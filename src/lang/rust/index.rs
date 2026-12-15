//! Rust nextest catalog discovery.
use crate::config::Config;
use crate::lang::rust::cargo_cmd::{
    apply_build_env, apply_package_select, package_dir_rel, relative_to_target, test_packages,
};
use crate::types::{Paths, TestInfo};
use anyhow::{bail, Context, Result};
use std::path::Path;

pub fn list_tests_plain(cfg: &Config, paths: &Paths) -> Result<Vec<TestInfo>> {
    let meta = crate::lang::rust::cargo_cmd::load_metadata_with_features(
        &paths.baseline,
        &cfg.cargo_features,
    )?;
    let target_dir = paths.baseline.join("target");
    let mut cmd = crate::lang::rust::cargo_cmd::cargo_command();
    cmd.current_dir(&paths.baseline);
    apply_build_env(&mut cmd, cfg);
    cmd.args([
        "nextest",
        "list",
        "--message-format",
        "json",
        "--profile",
        &cfg.nextest_profile,
    ]);
    let config = if cfg.test_env.is_empty() {
        None
    } else {
        Some(crate::lang::rust::baseline_env::prepare(cfg, paths)?)
    };
    if let Some(config) = &config {
        cmd.arg("--config-file").arg(&config.path);
    }
    apply_package_select(&mut cmd, &test_packages(cfg, &meta));
    cfg.cargo_features.apply(&mut cmd);
    cfg.cargo_profile.apply(
        &mut cmd,
        crate::lang::rust::cargo_profile::Frontend::Nextest,
    );
    let out = cmd.output().context("cargo nextest list")?;
    if !out.status.success() {
        bail!(
            "cargo nextest list failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let mut tests = parse_nextest_list(&out.stdout, &meta, &target_dir)?;
    tests.retain(|t| crate::lang::rust::cargo_cmd::keeps_test(cfg, &meta, t));
    for binary in &cfg.extra_tests {
        if !tests.iter().any(|t| t.binary_id == *binary) {
            bail!(
                "--extra-tests {binary}: no such test binary (nextest names binaries `package` or `package::target`)"
            );
        }
    }
    Ok(tests)
}

pub fn parse_nextest_list(
    bytes: &[u8],
    meta: &cargo_metadata::Metadata,
    target_dir: &Path,
) -> Result<Vec<TestInfo>> {
    let v: serde_json::Value = serde_json::from_slice(bytes).context("nextest list json")?;
    let suites = v
        .get("rust-suites")
        .or_else(|| v.get("rust-binaries"))
        .cloned()
        .unwrap_or(serde_json::Value::Object(Default::default()));
    let mut tests = Vec::new();
    let Some(map) = suites.as_object() else {
        return Ok(tests);
    };
    for (_id, suite) in map {
        let package = suite
            .get("package-name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let binary_id = suite
            .get("binary-id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let binary_name = suite
            .get("binary-name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let binary_path = suite
            .get("binary-path")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let binary_rel = relative_to_target(Path::new(binary_path), target_dir);
        let cwd_rel = package_dir_rel(meta, &package);
        let cases = suite
            .get("testcases")
            .or_else(|| suite.get("test-cases"))
            .cloned()
            .unwrap_or(serde_json::Value::Object(Default::default()));
        if let Some(obj) = cases.as_object() {
            for (name, spec) in obj {
                let kind = spec.get("kind").and_then(|k| k.as_str()).unwrap_or("test");
                if kind == "bench" {
                    continue;
                }
                let ignored = spec
                    .get("ignored")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                let excluded = spec
                    .get("filter-match")
                    .and_then(|m| m.get("status"))
                    .and_then(|v| v.as_str())
                    == Some("mismatch");
                if ignored || excluded {
                    continue;
                }
                tests.push(TestInfo {
                    id: format!("{binary_id}::{name}"),
                    name: name.clone(),
                    package: package.clone(),
                    binary_id: binary_id.clone(),
                    binary_name: binary_name.clone(),
                    binary_rel: binary_rel.clone(),
                    cwd_rel: cwd_rel.clone(),
                    duration_secs: 0.001,
                    cpu_secs: None,
                });
            }
        }
    }
    Ok(tests)
}
