//! Preparation of Go built-in mutation runs.

use super::{baseline, discover, selection::GoSelector, toolchain};
use crate::config::Config;
use crate::plan::{self, Plan};
use crate::scratch;
use crate::types::{BaselineReport, Paths};
use crate::worktree::{self, GoWorkspaceLock};
use anyhow::Result;

/// Inputs for a Go built-in run. The caller retains the workspace lock while
/// these worker paths and the resulting binaries are in use.
pub struct GoPrepared {
    pub cfg: Config,
    pub paths: Paths,
    pub baseline: BaselineReport,
    pub context: baseline::GoWorkspaceContext,
    pub mutants: Vec<discover::GoDiscoveredMutant>,
    pub selector: GoSelector,
    pub plan: Plan,
}

pub fn prepare_go(cfg: Config, lock: &GoWorkspaceLock) -> Result<GoPrepared> {
    let paths = cfg.paths();
    let (context, baseline) = baseline::prepare_go_builtin_baseline(&cfg, &paths, lock)?;
    toolchain::warn_nested_modules(
        &worktree::repo_of(&cfg.repo_root)?.toplevel,
        &context.provenance.commit,
        &cfg.prefix,
    );
    scratch::check_free_space(&paths.session, cfg.max_scratch)?;
    let mutants = discover::discover_locked(&cfg, lock)?;
    let selector = GoSelector::all_go_tests(&context.provenance.mutation_packages, &baseline.tests);
    let standard: Vec<_> = mutants.iter().map(|m| m.mutant.clone()).collect();
    let plan = plan::plan(&standard, &selector, &baseline, cfg.shard, cfg.build_jobs);
    Ok(GoPrepared {
        cfg,
        paths,
        baseline,
        context,
        mutants,
        selector,
        plan,
    })
}
