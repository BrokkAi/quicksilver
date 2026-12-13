//! Disposable Go compilation attempts and source identity.
use super::toolchain::{GoPackage, ResolvedGoEnv};
use crate::exec::test::{BinariesManifest, ChildExecutable, ManifestTest};
use crate::lang::{GoConfig, GoProvenance, GoRuntimeTarget, Language};
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn flags(cmd: &mut Command, cfg: &GoConfig, env: &ResolvedGoEnv) {
    cmd.arg(format!("-mod={}", env.mod_mode(cfg)));
    if cfg.race {
        cmd.arg("-race");
    }
    if !cfg.tags.is_empty() {
        cmd.arg(format!("-tags={}", cfg.tags.join(",")));
    }
}

/// Compile only packages with production source. The discard path belongs to the attempt.
pub fn compile_production_packages(
    env: &ResolvedGoEnv,
    cfg: &GoConfig,
    packages: &[GoPackage],
    attempt: &Path,
) -> Result<u64> {
    compile_production_counted(env, cfg, packages, attempt, None)
}

pub(crate) fn compile_production_counted(
    env: &ResolvedGoEnv,
    cfg: &GoConfig,
    packages: &[GoPackage],
    attempt: &Path,
    counter: Option<&std::cell::Cell<u64>>,
) -> Result<u64> {
    let names: Vec<_> = packages
        .iter()
        .filter(|p| !p.go_files.is_empty() || !p.cgo_files.is_empty())
        .map(|p| p.import_path.as_str())
        .collect();
    if names.is_empty() {
        return Ok(0);
    }
    let discard = if cfg!(unix) {
        PathBuf::from("/dev/null")
    } else {
        attempt.join("discard.exe")
    };
    let dir = env
        .values
        .get("GOMOD")
        .map(Path::new)
        .and_then(Path::parent)
        .context("missing Go module directory")?;
    let chunk_size = if cfg!(unix) { names.len() } else { 1 };
    let mut invocations = 0;
    for chunk in names.chunks(chunk_size) {
        let mut cmd = env.command(dir);
        cmd.arg("build");
        flags(&mut cmd, cfg, env);
        if let Some(counter) = counter {
            counter.set(counter.get() + 1);
        }
        let out = cmd
            .arg("-o")
            .arg(&discard)
            .args(chunk)
            .output()
            .context("go build")?;
        invocations += 1;
        if !out.status.success() {
            bail!("go build: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
    Ok(invocations)
}

/// Hash the complete workspace tree, including regular files, directories, and in-tree or
/// dangling symlinks. Special files and symlinks resolving outside the managed tree or into
/// `.git`/`.quicksilver` are rejected; managed state is excluded from traversal.
pub fn compute_source_digest(
    worker: &Path,
    prefix: &str,
    commit: &str,
    map_id: &str,
    generation: u32,
    provenance: &GoProvenance,
    runtime_targets: &[GoRuntimeTarget],
) -> Result<String> {
    let root = worker.canonicalize()?;
    #[cfg(unix)]
    fn path_bytes(path: &std::ffi::OsStr) -> Vec<u8> {
        use std::os::unix::ffi::OsStrExt;
        path.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    fn path_bytes(path: &std::ffi::OsStr) -> Vec<u8> {
        path.to_string_lossy().as_bytes().to_vec()
    }
    type DigestEntry = (Vec<u8>, u8, u32, Vec<u8>, Vec<u8>);
    let mut files: Vec<DigestEntry> = Vec::new();
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if dir == root && (name == ".git" || name == ".quicksilver") {
                continue;
            }
            let typ = entry.file_type()?;
            let path = entry.path();
            let rel = path_bytes(path.strip_prefix(&root)?.as_os_str());
            let meta = std::fs::symlink_metadata(&path)?;
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o777
            };
            #[cfg(not(unix))]
            let mode = if meta.permissions().readonly() {
                0o444
            } else {
                0o644
            };
            if typ.is_dir() {
                files.push((rel, b'd', mode, Vec::new(), Vec::new()));
                dirs.push(path);
            } else if typ.is_file() {
                files.push((
                    rel,
                    b'f',
                    mode,
                    Sha256::digest(std::fs::read(&path)?).to_vec(),
                    Vec::new(),
                ));
            } else if typ.is_symlink() {
                let target = std::fs::read_link(&path)?;
                let (kind, resolved_rel) = match std::fs::canonicalize(&path) {
                    Ok(resolved) => {
                        if !resolved.starts_with(&root)
                            || resolved.starts_with(root.join(".git"))
                            || resolved.starts_with(root.join(".quicksilver"))
                        {
                            bail!(
                                "symlink in Go workspace resolves outside managed tree: {} -> {}",
                                path.display(),
                                resolved.display()
                            );
                        }
                        (b'l', path_bytes(resolved.strip_prefix(&root)?.as_os_str()))
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => (b'L', Vec::new()),
                    Err(err) => {
                        return Err(err).with_context(|| {
                            format!("resolve symlink in Go workspace: {}", path.display())
                        });
                    }
                };
                files.push((rel, kind, 0, path_bytes(target.as_os_str()), resolved_rel));
            } else {
                bail!(
                    "unsupported special file in Go workspace: {}",
                    path.display()
                );
            }
        }
    }
    files.sort();
    let mut targets = runtime_targets.to_vec();
    targets.sort_by(|a, b| {
        (&a.import_path, &a.generated_rel_path).cmp(&(&b.import_path, &b.generated_rel_path))
    });
    let data = serde_json::to_vec(&(
        prefix, commit, map_id, generation, provenance, targets, files,
    ))?;
    Ok(format!("{:x}", Sha256::digest(data)))
}

fn is_go_version_element(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2
        || bytes[0] != b'v'
        || bytes[1] == b'0'
        || (bytes[1] == b'1' && bytes.len() == 2)
    {
        return false;
    }
    bytes[1..].iter().all(u8::is_ascii_digit)
}

fn exe_from_import_path(import_path: &str) -> Result<&str> {
    let trimmed = import_path.trim_end_matches('/');
    let (parent, elem) = match trimmed.rsplit_once('/') {
        Some((parent, elem)) => (Some(parent), elem),
        None => (None, trimmed),
    };
    let name = if let (Some(parent), true) = (parent, is_go_version_element(elem)) {
        parent.rsplit('/').next().unwrap_or(elem)
    } else {
        elem
    };
    anyhow::ensure!(
        !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0']),
        "invalid Go binary name derived from {import_path}"
    );
    Ok(name)
}

/// Refuse a staged generation unless its manifest describes the live source.
#[allow(clippy::too_many_arguments)]
pub fn verify_generation_source(
    run_dir: &Path,
    worker: &Path,
    prefix: &str,
    commit: &str,
    map_id: &str,
    generation: u32,
    provenance: &GoProvenance,
    runtime_targets: &[GoRuntimeTarget],
) -> Result<()> {
    let result = (|| -> Result<()> {
        let path = run_dir.join("manifest.json");
        let manifest: BinariesManifest = serde_json::from_slice(&std::fs::read(path)?)?;
        anyhow::ensure!(manifest.language == Language::Go, "generation is not Go");
        anyhow::ensure!(
            manifest.go_provenance.as_ref() == Some(provenance),
            "generation provenance changed"
        );
        let expected = manifest
            .source_digest
            .context("generation has no source digest")?;
        let actual = compute_source_digest(
            worker,
            prefix,
            commit,
            map_id,
            generation,
            provenance,
            runtime_targets,
        )?;
        anyhow::ensure!(actual == expected, "generation source changed");
        Ok(())
    })();
    result
        .context("Go generation does not match the live source; run `quicksilver build --rebuild`")
}

pub struct AttemptBuild {
    pub attempt_dir: PathBuf,
    pub manifest: BinariesManifest,
    pub build_invocations: u64,
    published: bool,
}
impl Drop for AttemptBuild {
    fn drop(&mut self) {
        if !self.published {
            let _ = std::fs::remove_dir_all(&self.attempt_dir);
        }
    }
}
impl AttemptBuild {
    pub fn publish(mut self, final_run_dir: &Path) -> Result<PathBuf> {
        anyhow::ensure!(
            !final_run_dir.exists(),
            "generation already exists: {}",
            final_run_dir.display()
        );
        if let Some(parent) = final_run_dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        rename_new(&self.attempt_dir, final_run_dir).context("publish Go attempt")?;
        self.published = true;
        Ok(final_run_dir.to_path_buf())
    }
}

#[cfg(target_os = "linux")]
fn rename_new(from: &Path, to: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both paths are valid NUL-terminated strings for this call.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn rename_new(from: &Path, to: &Path) -> Result<()> {
    anyhow::ensure!(!to.exists(), "generation already exists: {}", to.display());
    std::fs::rename(from, to)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn compile_test_attempt(
    session: &Path,
    worker: &Path,
    prefix: &str,
    env: &ResolvedGoEnv,
    cfg: &GoConfig,
    packages: &[GoPackage],
    tests_by_pkg: &BTreeMap<String, Vec<String>>,
    commit: &str,
    map_id: &str,
    generation: u32,
    provenance: &GoProvenance,
    runtime_targets: &[GoRuntimeTarget],
) -> Result<AttemptBuild> {
    compile_test_attempt_counted(
        session,
        worker,
        prefix,
        env,
        cfg,
        packages,
        tests_by_pkg,
        commit,
        map_id,
        generation,
        provenance,
        runtime_targets,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_test_attempt_counted(
    session: &Path,
    worker: &Path,
    prefix: &str,
    env: &ResolvedGoEnv,
    cfg: &GoConfig,
    packages: &[GoPackage],
    tests_by_pkg: &BTreeMap<String, Vec<String>>,
    commit: &str,
    map_id: &str,
    generation: u32,
    provenance: &GoProvenance,
    runtime_targets: &[GoRuntimeTarget],
    counter: Option<&std::cell::Cell<u64>>,
) -> Result<AttemptBuild> {
    let attempts = session.join("attempts");
    std::fs::create_dir_all(&attempts)?;
    let dir = loop {
        let p = attempts.join(format!(
            "{}{}",
            crate::sitemap::random_id(),
            crate::sitemap::random_id()
        ));
        match std::fs::create_dir(&p) {
            Ok(()) => break p,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    };
    let mut attempt = AttemptBuild {
        attempt_dir: dir,
        manifest: BinariesManifest::default(),
        build_invocations: 0,
        published: false,
    };
    let bins = attempt.attempt_dir.join("bins");
    std::fs::create_dir(&bins)?;
    let workspace = crate::worktree::under(worker, prefix).canonicalize()?;
    let mut children = Vec::new();
    if let Some(target) = &cfg.bin_target {
        let packages = env.load_packages(
            &workspace,
            &["./...".into()],
            &cfg.tags,
            cfg.race,
            env.mod_mode(cfg),
        )?;
        let pkg = super::toolchain::resolve_binary(target, &packages, &workspace)?;
        let name = exe_from_import_path(&pkg.import_path)?;
        let exe = env.values.get("GOEXE").map(String::as_str).unwrap_or("");
        let relative = PathBuf::from("bin").join(format!("{name}{exe}"));
        std::fs::create_dir_all(attempt.attempt_dir.join("bin"))?;
        let mut cmd = env.command(&workspace);
        cmd.arg("build");
        flags(&mut cmd, cfg, env);
        if let Some(counter) = counter {
            counter.set(counter.get() + 1);
        }
        let out = cmd
            .arg("-o")
            .arg(attempt.attempt_dir.join(&relative))
            .arg(&pkg.import_path)
            .output()
            .context("compile Go binary target")?;
        attempt.build_invocations += 1;
        if !out.status.success() {
            bail!(
                "go build {}: {}",
                pkg.import_path,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        children.push(ChildExecutable {
            sha256: crate::util::sha256_file(&attempt.attempt_dir.join(&relative))?,
            path: relative,
        });
    }
    let mut tests = Vec::new();
    for pkg in packages
        .iter()
        .filter(|p| !p.test_go_files.is_empty() || !p.x_test_go_files.is_empty())
    {
        let rel_dir = Path::new(&pkg.dir)
            .canonicalize()?
            .strip_prefix(&workspace)?
            .to_path_buf();
        let hash = crate::util::sha256_bytes(pkg.import_path.as_bytes());
        let exe = env.values.get("GOEXE").map(String::as_str).unwrap_or("");
        let binary = format!("bins/{}.test{}", &hash[..16], exe);
        let mut cmd = env.command(&workspace);
        cmd.args(["test", "-c", "-vet=off"]);
        flags(&mut cmd, cfg, env);
        if let Some(counter) = counter {
            counter.set(counter.get() + 1);
        }
        let out = cmd
            .arg("-o")
            .arg(attempt.attempt_dir.join(&binary))
            .arg(&pkg.import_path)
            .output()
            .with_context(|| format!("compile {}", pkg.import_path))?;
        attempt.build_invocations += 1;
        if !out.status.success() {
            bail!(
                "go test -c {}: {}",
                pkg.import_path,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        for name in tests_by_pkg.get(&pkg.import_path).into_iter().flatten() {
            tests.push(ManifestTest {
                name: name.clone(),
                binary: binary.clone(),
                cwd_rel: rel_dir.to_string_lossy().into_owned(),
                id: format!("{}::{name}", pkg.import_path),
                package: pkg.import_path.clone(),
            });
        }
    }
    attempt.manifest = BinariesManifest {
        language: Language::Go,
        go_provenance: Some(provenance.clone()),
        source_digest: Some(compute_source_digest(
            worker,
            prefix,
            commit,
            map_id,
            generation,
            provenance,
            runtime_targets,
        )?),
        mutant_id: "schema".into(),
        artifact_schema: 1,
        children,
        tests,
        ..Default::default()
    };
    let data = serde_json::to_vec_pretty(&attempt.manifest)?;
    std::fs::write(attempt.attempt_dir.join("manifest.json"), data)?;
    Ok(attempt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_names_follow_go_import_path_rules() {
        for (path, expected) in [
            ("example.com/app", "app"),
            ("example.com/app/cmd/tool", "tool"),
            ("example.com/app/v2", "app"),
            ("example.com/app/v10", "app"),
            ("example.com/app/v1", "v1"),
            ("example.com/app/v0", "v0"),
            ("example.com/app/v02", "v02"),
            ("app", "app"),
            ("v2", "v2"),
        ] {
            assert_eq!(exe_from_import_path(path).unwrap(), expected, "{path}");
        }
        for path in ["", ".", ".."] {
            assert!(exe_from_import_path(path).is_err(), "{path:?}");
        }
    }

    #[cfg(unix)]
    mod symlinks {
        use super::*;
        use std::os::unix::fs::symlink;

        fn digest(worker: &Path) -> Result<String> {
            compute_source_digest(
                worker,
                "",
                "commit",
                "map",
                1,
                &GoProvenance::default(),
                &[],
            )
        }

        #[test]
        fn digest_tracks_intermediate_symlink_destination_and_permissions() {
            use std::os::unix::fs::PermissionsExt;
            let worker = tempfile::tempdir().unwrap();
            let root = worker.path();
            std::fs::create_dir(root.join(".quicksilver")).unwrap();
            std::fs::write(root.join("file_a"), "a").unwrap();
            std::fs::write(root.join("file_b"), "b").unwrap();
            symlink("../file_a", root.join(".quicksilver/hop")).unwrap();
            symlink(".quicksilver/hop", root.join("link")).unwrap();
            let before = digest(root).unwrap();
            std::fs::remove_file(root.join(".quicksilver/hop")).unwrap();
            symlink("../file_b", root.join(".quicksilver/hop")).unwrap();
            assert_ne!(before, digest(root).unwrap());
            std::fs::set_permissions(root.join("file_a"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            let before = digest(root).unwrap();
            std::fs::set_permissions(root.join("file_a"), std::fs::Permissions::from_mode(0o644))
                .unwrap();
            assert_ne!(before, digest(root).unwrap());
        }

        #[test]
        fn rejects_external_and_managed_state_symlinks() {
            let worker = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("external.h"), "one").unwrap();
            symlink(
                outside.path().join("external.h"),
                worker.path().join("external.h"),
            )
            .unwrap();
            let err = digest(worker.path()).unwrap_err().to_string();
            assert!(
                err.contains("external.h") && err.contains("outside managed tree"),
                "{err}"
            );

            for hidden in [".git", ".quicksilver"] {
                let worker = tempfile::tempdir().unwrap();
                std::fs::create_dir(worker.path().join(hidden)).unwrap();
                std::fs::write(worker.path().join(hidden).join("secret"), "x").unwrap();
                symlink(
                    worker.path().join(hidden).join("secret"),
                    worker.path().join("link"),
                )
                .unwrap();
                assert!(digest(worker.path())
                    .unwrap_err()
                    .to_string()
                    .contains("outside managed tree"));
            }
        }

        #[test]
        fn hashes_valid_and_dangling_symlinks_and_rejects_later_escape() {
            let worker = tempfile::tempdir().unwrap();
            std::fs::write(worker.path().join("target"), "one").unwrap();
            symlink("target", worker.path().join("link")).unwrap();
            let first = digest(worker.path()).unwrap();
            std::fs::write(worker.path().join("target"), "two").unwrap();
            let changed_target = digest(worker.path()).unwrap();
            assert_ne!(first, changed_target);
            std::fs::write(worker.path().join("other"), "three").unwrap();
            std::fs::remove_file(worker.path().join("link")).unwrap();
            symlink("other", worker.path().join("link")).unwrap();
            let retargeted = digest(worker.path()).unwrap();
            assert_ne!(changed_target, retargeted);

            let dangling = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            symlink(outside.path().join("future"), dangling.path().join("link")).unwrap();
            let dangling_digest = digest(dangling.path()).unwrap();
            assert!(!dangling_digest.is_empty());
            std::fs::write(outside.path().join("future"), "created").unwrap();
            assert!(digest(dangling.path())
                .unwrap_err()
                .to_string()
                .contains("outside managed tree"));
        }
    }
}
