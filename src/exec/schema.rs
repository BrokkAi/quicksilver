//! Schema pool + test pool. Test binaries do not change between mutants.

use crate::cargo_cmd::{build_tests_captured, CapturedBuild};
use crate::config::Config;
use crate::exec::build::resolve_binary;
use crate::exec::test::{
    run_mutant_tests_observed, run_mutant_tests_with_env, BinariesManifest, ManifestTest,
    TestRunPolicy,
};
use crate::exec::{append_outcome, prepare_outcomes, ExecResult};
use crate::plan::Plan;
use crate::schema::{
    attribute_spans, build_sites, chunk_sites, disable_attributed, disable_sites, inject_runtime,
    lookup_variant, parse_compiler_error_spans, qs_mutant_env, restore_files, snapshot_sources,
    Site,
};
use crate::scratch::{ensure_worker, remove_extra_workers};
use crate::types::{Mutant, Outcome, Paths, PlannedMutant, TestInfo};
use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, Receiver, Sender};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{info, warn};

#[derive(Clone)]
struct SchemaReady {
    planned: PlannedMutant,
    run_dir: PathBuf,
    /// The worker tree that built this schema binary. Tests start in their
    /// package directory under it, so a test that runs `cargo build` (as
    /// trycmd does for clap's examples) compiles the schema source, and the
    /// child programs it starts can see the active mutant.
    tree: PathBuf,
    env: Vec<(String, String)>,
    /// Dropped once this mutant has a verdict. The build thread waits for
    /// every token of a batch before it restores the original source.
    _batch: Sender<()>,
}

pub fn execute(
    cfg: &Config,
    paths: &Paths,
    plan: Plan,
    cancel: Arc<AtomicBool>,
    limit: usize,
) -> Result<ExecResult> {
    execute_inner(cfg, paths, plan, cancel, limit, None)
}

pub fn execute_go(
    prepared: &crate::engine::GoPrepared,
    plan: Plan,
    cancel: Arc<AtomicBool>,
    limit: usize,
) -> Result<ExecResult> {
    execute_inner(
        &prepared.cfg,
        &prepared.paths,
        plan,
        cancel,
        limit,
        Some(prepared),
    )
}

