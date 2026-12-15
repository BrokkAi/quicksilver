//! SwiftPM owns the test build. Quicksilver selects functions in the primary
//! package, leaving its dependencies available in the same Git checkout.
pub(crate) mod builtin;
pub(crate) mod capture;
pub(crate) mod edited;
pub(crate) mod environment;
mod package;
pub(crate) mod selection;
pub(crate) mod syntax;
pub(crate) mod test_run;

use super::Language;
use crate::config::Config;
use crate::exec::test::{record_site_hits, SiteRecording, TestRunPolicy};
use crate::schema::{assign_unique_u32, default_site_hash, site_seed};
use crate::sitemap::{self, MapSite, SiteMap};
use crate::types::{Mutant, TestInfo};
use crate::worktree;
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub(crate) fn worker(cfg: &Config, name: &str, commit: &str) -> Result<PathBuf> {
    let repo = worktree::repo_of(&cfg.repo_root)?;
    let tree = worktree::ensure_clean_in(&repo, &cfg.worktree_root, name, commit)?;
    let dir = worktree::under(&tree, &cfg.prefix);
    worktree::checked_source_path(&dir, "Package.swift")
        .context("Swift requires a committed Package.swift")?;
    Ok(dir)
}

// Compare execution settings before capturing edits or reusing any verdict.
// Only the digest is persisted, including for configured test variables.
fn execution_digest(cfg: &Config) -> Result<String> {
    Ok(crate::util::sha256_bytes(&serde_json::to_vec(&(
        // Bump when changes to test execution or result interpretation
        // invalidate recorded coverage or verdicts from earlier runners.
        "swift-runner-v2",
        environment::current()?.digest(),
        &cfg.test_env,
        &cfg.skip_tests,
        cfg.sandbox,
        &cfg.sandbox_dir,
        cfg.timeout_floor,
        &cfg.test_budget,
        syntax::SOURCES,
    ))?))
}

pub(crate) fn check_settings(cfg: &Config, map: &SiteMap) -> Result<()> {
    let inputs = map
        .swift_inputs
        .as_ref()
        .context("missing Swift map inputs")?;
    ensure!(
        inputs.execution_digest == execution_digest(cfg)?,
        "Swift environment or test settings changed, run quicksilver map again"
    );
    Ok(())
}

fn verify(cfg: &Config, map: &SiteMap, worker: &Path, materialize: bool) -> Result<()> {
    ensure!(
        worktree::head(&cfg.repo_root)? == map.commit && cfg.prefix == map.prefix,
        "Swift map is for a different checkout or commit, run quicksilver map again"
    );
    let inputs = map
        .swift_inputs
        .as_ref()
        .context("missing Swift map inputs")?;
    let pinned = inputs.resolution.as_deref().map(str::as_bytes);
    let package = package::prepare(cfg, worker, pinned, true, materialize)?;
    ensure!(
        inputs.fingerprint == package.fingerprint && pinned == package.resolution.as_deref(),
        "Swift toolchain, dependencies or artifacts changed, run quicksilver map again"
    );
    Ok(())
}

pub(crate) fn check_inputs(cfg: &Config, map: &SiteMap) -> Result<()> {
    check_settings(cfg, map)?;
    let dir = worker(cfg, worktree::MAIN, &map.commit)?;
    verify(cfg, map, &dir, true)
}

struct TargetScan {
    paths: Vec<PathBuf>,
    indices: Vec<usize>,
    discovered: syntax::Discovery,
    store: Option<PathBuf>,
}

