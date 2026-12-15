use crate::config::{merge_config, Config, ConfigExtras, FileConfig};
use crate::types::Outcome;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub use crate::lang::go::builtin::{prepare_go, GoPrepared};
pub use crate::lang::rust::builtin::{
    discover_filter, maybe_preflight, prepare, run_schema, run_schema_detailed, Prepared,
};

pub fn repo_root_from_cli(manifest: &Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = manifest {
        if ["Cargo.toml", "go.mod", "go.work", "Package.swift"]
            .iter()
            .any(|name| p.ends_with(name))
        {
            let parent = p
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            return Ok(parent.canonicalize()?);
        }
        return Ok(p.canonicalize()?);
    }
    Ok(std::env::current_dir()?)
}

pub fn config_from_cli(
    common: &crate::cli::CommonOpts,
    extras: ConfigExtras,
) -> Result<(Config, FileConfig)> {
    let (cfg, file) = config_from_cli_unconfigured(common, extras)?;
    configure_execution(&cfg)?;
    Ok((cfg, file))
}

pub(crate) fn configure_execution(cfg: &Config) -> Result<()> {
    crate::exec::test::set_test_budgets(&cfg.test_budget);
    crate::sandbox::configure(cfg, &cfg.paths())
}

pub(crate) fn config_from_cli_unconfigured(
    common: &crate::cli::CommonOpts,
    extras: ConfigExtras,
) -> Result<(Config, FileConfig)> {
    let repo = repo_root_from_cli(&common.manifest_path)?;
    let file = Config::load_file(&repo)?;
    let mut extras = extras;
    extras.packages = common.packages.clone();
    extras.files = common.files.clone();
    extras.in_diff = common.in_diff.clone();
    extras.json = common.json.clone();
    extras.resume = common.resume;
    extras.shard = common
        .shard
        .as_deref()
        .map(crate::config::parse_shard)
        .transpose()?;
    extras.baseline_runs = common.baseline_runs;
    extras.timeout_floor_ms = common.timeout_floor_ms;
    extras.strict_source_isolation = common.strict_source_isolation;
    let cfg = merge_config(repo, file.clone(), common, extras)?;
    Ok((cfg, file))
}

/// A flag that Ctrl-C, SIGTERM or SIGHUP sets, for stopping after the work
/// in progress. A second signal ends the process at once. Every call
/// returns the same flag.
pub fn install_ctrlc() -> Arc<AtomicBool> {
    static FLAG: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
    FLAG.get_or_init(|| {
        let flag = Arc::new(AtomicBool::new(false));
        let f = Arc::clone(&flag);
        let _ = ctrlc::set_handler(move || {
            if f.swap(true, Ordering::SeqCst) {
                std::process::exit(130);
            }
        });
        flag
    })
    .clone()
}

pub fn write_outputs(cfg: &Config, outcomes: &[Outcome], cargo_invocations: u64) -> Result<()> {
    crate::report::print_outcomes(outcomes, cargo_invocations);
    if let Some(path) = &cfg.json {
        if cfg.language == crate::lang::Language::Go {
            let map =
                crate::sitemap::SiteMap::load(&cfg.paths())?.context("Go report requires a map")?;
            crate::report::write_json_with_metadata(
                path,
                outcomes,
                cargo_invocations,
                &cfg.cargo_profile,
                Some(cfg.language),
                map.go_provenance,
                None,
            )?;
        } else {
            crate::report::write_json_with_profile(
                path,
                outcomes,
                cargo_invocations,
                &cfg.cargo_profile,
            )?;
        }
    }
    Ok(())
}
