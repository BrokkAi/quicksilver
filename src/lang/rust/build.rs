//! Stage Cargo test binaries, reconstruct the nextest environment and read rustc errors.

use crate::config::Config;
use crate::exec::test::{BinariesManifest, ManifestTest};
use crate::types::TestInfo;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Which file to stage for `test`. The executables this build just produced
/// come first: a worker's `target/` is cloned from the baseline, so an exact
/// `binary_rel` path can still exist there as a stale baseline binary when
/// the schema build gave the target a new fingerprint (clap: a narrower
/// package set unified features differently). Staging that file runs tests
/// against code without the schema runtime.
pub(crate) fn resolve_binary(
    target_dir: &Path,
    test: &crate::types::TestInfo,
    built: &[crate::cargo_cmd::BuiltExe],
) -> Result<PathBuf> {
    let want = WantBase::for_test(test);
    let worker = target_dir.parent().unwrap_or(target_dir);
    let same_package = |e: &crate::cargo_cmd::BuiltExe| match &e.manifest_dir {
        Some(dir) => {
            let rel = dir.strip_prefix(worker).unwrap_or(dir);
            crate::util::rel_slash(rel) == test.cwd_rel
        }
        None => true,
    };
    let exact_name = Path::new(&test.binary_rel)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    let mut fresh: Vec<&crate::cargo_cmd::BuiltExe> = built
        .iter()
        .filter(|e| e.test_harness)
        .filter(|e| {
            e.path
                .file_name()
                .is_some_and(|n| strip_fingerprint(&n.to_string_lossy()) == want.base)
        })
        .filter(|e| same_package(e))
        .collect();
    fresh.sort_by(|a, b| a.path.cmp(&b.path));
    if let Some(e) = fresh
        .iter()
        .find(|e| {
            exact_name.as_deref() == e.path.file_name().map(|n| n.to_string_lossy()).as_deref()
        })
        .or_else(|| fresh.iter().max_by_key(|e| mtime_or_epoch(&e.path)))
    {
        if fresh.len() > 1 {
            tracing::debug!(
                "resolve {}: {} fresh fingerprints of {}; using {}",
                test.id,
                fresh.len(),
                want.base,
                e.path.display()
            );
        }
        return Ok(e.path.clone());
    }
    if built.iter().any(|e| e.artifacts.is_some()) {
        anyhow::bail!("no protected artifact from this build matches test {} (base {}, package path {}); refusing an unstaged target fallback", test.id, want.base, test.cwd_rel);
    }
    if !built.is_empty() {
        tracing::warn!(
            "resolve {}: no executable from this build matches base {} in {}; falling back to {}",
            test.id,
            want.base,
            if test.cwd_rel.is_empty() {
                "."
            } else {
                &test.cwd_rel
            },
            test.binary_rel
        );
    }
    let candidate = target_dir.join(&test.binary_rel);
    if candidate.is_file() {
        return Ok(candidate);
    }
    anyhow::bail!(
        "could not locate test binary for {} (rel {}, base {})",
        test.id,
        test.binary_rel,
        want.base
    )
}

/// The target base name a staged binary must match, and whether it had to be
/// guessed from the package name because the index entry was incomplete.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WantBase {
    pub base: String,
    pub from_package: bool,
}

impl WantBase {
    pub(crate) fn for_test(test: &crate::types::TestInfo) -> Self {
        Self::new(&test.binary_rel, &test.binary_name, &test.package)
    }

    pub(crate) fn new(binary_rel: &str, binary_name: &str, package: &str) -> Self {
        if let Some(name) = Path::new(binary_rel).file_name() {
            let name = name.to_string_lossy();
            if !name.is_empty() {
                return Self {
                    base: strip_fingerprint(&name).to_string(),
                    from_package: false,
                };
            }
        }
        // Cargo writes artifact file names with `-` replaced by `_`, so the
        // fallbacks have to be normalized the same way to compare equal.
        if !binary_name.is_empty() {
            return Self {
                base: strip_fingerprint(binary_name).replace('-', "_"),
                from_package: false,
            };
        }
        Self {
            base: package.replace('-', "_"),
            from_package: true,
        }
    }
}