pub(crate) fn discover(cfg: &Config, name: &str) -> Result<(SiteMap, Vec<Mutant>)> {
    let commit = worktree::require_committed(&cfg.repo_root)?;
    let worker = worker(cfg, worktree::MAIN, &commit)?;
    let paths = cfg.paths();
    paths.ensure()?;
    // Unlike Cargo, SwiftPM permits a source target rooted at target/.
    let files = sitemap::tracked_file_hashes_except(&worker, |_| false)?;
    let package = package::prepare(cfg, &worker, None, name != "list", true)?;
    for target in &cfg.packages {
        ensure!(
            package.sources.contains_key(target),
            "unknown Swift production target {target}"
        );
    }
    let globs = crate::discover::file_globset(&cfg.files)?;
    let diff = cfg
        .in_diff
        .as_deref()
        .map(|spec| crate::discover::diff_lines(&cfg.repo_root, spec))
        .transpose()?;
    // Records from previous builds can outlive a changed conformance. Only
    // consult units produced for this unmodified checkout and configuration.
    let baseline = tempfile::Builder::new()
        .prefix("swift-index-")
        .tempdir_in(&paths.runs)?;
    let listing = name == "list";
    let (tests, baseline_store) = if listing {
        (Vec::new(), None)
    } else {
        eprintln!("checking Swift baseline in {}", worker.display());
        test_run::indexed_baseline(cfg, &worker, baseline.path())?
    };
    let selected = |path: &str, f: &syntax::Function| {
        diff.as_ref()
            .is_none_or(|d| d.selects(path, f.start_line, f.end_line))
    };
    let mut scans = BTreeMap::new();
    for (target, sources) in &package.sources {
        if !cfg.packages.is_empty() && !cfg.packages.contains(target) {
            continue;
        }
        // An extension can use a generic parameter declared in another
        // source file, and a staged binding can shadow a standard type.
        // Limit mutations only after analyzing the entire compiled target.
        let paths_in_target = sources
            .iter()
            .map(|path| worktree::checked_source_path(&worker, path))
            .collect::<Result<Vec<_>>>()?;
        let contents = paths_in_target
            .iter()
            .map(std::fs::read_to_string)
            .collect::<std::io::Result<Vec<_>>>()?;
        let indices: Vec<_> = sources
            .iter()
            .enumerate()
            .filter_map(|(i, path)| {
                (package.tracked.contains(path) && globs.as_ref().is_none_or(|g| g.is_match(path)))
                    .then_some(i)
            })
            .collect();
        if indices.is_empty() {
            continue;
        }
        let discovered = syntax::discover_target(&paths.session, &contents, &indices)
            .with_context(|| format!("scan Swift target {target}"))?;
        // List only needs evidence that can expose a built-in replacement.
        // A map also needs ordinary methods that support edits alone.
        let store = if listing {
            let needs_index = indices
                .iter()
                .zip(&discovered.functions)
                .any(|(&i, functions)| {
                    functions
                        .iter()
                        .any(|f| f.needs_index && selected(&sources[i], f))
                });
            if needs_index {
                test_run::list_index(cfg, &worker, baseline.path(), target)
                    .inspect_err(|err| eprintln!("warning: cannot index Swift package target {target}, retaining conservative exclusions: {err:#}"))
                    .ok()
            } else {
                None
            }
        } else {
            baseline_store.clone()
        };
        if store.is_some() {
            for &i in &indices {
                let path = &sources[i];
                ensure!(
                    files.get(path) == Some(&crate::util::sha256_bytes(contents[i].as_bytes())),
                    "Swift source changed before indexing: {path}"
                );
            }
        }
        scans.insert(
            target,
            TargetScan {
                paths: paths_in_target,
                indices,
                discovered,
                store,
            },
        );
    }

    // Wait until all target builds have finished before opening a store.
    // Retain the scan metadata across targets, not their source text.
    let mut batches = BTreeMap::new();
    for (&target, scan) in &scans {
        let Some(store) = &scan.store else { continue };
        if let Some(request) =
            scan.discovered
                .index_target(&package.modules[target], &scan.paths, &scan.indices)
        {
            batches
                .entry(store)
                .or_insert_with(BTreeMap::new)
                .insert(target.as_str(), request);
        }
    }
    let mut confirmed = BTreeMap::new();
    for (store, batch) in batches {
        match syntax::read_index(&paths.session, store, &batch) {
            Ok(results) => confirmed.extend(results),
            Err(err) => eprintln!(
                "warning: cannot read Swift index, retaining conservative exclusions: {err:#}"
            ),
        }
    }

    let mut ordinary_methods = BTreeMap::new();
    let mut sites = Vec::new();
    let mut dropped = Vec::new();
    let mut mutants = Vec::new();
    let mut seeds = Vec::new();
    let mut shadows = BTreeMap::new();
    for (target, scan) in scans {
        let sources = &package.sources[target];
        let TargetScan {
            paths: paths_in_target,
            indices,
            mut discovered,
            ..
        } = scan;
        if let Some(mut evidence) = confirmed.remove(target) {
            discovered.apply_index(&indices, &evidence);
            for &i in &indices {
                if evidence[i].is_empty() {
                    continue;
                }
                let path = &sources[i];
                ensure!(
                    files.get(path) == Some(&crate::util::sha256_file(&paths_in_target[i])?),
                    "Swift source changed during indexing: {path}"
                );
                ordinary_methods
                    .entry(target.clone())
                    .or_insert_with(BTreeMap::new)
                    .insert(path.clone(), std::mem::take(&mut evidence[i]));
            }
        }
        for (index, functions) in indices.into_iter().zip(discovered.functions) {
            let path = &sources[index];
            if let Some(reason) = functions
                .first()
                .and_then(|f| f.dropped.as_deref())
                .filter(|reason| reason.starts_with("file contains #"))
            {
                eprintln!("skipping {path}: {reason}");
            }
            for f in functions {
                if !selected(path, &f) {
                    continue;
                }
                if let Some(reason) = f.dropped {
                    dropped.push((path.clone(), f.name, reason));
                    continue;
                }
                seeds.push(site_seed(target, path, &f.name, f.body_start_byte));
                for replacement in f.replacements {
                    mutants.push(Mutant {
                        id: crate::discover::mutant_id(target, path, &f.name, &replacement),
                        package: target.clone(),
                        path: path.clone(),
                        fqn: f.name.clone(),
                        start_byte: f.start_byte,
                        end_byte: f.body_end_byte,
                        body_start_byte: f.body_start_byte,
                        body_end_byte: f.body_end_byte,
                        start_line: f.start_line,
                        end_line: f.end_line,
                        replacement,
                        return_kind: "swift".into(),
                    });
                }
                sites.push(MapSite {
                    site_id: 0,
                    salt: 0,
                    package: target.clone(),
                    path: path.clone(),
                    fqn: f.name,
                    fn_start_byte: f.start_byte,
                    body_start_byte: f.body_start_byte,
                    body_end_byte: f.body_end_byte,
                    start_line: f.start_line,
                    end_line: f.end_line,
                    opaque_return: false,
                    trait_impl: false,
                    scaffolding: None,
                });
            }
        }
        shadows.insert(target.clone(), discovered.shadows);
    }
    for (site, (id, salt)) in sites
        .iter_mut()
        .zip(assign_unique_u32(&seeds, default_site_hash)?)
    {
        site.site_id = id;
        site.salt = salt;
    }
    let mut map = SiteMap {
        language: Language::Swift,
        swift_inputs: Some(sitemap::SwiftInputs {
            shadows,
            ordinary_methods,
            execution_digest: execution_digest(cfg)?,
            fingerprint: package.fingerprint,
            resolution: package.resolution.map(String::from_utf8).transpose()?,
        }),
        go_provenance: None,
        go_runtime_targets: vec![],
        version: sitemap::MAP_VERSION,
        map_id: sitemap::random_id(),
        commit,
        prefix: cfg.prefix.clone(),
        repo_root: cfg.repo_root.clone(),
        target: package.target,
        files,
        sites,
        dropped,
        cargo_features: Default::default(),
        cargo_profile: Default::default(),
        mutation_target: Default::default(),
        test_lines: Default::default(),
        crate_roots: Default::default(),
        test_packages: vec![],
        build_env: Default::default(),
        tests,
        hits: Default::default(),
        cpu_secs_by_test: Default::default(),
        not_green: vec![],
        baseline_failures: vec![],
        skipped_tests: vec![],
        not_green_output: Default::default(),
        property_tests: Default::default(),
        worker,
        run_dir: paths.runs.join(name),
        map_secs: 0.0,
    };
    if !listing {
        check_baseline(cfg, &mut map, baseline.path())?;
    }
    Ok((map, mutants))
}

