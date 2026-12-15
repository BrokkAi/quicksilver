//! Schema pool + test pool. Test binaries do not change between mutants.

use crate::config::Config;
use crate::exec::test::{run_mutant_tests_observed, run_mutant_tests_with_env, TestRunPolicy};
use crate::exec::{append_outcome, prepare_outcomes, ExecResult};
use crate::lang::rust::schema::{build_sites, restore_files, snapshot_sources};
use crate::plan::Plan;
use crate::schema::{chunk_sites, lookup_variant, qs_mutant_env, Site};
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
    let cfg = &prepared.cfg;
    let backend = crate::lang::go::batch::GoBatch::new(prepared, worker)?;
    let mut unviable = Vec::new();
    let chunks = chunk_sites(backend.sites(&planned)?, cfg.schema_batch_size);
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
        let crate::lang::go::batch::CompiledBatch {
            isolation,
            artifact,
            sites: active_sites,
        } = backend.compile(&batch, builds)?;
        if !isolation.interactions.is_empty() {
            if batch.len() < 2 {
                bail!("Go schema interaction cannot be split further");
            }
            let midpoint = batch.len() / 2;
            pending.push_front(batch[midpoint..].to_vec());
            pending.push_front(batch[..midpoint].to_vec());
            continue;
        }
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
        let mut isolated = crate::lang::rust::batch::isolate(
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
        crate::lang::rust::batch::stage_binaries(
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
fn record_sites<P>(
    cfg: &Config,
    run_dir: &Path,
    baseline: &Path,
    planned: &[PlannedMutant],
    sites: &[Site<P>],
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

fn identity_gate<P>(
    cfg: &Config,
    run_dir: &Path,
    baseline: &Path,
    sites: &[Site<P>],
    by_id: &HashMap<String, PlannedMutant>,
) -> Result<()> {
    let mut sample: Vec<&Site<P>> = sites.iter().collect();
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

pub(crate) fn rebase_to_worker(path: &Path, baseline: &Path, worker: &Path) -> PathBuf {
    if let Ok(rel) = path.strip_prefix(worker) {
        return worker.join(rel);
    }
    if let Ok(rel) = path.strip_prefix(baseline) {
        return worker.join(rel);
    }
    path.to_path_buf()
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
