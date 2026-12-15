//! Select the language once and keep its workspace locked through reporting.
//! Cargo's build leases are acquired by the Rust backend at build time.

use super::{go, rust, swift, Language};
use crate::capture::EditedMutant;
use crate::config::Config;
use crate::exec::edited::{self, BuildReport, CaptureSources, Verdict};
use crate::sitemap::SiteMap;
use crate::types::{Mutant, Paths};
use crate::worktree::{self, WorkspaceLock};
use anyhow::Result;

enum Backend {
    Rust,
    Go(WorkspaceLock),
    Swift { _lock: WorkspaceLock },
}

pub(crate) struct Session<'a> {
    cfg: &'a Config,
    backend: Backend,
    pub(crate) paths: Paths,
}

impl<'a> Session<'a> {
    fn open(cfg: &'a Config) -> Result<Self> {
        let lock = || {
            WorkspaceLock::acquire_for(
                &worktree::repo_of(&cfg.repo_root)?,
                &cfg.prefix,
                cfg.language,
            )
        };
        let backend = match cfg.language {
            Language::Rust => Backend::Rust,
            Language::Go => Backend::Go(lock()?),
            Language::Swift => Backend::Swift { _lock: lock()? },
        };
        Ok(Self {
            cfg,
            backend,
            paths: cfg.paths(),
        })
    }

    pub(crate) fn list(cfg: &'a Config) -> Result<Vec<Mutant>> {
        let session = Self::open(cfg)?;
        match &session.backend {
            Backend::Rust => {
                rust::discover::discover(&cfg.repo_root, &crate::engine::discover_filter(cfg))
            }
            Backend::Go(lock) => {
                let repo = worktree::repo_of(&cfg.repo_root)?;
                go::toolchain::warn_nested_modules(
                    &repo.toplevel,
                    &worktree::head(&repo.toplevel)?,
                    &cfg.prefix,
                );
                Ok(go::discover::discover_locked(cfg, lock)?
                    .into_iter()
                    .map(|m| m.mutant)
                    .collect())
            }
            Backend::Swift { .. } => Ok(swift::discover(cfg, "list")?.1),
        }
    }

    pub(crate) fn edited(cfg: &'a Config) -> Result<Self> {
        let session = Self::open(cfg)?;
        // Go validates the existing workspace before creating scratch state.
        match session.backend {
            Backend::Go(_) => crate::exec::test::set_test_budgets(&cfg.test_budget),
            _ => crate::engine::configure_execution(cfg)?,
        }
        Ok(session)
    }

    pub(crate) fn map(&self) -> Result<SiteMap> {
        match &self.backend {
            Backend::Go(lock) => go::edited::build_map(self.cfg, &self.paths, lock),
            Backend::Swift { .. } => swift::build_map(self.cfg),
            Backend::Rust => rust::edited::build_map(self.cfg, &self.paths),
        }
    }

    pub(crate) fn resume(cfg: &'a Config) -> Result<Self> {
        let session = Self::edited(cfg)?;
        if !matches!(session.backend, Backend::Go(_)) {
            session.paths.ensure()?;
        }
        Ok(session)
    }

    pub(crate) fn build(&self, sources: &CaptureSources) -> Result<BuildReport> {
        match &self.backend {
            Backend::Go(lock) => go::edited::build(self.cfg, &self.paths, sources, lock),
            Backend::Rust | Backend::Swift { .. } => edited::build(self.cfg, &self.paths, sources),
        }
    }

    pub(crate) fn test(&self, args: &crate::cli::TestArgs) -> Result<Vec<(EditedMutant, Verdict)>> {
        match &self.backend {
            Backend::Go(lock) => go::edited::test(
                self.cfg,
                &self.paths,
                &args.mutants,
                args.proptest_cases,
                &args.again,
                lock,
            ),
            Backend::Rust | Backend::Swift { .. } => edited::test(
                self.cfg,
                &self.paths,
                &args.mutants,
                args.proptest_cases,
                &args.again,
            ),
        }
    }
}
