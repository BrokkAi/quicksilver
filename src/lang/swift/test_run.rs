mod harness;
pub use harness::run_swift_exact_with_env;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::exec::test::{BinariesManifest, ManifestTest};
use crate::types::TestInfo;

fn apply_build_defaults(command: &mut Command, build_env: &BTreeMap<String, String>, temp: &Path) {
    // Explicit build overrides previously took precedence over these defaults.
    if !build_env.contains_key("TMPDIR") {
        command.env(
            "TMPDIR",
            if cfg!(target_os = "macos") {
                std::path::PathBuf::from("/tmp")
            } else {
                std::env::temp_dir()
            },
        );
    }
    if !build_env.contains_key("CLANG_MODULE_CACHE_PATH") {
        command.env("CLANG_MODULE_CACHE_PATH", temp.join("clang-cache"));
    }
}

/// Build and discover tests with SwiftPM, retaining its scratch directory as
/// the test artifact. The same build environment is needed when SwiftPM
/// evaluates the package again for a filtered, skip-build invocation.
fn swift_build_command(
    cfg: &crate::config::Config,
    worker: &Path,
    run_dir: &Path,
    test_list: bool,
    index: bool,
) -> Result<(Command, PathBuf)> {
    std::fs::create_dir_all(run_dir)?;
    let run_dir = run_dir.canonicalize()?;
    let scratch = run_dir.join("build");
    let temp = run_dir.join("tmp");
    std::fs::create_dir_all(&temp)?;
    let lockfile = worker.join("Package.resolved");
    let pinned = match std::fs::symlink_metadata(&lockfile) {
        Ok(m) if m.file_type().is_symlink() => {
            bail!("SwiftPM lockfile is a symlink: {}", lockfile.display())
        }
        Ok(m) if m.is_file() => true,
        Ok(_) => bail!("SwiftPM lockfile is not a file: {}", lockfile.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let mut command = super::environment::current()?.command("swift");
    command
        .current_dir(worker)
        .args(if test_list {
            &["test", "list"][..]
        } else {
            &["build"][..]
        })
        .arg("--scratch-path")
        .arg(&scratch)
        .env_remove("QS_MUTANT")
        .env_remove("QS_RECORD_SITES");
    if index {
        command.arg("--enable-index-store");
    }
    apply_build_defaults(&mut command, &cfg.build_env, &temp);
    if pinned {
        command.arg("--force-resolved-versions");
    }
    Ok((command, run_dir))
}

fn index_store(run_dir: &Path) -> Result<PathBuf> {
    let scratch = run_dir.join("build");
    let root = scratch
        .canonicalize()
        .context("Swift scratch directory missing")?;
    anyhow::ensure!(
        root.starts_with(run_dir),
        "Swift scratch directory escapes run directory"
    );
    let mut candidates = vec![
        scratch.join("out/Products/Debug/index/store"),
        scratch.join("debug/index/store"),
    ];
    // SwiftPM's native backend stores builds under a target-triple directory.
    // Only inspect direct children, never recurse through the checkout.
    for entry in std::fs::read_dir(&scratch)? {
        let entry = entry?;
        if entry.path().is_dir() {
            candidates.push(entry.path().join("debug/index/store"));
        }
    }
    let mut found = BTreeSet::new();
    for candidate in candidates {
        match candidate.canonicalize() {
            Ok(path) => {
                anyhow::ensure!(
                    path.starts_with(&root),
                    "Swift index store escapes scratch directory: {}",
                    candidate.display()
                );
                anyhow::ensure!(
                    path.is_dir(),
                    "Swift index store is not a directory: {}",
                    candidate.display()
                );
                found.insert(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("checking Swift index store {}", candidate.display()))
            }
        }
    }
    anyhow::ensure!(
        found.len() == 1,
        "expected one Swift index store, found {}",
        found.len()
    );
    Ok(found.into_iter().next().unwrap())
}

fn run_test_list(
    cfg: &crate::config::Config,
    worker: &Path,
    run_dir: &Path,
    index: bool,
) -> Result<(Vec<TestInfo>, PathBuf)> {
    let (mut command, run_dir) = swift_build_command(cfg, worker, run_dir, true, index)?;
    let output = command.output().context("running swift test list")?;
    if !output.status.success() {
        bail!(
            "swift test list failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let list = std::str::from_utf8(&output.stdout).context("Swift test list is not UTF-8")?;
    let mut seen = HashSet::new();
    let mut tests = Vec::new();
    let mut info = Vec::new();
    for name in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
        anyhow::ensure!(
            seen.insert(name.to_owned()),
            "duplicate Swift test id {name:?}"
        );
        tests.push(ManifestTest {
            name: name.into(),
            binary: "build".into(),
            cwd_rel: String::new(),
            id: name.into(),
            package: String::new(),
        });
        info.push(TestInfo {
            id: name.into(),
            name: name.into(),
            package: String::new(),
            binary_id: "build".into(),
            binary_name: "build".into(),
            binary_rel: "build".into(),
            cwd_rel: String::new(),
            duration_secs: 0.001,
            cpu_secs: None,
        });
    }
    let manifest = BinariesManifest {
        language: crate::lang::Language::Swift,
        tests,
        ..Default::default()
    };
    std::fs::write(
        run_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok((info, run_dir))
}

pub(crate) fn build_and_list(
    cfg: &crate::config::Config,
    worker: &Path,
    run_dir: &Path,
) -> Result<Vec<TestInfo>> {
    Ok(run_test_list(cfg, worker, run_dir, false)?.0)
}

pub(crate) fn indexed_baseline(
    cfg: &crate::config::Config,
    worker: &Path,
    run_dir: &Path,
) -> Result<(Vec<TestInfo>, Option<PathBuf>)> {
    let (tests, run_dir) = run_test_list(cfg, worker, run_dir, true)?;
    let store = match index_store(&run_dir) {
        Ok(store) => Some(store),
        Err(err) => {
            eprintln!("warning: Swift index store unavailable: {err:#}");
            None
        }
    };
    Ok((tests, store))
}

pub(crate) fn list_index(
    cfg: &crate::config::Config,
    worker: &Path,
    run_dir: &Path,
) -> Result<PathBuf> {
    let (mut command, run_dir) = swift_build_command(cfg, worker, run_dir, false, true)?;
    let output = command.output().context("running indexed swift build")?;
    if !output.status.success() {
        bail!(
            "indexed swift build failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    index_store(&run_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn finds_swiftbuild_and_native_index_stores_and_rejects_ambiguity() {
        let temp = tempfile::tempdir().unwrap();
        let run = temp.path().canonicalize().unwrap();
        let swiftbuild = run.join("build/out/Products/Debug/index/store");
        std::fs::create_dir_all(&swiftbuild).unwrap();
        assert_eq!(
            index_store(&run).unwrap(),
            swiftbuild.canonicalize().unwrap()
        );
        std::fs::remove_dir_all(run.join("build/out")).unwrap();
        let native = run.join("build/aarch64-unknown-linux-gnu/debug/index/store");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::write(run.join("build/workspace-state.json"), "{}").unwrap();
        assert_eq!(index_store(&run).unwrap(), native.canonicalize().unwrap());
        std::fs::create_dir_all(&swiftbuild).unwrap();
        assert!(index_store(&run).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn deduplicates_native_alias_but_rejects_escaping_index() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let run = temp.path().join("run");
        let native = run.join("build/triple/debug/index/store");
        std::fs::create_dir_all(&native).unwrap();
        let run = run.canonicalize().unwrap();
        symlink("triple/debug", run.join("build/debug")).unwrap();
        assert_eq!(index_store(&run).unwrap(), native.canonicalize().unwrap());
        let other = temp.path().join("outside");
        std::fs::create_dir_all(other.join("index/store")).unwrap();
        std::fs::create_dir(run.join("build/other")).unwrap();
        symlink(&other, run.join("build/other/debug")).unwrap();
        assert!(index_store(&run).is_err());
    }

    #[test]
    fn build_defaults_preserve_explicit_overrides_and_normalized_path() {
        let values = [
            ("PATH".into(), "relative/bin".into()),
            ("TMPDIR".into(), "/custom/tmp".into()),
            ("CLANG_MODULE_CACHE_PATH".into(), "/custom/cache".into()),
        ]
        .into_iter()
        .collect::<BTreeMap<String, String>>();
        let mut command = Command::new("swift");
        command
            .env("PATH", "/invocation/relative/bin")
            .env("TMPDIR", "/custom/tmp")
            .env("CLANG_MODULE_CACHE_PATH", "/custom/cache");
        apply_build_defaults(&mut command, &values, Path::new("/scratch"));
        let actual: BTreeMap<_, _> = command
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
            .collect();
        for (key, value) in [
            ("PATH", "/invocation/relative/bin"),
            ("TMPDIR", "/custom/tmp"),
            ("CLANG_MODULE_CACHE_PATH", "/custom/cache"),
        ] {
            assert_eq!(
                actual.get(OsStr::new(key)).unwrap().as_deref(),
                Some(OsStr::new(value))
            );
        }
        let mut defaults = Command::new("swift");
        apply_build_defaults(&mut defaults, &BTreeMap::new(), Path::new("/scratch"));
        assert!(defaults
            .get_envs()
            .any(|(k, v)| k == "CLANG_MODULE_CACHE_PATH"
                && v == Some(OsStr::new("/scratch/clang-cache"))));
        assert!(defaults
            .get_envs()
            .any(|(k, v)| k == "TMPDIR" && v.is_some()));
    }
}
