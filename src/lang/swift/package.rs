use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) struct Package {
    // SwiftPM compiles staged bindings too. Only tracked source files can
    // supply mutation sites, but every source contributes type declarations.
    pub sources: BTreeMap<String, Vec<String>>,
    // SwiftPM normalizes target names such as "My-Lib" for the compiler.
    pub modules: BTreeMap<String, String>,
    pub tracked: BTreeSet<String>,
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

// Hash the completed snapshot, rejecting symlinks outside the worker tree.
pub(super) fn artifact(src: &Path, root: &Path, hash: &mut Sha256, depth: usize) -> Result<()> {
    artifact_inner(src, root, hash, depth, false)
}

fn artifact_inner(
    src: &Path,
    root: &Path,
    hash: &mut Sha256,
    depth: usize,
    binary: bool,
) -> Result<()> {
    if depth > 64 {
        bail!("artifact nesting or symlink cycle: {}", src.display());
    }
    let metadata = std::fs::symlink_metadata(src)?;
    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(src)?;
        if binary && target.is_absolute() {
            bail!(
                "absolute symlink in binary artifact is unsupported: {}",
                src.display()
            );
        }
        let resolved = src
            .canonicalize()
            .with_context(|| format!("resolving artifact link {}", src.display()))?;
        if !resolved.starts_with(root) {
            bail!("artifact link escapes root: {}", src.display());
        }
        let bytes = target.as_os_str().as_encoded_bytes();
        hash.update(b"symlink\0");
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
        return artifact_inner(&resolved, root, hash, depth + 1, binary);
    }
    let resolved = src
        .canonicalize()
        .with_context(|| format!("resolving {}", src.display()))?;
    if !resolved.starts_with(root) {
        bail!("artifact escapes repository: {}", src.display());
    }
    if resolved.is_dir() {
        hash.update(b"directory\0");
        let mut entries = std::fs::read_dir(&resolved)?.collect::<std::io::Result<Vec<_>>>()?;
        hash.update((entries.len() as u64).to_le_bytes());
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_str().context("non-UTF8 artifact name")?;
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
            artifact_inner(&entry.path(), root, hash, depth + 1, binary)?;
        }
    } else if resolved.is_file() {
        hash.update(b"file\0");
        let mut file = std::fs::File::open(&resolved)?;
        // SwiftPM artifact bundles can supply executable tools. The same
        // bytes without execute permission are not the same build input.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hash.update((file.metadata()?.permissions().mode() & 0o111).to_le_bytes());
        }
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

// Binary bundles need their own root: links within a versioned framework
// must remain links, and may not refer to a sibling artifact in the repo.
fn stage_binary_entry(
    src: &Path,
    dst: &Path,
    source_root: &Path,
    staged_root: &Path,
    tree: &Path,
    materialize: bool,
    depth: usize,
) -> Result<()> {
    if depth > 64 {
        bail!("artifact nesting or symlink cycle: {}", src.display());
    }
    if !src.starts_with(source_root) || !dst.starts_with(staged_root) {
        bail!("binary artifact entry escapes root: {}", src.display());
    }
    let metadata = std::fs::symlink_metadata(src)?;
    let source = src
        .canonicalize()
        .with_context(|| format!("resolving binary artifact {}", src.display()))?;
    if !source.starts_with(source_root) {
        bail!("binary artifact link escapes root: {}", src.display());
    }
    let parent = dst.parent().context("binary artifact destination parent")?;
    safe_destination(tree, parent.strip_prefix(tree)?)?;
    let existing = match std::fs::symlink_metadata(dst) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(src)?;
        if target.is_absolute() {
            bail!(
                "absolute symlink in binary artifact is unsupported: {}",
                src.display()
            );
        }
        if let Some(existing) = existing {
            if !existing.file_type().is_symlink() || std::fs::read_link(dst)? != target {
                bail!("binary artifact link changed: {}", dst.display());
            }
        } else {
            if !materialize {
                bail!(
                    "existing Swift generation is missing artifact: {}",
                    dst.display()
                );
            }
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, dst)?;
            #[cfg(not(unix))]
            bail!("staging binary artifact symlinks requires Unix");
        }
    } else if metadata.is_dir() {
        if let Some(existing) = existing {
            if !existing.is_dir() || existing.file_type().is_symlink() {
                bail!("binary artifact directory changed: {}", dst.display());
            }
        } else {
            if !materialize {
                bail!(
                    "existing Swift generation is missing artifact: {}",
                    dst.display()
                );
            }
            std::fs::create_dir_all(dst)?;
        }
        let mut entries = std::fs::read_dir(src)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            stage_binary_entry(
                &entry.path(),
                &dst.join(entry.file_name()),
                source_root,
                staged_root,
                tree,
                materialize,
                depth + 1,
            )?;
        }
    } else if metadata.is_file() {
        if let Some(existing) = existing {
            if !existing.is_file() || existing.file_type().is_symlink() {
                bail!("binary artifact file changed: {}", dst.display());
            }
        } else {
            if !materialize {
                bail!(
                    "existing Swift generation is missing artifact: {}",
                    dst.display()
                );
            }
            std::fs::create_dir_all(parent)?;
            let mut input = std::fs::File::open(src)?;
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dst)?;
            std::io::copy(&mut input, &mut output)?;
            output.set_permissions(input.metadata()?.permissions())?;
        }
    } else {
        bail!("unsupported binary artifact: {}", src.display());
    }
    Ok(())
}

