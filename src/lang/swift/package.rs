use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) struct Package {
    pub sources: BTreeMap<String, Vec<String>>,
    pub fingerprint: String,
    pub target: String,
    pub resolution: Option<Vec<u8>>,
}

fn output(cmd: &mut Command) -> Result<Vec<u8>> {
    let result = cmd.output().context("starting package discovery command")?;
    if !result.status.success() {
        bail!(
            "package discovery command failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    Ok(result.stdout)
}

// Normalize before joining, so ../ paths can refer to siblings but not escape the tree.
fn relative(base: &Path, path: &Path) -> Result<PathBuf> {
    let mut result = base.to_path_buf();
    for part in path.components() {
        match part {
            Component::Normal(p) => result.push(p),
            Component::CurDir => (),
            Component::ParentDir => {
                if !result.pop() {
                    bail!("path escapes repository: {}", path.display());
                }
            }
            _ => bail!("absolute or invalid path: {}", path.display()),
        }
    }
    Ok(result)
}

// Hash a tree deterministically. Copy only when requested; all resolved paths must
// remain within the supplied root. The depth limit also rejects symlink cycles.
fn artifact(
    src: &Path,
    dst: Option<&Path>,
    root: &Path,
    hash: &mut Sha256,
    depth: usize,
) -> Result<()> {
    if depth > 64 {
        bail!("artifact nesting or symlink cycle: {}", src.display());
    }
    let resolved = src
        .canonicalize()
        .with_context(|| format!("resolving {}", src.display()))?;
    if !resolved.starts_with(root) {
        bail!("artifact escapes repository: {}", src.display());
    }
    if resolved.is_dir() {
        hash.update(b"directory\0");
        if let Some(dst) = dst {
            std::fs::create_dir_all(dst)?;
        }
        let mut entries = std::fs::read_dir(&resolved)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_str().context("non-UTF8 artifact name")?;
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
            let child_dst = dst.map(|p| p.join(name));
            artifact(&entry.path(), child_dst.as_deref(), root, hash, depth + 1)?;
        }
    } else if resolved.is_file() {
        hash.update(b"file\0");
        // Hash the exact snapshot SwiftPM will read, even when a sibling
        // build replaces the input between discovery and copying.
        let snapshot = if let Some(dst) = dst {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&resolved, dst)?;
            dst
        } else {
            &resolved
        };
        let mut file = std::fs::File::open(snapshot)?;
        let mut file_hash = Sha256::new();
        let mut buf = [0u8; 65536];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file_hash.update(&buf[..n]);
        }
        hash.update(file_hash.finalize());
    } else {
        bail!("unsupported artifact: {}", src.display());
    }
    Ok(())
}

