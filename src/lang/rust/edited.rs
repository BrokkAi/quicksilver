//! Rust-specific map and edited-mutant builds.

use super::build::{compiler_errors, stage_tests, tail_utf8};
use crate::capture::EditedMutant;
use crate::cargo_cmd::{build_tests_captured, BuiltExe};
use crate::config::Config;
use crate::exec::edited::{
    all_tests_planned, generation_dir, identity_gate_map, recording_policy, BuildReport, State,
    Status,
};
use crate::exec::schema::null_schema_gate;
use crate::exec::test::record_site_hits;
use crate::lang::rust::schema::{
    attribute_spans, disable_attributed, disable_sites, parse_compiler_error_spans, restore_files,
    Site, SiteVariant,
};
use crate::sitemap::{sites_from_functions, tracked_file_hashes, MapSite, SiteMap};
use crate::types::{Paths, TestInfo};
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tracing::{info, warn};

/// Binaries of one directly built mutant: `runs/edited/gen-N/direct-<id>`.
pub(crate) fn direct_dir(paths: &Paths, generation: u32, id: &str) -> PathBuf {
    generation_dir(paths, generation).join(format!("direct-{id}"))
}

/// Build one mutant of an `impl Trait` function directly: its body replaces
/// the original in the source, and every other site is as in the main
/// generation (`main_sites`, which compiled), so a failure is the mutant's.
/// A schema arm cannot hold such a mutant: the original body stays after the
/// prologue, and the opaque type must be the same for every return, which a
/// different closure or iterator adapter already breaks. Returns the test
/// executables, or rustc's errors when the mutant does not compile.
fn build_direct(
    cfg: &Config,
    map: &SiteMap,
    originals: &HashMap<String, Vec<u8>>,
    main_sites: &[Site],
    edit: &crate::capture::BodyEdit,
) -> Result<std::result::Result<Vec<BuiltExe>, String>> {
    let site = map
        .site(edit.site_id)
        .with_context(|| format!("unknown site {:#x}", edit.site_id))?;
    let (start, end) = (site.body_start_byte, site.body_end_byte);
    let original = originals
        .get(&edit.path)
        .with_context(|| format!("no original text for {}", edit.path))?;
    let text = std::str::from_utf8(original).context("source is not UTF-8")?;
    let mut files = originals.clone();
    files.insert(
        edit.path.clone(),
        format!("{}{}{}", &text[..start], edit.body, &text[end..]).into_bytes(),
    );
    let delta = edit.body.len() as isize - (end - start) as isize;
    let shift = |off: usize| {
        if off >= end {
            (off as isize + delta) as usize
        } else {
            off
        }
    };
    // The replaced function and anything nested in it lose their prologues;
    // sites after it in the same file move by the change in length.
    let sites: Vec<Site> = main_sites
        .iter()
        .filter(|s| !(s.path == edit.path && s.body_start_byte >= start && s.body_end_byte <= end))
        .map(|s| {
            let mut s = s.clone();
            if s.path == edit.path {
                s.fn_start_byte = shift(s.fn_start_byte);
                s.body_start_byte = shift(s.body_start_byte);
                s.body_end_byte = shift(s.body_end_byte);
            }
            s
        })
        .collect();
    restore_files(&map.worker, &files)?;
    apply_all(cfg, &map.worker, &sites, &map.crate_roots)?;
    let built = build_schema(cfg, &map.worker, &map.test_packages, &AtomicU64::new(0))?;
    if built.success {
        Ok(Ok(built.executables))
    } else {
        Ok(Err(format!(
            "rustc (built on its own, as an `impl Trait` function's mutant):\n{}",
            first_error_for(&compiler_errors(&built.stdout, &built.stderr), 1500)
        )))
    }
}

fn first_error_for(rendered: &str, max: usize) -> String {
    let s = rendered.trim();
    let end = s
        .char_indices()
        .map(|(i, _)| i)
        .find(|i| *i >= max)
        .unwrap_or(s.len());
    s[..end].to_string()
}