fn ignored_entries(original: &Path, requested: &Path) -> Result<Vec<PathBuf>> {
    let bytes = output(
        Command::new("git")
            .current_dir(original)
            .args([
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
                "--",
            ])
            .arg(requested),
    )?;
    bytes
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let name = std::str::from_utf8(p).context("non-UTF8 ignored artifact")?;
            let path = relative(Path::new(""), Path::new(name))?;
            if !path.starts_with(requested) {
                bail!("ignored artifact escapes requested path: {name}");
            }
            Ok(path)
        })
        .collect()
}

fn stage_binary(
    original: &Path,
    tree: &Path,
    path: &Path,
    materialize: bool,
    hash: &mut Sha256,
) -> Result<()> {
    let dst = tree.join(path);
    let exists = match std::fs::symlink_metadata(&dst) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let ignored = if exists {
        ignored_entries(original, path)?
    } else {
        Vec::new()
    };
    // A fully tracked worker artifact does not depend on a live checkout copy.
    if !exists || !ignored.is_empty() {
        // Snapshot a root alias, while preserving links inside the artifact.
        let source_root = original
            .join(path)
            .canonicalize()
            .with_context(|| format!("resolving binary artifact {}", path.display()))?;
        if !source_root.starts_with(original) {
            bail!("binary artifact escapes repository: {}", path.display());
        }
        if exists {
            for entry in ignored {
                let suffix = entry.strip_prefix(path)?;
                let src = if suffix.as_os_str().is_empty() {
                    source_root.clone()
                } else {
                    source_root.join(suffix)
                };
                let target = if suffix.as_os_str().is_empty() {
                    dst.clone()
                } else {
                    dst.join(suffix)
                };
                stage_binary_entry(&src, &target, &source_root, &dst, tree, materialize, 0)?;
            }
        } else {
            stage_binary_entry(&source_root, &dst, &source_root, &dst, tree, materialize, 0)?;
        }
    }
    let staged_root = dst.canonicalize()?;
    if !staged_root.starts_with(tree) {
        bail!("binary artifact escapes worker: {}", dst.display());
    }
    artifact_inner(&staged_root, &staged_root, hash, 0, true)
}

