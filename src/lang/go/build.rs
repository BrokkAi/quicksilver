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

/// Hash all regular workspace files (a conservative superset of Go and embed inputs).
/// Managed state is excluded; filenames and content hashes are length-delimited by JSON.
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
    let mut files: Vec<(Vec<u8>, u8, Vec<u8>)> = Vec::new();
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
            if typ.is_dir() {
                files.push((rel, b'd', Vec::new()));
                dirs.push(path);
            } else if typ.is_file() {
                files.push((rel, b'f', Sha256::digest(std::fs::read(&path)?).to_vec()));
            } else if typ.is_symlink() {
                files.push((
                    rel,
                    b'l',
                    path_bytes(std::fs::read_link(&path)?.as_os_str()),
                ));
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
        let name = Path::new(&pkg.dir)
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid Go binary name")?;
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