/// The committed text of every file a site or crate root lives in, keyed by
/// workspace-relative path. The worktree itself may hold schema source, so
/// the originals come from git.
fn read_originals(
    cfg: &Config,
    tree: &Path,
    commit: &str,
    prefix: &str,
    map_sites: &[MapSite],
    crate_roots: &BTreeMap<String, String>,
) -> Result<HashMap<String, Vec<u8>>> {
    let mut files: BTreeSet<&str> = map_sites.iter().map(|s| s.path.as_str()).collect();
    files.extend(crate_roots.values().map(String::as_str));
    let mut out = HashMap::new();
    for rel in files {
        let bytes = crate::worktree::show(tree, commit, &format!("{prefix}{rel}"))?;
        out.insert(rel.to_string(), bytes);
    }
    let sources: Vec<Site> = map_sites.iter().map(identity_site).collect();
    for rel in crate_roots.values() {
        crate::production::extend_snapshot(cfg, tree, &tree.join(rel), &sources, &mut out)?;
    }
    Ok(out)
}

/// A map site as an identity-only schema site: a prologue with no arms but
/// the identity one, which is enough to record entry.
fn identity_site(s: &MapSite) -> Site {
    Site {
        site_id: s.site_id,
        salt: s.salt,
        package: s.package.clone(),
        path: s.path.clone(),
        fqn: s.fqn.clone(),
        body_start_byte: s.body_start_byte,
        body_end_byte: s.body_end_byte,
        fn_start_byte: s.fn_start_byte,
        identity_variant: 0,
        variants: Vec::new(),
    }
}

struct IsolatedAll {
    sites: Vec<Site>,
    /// (mutant id, why) for variants rustc rejected.
    unviable: Vec<(String, String)>,
    /// Site ids that were dropped whole.
    dropped_sites: BTreeSet<u32>,
    executables: Vec<BuiltExe>,
    builds: u64,
}

/// Apply every crate's sites to its crate root in the worker.
fn apply_all(
    cfg: &Config,
    worker: &Path,
    sites: &[Site],
    crate_roots: &BTreeMap<String, String>,
) -> Result<Vec<crate::lang::rust::schema::AppliedSite>> {
    let mut by_pkg: BTreeMap<&str, Vec<Site>> = BTreeMap::new();
    for s in sites {
        by_pkg
            .entry(s.package.as_str())
            .or_default()
            .push(s.clone());
    }
    let mut applied = Vec::new();
    for (pkg, sites) in by_pkg {
        let rel = crate_roots
            .get(pkg)
            .with_context(|| format!("no crate root recorded for package {pkg}"))?;
        applied.extend(crate::production::apply_schema(
            worker,
            &sites,
            &worker.join(rel),
            cfg,
        )?);
    }
    Ok(applied)
}

/// Build the tests of `test_packages` (empty: the workspace) in `worker`.
fn build_schema(
    cfg: &Config,
    worker: &Path,
    test_packages: &[String],
    builds: &AtomicU64,
) -> Result<crate::cargo_cmd::CapturedBuild> {
    builds.fetch_add(1, Ordering::SeqCst);
    let target = worker.join("target");
    let progress = crate::progress::Progress::new("compiling", None, cfg.quiet);
    let built = build_tests_captured(worker, &target, cfg, test_packages, Some(&progress))?;
    progress.finish(&format!(
        "compiled {} crate(s) in {:.1}s{}",
        progress.done(),
        progress.elapsed_secs(),
        if built.success {
            ""
        } else {
            "; the build failed"
        }
    ));
    Ok(built)
}