fn execute_inner(
    cfg: &Config,
    paths: &Paths,
    plan: Plan,
    cancel: Arc<AtomicBool>,
    limit: usize,
    go: Option<&crate::engine::GoPrepared>,
) -> Result<ExecResult> {
    let mut outcomes = Vec::new();
    let outcomes_path = paths.state.join("outcomes.jsonl");
    let decided = if cfg.language == crate::lang::Language::Go {
        let prepared = go.context("Go run requires prepared Go context")?;
        let provenance = &prepared.context.provenance;
        let mut green_tests: Vec<_> = prepared
            .baseline
            .tests
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        green_tests.sort_unstable();
        let green_tests_digest = crate::util::sha256_bytes(&serde_json::to_vec(&(
            prepared.baseline.baseline_runs,
            green_tests,
        ))?);
        let exec_policy_digest = crate::lang::go::baseline::go_exec_policy_digest(
            cfg,
            crate::lang::go::baseline::GoExecPolicyScope::Resume,
        )?
        .context("missing Go execution policy digest")?;
        let mut ids: Vec<_> = plan
            .not_covered
            .iter()
            .map(|m| m.id.as_str())
            .chain(
                plan.batches
                    .iter()
                    .flat_map(|b| b.mutants.iter().map(|p| p.mutant.id.as_str())),
            )
            .collect();
        ids.sort_unstable();
        let digest = crate::util::sha256_bytes(&serde_json::to_vec(&ids)?);
        crate::exec::prepare_go_outcomes(
            &outcomes_path,
            &crate::exec::GoRunResumeSpec {
                provenance,
                commit: &provenance.commit,
                candidate_digest: &digest,
                exec_policy_digest: &exec_policy_digest,
                green_tests_digest: &green_tests_digest,
                identity_sample: cfg.identity_sample,
                schema_batch_size: cfg.schema_batch_size,
            },
            cfg.resume,
        )?
    } else {
        prepare_outcomes(&outcomes_path, &cfg.cargo_profile, cfg.resume)?
    };
    let decided_ids: std::collections::HashSet<String> =
        decided.iter().map(|o| o.mutant.id.clone()).collect();
    outcomes.extend(decided);

    let jsonl = paths.state.join("outcomes.jsonl");
    let full_suite = plan.full_suite;
    for m in plan.not_covered {
        if decided_ids.contains(&m.id) {
            continue;
        }
        let o = Outcome::not_covered(m);
        append_outcome(&jsonl, &o)?;
        outcomes.push(o);
    }

    let mut planned: Vec<PlannedMutant> = plan
        .batches
        .into_iter()
        .flat_map(|b| b.mutants)
        .filter(|m| !decided_ids.contains(&m.mutant.id))
        .collect();
    if limit > 0 && planned.len() > limit {
        planned.truncate(limit);
    }

    let mut by_pkg: HashMap<String, Vec<PlannedMutant>> = HashMap::new();
    for p in planned {
        by_pkg.entry(p.mutant.package.clone()).or_default().push(p);
    }

    let cargo_invocations = Arc::new(AtomicU64::new(0));
    let selected_test_ids = Arc::new(Mutex::new(HashMap::<String, Vec<String>>::new()));
    let jobs: Vec<(String, Vec<PlannedMutant>)> = by_pkg.into_iter().collect();
    let n_mutants: usize = jobs.iter().map(|(_, v)| v.len()).sum();
    info!(
        "schema exec: {} mutants across {} crates ({} build / {} test jobs)",
        n_mutants,
        jobs.len(),
        cfg.build_jobs,
        cfg.test_jobs
    );

    let test_bound = (4 * cfg.test_jobs).max(4);
    let (job_tx, job_rx) = bounded::<(String, Vec<PlannedMutant>)>(jobs.len().max(1));
    let (ready_tx, ready_rx) = bounded::<SchemaReady>(test_bound);
    let (out_tx, out_rx) = bounded::<Outcome>(test_bound.max(32));
    for j in jobs {
        job_tx.send(j).ok();
    }
    drop(job_tx);

    let cfg = Arc::new(cfg.clone());
    let paths = Arc::new(paths.clone());
    let progress = crate::progress::Progress::new("run", Some(n_mutants as u64), cfg.quiet);

    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let failed = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        for slot in 0..if go.is_some() {
            1
        } else {
            cfg.build_jobs.max(1)
        } {
            let job_rx = job_rx.clone();
            let ready_tx = ready_tx.clone();
            let out_tx = out_tx.clone();
            let cfg = Arc::clone(&cfg);
            let paths = Arc::clone(&paths);
            let cancel = Arc::clone(&cancel);
            let cargo_invocations = Arc::clone(&cargo_invocations);
            let errors = Arc::clone(&errors);
            let failed = Arc::clone(&failed);
            scope.spawn(move || {
                let mut worker: Option<PathBuf> = None;
                while let Ok((package, planned)) = job_rx.recv() {
                    if cancel.load(Ordering::Relaxed) || failed.load(Ordering::Relaxed) {
                        break;
                    }
                    let w = match &worker {
                        Some(w) => w.clone(),
                        None => match if go.is_some() {
                            Ok(crate::worktree::under(
                                &paths.workers.join("w01"),
                                &cfg.prefix,
                            ))
                        } else {
                            ensure_worker(&paths, slot)
                        } {
                            Ok(w) => {
                                worker = Some(w.clone());
                                w
                            }
                            Err(err) => {
                                failed.store(true, Ordering::Relaxed);
                                errors
                                    .lock()
                                    .unwrap()
                                    .push(format!("schema worker {slot} clone failed: {err:#}"));
                                return;
                            }
                        },
                    };
                    let dispatch = |r: SchemaReady| -> bool { ready_tx.send(r).is_ok() };
                    let result = if let Some(go) = go {
                        run_go_crate(
                            go,
                            full_suite,
                            &w,
                            &package,
                            planned,
                            &cargo_invocations,
                            &cancel,
                            &failed,
                            &dispatch,
                        )
                    } else {
                        run_crate(
                            &cfg,
                            &paths,
                            full_suite,
                            &w,
                            &package,
                            planned,
                            &cargo_invocations,
                            &cancel,
                            &dispatch,
                        )
                    };
                    match result {
                        Ok(CrateDone { unviable, keep }) => {
                            for o in unviable {
                                if out_tx.send(o).is_err() {
                                    return;
                                }
                            }
                            let _ = keep;
                        }
                        Err(err) => {
                            failed.store(true, Ordering::Relaxed);
                            errors
                                .lock()
                                .unwrap()
                                .push(format!("schema crate {package}: {err:#}"));
                            return;
                        }
                    }
                }
            });
        }

        for _ in 0..cfg.test_jobs.max(1) {
            let ready_rx: Receiver<SchemaReady> = ready_rx.clone();
            let out_tx: Sender<Outcome> = out_tx.clone();
            let cfg = Arc::clone(&cfg);
            let cancel = Arc::clone(&cancel);
            let selected_test_ids = Arc::clone(&selected_test_ids);
            let errors = Arc::clone(&errors);
            let failed = Arc::clone(&failed);
            scope.spawn(move || {
                while let Ok(ready) = ready_rx.recv() {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let policy = mutant_pool_policy(&cfg, full_suite);
                    let observed = run_mutant_tests_observed(
                        &ready.planned,
                        &ready.run_dir,
                        &ready.tree,
                        &policy,
                        &ready.env,
                        false,
                    );
                    match observed {
                        Ok(run) => {
                            if cfg.language == crate::lang::Language::Go
                                && (run.observations.is_empty()
                                    || run.observations.iter().any(|o| {
                                        o.verdict == crate::types::TestVerdict::Infrastructure
                                    }))
                            {
                                failed.store(true, Ordering::Relaxed);
                                errors.lock().unwrap().push(format!(
                                    "Go test infrastructure failure for {}: {}",
                                    ready.planned.mutant.id,
                                    run.outcome
                                        .message
                                        .as_deref()
                                        .unwrap_or("no usable test evidence")
                                ));
                                continue;
                            }
                            selected_test_ids.lock().unwrap().insert(
                                ready.planned.mutant.id.clone(),
                                ready
                                    .planned
                                    .tests
                                    .iter()
                                    .map(|test| {
                                        if test.id.is_empty() {
                                            test.name.clone()
                                        } else {
                                            test.id.clone()
                                        }
                                    })
                                    .collect(),
                            );
                            let _ = out_tx.send(run.outcome);
                        }
                        Err(err) => {
                            failed.store(true, Ordering::Relaxed);
                            errors
                                .lock()
                                .unwrap()
                                .push(format!("schema test execution: {err:#}"));
                        }
                    }
                }
            });
        }

        drop(ready_tx);
        drop(out_tx);
        drop(ready_rx);

        let collected = Arc::new(Mutex::new(Vec::<Outcome>::new()));
        while let Ok(o) = out_rx.recv() {
            if let Err(err) = append_outcome(&jsonl, &o) {
                errors
                    .lock()
                    .unwrap()
                    .push(format!("cannot record schema outcome: {err:#}"));
            }
            progress.inc(1);
            collected.lock().unwrap().push(o);
        }
        outcomes.extend(collected.lock().unwrap().clone());
    });

    progress.finish(&format!(
        "decided {} mutant(s) in {:.1}s",
        progress.done(),
        progress.elapsed_secs()
    ));
    if go.is_none() {
        remove_extra_workers(&paths);
    }
    // QS_KEEP_RUNS=1 keeps staged schema binaries for debugging.
    if std::env::var_os("QS_KEEP_RUNS").is_none() {
        let _ = fs::remove_dir_all(paths.runs.join("schema"));
    }

    let errors = errors.lock().unwrap();
    if !errors.is_empty() {
        bail!("schema infrastructure failure: {}", errors.join("; "));
    }

    let selected_test_ids = selected_test_ids.lock().unwrap().clone();
    Ok(ExecResult {
        cargo_invocations: cargo_invocations.load(Ordering::SeqCst),
        outcomes,
        selected_test_ids,
    })
}

