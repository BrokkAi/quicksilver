//! Rust built-in schema compilation and isolation.

use super::build::{compiler_errors, stage_tests, tail_utf8};
use crate::cargo_cmd::{build_tests_captured, CapturedBuild};
use crate::config::Config;
use crate::lang::rust::schema::{
    attribute_spans, disable_attributed, disable_sites, inject_runtime, parse_compiler_error_spans,
    restore_files,
};
use crate::schema::Site;
use crate::types::{PlannedMutant, TestInfo};
use anyhow::{bail, Result};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::warn;

pub(crate) struct Isolated {
    pub(crate) sites: Vec<Site>,
    pub(crate) unviable: Vec<(String, String)>,
    pub(crate) executables: Vec<crate::cargo_cmd::BuiltExe>,
}

fn cargo_build(
    cfg: &Config,
    worker: &Path,
    target: &Path,
    packages: &[String],
    cargo_invocations: &AtomicU64,
) -> Result<CapturedBuild> {
    cargo_invocations.fetch_add(1, Ordering::SeqCst);
    build_tests_captured(worker, target, cfg, packages, None)
}

/// Attribution rounds compile only `mutated`. The prologue never changes a
/// signature, so no dependent crate can newly fail to compile. `-> impl Trait`
/// is pre-filtered before we get here. The full `test_packages` list is built
/// once, after the mutated crate is clean, to produce test binaries.
fn finalize_test_binaries(
    cfg: &Config,
    worker: &Path,
    target: &Path,
    mutated: &str,
    test_packages: &[String],
    crate_only: CapturedBuild,
    cargo_invocations: &AtomicU64,
) -> Result<Vec<crate::cargo_cmd::BuiltExe>> {
    let only_mutated =
        test_packages.is_empty() || (test_packages.len() == 1 && test_packages[0] == mutated);
    if only_mutated {
        return Ok(crate_only.executables);
    }
    let full = cargo_build(cfg, worker, target, test_packages, cargo_invocations)?;
    if !full.success {
        bail!(
            "schema test packages failed to compile against a clean mutated crate:\n{}",
            compiler_errors(&full.stdout, &full.stderr)
        );
    }
    Ok(full.executables)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn isolate(
    cfg: &Config,
    worker: &Path,
    target: &Path,
    mutated: &str,
    test_packages: &[String],
    originals: &HashMap<String, Vec<u8>>,
    crate_root: &Path,
    mut sites: Vec<Site>,
    cargo_invocations: &AtomicU64,
) -> Result<Isolated> {
    let mutated_pkgs = [mutated.to_string()];
    let mut unviable = Vec::new();
    let max_rounds = cfg.schema_max_rounds.max(1);
    for round in 1..=max_rounds {
        restore_files(worker, originals)?;
        if sites.is_empty() {
            inject_runtime(crate_root)?;
            let built = cargo_build(cfg, worker, target, &mutated_pkgs, cargo_invocations)?;
            if !built.success {
                bail!(
                    "schema runtime itself does not compile:\n{}",
                    tail_utf8(&built.stderr)
                );
            }
            return Ok(Isolated {
                sites,
                unviable,
                executables: Vec::new(),
            });
        }
        let applied = crate::production::apply_schema(worker, &sites, crate_root, cfg)?;
        let built = cargo_build(cfg, worker, target, &mutated_pkgs, cargo_invocations)?;
        if built.success {
            let executables = finalize_test_binaries(
                cfg,
                worker,
                target,
                mutated,
                test_packages,
                built,
                cargo_invocations,
            )?;
            return Ok(Isolated {
                sites,
                unviable,
                executables,
            });
        }
        let spans = parse_compiler_error_spans(&built.stdout);
        let attr = attribute_spans(&applied, &spans, worker);
        if attr.is_empty() {
            warn!(
                "schema isolation round {round}: no attributable rustc span; bisecting this crate"
            );
            let offenders = bisect_offenders(
                cfg,
                worker,
                target,
                mutated,
                originals,
                crate_root,
                &sites,
                cargo_invocations,
            )?;
            let disabled = disable_sites(&mut sites, &offenders);
            if disabled.is_empty() {
                bail!(
                    "schema build failed with no attributable site and bisection found none:\n{}",
                    tail_utf8(&built.stderr)
                );
            }
            for (id, why) in disabled {
                unviable.push((id, format!("bisection (round {round}): {why}")));
            }
            continue;
        }
        let disabled = disable_attributed(&mut sites, &attr);
        if disabled.is_empty() {
            bail!(
                "schema isolation attributed diagnostics but disabled nothing:\n{}",
                tail_utf8(&built.stderr)
            );
        }
        for (id, why) in disabled {
            unviable.push((id, format!("rustc diagnostic (round {round}): {why}")));
        }
        let _ = applied;
    }

    restore_files(worker, originals)?;
    if !sites.is_empty() {
        let applied = crate::production::apply_schema(worker, &sites, crate_root, cfg)?;
        let built = cargo_build(cfg, worker, target, &mutated_pkgs, cargo_invocations)?;
        if !built.success {
            warn!("schema still failing after {max_rounds} diagnostic rounds; bisecting");
            let offenders = bisect_offenders(
                cfg,
                worker,
                target,
                mutated,
                originals,
                crate_root,
                &sites,
                cargo_invocations,
            )?;
            let disabled = disable_sites(&mut sites, &offenders);
            for (id, why) in disabled {
                unviable.push((id, format!("bisection (after max rounds): {why}")));
            }
            restore_files(worker, originals)?;
            if !sites.is_empty() {
                let _ = crate::production::apply_schema(worker, &sites, crate_root, cfg)?;
                let last = cargo_build(cfg, worker, target, &mutated_pkgs, cargo_invocations)?;
                if !last.success {
                    bail!(
                        "schema build still failing after bisection:\n{}",
                        tail_utf8(&last.stderr)
                    );
                }
                let executables = finalize_test_binaries(
                    cfg,
                    worker,
                    target,
                    mutated,
                    test_packages,
                    last,
                    cargo_invocations,
                )?;
                return Ok(Isolated {
                    sites,
                    unviable,
                    executables,
                });
            }
        } else {
            let executables = finalize_test_binaries(
                cfg,
                worker,
                target,
                mutated,
                test_packages,
                built,
                cargo_invocations,
            )?;
            return Ok(Isolated {
                sites,
                unviable,
                executables,
            });
        }
        let _ = applied;
    }
    Ok(Isolated {
        sites,
        unviable,
        executables: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
fn bisect_offenders(
    cfg: &Config,
    worker: &Path,
    target: &Path,
    mutated: &str,
    originals: &HashMap<String, Vec<u8>>,
    crate_root: &Path,
    sites: &[Site],
    cargo_invocations: &AtomicU64,
) -> Result<BTreeSet<u32>> {
    let mutated_pkgs = [mutated.to_string()];
    restore_files(worker, originals)?;
    inject_runtime(crate_root)?;
    let rt_only = cargo_build(cfg, worker, target, &mutated_pkgs, cargo_invocations)?;
    if !rt_only.success {
        bail!(
            "schema __qs_rt does not compile (bisection aborted):\n{}",
            tail_utf8(&rt_only.stderr)
        );
    }

    let mut remaining = sites.to_vec();
    let mut offenders = BTreeSet::new();
    while !remaining.is_empty() {
        restore_files(worker, originals)?;
        crate::production::apply_schema(worker, &remaining, crate_root, cfg)?;
        let built = cargo_build(cfg, worker, target, &mutated_pkgs, cargo_invocations)?;
        if built.success {
            break;
        }
        if remaining.len() == 1 {
            offenders.insert(remaining[0].site_id);
            remaining.clear();
            continue;
        }
        let mid = remaining.len() / 2;
        let left = remaining[..mid].to_vec();
        restore_files(worker, originals)?;
        crate::production::apply_schema(worker, &left, crate_root, cfg)?;
        let left_built = cargo_build(cfg, worker, target, &mutated_pkgs, cargo_invocations)?;
        if !left_built.success {
            remaining = left;
        } else {
            remaining = remaining[mid..].to_vec();
        }
    }
    Ok(offenders)
}

pub(crate) fn stage_binaries(
    cfg: &Config,
    target: &Path,
    run_dir: &Path,
    planned: &[PlannedMutant],
    sites: &[Site],
    executables: &[crate::cargo_cmd::BuiltExe],
) -> Result<()> {
    let live: BTreeSet<&str> = sites
        .iter()
        .flat_map(|s| s.variants.iter().map(|v| v.mutant_id.as_str()))
        .collect();
    let mut tests: Vec<&TestInfo> = Vec::new();
    for p in planned {
        if !live.contains(p.mutant.id.as_str()) {
            continue;
        }
        for t in &p.tests {
            if !tests.iter().any(|x| x.id == t.id) {
                tests.push(t);
            }
        }
    }
    stage_tests(cfg, target, run_dir, &tests, executables)
}