fn swift(package: &Path, verb: &str, pinned: bool) -> Result<Value> {
    let mut cmd = super::environment::current()?.command("swift");
    cmd.current_dir(package)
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

fn verify_resolution(tree: &Path, rel: &Path, expected: &[u8]) -> Result<()> {
    safe_destination(tree, rel)?;
    let existing = std::fs::read(tree.join(rel))
        .context("existing Swift generation is missing Package.resolved")?;
    if existing != expected {
        bail!("existing Swift generation has altered Package.resolved");
    }
    Ok(())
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
    materialize: bool,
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
        if materialize {
            install_resolution(&tree, &lock_rel, bytes)?;
        } else {
            verify_resolution(&tree, &lock_rel, bytes)?;
        }
    }
    let mut hash = Sha256::new();
    let env = super::environment::current()?;
    hash.update(output(env.command("swift").arg("--version"))?);
    let target_info = output(env.command("swift").arg("-print-target-info"))?;
    let target_json: Value =
        serde_json::from_slice(&target_info).context("parsing swift target info")?;
    let target = target_json["target"]["triple"]
        .as_str()
        .context("missing Swift target triple")?
        .to_owned();
    hash.update(&target_info);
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
        let manifest = swift(&package, "dump-package", false)?;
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
                let name = path.to_str().context("non-UTF8 artifact path")?;
                hash.update((name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                stage_binary(&original, &tree, &path, materialize, &mut hash)?;
            }
        }
        // Generated ignored Swift can be required for describing FFI packages.
        if has_local_binary {
            for path in ignored_entries(&original, &rel.join("Sources"))? {
                let name = path.to_str().context("non-UTF8 ignored source")?;
                if !name.ends_with(".swift") {
                    continue;
                }
                let dst = tree.join(&path);
                hash.update((name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                // Generated bindings can be root aliases into the repository.
                let source = original.join(&path).canonicalize()?;
                if !source.starts_with(&original) {
                    bail!("generated binding escapes repository: {}", path.display());
                }
                stage_binary_entry(&source, &dst, &source, &dst, &tree, materialize, 0)?;
                artifact(&dst, &tree, &mut hash, 0)?;
            }
        }
    }
    let resolution = if has_remote {
        if let Some(bytes) = pinned {
            Some(bytes.to_vec())
        } else if resolve {
            if !materialize {
                bail!("existing Swift generation requires pinned Package.resolved");
            }
            safe_destination(&tree, &lock_rel)?;
            output(
                env.command("swift")
                    .current_dir(&selected)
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
    let description = swift(&selected, "describe", resolution.is_some())?;
    let mut sources = BTreeMap::new();
    let mut modules = BTreeMap::new();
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
        modules.insert(
            name.to_owned(),
            target["c99name"].as_str().unwrap_or(name).to_owned(),
        );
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
            let full = tree.join(&path).canonicalize()?;
            if !full.starts_with(&selected) {
                bail!("source escapes package: {}", repo_path);
            }
            files.push(repo_path.to_owned());
        }
        files.sort();
        sources.insert(name.to_owned(), files);
    }
    Ok(Package {
        sources,
        modules,
        tracked,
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
    fn framework_digest_distinguishes_siblings_from_nested_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        std::fs::create_dir(root.join("A"))?;
        std::fs::write(root.join("B"), b"library")?;
        let digest = || -> Result<_> {
            let mut hash = Sha256::new();
            artifact(&root, &root, &mut hash, 0)?;
            Ok(hash.finalize())
        };
        let siblings = digest()?;
        std::fs::rename(root.join("B"), root.join("A/B"))?;
        assert_ne!(siblings, digest()?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn artifact_digest_tracks_executable_permissions() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let tool = root.join("tool");
        std::fs::write(&tool, b"#!/bin/sh\n")?;
        let digest = |mode| -> Result<_> {
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(mode))?;
            let mut hash = Sha256::new();
            artifact(&root, &root, &mut hash, 0)?;
            Ok(hash.finalize())
        };
        let plain = digest(0o644)?;
        let executable = digest(0o755)?;
        assert_ne!(plain, executable);
        assert_ne!(executable, digest(0o744)?);
        assert_eq!(plain, digest(0o644)?);
        Ok(())
    }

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

    #[test]
    fn validation_requires_exact_existing_resolution() {
        let tree = tempfile::tempdir().unwrap();
        let path = Path::new("Package.resolved");
        assert!(verify_resolution(tree.path(), path, b"pinned").is_err());
        std::fs::write(tree.path().join(path), b"changed").unwrap();
        assert!(verify_resolution(tree.path(), path, b"pinned").is_err());
        std::fs::write(tree.path().join(path), b"pinned").unwrap();
        verify_resolution(tree.path(), path, b"pinned").unwrap();
    }

    #[test]
    fn overlays_missing_binary_without_overwriting_and_checks_resume() {
        let original = tempfile::tempdir().unwrap();
        let worker = tempfile::tempdir().unwrap();
        let original_root = original.path().canonicalize().unwrap();
        let worker_root = worker.path().canonicalize().unwrap();
        let src = original_root.as_path().join("Framework");
        let dst = worker_root.as_path().join("Framework");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("metadata"), b"original").unwrap();
        std::fs::write(dst.join("metadata"), b"tracked").unwrap();
        std::fs::write(src.join("binary"), b"binary").unwrap();
        assert!(stage_binary_entry(
            &src.join("binary"),
            &dst.join("binary"),
            original_root.as_path(),
            worker_root.as_path(),
            worker_root.as_path(),
            false,
            0
        )
        .is_err());
        stage_binary_entry(
            &src.join("binary"),
            &dst.join("binary"),
            original_root.as_path(),
            worker_root.as_path(),
            worker_root.as_path(),
            true,
            0,
        )
        .unwrap();
        assert_eq!(std::fs::read(dst.join("metadata")).unwrap(), b"tracked");
        let mut first = Sha256::new();
        artifact(&dst, worker_root.as_path(), &mut first, 0).unwrap();
        stage_binary_entry(
            &src.join("binary"),
            &dst.join("binary"),
            original_root.as_path(),
            worker_root.as_path(),
            worker_root.as_path(),
            false,
            0,
        )
        .unwrap();
        let mut second = Sha256::new();
        artifact(&dst, worker_root.as_path(), &mut second, 0).unwrap();
        assert_eq!(first.finalize(), second.finalize());
        std::fs::remove_file(dst.join("binary")).unwrap();
        assert!(stage_binary_entry(
            &src.join("binary"),
            &dst.join("binary"),
            original_root.as_path(),
            worker_root.as_path(),
            worker_root.as_path(),
            false,
            0
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_artifact_symlink_outside_tree() {
        let original = tempfile::tempdir().unwrap();
        let worker = tempfile::tempdir().unwrap();
        let original_root = original.path().canonicalize().unwrap();
        let worker_root = worker.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("binary"), b"outside").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("binary"),
            original_root.as_path().join("binary"),
        )
        .unwrap();
        assert!(stage_binary_entry(
            &original_root.as_path().join("binary"),
            &worker_root.as_path().join("binary"),
            original_root.as_path(),
            worker_root.as_path(),
            worker_root.as_path(),
            true,
            0
        )
        .is_err());
    }

    #[cfg(unix)]
    fn git_init(root: &Path) {
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
    }

    #[cfg(unix)]
    fn versioned_framework(root: &Path) {
        use std::os::unix::fs::{symlink, PermissionsExt};
        std::fs::create_dir_all(root.join("Versions/A/Resources")).unwrap();
        std::fs::write(root.join("Versions/A/Example"), b"executable").unwrap();
        std::fs::set_permissions(
            root.join("Versions/A/Example"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(root.join("Versions/A/Resources/info"), b"data").unwrap();
        symlink("A", root.join("Versions/Current")).unwrap();
        symlink("Versions/Current/Example", root.join("Example")).unwrap();
        symlink("Versions/Current/Resources", root.join("Resources")).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn ignored_root_alias_snapshots_versioned_links_and_validates_resume() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let original_tmp = tempfile::tempdir().unwrap();
        let worker_tmp = tempfile::tempdir().unwrap();
        let original = original_tmp.path().canonicalize().unwrap();
        let tree = worker_tmp.path().canonicalize().unwrap();
        git_init(&original);
        std::fs::write(original.join(".gitignore"), "/Bundle.xcframework\n").unwrap();
        let real = original.join("generated/Bundle.xcframework");
        versioned_framework(&real);
        symlink(
            "generated/Bundle.xcframework",
            original.join("Bundle.xcframework"),
        )
        .unwrap();
        let path = Path::new("Bundle.xcframework");
        let mut first = Sha256::new();
        stage_binary(&original, &tree, path, true, &mut first).unwrap();
        let dst = tree.join(path);
        assert!(std::fs::symlink_metadata(&dst).unwrap().is_dir());
        assert_eq!(
            std::fs::read_link(dst.join("Versions/Current")).unwrap(),
            Path::new("A")
        );
        assert_eq!(
            std::fs::read_link(dst.join("Example")).unwrap(),
            Path::new("Versions/Current/Example")
        );
        assert_eq!(
            std::fs::read_link(dst.join("Resources")).unwrap(),
            Path::new("Versions/Current/Resources")
        );
        assert_ne!(
            std::fs::metadata(dst.join("Versions/A/Example"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
        let mut second = Sha256::new();
        stage_binary(&original, &tree, path, false, &mut second).unwrap();
        assert_eq!(first.finalize(), second.finalize());
        std::fs::remove_file(dst.join("Versions/A/Example")).unwrap();
        assert!(stage_binary(&original, &tree, path, false, &mut Sha256::new()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn partial_ignored_framework_overlays_links_and_preserves_tracked_files() {
        let original_tmp = tempfile::tempdir().unwrap();
        let worker_tmp = tempfile::tempdir().unwrap();
        let original = original_tmp.path().canonicalize().unwrap();
        let tree = worker_tmp.path().canonicalize().unwrap();
        git_init(&original);
        std::fs::write(original.join(".gitignore"), "/Bundle.xcframework/Example\n/Bundle.xcframework/Resources\n/Bundle.xcframework/Versions/\n").unwrap();
        let src = original.join("Bundle.xcframework");
        versioned_framework(&src);
        std::fs::write(src.join("Info.plist"), b"original metadata").unwrap();
        let dst = tree.join("Bundle.xcframework");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("Info.plist"), b"tracked metadata").unwrap();
        let mut first = Sha256::new();
        stage_binary(
            &original,
            &tree,
            Path::new("Bundle.xcframework"),
            true,
            &mut first,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(dst.join("Info.plist")).unwrap(),
            b"tracked metadata"
        );
        assert!(std::fs::symlink_metadata(dst.join("Example"))
            .unwrap()
            .file_type()
            .is_symlink());
        let mut second = Sha256::new();
        stage_binary(
            &original,
            &tree,
            Path::new("Bundle.xcframework"),
            false,
            &mut second,
        )
        .unwrap();
        assert_eq!(first.finalize(), second.finalize());
    }

    #[cfg(unix)]
    #[test]
    fn binary_links_reject_escape_cycles_absolute_and_hash_retargeting() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let bundle = root.join("bundle");
        std::fs::create_dir(&bundle).unwrap();
        std::fs::write(bundle.join("a"), b"same").unwrap();
        std::fs::write(bundle.join("b"), b"same").unwrap();
        symlink("a", bundle.join("link")).unwrap();
        let mut first = Sha256::new();
        artifact_inner(&bundle, &bundle, &mut first, 0, true).unwrap();
        std::fs::remove_file(bundle.join("link")).unwrap();
        symlink("b", bundle.join("link")).unwrap();
        let mut second = Sha256::new();
        artifact_inner(&bundle, &bundle, &mut second, 0, true).unwrap();
        assert_ne!(first.finalize(), second.finalize());
        std::fs::remove_file(bundle.join("link")).unwrap();
        std::fs::write(root.join("outside"), b"outside").unwrap();
        symlink("../outside", bundle.join("link")).unwrap();
        assert!(artifact_inner(&bundle, &bundle, &mut Sha256::new(), 0, true).is_err());
        std::fs::remove_file(bundle.join("link")).unwrap();
        symlink("loop", bundle.join("link")).unwrap();
        symlink("link", bundle.join("loop")).unwrap();
        assert!(artifact_inner(&bundle, &bundle, &mut Sha256::new(), 0, true).is_err());
        std::fs::remove_file(bundle.join("link")).unwrap();
        std::fs::remove_file(bundle.join("loop")).unwrap();
        symlink(bundle.join("a"), bundle.join("link")).unwrap();
        assert!(artifact_inner(&bundle, &bundle, &mut Sha256::new(), 0, true).is_err());
        artifact(&bundle, &bundle, &mut Sha256::new(), 0).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn source_binary_links_cannot_escape_artifact_or_form_cycles() {
        use std::os::unix::fs::symlink;
        let original_tmp = tempfile::tempdir().unwrap();
        let worker_tmp = tempfile::tempdir().unwrap();
        let original = original_tmp.path().canonicalize().unwrap();
        let tree = worker_tmp.path().canonicalize().unwrap();
        let source = original.join("bundle");
        let dst = tree.join("bundle");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(original.join("outside"), b"outside").unwrap();
        symlink("../outside", source.join("link")).unwrap();
        assert!(stage_binary_entry(&source, &dst, &source, &dst, &tree, true, 0).is_err());
        std::fs::remove_file(source.join("link")).unwrap();
        symlink("loop", source.join("link")).unwrap();
        symlink("link", source.join("loop")).unwrap();
        assert!(stage_binary_entry(&source, &dst, &source, &dst, &tree, true, 0).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn ignored_file_alias_resumes_and_fully_tracked_bundle_needs_no_source() {
        use std::os::unix::fs::symlink;
        let original_tmp = tempfile::tempdir().unwrap();
        let worker_tmp = tempfile::tempdir().unwrap();
        let original = original_tmp.path().canonicalize().unwrap();
        let tree = worker_tmp.path().canonicalize().unwrap();
        git_init(&original);
        std::fs::write(original.join(".gitignore"), "/alias.a\n").unwrap();
        std::fs::write(original.join("real.a"), b"payload").unwrap();
        symlink("real.a", original.join("alias.a")).unwrap();
        let mut first = Sha256::new();
        stage_binary(&original, &tree, Path::new("alias.a"), true, &mut first).unwrap();
        let mut second = Sha256::new();
        stage_binary(&original, &tree, Path::new("alias.a"), false, &mut second).unwrap();
        assert_eq!(first.finalize(), second.finalize());
        std::fs::create_dir(tree.join("tracked.xcframework")).unwrap();
        std::fs::write(tree.join("tracked.xcframework/info"), b"tracked").unwrap();
        stage_binary(
            &original,
            &tree,
            Path::new("tracked.xcframework"),
            false,
            &mut Sha256::new(),
        )
        .unwrap();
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