/// Compile and split interacting Go batches in the shared scheduler.
#[allow(clippy::too_many_arguments)]
fn run_go_crate(
    prepared: &crate::engine::GoPrepared,
    full_suite: bool,
    worker: &Path,
    _package: &str,
    planned: Vec<PlannedMutant>,
    builds: &AtomicU64,
    cancel: &AtomicBool,
    failed: &AtomicBool,
    dispatch: &dyn Fn(SchemaReady) -> bool,
) -> Result<CrateDone> {
    use crate::lang::go::{
        build,
        helper::{GoHelperPackage, ScanRequest},
        schema::{self as go_schema, IsolationSite, IsolationVariant},
    };
    use std::collections::BTreeMap;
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
    let mut unviable = Vec::new();
    let payloads = planned
        .iter()
        .map(|p| {
            prepared
                .mutants
                .iter()
                .find(|m| m.mutant.id == p.mutant.id)
                .cloned()
                .context("missing Go variant payload")
        })
        .collect::<Result<Vec<_>>>()?;
    let chunks = chunk_sites(
        crate::schema::build_go_sites(&payloads)?,
        cfg.schema_batch_size,
    );
    let mut pending = std::collections::VecDeque::new();
    for chunk in chunks {
        let ids: BTreeSet<_> = chunk
            .iter()
            .flat_map(|s| s.variants.iter().map(|v| v.mutant_id.as_str()))
            .collect();
        pending.push_back(
            planned
                .iter()
                .filter(|p| ids.contains(p.mutant.id.as_str()))
                .cloned()
                .collect::<Vec<_>>(),
        );
    }
    while let Some(batch) = pending.pop_front() {
        if cancel.load(Ordering::Relaxed) || failed.load(Ordering::Relaxed) {
            break;
        }
        let payloads = batch
            .iter()
            .map(|p| {
                prepared
                    .mutants
                    .iter()
                    .find(|m| m.mutant.id == p.mutant.id)
                    .cloned()
                    .context("missing Go variant payload")
            })
            .collect::<Result<Vec<_>>>()?;
        let sites = crate::schema::build_go_sites(&payloads)?;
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
            ctx.env.mod_mode(&go_cfg),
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
        let materialize = |selected: &[IsolationSite]| -> Vec<Site> {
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
            let rendered = go_schema::render_builtin_schema(&root, worker, &ctx.helper, &ctx.packages, &scan, &materialize(selected))?;
            let counter = std::cell::Cell::new(0);
            let attempt = build::compile_test_attempt_counted(&prepared.paths.session, &root, &cfg.prefix, &ctx.env, &go_cfg, &test_packages, &by_test, &ctx.provenance.commit, "builtin", 0, &ctx.provenance, &rendered.runtime_targets, Some(&counter));
            builds.fetch_add(counter.get(), Ordering::Relaxed);
            let attempt = attempt?;
            let counter = std::cell::Cell::new(0);
            let production = build::compile_production_counted(&ctx.env, &go_cfg, &ctx.packages, &attempt.attempt_dir, Some(&counter));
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
        if !isolation.interactions.is_empty() {
            if batch.len() < 2 {
                bail!("Go schema interaction cannot be split further");
            }
            let midpoint = batch.len() / 2;
            pending.push_front(batch[midpoint..].to_vec());
            pending.push_front(batch[..midpoint].to_vec());
            continue;
        }
        let active_sites = materialize(&isolation.sites);
        let active_ids: BTreeSet<_> = active_sites
            .iter()
            .flat_map(|s| s.variants.iter().map(|v| v.mutant_id.as_str()))
            .collect();
        for p in &batch {
            if !active_ids.contains(p.mutant.id.as_str()) {
                unviable.push(Outcome::unviable(
                    p.mutant.clone(),
                    "Go schema variant does not compile".into(),
                ));
            }
        }
        if active_ids.is_empty() {
            continue;
        }
        let (mut rendered, attempt) = artifact.context("missing isolated Go schema artifact")?;
        crate::lang::go::edited::gate(cfg, &attempt, worker, &prepared.baseline.tests, None)?;
        null_schema_gate(cfg, &attempt.attempt_dir, worker, &batch)?;
        let by_id: HashMap<_, _> = batch
            .iter()
            .map(|p| (p.mutant.id.clone(), p.clone()))
            .collect();
        identity_gate(cfg, &attempt.attempt_dir, worker, &active_sites, &by_id)?;
        let recording = if !full_suite {
            let recording = record_sites(cfg, &attempt.attempt_dir, worker, &batch, &active_sites)?;
            anyhow::ensure!(
                recording.not_green.is_empty(),
                "Go recording has non-green baseline tests: {:?}",
                recording.not_green
            );
            Some(recording)
        } else {
            None
        };
        let (batch_tx, batch_rx) = crossbeam_channel::unbounded();
        for p in &batch {
            if failed.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                break;
            }
            let Some((site, variant)) = lookup_variant(&active_sites, &p.mutant.id) else {
                continue;
            };
            let mut selected = p.clone();
            if let Some(recording) = &recording {
                selected
                    .tests
                    .retain(|t| recording.entered(t, site.site_id));
                if selected.tests.is_empty() {
                    unviable.push(Outcome::not_covered(p.mutant.clone()));
                    continue;
                }
            }
            let ready = SchemaReady {
                planned: selected,
                run_dir: attempt.attempt_dir.clone(),
                tree: worker.to_path_buf(),
                env: vec![qs_mutant_env(site.site_id, variant)],
                _batch: batch_tx.clone(),
            };
            if !dispatch(ready) {
                bail!("Go schema dispatch failed");
            }
        }
        drop(batch_tx);
        while batch_rx.recv().is_ok() {}
        rendered.snapshot.restore()?;
    }
    Ok(CrateDone {
        unviable,
        keep: Vec::new(),
    })
}