/// `isolate` from the per-crate executor, over every crate at once: build
/// the tests of `test_packages`, attribute rustc errors to variants or
/// sites, drop them, repeat. When nothing can be attributed, bisect the
/// sites.
fn isolate_all(
    cfg: &Config,
    worker: &Path,
    test_packages: &[String],
    originals: &HashMap<String, Vec<u8>>,
    crate_roots: &BTreeMap<String, String>,
    mut sites: Vec<Site>,
) -> Result<IsolatedAll> {
    let builds = AtomicU64::new(0);
    let mut unviable = Vec::new();
    let mut dropped_sites = BTreeSet::new();
    let before: BTreeSet<u32> = sites.iter().map(|s| s.site_id).collect();
    let max_rounds = cfg.schema_max_rounds.max(1);
    let mut round = 0u32;
    loop {
        round += 1;
        restore_files(worker, originals)?;
        if sites.is_empty() {
            for rel in crate_roots.values() {
                crate::production::inject_selected_runtime(cfg, worker, &worker.join(rel))?;
            }
        }
        let applied = apply_all(cfg, worker, &sites, crate_roots)?;
        let built = build_schema(cfg, worker, test_packages, &builds)?;
        if built.success {
            return Ok(IsolatedAll {
                sites,
                unviable,
                dropped_sites,
                executables: built.executables,
                builds: builds.load(Ordering::SeqCst),
            });
        }
        if sites.is_empty() {
            bail!(
                "the workspace does not compile with only the schema runtime injected:\n{}",
                compiler_errors(&built.stdout, &built.stderr)
            );
        }
        let spans = parse_compiler_error_spans(&built.stdout);
        let attr = attribute_spans(&applied, &spans, worker);
        if !attr.is_empty() && round <= max_rounds {
            let disabled = disable_attributed(&mut sites, &attr);
            for (id, why) in disabled {
                unviable.push((id, format!("rustc (round {round}): {why}")));
            }
            let after: BTreeSet<u32> = sites.iter().map(|s| s.site_id).collect();
            dropped_sites.extend(before.difference(&after).copied());
            continue;
        }
        warn!("schema isolation round {round}: no attributable rustc span; bisecting");
        let offenders = bisect_all(
            cfg,
            worker,
            test_packages,
            originals,
            crate_roots,
            &sites,
            &builds,
        )?;
        if offenders.is_empty() {
            bail!(
                "schema build failed with no attributable site and bisection found none:\n{}",
                tail_utf8(&built.stderr)
            );
        }
        for (id, why) in disable_sites(&mut sites, &offenders) {
            unviable.push((id, format!("bisection (round {round}): {why}")));
        }
        dropped_sites.extend(offenders);
    }
}

