//! Go built-in schema preparation and compilation.

use super::schema::BuiltinSite;
use crate::engine::GoPrepared;
use crate::lang::go::{
    build,
    helper::{GoHelperPackage, ScanRequest, ScanResponse},
    schema::{self as go_schema, IsolationSite, IsolationVariant},
    toolchain::GoPackage,
};
use crate::types::PlannedMutant;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) struct GoBatch<'a> {
    prepared: &'a GoPrepared,
    worker: &'a Path,
    root: PathBuf,
    scan: ScanResponse,
    by_test: BTreeMap<String, Vec<String>>,
    test_packages: Vec<GoPackage>,
    go_cfg: crate::lang::GoConfig,
}

pub(crate) struct CompiledBatch {
    pub(crate) isolation: go_schema::IsolationResult,
    pub(crate) artifact: Option<(go_schema::BuiltinSchema, build::AttemptBuild)>,
    pub(crate) sites: Vec<BuiltinSite>,
}

impl<'a> GoBatch<'a> {
    pub(crate) fn new(prepared: &'a GoPrepared, worker: &'a Path) -> Result<Self> {
        let cfg = &prepared.cfg;
        let ctx = &prepared.context;
        let root = prepared.paths.workers.join("w01");
        let scan = ctx.helper.scan(&ScanRequest {
            workspace_root: worker.to_path_buf(),
            include_generated: cfg.go.include_generated,
            import_names: ctx.env.resolve_import_names(
                worker,
                &ctx.packages,
                &ctx.packages,
                &cfg.go.tags,
                cfg.go.race,
                ctx.env.mod_mode(&cfg.go),
            )?,
            packages: ctx
                .packages
                .iter()
                .map(|p| GoHelperPackage {
                    import_path: p.import_path.clone(),
                    dir: p.dir.clone().into(),
                    go_files: p.go_files.clone(),
                    cgo_files: p.cgo_files.clone(),
                    test_go_files: p.test_go_files.clone(),
                    x_test_go_files: p.x_test_go_files.clone(),
                    ..Default::default()
                })
                .collect(),
        })?;
        let mut by_test = BTreeMap::<String, Vec<String>>::new();
        for t in &prepared.baseline.tests {
            by_test
                .entry(t.package.clone())
                .or_default()
                .push(t.name.clone());
        }
        let test_packages: Vec<_> = ctx
            .packages
            .iter()
            .filter(|p| ctx.provenance.test_packages.contains(&p.import_path))
            .cloned()
            .collect();
        let mut go_cfg = cfg.go.clone();
        go_cfg.mod_mode = ctx.provenance.mod_mode.clone();
        Ok(Self {
            prepared,
            worker,
            root,
            scan,
            by_test,
            test_packages,
            go_cfg,
        })
    }

    pub(crate) fn sites(&self, batch: &[PlannedMutant]) -> Result<Vec<BuiltinSite>> {
        let payloads = batch
            .iter()
            .map(|p| {
                self.prepared
                    .mutants
                    .iter()
                    .find(|m| m.mutant.id == p.mutant.id)
                    .cloned()
                    .context("missing Go variant payload")
            })
            .collect::<Result<Vec<_>>>()?;
        crate::schema::build_go_sites(&payloads)
    }

    pub(crate) fn compile(
        &self,
        batch: &[PlannedMutant],
        builds: &AtomicU64,
    ) -> Result<CompiledBatch> {
        let Self {
            prepared,
            worker,
            root,
            scan,
            by_test,
            test_packages,
            go_cfg,
        } = self;
        let worker = *worker;
        let cfg = &prepared.cfg;
        let ctx = &prepared.context;
        let sites = self.sites(batch)?;
        let mut candidates = BTreeMap::<String, Vec<PathBuf>>::new();
        for site in &sites {
            candidates
                .entry(site.package.clone())
                .or_default()
                .push(worker.join(&site.path));
        }
        let conflicts = go_schema::find_embed_conflicting_packages(
            &ctx.env,
            worker,
            &ctx.packages,
            &candidates,
            &go_cfg.tags,
            go_cfg.race,
            ctx.env.mod_mode(go_cfg),
        )?;
        anyhow::ensure!(
            conflicts.is_empty(),
            "planned Go packages conflict with //go:embed: {conflicts:?}"
        );
        let inputs: Vec<_> = sites
            .iter()
            .enumerate()
            .map(|(slot, s)| IsolationSite {
                site_id: s.site_id,
                package: s.package.clone(),
                path: s.path.clone().into(),
                slot,
                variants: s
                    .variants
                    .iter()
                    .map(|v| IsolationVariant {
                        mutant_id: v.mutant_id.clone(),
                        call: 0..0,
                        helper: 0..0,
                    })
                    .collect(),
            })
            .collect();
        let materialize = |selected: &[IsolationSite]| -> Vec<BuiltinSite> {
            sites
                .iter()
                .filter_map(|site| {
                    let input = selected.iter().find(|s| s.site_id == site.site_id)?;
                    let ids: BTreeSet<_> = input
                        .variants
                        .iter()
                        .map(|v| v.mutant_id.as_str())
                        .collect();
                    let mut s = site.clone();
                    s.variants.retain(|v| ids.contains(v.mutant_id.as_str()));
                    Some(s)
                })
                .collect()
        };
        let compile = |selected: &[IsolationSite]| -> Result<(go_schema::BuiltinSchema, build::AttemptBuild)> {
            let rendered = go_schema::render_builtin_schema(root, worker, &ctx.helper, &ctx.packages, scan, &materialize(selected))?;
            let counter = std::cell::Cell::new(0);
            let attempt = build::compile_test_attempt_counted(&prepared.paths.session, root, &cfg.prefix, &ctx.env, go_cfg, test_packages, by_test, &ctx.provenance.commit, "builtin", 0, &ctx.provenance, &rendered.runtime_targets, Some(&counter));
            builds.fetch_add(counter.get(), Ordering::Relaxed);
            let attempt = attempt?;
            let counter = std::cell::Cell::new(0);
            let production = build::compile_production_counted(&ctx.env, go_cfg, &ctx.packages, &attempt.attempt_dir, Some(&counter));
            builds.fetch_add(counter.get(), Ordering::Relaxed);
            production?;
            Ok((rendered, attempt))
        };
        let (isolation, artifact) =
            go_schema::isolate_go_schema_with_artifact(&inputs, |selected| {
                match compile(selected) {
                    Ok(artifact) => Ok(Some(artifact)),
                    Err(err) => {
                        let diagnostic = format!("{err:#}");
                        if diagnostic.contains("Go variant rejected")
                            || !go_schema::parse_go_compiler_errors(worker, &diagnostic)?.is_empty()
                        {
                            Ok(None)
                        } else {
                            Err(err)
                        }
                    }
                }
            })?;
        let active_sites = materialize(&isolation.sites);
        Ok(CompiledBatch {
            isolation,
            artifact,
            sites: active_sites,
        })
    }
}