struct CrateDone {
    unviable: Vec<Outcome>,
    keep: Vec<PathBuf>,
}

#[allow(clippy::too_many_arguments)]
fn run_crate(
    cfg: &Config,
    paths: &Paths,
    full_suite: bool,
    worker: &Path,
    package: &str,
    planned: Vec<PlannedMutant>,
    cargo_invocations: &AtomicU64,
    cancel: &AtomicBool,
    dispatch: &dyn Fn(SchemaReady) -> bool,
) -> Result<CrateDone> {
    let _target_lease = crate::artifacts::TargetLease::if_needed(cfg, worker)?;
    let mutants: Vec<Mutant> = planned.iter().map(|p| p.mutant.clone()).collect();
    let (sites, prefiltered) = build_sites(&mutants)?;
    let mut unviable = Vec::new();
    let by_id: HashMap<String, PlannedMutant> = planned
        .iter()
        .map(|p| (p.mutant.id.clone(), p.clone()))
        .collect();
    for m in prefiltered {
        unviable.push(Outcome::unviable_skipped(
            m.clone(),
            format!(
                "pre-filtered: return kind `{}` is structurally unviable under schemata",
                m.return_kind
            ),
        ));
    }
    if sites.is_empty() {
        return Ok(CrateDone {
            unviable,
            keep: Vec::new(),
        });
    }

    if cancel.load(Ordering::Relaxed) {
        return Ok(CrateDone {
            unviable,
            keep: Vec::new(),
        });
    }

    let target = worker.join("target");
    let meta = crate::cargo_cmd::load_metadata_with_features(worker, &cfg.cargo_features)?;
    let crate_root_abs = cfg
        .mutation_target
        .root(&meta, package)?
        .with_context(|| format!("crate root for {package}"))?;
    let crate_root = rebase_to_worker(&crate_root_abs, &paths.baseline, worker);
    let crate_root_rel = crate::util::rel_slash(
        crate_root
            .strip_prefix(worker)
            .unwrap_or(crate_root.as_path()),
    );

    // A crate whose mutants have no candidate tests cannot be judged; build
    // nothing and say so rather than fail the null-schema gate on 0 tests.
    if planned.iter().all(|p| p.tests.is_empty()) {
        let decided: BTreeSet<String> = unviable.iter().map(|o| o.mutant.id.clone()).collect();
        for p in &planned {
            if !decided.contains(&p.mutant.id) {
                unviable.push(Outcome::not_covered(p.mutant.clone()));
            }
        }
        return Ok(CrateDone {
            unviable,
            keep: Vec::new(),
        });
    }

    let mut packages = vec![package.to_string()];
    for p in &planned {
        for t in &p.tests {
            if !packages.iter().any(|x| x == &t.package) {
                packages.push(t.package.clone());
            }
        }
    }

    let batches = chunk_sites(sites, cfg.schema_batch_size);
    let mut keep = Vec::new();

    for (bi, batch) in batches.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let mut snap = snapshot_sources(worker, &batch, &crate_root_rel)?;
        crate::production::extend_snapshot(cfg, worker, &crate_root, &batch, &mut snap)?;
        let mut isolated = isolate(
            cfg,
            worker,
            &target,
            package,
            &packages,
            &snap,
            &crate_root,
            batch,
            cargo_invocations,
        )?;
        for (id, msg) in isolated.unviable {
            if let Some(p) = by_id.get(&id) {
                unviable.push(Outcome::unviable(p.mutant.clone(), msg));
            }
        }
        if isolated.sites.is_empty() {
            restore_files(worker, &snap)?;
            continue;
        }
        let hash = crate::util::sha256_bytes(package.as_bytes());
        let run_dir = paths
            .runs
            .join("schema")
            .join(format!("{}-{bi}", &hash[..16]));
        stage_binaries(
            cfg,
            &target,
            &run_dir,
            &planned,
            &isolated.sites,
            &isolated.executables,
        )?;
        isolated.executables.clear();
        // Gates, recording and mutant runs all start tests under the worker,
        // which holds this batch's schema source until every mutant of the
        // batch has a verdict.
        null_schema_gate(cfg, &run_dir, worker, &planned)?;
        identity_gate(cfg, &run_dir, worker, &isolated.sites, &by_id)?;
        let recording = if !full_suite {
            Some(record_sites(
                cfg,
                &run_dir,
                worker,
                &planned,
                &isolated.sites,
            )?)
        } else {
            None
        };
        let (batch_tx, batch_rx) = crossbeam_channel::unbounded::<()>();
        let mut batch_ready = Vec::new();
        for p in &planned {
            if let Some((site, variant)) = lookup_variant(&isolated.sites, &p.mutant.id) {
                let mut selected = p.clone();
                if let Some(recording) = &recording {
                    selected
                        .tests
                        .retain(|t| recording.entered(t, site.site_id));
                    for t in &mut selected.tests {
                        if let Some(secs) = recording.recorded_secs(t) {
                            t.duration_secs = secs;
                            t.cpu_secs = recording.recorded_cpu_secs(t);
                        }
                    }
                    if selected.tests.is_empty() {
                        unviable.push(Outcome::not_covered(p.mutant.clone()));
                        continue;
                    }
                    selected.estimated_cost_secs =
                        selected.tests.iter().map(|t| t.duration_secs).sum();
                }
                batch_ready.push(SchemaReady {
                    planned: selected,
                    run_dir: run_dir.clone(),
                    tree: worker.to_path_buf(),
                    env: vec![qs_mutant_env(site.site_id, variant)],
                    _batch: batch_tx.clone(),
                });
            }
        }
        drop(batch_tx);
        for r in batch_ready {
            if !dispatch(r) {
                break;
            }
        }
        wait_for_batch(&batch_rx, cancel);
        keep.push(run_dir);
        restore_files(worker, &snap)?;
    }

    Ok(CrateDone { unviable, keep })
}