/// `my_core-c4d0bb3ad97e1f96` -> `my_core`. The only
/// `-` cargo leaves in an artifact file name is the fingerprint separator.
pub(crate) fn strip_fingerprint(name: &str) -> &str {
    match name.rsplit_once('-') {
        Some((base, hash))
            if hash.len() >= 8
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            base
        }
        _ => name,
    }
}

fn mtime_or_epoch(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Copy the test binaries `tests` need from `target` into `run_dir` and
/// write the manifest that names each test's binary and working directory.
pub(crate) fn stage_tests(
    cfg: &Config,
    target: &Path,
    run_dir: &Path,
    tests: &[&TestInfo],
    executables: &[crate::cargo_cmd::BuiltExe],
) -> Result<()> {
    let result = stage_tests_inner(cfg, target, run_dir, tests, executables);
    if let Err(error) = &result {
        let path = cfg.paths().index.join("last-staging-failure.json");
        let diagnostic = serde_json::json!({
            "phase": "final staging", "target": target, "run_dir": run_dir,
            "target_exists": target.exists(), "error": format!("{error:#}"),
            "reported_artifacts": executables.iter().map(|e| &e.path).collect::<Vec<_>>(),
            "tests": tests.iter().map(|t| &t.id).collect::<Vec<_>>()
        });
        if let Err(save) = crate::util::write_atomic(&path, serde_json::to_vec_pretty(&diagnostic)?)
        {
            tracing::warn!(
                "could not save staging failure {}: {save:#}",
                path.display()
            );
        }
    }
    result
}

fn stage_tests_inner(
    cfg: &Config,
    target: &Path,
    run_dir: &Path,
    tests: &[&TestInfo],
    executables: &[crate::cargo_cmd::BuiltExe],
) -> Result<()> {
    if let Some(parent) = run_dir.parent() {
        fs::create_dir_all(parent)?;
        crate::scratch::check_free_space(parent, cfg.max_scratch)?;
    }
    if run_dir.exists() {
        let _ = fs::remove_dir_all(run_dir);
    }
    fs::create_dir_all(run_dir)?;
    anyhow::ensure!(tests.is_empty() || !executables.is_empty(),
        "Cargo reported no test harnesses for {} selected tests; refusing to scan unprotected target artifacts", tests.len());
    let built = executables.to_vec();
    // One staged copy per distinct binary: tests share harnesses, and a copy
    // per test staged 1,380 copies of clap's test binaries.
    let mut staged: HashMap<PathBuf, String> = HashMap::new();
    let mut manifest_tests = Vec::new();
    for t in tests.iter() {
        let src = resolve_binary(target, t, &built)?;
        let dest_name = match staged.get(&src) {
            Some(name) => name.clone(),
            None => {
                let dest_name = format!("bin{}", staged.len());
                let dest = run_dir.join(&dest_name);
                // A copy, not a link into `target/`: mbx may collect the
                // managed target, and later builds rewrite it.
                reflink_copy::reflink_or_copy(&src, &dest)
                    .with_context(|| format!("stage {} -> {}", src.display(), dest.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mut perm = fs::metadata(&dest)?.permissions();
                    perm.set_mode(0o755);
                    fs::set_permissions(&dest, perm)?;
                }
                staged.insert(src.clone(), dest_name.clone());
                dest_name
            }
        };
        manifest_tests.push(ManifestTest {
            name: t.name.clone(),
            binary: dest_name,
            cwd_rel: t.cwd_rel.clone(),
            id: t.id.clone(),
            package: t.package.clone(),
        });
    }
    // Tests read CARGO and CARGO_PKG_* at run time as they would under
    // nextest; a test that falls back to `cargo` on PATH can reach a wrapper
    // such as mbx's instead of the toolchain.
    let tree = target.parent().unwrap_or(target);
    let packages: std::collections::BTreeSet<String> =
        tests.iter().map(|t| t.package.clone()).collect();
    let package_env = crate::cargo_cmd::package_env(tree, &packages).unwrap_or_else(|err| {
        tracing::warn!("cannot read package metadata for test variables: {err:#}");
        Default::default()
    });
    let cargo = crate::target::toolchain_cargo(tree).map(|c| c.to_string_lossy().into_owned());
    if cargo.is_none() {
        tracing::warn!("cannot find the toolchain's cargo; tests get no CARGO variable");
    }
    let children = executables
        .iter()
        .filter(|e| !e.test_harness)
        .map(|e| {
            Ok(crate::exec::test::ChildExecutable {
                path: e
                    .original_path
                    .clone()
                    .context("child artifact original path")?,
                sha256: crate::util::sha256_file(&e.path)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    crate::production::require_selected_binary(cfg, tree, executables)?;
    let manifest = BinariesManifest {
        language: Default::default(),
        go_provenance: None,
        source_digest: None,
        cargo_profile: cfg.cargo_profile.clone(),
        artifact_schema: 1,
        children,
        mutant_id: "schema".into(),
        tests: manifest_tests,
        package_env,
        cargo,
    };
    fs::write(
        run_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}

/// The first rendered rustc errors from a `--message-format=json` build.
/// With JSON output, diagnostics are on stdout and stderr only has cargo's
/// "could not compile" summary, so a stderr tail hides the actual error.
pub(crate) fn compiler_errors(stdout: &[u8], stderr: &[u8]) -> String {
    let mut out = String::new();
    for line in stdout.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("reason").and_then(|r| r.as_str()) != Some("compiler-message") {
            continue;
        }
        let msg = &v["message"];
        if msg.get("level").and_then(|l| l.as_str()) != Some("error") {
            continue;
        }
        if let Some(rendered) = msg.get("rendered").and_then(|r| r.as_str()) {
            out.push_str(rendered);
            if out.len() > 6000 {
                break;
            }
        }
    }
    out.push_str(&tail_utf8(stderr));
    out
}

pub(crate) fn tail_utf8(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let n = s.len().saturating_sub(4000);
    s[n..].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_suffix_is_stripped_only_when_it_is_a_hash() {
        assert_eq!(strip_fingerprint("my_core-c4d0bb3ad97e1f96"), "my_core");
        assert_eq!(strip_fingerprint("myapp"), "myapp");
        // Too short to be a fingerprint.
        assert_eq!(strip_fingerprint("mcp-fuzz01"), "mcp-fuzz01");
        // Not hex.
        assert_eq!(
            strip_fingerprint("integration-tests_zzzzzzzz"),
            "integration-tests_zzzzzzzz"
        );
        assert_eq!(
            strip_fingerprint("proptest-not_hex_here"),
            "proptest-not_hex_here"
        );
    }

    #[test]
    fn want_base_prefers_binary_rel_then_binary_name_then_package() {
        let from_rel = WantBase::new(
            "quicksilver/deps/my_core-c4d0bb3ad97e1f96",
            "ignored",
            "ignored",
        );
        assert_eq!(from_rel.base, "my_core");
        assert!(!from_rel.from_package);

        let from_name = WantBase::new("", "my-core", "other-pkg");
        assert_eq!(from_name.base, "my_core");
        assert!(!from_name.from_package);

        let from_pkg = WantBase::new("", "", "my-core");
        assert_eq!(from_pkg.base, "my_core");
        assert!(from_pkg.from_package, "package fallback is flagged");
    }

    use crate::cargo_cmd::BuiltExe;
    use crate::types::TestInfo;

    struct Worker {
        _tmp: tempfile::TempDir,
        root: std::path::PathBuf,
    }

    impl Worker {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().to_path_buf();
            fs::create_dir_all(root.join("target/quicksilver/deps")).unwrap();
            Self { _tmp: tmp, root }
        }
        fn target(&self) -> std::path::PathBuf {
            self.root.join("target")
        }
        /// Write a deps binary and report it as built by the package in `pkg_dir`.
        fn exe(&self, name: &str, pkg_dir: &str) -> BuiltExe {
            let path = self.target().join("quicksilver/deps").join(name);
            fs::write(&path, name).unwrap();
            BuiltExe {
                test_harness: true,
                binary_target: None,
                original_path: None,
                path,
                manifest_dir: Some(self.root.join(pkg_dir)),
                artifacts: None,
            }
        }
    }

    fn test(binary_rel: &str, cwd_rel: &str) -> TestInfo {
        TestInfo {
            id: format!("{cwd_rel}::t"),
            name: "t".into(),
            package: cwd_rel.into(),
            binary_id: cwd_rel.into(),
            binary_name: String::new(),
            binary_rel: binary_rel.into(),
            cwd_rel: cwd_rel.into(),
            duration_secs: 0.1,
            cpu_secs: None,
        }
    }

    #[test]
    fn a_custom_profile_never_falls_back_to_a_debug_artifact() {
        let w = Worker::new();
        let name = "core-1111111111111111";
        fs::create_dir_all(w.target().join("debug/deps")).unwrap();
        fs::write(w.target().join("debug/deps").join(name), "stale").unwrap();
        let t = test(&format!("measure/deps/{name}"), "");
        assert!(resolve_binary(&w.target(), &t, &[]).is_err());
        fs::create_dir_all(w.target().join("measure/deps")).unwrap();
        let expected = w.target().join(&t.binary_rel);
        fs::write(&expected, "right profile").unwrap();
        assert_eq!(resolve_binary(&w.target(), &t, &[]).unwrap(), expected);
    }

    #[test]
    fn fresh_fingerprint_beats_a_stale_exact_path() {
        // clap: the baseline's `builder-225d...` is still in the cloned
        // target/, but the schema build produced `builder-9999...`.
        let w = Worker::new();
        let stale = w.exe("builder-225d7afc8b310acb", "clap");
        let fresh = w.exe("builder-9999999999999999", "clap");
        let got = resolve_binary(
            &w.target(),
            &test("quicksilver/deps/builder-225d7afc8b310acb", "clap"),
            std::slice::from_ref(&fresh),
        )
        .unwrap();
        assert_eq!(got, fresh.path);
        assert_ne!(got, stale.path);
    }

    #[test]
    fn same_target_name_in_two_packages_resolves_by_manifest_dir() {
        let w = Worker::new();
        let a = w.exe("testsuite-1111111111111111", "crate_a");
        let b = w.exe("testsuite-2222222222222222", "crate_b");
        let built = vec![a.clone(), b.clone()];
        let rel = "quicksilver/deps/testsuite-0000000000000000";
        assert_eq!(
            resolve_binary(&w.target(), &test(rel, "crate_a"), &built).unwrap(),
            a.path
        );
        assert_eq!(
            resolve_binary(&w.target(), &test(rel, "crate_b"), &built).unwrap(),
            b.path
        );
    }

    #[test]
    fn base_match_is_exact_and_never_a_substring() {
        // The old substring scan matched the fuzzer for needle "myapp".
        let w = Worker::new();
        let fuzzer = w.exe("myapp_property_fuzzer-abcdef1234567890", "");
        let harness = w.exe("myapp-1111111111111111", "");
        let built = vec![fuzzer, harness.clone()];
        let rel = "quicksilver/deps/myapp-0000000000000000";
        assert_eq!(
            resolve_binary(&w.target(), &test(rel, ""), &built).unwrap(),
            harness.path
        );
        let rel = "quicksilver/deps/property_fuzzer-0000000000000000";
        assert!(resolve_binary(&w.target(), &test(rel, ""), &built).is_err());
    }

    #[test]
    fn exact_fresh_name_wins_over_other_fresh_fingerprints() {
        let w = Worker::new();
        let one = w.exe("core-1111111111111111", "");
        let two = w.exe("core-2222222222222222", "");
        let built = vec![one.clone(), two];
        let rel = "quicksilver/deps/core-1111111111111111";
        assert_eq!(
            resolve_binary(&w.target(), &test(rel, ""), &built).unwrap(),
            one.path
        );
    }
}
