use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::exec::test::{BinariesManifest, ManifestTest};
use crate::types::TestInfo;

/// Build and discover tests with SwiftPM, retaining its scratch directory as
/// the test artifact. The same build environment is needed when SwiftPM
/// evaluates the package again for a filtered, skip-build invocation.
pub(crate) fn build_and_list(
    cfg: &crate::config::Config,
    worker: &Path,
    run_dir: &Path,
) -> Result<Vec<TestInfo>> {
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
    let mut command = Command::new("swift");
    command
        .current_dir(worker)
        .args(["test", "list", "--scratch-path"])
        .arg(&scratch)
        .env(
            "TMPDIR",
            if cfg!(target_os = "macos") {
                std::path::PathBuf::from("/tmp")
            } else {
                std::env::temp_dir()
            },
        )
        .env("CLANG_MODULE_CACHE_PATH", temp.join("clang-cache"))
        .envs(&cfg.build_env)
        .env_remove("QS_MUTANT")
        .env_remove("QS_RECORD_SITES");
    if pinned {
        command.arg("--force-resolved-versions");
    }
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
    Ok(info)
}