/// Block until every mutant of a batch has a verdict, which is when the last
/// `SchemaReady::_batch` sender is dropped. A cancelled run stops waiting:
/// test threads stop taking work, so queued mutants would never finish.
fn wait_for_batch(batch: &Receiver<()>, cancel: &AtomicBool) {
    loop {
        match batch.recv_timeout(Duration::from_millis(100)) {
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if cancel.load(Ordering::Relaxed) => {
                return
            }
            _ => {}
        }
    }
}

struct Isolated {
    sites: Vec<Site>,
    unviable: Vec<(String, String)>,
    executables: Vec<crate::cargo_cmd::BuiltExe>,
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
fn isolate(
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

pub(crate) fn union_selected_tests(planned: &[PlannedMutant]) -> Vec<TestInfo> {
    let mut tests: Vec<TestInfo> = Vec::new();
    for p in planned {
        for t in &p.tests {
            if !tests.iter().any(|x| x.id == t.id) {
                tests.push(t.clone());
            }
        }
    }
    tests
}

/// Smoke the schema binary. The union of selected tests for a crate sample
/// may include thousands of reverse-dependent tests; running them all serially
/// with `--exact` is a full-suite gate, not a schema check.
pub(crate) const NULL_GATE_TESTS: usize = 8;

/// Schema binaries carry a per-call dispatch check in every instrumented
/// function, so 3× the green duration is not enough budget.
pub(crate) const SCHEMA_SLOWDOWN: f64 = 3.0;

/// Budget for mutant runs. The recording run timed every selected test under
/// this schema binary with no mutant active, so 3x that time over the
/// ordinary floor is enough; a 30 s floor made each hanging mutant cost 30 s
/// per run on tests that take milliseconds. A full-suite run records nothing,
/// so it has only the baseline binary's durations, padded for the schema
/// binary, with the 30 s floor.
fn mutant_pool_policy(cfg: &Config, full_suite: bool) -> TestRunPolicy {
    if full_suite {
        TestRunPolicy {
            floor: cfg.timeout_floor.max(Duration::from_secs(30)),
            slowdown: SCHEMA_SLOWDOWN,
            confirm: true,
            unusable: Default::default(),
        }
    } else {
        TestRunPolicy {
            floor: cfg.timeout_floor,
            slowdown: 1.0,
            confirm: true,
            unusable: Default::default(),
        }
    }
}

pub(crate) fn cheapest_tests(mut tests: Vec<TestInfo>, n: usize) -> Vec<TestInfo> {
    tests.sort_by(|a, b| {
        a.duration_secs
            .partial_cmp(&b.duration_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.id.cmp(&b.id))
    });
    tests.truncate(n.max(1));
    tests
}

pub(crate) fn null_schema_gate(
    cfg: &Config,
    run_dir: &Path,
    baseline: &Path,
    planned: &[PlannedMutant],
) -> Result<()> {
    let dummy = PlannedMutant {
        mutant: planned
            .first()
            .map(|p| p.mutant.clone())
            .unwrap_or_else(|| Mutant {
                id: "null-schema".into(),
                package: String::new(),
                path: String::new(),
                fqn: String::new(),
                start_byte: 0,
                end_byte: 0,
                start_line: 1,
                end_line: 1,
                body_start_byte: 0,
                body_end_byte: 0,
                replacement: String::new(),
                return_kind: String::new(),
            }),
        tests: {
            let union = union_selected_tests(planned);
            info!(
                "null-schema gate: {} of {} unique selected tests (cheapest)",
                union.len().min(NULL_GATE_TESTS),
                union.len()
            );
            cheapest_tests(union, NULL_GATE_TESTS)
        },
        estimated_cost_secs: 0.0,
    };
    // Schema binaries carry a prologue in every site. 3× green duration is
    // not enough; a 0.4s test timed out at 5s and failed the whole crate.
    let policy = TestRunPolicy {
        floor: cfg.timeout_floor.max(Duration::from_secs(30)),
        slowdown: 1.0,
        confirm: false,
        unusable: Default::default(),
    };
    // Every sampled test runs. The gate is for a schema binary that breaks
    // tests across the board (a runtime that deadlocks in every test), so
    // it fails only when no sampled test passes. A test that is red for
    // its own reasons, such as the sandbox or `[test-env]`, is reported by
    // the site recording, with its output, and selects nothing.
    let run = run_mutant_tests_observed(&dummy, run_dir, baseline, &policy, &[], true)?;
    let not_green: Vec<String> = run
        .observations
        .iter()
        .filter(|o| o.verdict != crate::types::TestVerdict::Passed)
        .map(|o| format!("{} ({:?})", o.test_name, o.verdict))
        .collect();
    let outcome = &run.outcome;
    if run.observations.len() == not_green.len() {
        bail!(
            "null-schema gate failed: no staged test is green with QS_MUTANT unset ({:?} {}); the schema binary may break every test",
            outcome.kind,
            outcome
                .test
                .as_deref()
                .or(outcome.message.as_deref())
                .unwrap_or("")
        );
    }
    if !not_green.is_empty() {
        warn!(
            "null-schema gate: {} of {} sampled tests are not green with QS_MUTANT unset, the others are: {}",
            not_green.len(),
            run.observations.len(),
            not_green.join(", ")
        );
    }
    Ok(())
}

/// One run of every candidate test under the schema binary with no mutant
/// active, recording which sites each test enters. This replaces LLVM
/// Stage A and Stage B: a mutant's tests are exactly the green tests that
/// entered its site, and a site no green test entered is NotCovered.
fn record_sites(
    cfg: &Config,
    run_dir: &Path,
    baseline: &Path,
    planned: &[PlannedMutant],
    sites: &[Site],
) -> Result<crate::exec::test::SiteRecording> {
    let Some(first) = planned.first() else {
        return Ok(Default::default());
    };
    let union = PlannedMutant {
        mutant: first.mutant.clone(),
        tests: union_selected_tests(planned),
        estimated_cost_secs: 0.0,
    };
    let policy = TestRunPolicy {
        floor: cfg.timeout_floor.max(Duration::from_secs(30)),
        slowdown: SCHEMA_SLOWDOWN,
        confirm: false,
        unusable: Default::default(),
    };
    let recording = crate::exec::test::record_site_hits(
        &union,
        run_dir,
        baseline,
        &policy,
        cfg.test_jobs,
        None,
    )?;
    let site_ids: BTreeSet<u32> = sites.iter().map(|s| s.site_id).collect();
    let entered: BTreeSet<u32> = recording
        .sites_by_test
        .values()
        .flat_map(|s| s.iter().copied())
        .filter(|s| site_ids.contains(s))
        .collect();
    info!(
        "site recording: {} tests in {:.1}s, {} not green; {} of {} sites entered",
        recording.sites_by_test.len() + recording.not_green.len(),
        recording.wall_secs,
        recording.not_green.len(),
        entered.len(),
        site_ids.len()
    );
    for line in
        crate::exec::test::describe_not_green(&recording.not_green, &recording.not_green_output, 8)
    {
        warn!("  not green under the schema binary, selects nothing: {line}");
    }
    if !recording.sites_by_test.is_empty() && entered.is_empty() {
        // Legitimate when no test calls this crate's mutated functions. A
        // recorder that cannot open its file panics, which fails the test
        // and lands it in not_green instead.
        warn!(
            "site recording: {} green tests entered none of {} sites; every mutant in this batch is NotCovered",
            recording.sites_by_test.len(),
            site_ids.len()
        );
    }
    Ok(recording)
}

fn identity_gate(
    cfg: &Config,
    run_dir: &Path,
    baseline: &Path,
    sites: &[Site],
    by_id: &HashMap<String, PlannedMutant>,
) -> Result<()> {
    let mut sample: Vec<&Site> = sites.iter().collect();
    sample.sort_by(|a, b| a.fqn.cmp(&b.fqn));
    let n = if cfg.identity_sample == 0 {
        sample.len()
    } else {
        cfg.identity_sample.min(sample.len())
    };
    sample.truncate(n);
    for site in sample {
        let mut tests: Vec<TestInfo> = Vec::new();
        for v in &site.variants {
            if let Some(p) = by_id.get(&v.mutant_id) {
                for t in &p.tests {
                    if !tests.iter().any(|x| x.id == t.id) {
                        tests.push(t.clone());
                    }
                }
            }
        }
        if tests.is_empty() {
            continue;
        }
        tests = cheapest_tests(tests, NULL_GATE_TESTS);
        let dummy = PlannedMutant {
            mutant: by_id
                .get(&site.variants[0].mutant_id)
                .map(|p| p.mutant.clone())
                .unwrap_or_else(|| Mutant {
                    id: site.fqn.clone(),
                    package: site.package.clone(),
                    path: site.path.clone(),
                    fqn: site.fqn.clone(),
                    start_byte: site.fn_start_byte,
                    end_byte: site.body_end_byte,
                    start_line: 1,
                    end_line: 1,
                    body_start_byte: site.body_start_byte,
                    body_end_byte: site.body_end_byte,
                    replacement: String::new(),
                    return_kind: String::new(),
                }),
            tests,
            estimated_cost_secs: 0.0,
        };
        let env = vec![qs_mutant_env(site.site_id, site.identity_variant)];
        let floor = cfg.timeout_floor.max(Duration::from_secs(30));
        let outcome = run_mutant_tests_with_env(&dummy, run_dir, baseline, floor, &env)?;
        match outcome.kind {
            crate::types::VerdictKind::Caught
            | crate::types::VerdictKind::Timeout
            | crate::types::VerdictKind::Errored => {
                bail!(
                    "identity-mutant gate failed for {} (QS_MUTANT={}:{}): {:?} {}",
                    site.fqn,
                    site.site_id,
                    site.identity_variant,
                    outcome.kind,
                    outcome
                        .test
                        .as_deref()
                        .or(outcome.message.as_deref())
                        .unwrap_or("")
                );
            }
            _ => {}
        }
    }
    Ok(())
}

fn stage_binaries(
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

pub(crate) fn rebase_to_worker(path: &Path, baseline: &Path, worker: &Path) -> PathBuf {
    if let Ok(rel) = path.strip_prefix(worker) {
        return worker.join(rel);
    }
    if let Ok(rel) = path.strip_prefix(baseline) {
        return worker.join(rel);
    }
    path.to_path_buf()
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
    use crate::types::Mutant;

    fn mutant(id: &str) -> Mutant {
        Mutant {
            id: id.into(),
            package: "p".into(),
            path: "p/src/lib.rs".into(),
            fqn: "p::f".into(),
            start_byte: 0,
            end_byte: 1,
            start_line: 1,
            end_line: 1,
            body_start_byte: 0,
            body_end_byte: 1,
            replacement: "{ 0 }".into(),
            return_kind: "number".into(),
        }
    }

    fn testinfo(id: &str, dur: f64) -> TestInfo {
        TestInfo {
            id: id.into(),
            name: id.into(),
            package: "p".into(),
            binary_id: "p".into(),
            binary_name: "p".into(),
            binary_rel: "deps/p".into(),
            cwd_rel: "p".into(),
            duration_secs: dur,
            cpu_secs: None,
        }
    }

    #[test]
    fn null_gate_uses_cheapest_tests_not_the_whole_union() {
        let planned = vec![
            PlannedMutant {
                mutant: mutant("a"),
                tests: vec![testinfo("t1", 20.0), testinfo("t2", 10.0)],
                estimated_cost_secs: 0.0,
            },
            PlannedMutant {
                mutant: mutant("b"),
                tests: vec![testinfo("t2", 10.0), testinfo("t3", 0.4)],
                estimated_cost_secs: 0.0,
            },
        ];
        let union = union_selected_tests(&planned);
        assert_eq!(union.len(), 3);
        let gate = cheapest_tests(union, 1);
        assert_eq!(gate.len(), 1);
        assert_eq!(gate[0].id, "t3");
        assert!((gate[0].duration_secs - 0.4).abs() < 1e-9);
    }
}