fn bisect_all(
    cfg: &Config,
    worker: &Path,
    test_packages: &[String],
    originals: &HashMap<String, Vec<u8>>,
    crate_roots: &BTreeMap<String, String>,
    sites: &[Site],
    builds: &AtomicU64,
) -> Result<BTreeSet<u32>> {
    let mut remaining = sites.to_vec();
    let mut offenders = BTreeSet::new();
    while !remaining.is_empty() {
        restore_files(worker, originals)?;
        apply_all(cfg, worker, &remaining, crate_roots)?;
        if build_schema(cfg, worker, test_packages, builds)?.success {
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
        apply_all(cfg, worker, &left, crate_roots)?;
        if !build_schema(cfg, worker, test_packages, builds)?.success {
            remaining = left;
        } else {
            remaining = remaining[mid..].to_vec();
        }
    }
    Ok(offenders)
}

pub fn build_map(cfg: &Config, paths: &Paths) -> Result<SiteMap> {
    if cfg.language != crate::lang::Language::Rust {
        bail!("the Cargo mapper requires a Rust workspace");
    }
    info!(
        "Cargo feature selection: {}",
        serde_json::to_string(&cfg.cargo_features)?
    );
    info!(
        "Cargo compilation profile: {}",
        serde_json::to_string(&cfg.cargo_profile)?
    );
    crate::baseline::checkout_main(cfg, paths)?;
    let _target_lease = crate::artifacts::TargetLease::if_needed(cfg, &paths.baseline)?;
    let baseline = crate::baseline::prepare_baseline(cfg, paths, false)?;
    let mut tests = crate::index::list_tests_plain(cfg, paths)?;
    let timing = crate::index::attach_timings(&mut tests, &baseline.tests);
    info!(
        "map: {} tests catalogued, {} with baseline durations",
        tests.len(),
        timing.matched
    );
    build_map_with_failures(cfg, paths, tests, baseline.failures)
}

/// [`build_map`] for a baseline that is already checked out and built, with
/// its tests listed and timed.
pub fn build_map_from(cfg: &Config, paths: &Paths, tests: Vec<TestInfo>) -> Result<SiteMap> {
    build_map_with_failures(cfg, paths, tests, Vec::new())
}

fn build_map_with_failures(
    cfg: &Config,
    paths: &Paths,
    tests: Vec<TestInfo>,
    baseline_failures: Vec<crate::types::BaselineFailure>,
) -> Result<SiteMap> {
    let started = Instant::now();
    let mut listed = tests;
    let skipped_tests = crate::index::drop_skipped(cfg, &mut listed)?;
    if !skipped_tests.is_empty() {
        info!(
            "map: {} test(s) left out by [map] skip-tests",
            skipped_tests.len()
        );
    }
    let excluded: BTreeSet<_> = baseline_failures.iter().map(|f| f.id.as_str()).collect();
    listed.retain(|t| !excluded.contains(t.id.as_str()));
    eprint!(
        "{}",
        crate::types::baseline_failure_summary(&baseline_failures)
    );
    let mut files = tracked_file_hashes(&cfg.repo_root)?;

    let (fns, test_lines) = crate::discover::scan_workspace_with_tests(
        &paths.baseline,
        &crate::engine::discover_filter(cfg),
    )?;
    for path in test_lines.keys() {
        files.insert(
            path.clone(),
            crate::util::sha256_file(&cfg.repo_root.join(path))?,
        );
    }
    let (map_sites, mut dropped) = sites_from_functions(&fns)?;
    info!(
        "map: {} sites, {} functions without a site",
        map_sites.len(),
        dropped.len()
    );

    let meta = crate::cargo_cmd::load_metadata_with_features(&paths.baseline, &cfg.cargo_features)?;
    let mut crate_roots = BTreeMap::new();
    for pkg in map_sites
        .iter()
        .map(|s| s.package.as_str())
        .collect::<BTreeSet<_>>()
    {
        let abs = cfg
            .mutation_target
            .root(&meta, pkg)?
            .with_context(|| format!("crate root for {pkg}"))?;
        let repo = crate::worktree::repo_of(&paths.baseline)?;
        let top = abs.strip_prefix(&repo.toplevel).with_context(|| {
            format!("crate root {} is outside the Git repository", abs.display())
        })?;
        let rel = crate::worktree::workspace_path(&cfg.prefix, &crate::util::rel_slash(top))?;
        crate_roots.insert(pkg.to_string(), rel);
    }

    let worker = crate::scratch::ensure_worker(paths, 0)?;
    let commit = crate::worktree::head(&worker)?;
    let property_tests =
        crate::proptest::property_tests(&worker, &meta, &listed).unwrap_or_else(|err| {
            warn!("cannot look for proptest properties: {err:#}");
            Default::default()
        });
    let originals = read_originals(cfg, &worker, &commit, &cfg.prefix, &map_sites, &crate_roots)?;
    let sites: Vec<Site> = map_sites.iter().map(identity_site).collect();
    let test_packages = crate::cargo_cmd::test_packages(cfg, &meta);
    let mut isolated = isolate_all(
        cfg,
        &worker,
        &test_packages,
        &originals,
        &crate_roots,
        sites,
    )?;
    let kept: BTreeSet<u32> = isolated.sites.iter().map(|s| s.site_id).collect();
    let mut map_sites: Vec<MapSite> = map_sites;
    for s in &map_sites {
        if !kept.contains(&s.site_id) {
            dropped.push((
                s.path.clone(),
                s.fqn.clone(),
                "its prologue did not compile; see the map build log".into(),
            ));
        }
    }
    map_sites.retain(|s| kept.contains(&s.site_id));
    info!(
        "map: schema built in {} cargo invocation(s); {} sites kept",
        isolated.builds,
        map_sites.len()
    );

    let run_dir = paths.runs.join("map");
    let test_refs: Vec<&TestInfo> = listed.iter().collect();
    stage_tests(
        cfg,
        &worker.join("target"),
        &run_dir,
        &test_refs,
        &isolated.executables,
    )?;
    isolated.executables.clear();
    let planned = all_tests_planned(&listed);
    null_schema_gate(cfg, &run_dir, &worker, std::slice::from_ref(&planned))?;

    let progress =
        crate::progress::Progress::new("recording", Some(listed.len() as u64), cfg.quiet);
    let recording = record_site_hits(
        &planned,
        &run_dir,
        &worker,
        &recording_policy(cfg),
        cfg.test_jobs,
        Some(&progress),
    )?;
    progress.finish(&format!(
        "recorded {} tests in {:.1}s",
        listed.len(),
        progress.elapsed_secs()
    ));
    let site_ids: BTreeSet<u32> = map_sites.iter().map(|s| s.site_id).collect();
    let mut hits: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    for (test, sites) in &recording.sites_by_test {
        let entered: Vec<u32> = sites
            .iter()
            .copied()
            .filter(|s| site_ids.contains(s))
            .collect();
        hits.insert(test.clone(), entered);
    }
    let mut tests = listed.clone();
    for t in &mut tests {
        if let Some(secs) = recording.recorded_secs(t) {
            t.duration_secs = secs;
        }
    }
    let entered: BTreeSet<u32> = hits.values().flatten().copied().collect();
    info!(
        "map: recorded {} tests in {:.1}s, {} not green; {} of {} sites entered",
        recording.sites_by_test.len(),
        recording.wall_secs,
        recording.not_green.len(),
        entered.len(),
        site_ids.len()
    );
    for line in
        crate::exec::test::describe_not_green(&recording.not_green, &recording.not_green_output, 8)
    {
        warn!("  not green under the schema binary: {line}");
    }

    let map = SiteMap {
        language: Default::default(),
        go_provenance: None,
        swift_inputs: None,
        go_runtime_targets: Vec::new(),
        mutation_target: cfg.mutation_target.clone(),
        cargo_features: cfg.cargo_features.clone(),
        cargo_profile: cfg.cargo_profile.clone(),
        version: crate::sitemap::MAP_VERSION,
        map_id: crate::sitemap::random_id(),
        commit: commit.clone(),
        prefix: cfg.prefix.clone(),
        repo_root: cfg.repo_root.clone(),
        target: crate::target::host_triple(&worker).unwrap_or_default(),
        files,
        test_lines,
        sites: map_sites,
        dropped,
        crate_roots,
        test_packages,
        build_env: cfg.build_env.clone(),
        tests,
        hits,
        cpu_secs_by_test: recording.cpu_secs_by_test.clone().into_iter().collect(),
        not_green: recording.not_green.clone(),
        baseline_failures,
        skipped_tests,
        not_green_output: recording.not_green_output.clone(),
        property_tests,
        worker: worker.clone(),
        run_dir: run_dir.clone(),
        map_secs: started.elapsed().as_secs_f64(),
    };
    identity_gate_map(cfg, &map)?;
    map.save(paths)?;
    Ok(map)
}

pub(crate) fn build(
    cfg: &Config,
    paths: &Paths,
    map: &SiteMap,
    state: &mut State,
    set: &[EditedMutant],
    report: &mut BuildReport,
) -> Result<()> {
    eprintln!(
        "building {} mutant(s) not yet tested into the schema binary",
        set.len()
    );

    if !map.worker.join("Cargo.toml").is_file() {
        bail!(
            "the map's worker tree {} is gone; run `cargo quicksilver map` again",
            map.worker.display()
        );
    }

    // Every map site keeps its identity-only prologue, so the files differ
    // from the map build only at the edited functions and cargo rebuilds
    // little. Edited sites get one arm per mutant.
    let mut sites: BTreeMap<u32, Site> = map
        .sites
        .iter()
        .map(|s| (s.site_id, identity_site(s)))
        .collect();
    let mut activation: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    let opaque = |m: &EditedMutant| {
        m.edits
            .iter()
            .any(|e| map.site(e.site_id).is_some_and(|s| s.opaque_return))
    };
    let direct_set: Vec<EditedMutant> = set.iter().filter(|m| opaque(m)).cloned().collect();
    for m in set.iter().filter(|m| !opaque(m)) {
        for e in &m.edits {
            let site = sites
                .get_mut(&e.site_id)
                .with_context(|| format!("mutant {} edits unknown site {:#x}", m.id, e.site_id))?;
            let index = site.variants.len() as u32;
            site.variants.push(SiteVariant {
                index,
                mutant_id: m.id.clone(),
                return_kind: "edited".into(),
                payload: format!("return {}", e.body),
            });
            site.identity_variant = site.variants.len() as u32;
            activation
                .entry(m.id.clone())
                .or_default()
                .push((e.site_id, index));
        }
    }
    let touched: BTreeSet<u32> = set
        .iter()
        .flat_map(|m| m.edits.iter().map(|e| e.site_id))
        .collect();

    let originals = read_originals(
        cfg,
        &map.worker,
        &map.commit,
        &map.prefix,
        &map.sites,
        &map.crate_roots,
    )?;
    let all_sites: Vec<Site> = sites.into_values().collect();
    let mut isolated = isolate_all(
        cfg,
        &map.worker,
        &map.test_packages,
        &originals,
        &map.crate_roots,
        all_sites,
    )?;
    report.builds = isolated.builds;
    let mut unviable: BTreeMap<String, String> = BTreeMap::new();
    for (id, why) in &isolated.unviable {
        unviable.entry(id.clone()).or_insert_with(|| why.clone());
    }
    for m in set {
        if unviable.contains_key(&m.id) {
            continue;
        }
        if let Some(e) = m
            .edits
            .iter()
            .find(|e| isolated.dropped_sites.contains(&e.site_id))
        {
            unviable.insert(
                m.id.clone(),
                format!(
                    "site {} was dropped whole: its prologue no longer compiles",
                    e.fqn
                ),
            );
        }
    }

    state.generation += 1;
    let generation = state.generation;
    let run_dir = generation_dir(paths, generation);
    let touched_ids: Vec<u32> = touched.iter().copied().collect();
    let union = map.tests_entering(&touched_ids);
    let union_refs: Vec<&TestInfo> = union.iter().collect();
    stage_tests(
        cfg,
        &map.worker.join("target"),
        &run_dir,
        &union_refs,
        &isolated.executables,
    )?;
    isolated.executables.clear();
    if !union.is_empty() {
        null_schema_gate(cfg, &run_dir, &map.worker, &[all_tests_planned(&union)])?;
    }
    if generation > 1 {
        let _ = std::fs::remove_dir_all(generation_dir(paths, generation - 1));
    }

    // Mutants of `impl Trait` functions: one build each, then the main
    // generation's source again, so that tests which run cargo themselves
    // build what the main binaries were built from.
    let mut direct: BTreeSet<String> = BTreeSet::new();
    if !direct_set.is_empty() {
        eprintln!(
            "building {} mutant(s) of `impl Trait` functions one at a time",
            direct_set.len()
        );
        for m in &direct_set {
            let Some(e) = m.edits.first() else { continue };
            let tests = map.tests_entering(&[e.site_id]);
            if tests.is_empty() {
                // No test enters it: NotCovered at test time, no build needed.
                direct.insert(m.id.clone());
                continue;
            }
            report.builds += 1;
            match build_direct(cfg, map, &originals, &isolated.sites, e)? {
                Ok(executables) => {
                    let refs: Vec<&TestInfo> = tests.iter().collect();
                    stage_tests(
                        cfg,
                        &map.worker.join("target"),
                        &direct_dir(paths, generation, &m.id),
                        &refs,
                        &executables,
                    )?;
                    direct.insert(m.id.clone());
                }
                Err(why) => {
                    unviable.insert(m.id.clone(), why);
                }
            }
        }
        restore_files(&map.worker, &originals)?;
        apply_all(cfg, &map.worker, &isolated.sites, &map.crate_roots)?;
        report.builds += 1;
        let back = build_schema(cfg, &map.worker, &map.test_packages, &AtomicU64::new(0))?;
        if !back.success {
            bail!(
                "the main generation no longer builds after the `impl Trait` builds:\n{}",
                compiler_errors(&back.stdout, &back.stderr)
            );
        }
    }

    for r in &mut state.records {
        if !set.iter().any(|m| m.id == r.mutant.id) {
            continue;
        }
        r.status = match unviable.get(&r.mutant.id) {
            Some(why) => Status::Unviable {
                message: why.clone(),
            },
            None => Status::Built {
                generation,
                activation: activation.remove(&r.mutant.id).unwrap_or_default(),
                direct: direct.contains(&r.mutant.id),
            },
        };
        report.results.push((r.mutant.clone(), r.status.clone()));
    }
    state.save(paths)?;
    report.generation = generation;
    Ok(())
}