fn green(cfg: &Config, worker: &Path, run_dir: &Path, tests: &[TestInfo]) -> Result<SiteRecording> {
    ensure!(!tests.is_empty(), "no Swift tests selected");
    let policy = TestRunPolicy {
        floor: cfg.timeout_floor,
        slowdown: 1.0,
        confirm: false,
        unusable: Default::default(),
    };
    // SwiftPM takes an exclusive lock on its scratch directory.
    let recording_plan = selection::recording_plan(tests);
    let recording = record_site_hits(
        &recording_plan.tests,
        run_dir,
        worker,
        &policy,
        recording_plan.jobs,
        None,
    )?;
    if let Some((id, reason)) = recording.not_green.first() {
        anyhow::bail!(
            "Swift test {id} {reason}\n{}",
            recording
                .not_green_output
                .get(id)
                .map_or("", String::as_str)
        );
    }
    ensure!(
        !recording.sites_by_test.is_empty(),
        "Swift skipped every selected test"
    );
    Ok(recording)
}

/// Insert every mapped site even when it has no variants. This checks the
/// same source transformations in the map and each edited generation.
pub(crate) fn compile(
    cfg: &Config,
    map: &SiteMap,
    worker: &Path,
    run_dir: &Path,
    arms: &[(u32, String, String)],
) -> Result<SiteRecording> {
    let mut by_site = BTreeMap::<_, Vec<_>>::new();
    for (site, key, body) in arms {
        by_site
            .entry(*site)
            .or_default()
            .push((key.clone(), body.clone()));
    }
    let mut files = BTreeMap::<_, BTreeMap<_, _>>::new();
    for site in &map.sites {
        let variants = by_site.remove(&site.site_id).unwrap_or_default();
        files
            .entry((&site.package, &site.path))
            .or_default()
            .insert(site.body_start_byte, (site.site_id, variants));
    }
    ensure!(by_site.is_empty(), "unknown Swift mutation site");
    let inputs = map
        .swift_inputs
        .as_ref()
        .context("missing Swift map inputs")?;
    for ((target, path), edits) in files {
        let file = worktree::checked_source_path(worker, path)?;
        let source = std::fs::read_to_string(&file)?;
        ensure!(
            map.files.get(path) == Some(&crate::util::sha256_bytes(source.as_bytes())),
            "Swift source changed before instrumentation: {path}"
        );
        let shadows = inputs
            .shadows
            .get(target)
            .context("missing Swift target type information")?;
        let rendered = syntax::render(
            &cfg.paths().session,
            &source,
            &edits,
            shadows,
            inputs.ordinary(target, path),
        )
        .with_context(|| format!("instrument {path}"))?;
        std::fs::write(file, rendered)?;
    }
    let mut tests = test_run::build_and_list(cfg, worker, run_dir)?;
    let configured = crate::index::drop_skipped(cfg, &mut tests)?;
    tests.sort_by(|a, b| a.id.cmp(&b.id));
    ensure!(
        tests
            .iter()
            .map(|t| &t.id)
            .eq(map.tests.iter().map(|t| &t.id)),
        "Swift test catalog changed after instrumentation, run quicksilver map again"
    );
    let recording = green(cfg, worker, run_dir, &map.tests)
        .context("instrumented Swift suite failed with all mutants off")?;
    ensure!(
        configured
            .iter()
            .chain(&recording.skipped)
            .eq(&map.skipped_tests),
        "Swift skipped a different set of tests after instrumentation"
    );
    Ok(recording)
}