fn safe_destination(tree: &Path, relative: &Path) -> Result<()> {
    let mut path = tree.to_path_buf();
    for part in relative.components() {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!("worker path contains symlink: {}", path.display())
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn swift(cfg: &crate::config::Config, package: &Path, verb: &str, pinned: bool) -> Result<Value> {
    let mut cmd = Command::new("swift");
    cmd.current_dir(package)
        .envs(&cfg.build_env)
        .args(["package", "--package-path"])
        .arg(package)
        .args(["--manifest-cache", "none"]);
    if pinned {
        cmd.arg("--force-resolved-versions");
    }
    cmd.arg(verb);
    if verb == "describe" {
        cmd.args(["--type", "json"]);
    }
    serde_json::from_slice(&output(&mut cmd)?).context("parsing swift package JSON")
}

// Install by replacing a directory entry, never by following a lockfile link.
fn install_resolution(tree: &Path, rel: &Path, bytes: &[u8]) -> Result<()> {
    safe_destination(tree, rel)?;
    let dst = tree.join(rel);
    let dir = dst.parent().context("lockfile parent")?;
    let mut tmp;
    let mut file;
    loop {
        tmp = dir.join(format!(
            ".quicksilver-resolved-{:016x}",
            rand::random::<u64>()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(f) => {
                file = f;
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        drop(file);
        safe_destination(tree, rel)?;
        std::fs::rename(&tmp, &dst)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn remote_dependency(dep: &Value) -> Result<bool> {
    if dep.get("fileSystem").is_some() {
        Ok(false)
    } else if dep.get("sourceControl").is_some() || dep.get("registry").is_some() {
        Ok(true)
    } else {
        bail!("unrecognized SwiftPM dependency: {dep}")
    }
}

pub(crate) fn prepare(
    cfg: &crate::config::Config,
    worker: &Path,
    pinned: Option<&[u8]>,
    resolve: bool,
) -> Result<Package> {
    let original = crate::worktree::repo_of(&cfg.repo_root)?
        .toplevel
        .canonicalize()?;
    let selected = worker.canonicalize()?;
    let mut tree = selected.clone();
    for _ in Path::new(&cfg.prefix).components() {
        tree = tree
            .parent()
            .context("invalid package prefix")?
            .to_path_buf();
    }
    let tree = tree.canonicalize()?;
    if tree == original {
        bail!("Swift package worker must be separate from user repository");
    }
    let selected_rel = selected.strip_prefix(&tree)?.to_path_buf();
    let lock_rel = selected_rel.join("Package.resolved");
    safe_destination(&tree, &lock_rel)?;
    if let Some(bytes) = pinned {
        install_resolution(&tree, &lock_rel, bytes)?;
    }
    let mut hash = Sha256::new();
    hash.update(output(
        Command::new("swift").envs(&cfg.build_env).arg("--version"),
    )?);
    let target_info = output(
        Command::new("swift")
            .envs(&cfg.build_env)
            .arg("-print-target-info"),
    )?;
    let target_json: Value =
        serde_json::from_slice(&target_info).context("parsing swift target info")?;
    let target = target_json["target"]["triple"]
        .as_str()
        .context("missing Swift target triple")?
        .to_owned();
    hash.update(&target_info);
    hash.update(serde_json::to_vec(&cfg.build_env)?);
    let mut pending = vec![selected_rel.clone()];
    let mut seen = BTreeSet::new();
    let mut has_remote = false;
    while let Some(rel) = pending.pop() {
        if !seen.insert(rel.clone()) {
            continue;
        }
        let package = tree.join(&rel);
        if !package.canonicalize()?.starts_with(&tree) {
            bail!("package escapes worker tree");
        }
        let manifest = swift(cfg, &package, "dump-package", false)?;
        for dep in manifest["dependencies"].as_array().into_iter().flatten() {
            has_remote |= remote_dependency(dep)?;
            if let Some(local) = dep["fileSystem"].as_array() {
                for item in local {
                    let path = Path::new(item["path"].as_str().context("local dependency path")?);
                    let dep_rel = path
                        .strip_prefix(&tree)
                        .context("local dependency escapes worker")?;
                    let dep_rel = relative(Path::new(""), dep_rel)?;
                    if !tree.join(&dep_rel).canonicalize()?.starts_with(&tree) {
                        bail!("local dependency escapes worker");
                    }
                    pending.push(dep_rel);
                }
            }
        }
        let mut has_local_binary = false;
        for target in manifest["targets"].as_array().into_iter().flatten() {
            if target["type"] != "binary" {
                continue;
            }
            if let Some(path) = target["path"].as_str() {
                has_local_binary = true;
                let path = relative(&rel, Path::new(path))?;
                let dst = tree.join(&path);
                let name = path.to_str().context("non-UTF8 artifact path")?;
                hash.update((name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                // Existing artifacts, including tracked symlinks, are read only.
                // Resolving them still must not leave the worker tree.
                if std::fs::symlink_metadata(&dst).is_ok() {
                    artifact(&dst, None, &tree, &mut hash, 0)?;
                } else {
                    safe_destination(&tree, &path)?;
                    artifact(&original.join(&path), Some(&dst), &original, &mut hash, 0)?;
                }
            }
        }
        // Generated ignored Swift can be required for describing FFI packages.
        if has_local_binary {
            let mut git = Command::new("git");
            git.current_dir(&original)
                .args([
                    "ls-files",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "-z",
                    "--",
                ])
                .arg(rel.join("Sources"));
            for file in output(&mut git)?
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
            {
                let name = std::str::from_utf8(file).context("non-UTF8 ignored source")?;
                if !name.ends_with(".swift") {
                    continue;
                }
                let path = relative(Path::new(""), Path::new(name))?;
                let dst = tree.join(&path);
                hash.update((name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                if std::fs::symlink_metadata(&dst).is_ok() {
                    artifact(&dst, None, &tree, &mut hash, 0)?;
                } else {
                    safe_destination(&tree, &path)?;
                    artifact(&original.join(&path), Some(&dst), &original, &mut hash, 0)?;
                }
            }
        }
    }
    let resolution = if has_remote {
        if let Some(bytes) = pinned {
            Some(bytes.to_vec())
        } else if resolve {
            safe_destination(&tree, &lock_rel)?;
            output(
                Command::new("swift")
                    .current_dir(&selected)
                    .envs(&cfg.build_env)
                    .args(["package", "--package-path"])
                    .arg(&selected)
                    .args(["--manifest-cache", "none", "resolve"]),
            )?;
            safe_destination(&tree, &lock_rel)?;
            Some(
                std::fs::read(tree.join(&lock_rel))
                    .context("reading SwiftPM Package.resolved after resolve")?,
            )
        } else {
            None
        }
    } else {
        if pinned.is_some() {
            bail!("pinned SwiftPM resolution supplied without remote dependencies");
        }
        None
    };
    if let Some(bytes) = &resolution {
        hash.update(b"SwiftPM Package.resolved\0");
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    let tracked = output(
        Command::new("git")
            .current_dir(&selected)
            .args(["ls-files", "-z", "--", "."]),
    )?;
    let tracked: BTreeSet<_> = tracked
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8(p.to_vec()))
        .collect::<std::result::Result<_, _>>()?;
    let description = swift(cfg, &selected, "describe", resolution.is_some())?;
    let mut sources = BTreeMap::new();
    for target in description["targets"]
        .as_array()
        .context("missing Swift targets")?
    {
        if target["module_type"] != "SwiftTarget"
            || !matches!(target["type"].as_str(), Some("library" | "executable"))
        {
            continue;
        }
        let name = target["name"].as_str().context("target name")?;
        let dir = Path::new(target["path"].as_str().context("target path")?);
        let mut files = Vec::new();
        for source in target["sources"].as_array().context("target sources")? {
            let path = relative(
                &selected_rel,
                &dir.join(source.as_str().context("source path")?),
            )?;
            let package_path = path
                .strip_prefix(&selected_rel)
                .context("source escapes package")?;
            let repo_path = package_path.to_str().context("non-UTF8 source path")?;
            if tracked.contains(repo_path) {
                let full = tree.join(&path).canonicalize()?;
                if !full.starts_with(&selected) {
                    bail!("source escapes package: {}", repo_path);
                }
                files.push(
                    path.strip_prefix(&selected_rel)?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        files.sort();
        sources.insert(name.to_owned(), files);
    }
    Ok(Package {
        sources,
        target,
        resolution,
        fingerprint: format!("{:x}", hash.finalize()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_source_control_and_registry_dependencies() {
        assert!(!remote_dependency(&json!({"fileSystem": []})).unwrap());
        assert!(remote_dependency(&json!({"sourceControl": []})).unwrap());
        assert!(remote_dependency(&json!({"registry": []})).unwrap());
        assert!(remote_dependency(&json!({"unknown": []})).is_err());
    }

    #[test]
    fn installs_exact_resolution_and_replaces_existing_file() {
        let tree = tempfile::tempdir().unwrap();
        let lock = Path::new("Package.resolved");
        std::fs::write(tree.path().join(lock), b"old").unwrap();
        install_resolution(tree.path(), lock, b"pinned\n").unwrap();
        assert_eq!(std::fs::read(tree.path().join(lock)).unwrap(), b"pinned\n");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_resolution_without_touching_target() {
        let tree = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target");
        std::fs::write(&target, b"original").unwrap();
        std::os::unix::fs::symlink(&target, tree.path().join("Package.resolved")).unwrap();
        assert!(
            install_resolution(tree.path(), Path::new("Package.resolved"), b"changed").is_err()
        );
        assert_eq!(std::fs::read(target).unwrap(), b"original");
    }
}