// Neither the recording timeout nor the runaway CPU threshold should shrink
// because the last successful sample happened to be the fastest one.
fn retain_slowest(tests: &mut [TestInfo], sample: &SiteRecording) {
    for test in tests {
        if let Some(secs) = sample.recorded_secs(test) {
            test.duration_secs = test.duration_secs.max(secs);
        }
        if let Some(cpu) = sample.recorded_cpu_secs(test) {
            test.cpu_secs = Some(test.cpu_secs.unwrap_or_default().max(cpu));
        }
    }
}

fn check_baseline(cfg: &Config, map: &mut SiteMap, run_dir: &Path) -> Result<()> {
    map.skipped_tests = crate::index::drop_skipped(cfg, &mut map.tests)?;
    map.tests.sort_by(|a, b| a.id.cmp(&b.id));
    let mut skipped = None;
    for _ in 0..cfg.baseline_runs.max(1) {
        let baseline =
            green(cfg, &map.worker, run_dir, &map.tests).context("Swift baseline failed")?;
        retain_slowest(&mut map.tests, &baseline);
        ensure!(
            skipped.as_ref().is_none_or(|ids| *ids == baseline.skipped),
            "Swift skipped a different set of tests between baseline runs"
        );
        skipped = Some(baseline.skipped);
    }
    for id in skipped.unwrap_or_default() {
        eprintln!("Swift baseline skipped {id}");
        map.skipped_tests.push(id);
    }
    Ok(())
}

fn record(cfg: &Config, map: &mut SiteMap, arms: &[(u32, String, String)]) -> Result<()> {
    eprintln!(
        "recording {} Swift sites with {} tests",
        map.sites.len(),
        map.tests.len()
    );
    let recording = compile(cfg, map, &map.worker, &map.run_dir, arms)?;
    retain_slowest(&mut map.tests, &recording);
    map.cpu_secs_by_test = map
        .tests
        .iter()
        .filter_map(|test| Some((test.id.clone(), test.cpu_secs?)))
        .collect();
    map.hits = recording
        .sites_by_test
        .into_iter()
        .map(|(test, sites)| (test, sites.into_iter().collect()))
        .collect();
    Ok(())
}

pub(crate) fn build_map(cfg: &Config) -> Result<SiteMap> {
    let started = Instant::now();
    let (mut map, _) = discover(cfg, "map")?;
    record(cfg, &mut map, &[])?;
    map.map_secs = started.elapsed().as_secs_f64();
    map.save(&cfg.paths())?;
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swift_budgets_keep_the_slowest_green_samples() {
        let mut tests = [TestInfo {
            id: "id".into(),
            name: "test".into(),
            package: String::new(),
            binary_id: String::new(),
            binary_name: String::new(),
            binary_rel: String::new(),
            cwd_rel: String::new(),
            duration_secs: 0.001,
            cpu_secs: None,
        }];
        for (wall, cpu) in [(30.0, 0.1), (4.0, 2.0), (1.0, 0.5)] {
            let mut sample = SiteRecording::default();
            sample.secs_by_test.insert("id".into(), wall);
            sample.cpu_secs_by_test.insert("id".into(), cpu);
            retain_slowest(&mut tests, &sample);
        }
        assert_eq!(tests[0].duration_secs, 30.0);
        assert_eq!(tests[0].cpu_secs, Some(2.0));
    }
}
