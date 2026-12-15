use crate::types::{BaselineReport, LocalityBatch, Mutant, PlannedMutant, TestInfo};
use std::collections::HashMap;

/// Where the planner gets each mutant's tests.
pub trait TestSelector {
    /// False files the mutant as NotCovered at plan time.
    fn covers(&self, m: &Mutant) -> bool;
    fn tests_for(&self, m: &Mutant) -> Vec<TestInfo>;
    /// Every test the selector knows about.
    fn catalog(&self) -> &[TestInfo];
}

// Preserve the original Rust selector path for callers.
pub use crate::lang::rust::selection::PackageSelector;

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub batches: Vec<LocalityBatch>,
    pub not_covered: Vec<Mutant>,
    /// Run every planned test. Otherwise the executor records which tests
    /// enter each mutant's function and runs only those.
    pub full_suite: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestMode {
    /// Tests the coverage index claims execute this mutant.
    Impact,
    /// Every catalogued test, for the full-suite ground truth.
    FullSuite,
}

pub fn plan(
    mutants: &[Mutant],
    index: &dyn TestSelector,
    baseline: &BaselineReport,
    shard: Option<(u32, u32)>,
    build_jobs: usize,
) -> Plan {
    plan_with(
        mutants,
        index,
        baseline,
        shard,
        build_jobs,
        TestMode::Impact,
    )
}

/// Same as `plan`, but every union-covered mutant runs the whole suite.
pub fn plan_full_suite(
    mutants: &[Mutant],
    index: &dyn TestSelector,
    baseline: &BaselineReport,
    shard: Option<(u32, u32)>,
    build_jobs: usize,
) -> Plan {
    plan_with(
        mutants,
        index,
        baseline,
        shard,
        build_jobs,
        TestMode::FullSuite,
    )
}

fn plan_with(
    mutants: &[Mutant],
    index: &dyn TestSelector,
    baseline: &BaselineReport,
    shard: Option<(u32, u32)>,
    build_jobs: usize,
    mode: TestMode,
) -> Plan {
    let cost_by_pkg: HashMap<&str, f64> = baseline
        .package_costs
        .iter()
        .map(|p| (p.package.as_str(), p.rebuild_secs))
        .collect();

    let mut all_suite = if !baseline.tests.is_empty() {
        baseline.tests.clone()
    } else {
        index.catalog().to_vec()
    };
    all_suite.sort_by(|a, b| {
        a.duration_secs
            .partial_cmp(&b.duration_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.name.cmp(&b.name))
    });

    let mut not_covered = Vec::new();
    let mut covered = Vec::new();
    for m in mutants {
        if !index.covers(m) {
            not_covered.push(m.clone());
            continue;
        }
        let mut tests = match mode {
            TestMode::Impact => index.tests_for(m),
            TestMode::FullSuite => all_suite.clone(),
        };
        tests.sort_by(|a, b| {
            a.duration_secs
                .partial_cmp(&b.duration_secs)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.name.cmp(&b.name))
        });
        let t_build = cost_by_pkg.get(m.package.as_str()).copied().unwrap_or(1.0);
        let t_sel: f64 = tests.iter().map(|t| t.duration_secs).sum();
        covered.push(PlannedMutant {
            mutant: m.clone(),
            tests,
            estimated_cost_secs: t_build + t_sel,
        });
    }

    // Locality batches keyed (package, file), ordered by start_byte.
    let mut groups: HashMap<(String, String), Vec<PlannedMutant>> = HashMap::new();
    for p in covered {
        groups
            .entry((p.mutant.package.clone(), p.mutant.path.clone()))
            .or_default()
            .push(p);
    }
    let mut batches: Vec<LocalityBatch> = groups
        .into_iter()
        .map(|((package, file), mut mutants)| {
            mutants.sort_by_key(|m| m.mutant.start_byte);
            LocalityBatch {
                package,
                file,
                mutants,
            }
        })
        .collect();
    batches.sort_by(|a, b| (&a.package, &a.file).cmp(&(&b.package, &b.file)));

    if let Some((k, n)) = shard {
        batches = batches
            .into_iter()
            .enumerate()
            .filter(|(i, _)| (*i as u32) % n == k - 1)
            .map(|(_, b)| b)
            .collect();
    }

    // Balance total estimated cost across build workers by assigning whole batches.
    batches = balance_batches(batches, build_jobs.max(1));

    Plan {
        batches,
        not_covered,
        full_suite: mode == TestMode::FullSuite,
    }
}

fn balance_batches(batches: Vec<LocalityBatch>, jobs: usize) -> Vec<LocalityBatch> {
    // Keep locality order; the assignment is "whole batch to one worker" at
    // execution time via a shared queue. We only reorder here so costly
    // batches go first (better packing).
    let mut batches = batches;
    batches.sort_by(|a, b| {
        let ca: f64 = a.mutants.iter().map(|m| m.estimated_cost_secs).sum();
        let cb: f64 = b.mutants.iter().map(|m| m.estimated_cost_secs).sum();
        cb.partial_cmp(&ca)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| (&a.package, &a.file).cmp(&(&b.package, &b.file)))
    });
    let _ = jobs;
    batches
}

pub fn mean_t_sel(plan: &Plan) -> f64 {
    let mut sum = 0.0;
    let mut n = 0.0;
    for b in &plan.batches {
        for m in &b.mutants {
            if m.tests.is_empty() {
                continue;
            }
            sum += m.tests.iter().map(|t| t.duration_secs).sum::<f64>();
            n += 1.0;
        }
    }
    if n == 0.0 {
        0.0
    } else {
        sum / n
    }
}

pub fn unique_functions(plan: &Plan) -> usize {
    let mut set = std::collections::BTreeSet::new();
    for b in &plan.batches {
        for m in &b.mutants {
            set.insert((m.mutant.package.as_str(), m.mutant.fqn.as_str()));
        }
    }
    set.len()
}

/// Schemata batches per crate that has at least one covered mutant.
pub fn unique_packages(plan: &Plan) -> usize {
    let mut set = std::collections::BTreeSet::new();
    for b in &plan.batches {
        if !b.mutants.is_empty() {
            set.insert(b.package.as_str());
        }
    }
    set.len()
}

pub fn scoped_len(plan: &Plan) -> usize {
    plan.batches.iter().map(|b| b.mutants.len()).sum::<usize>() + plan.not_covered.len()
}

/// Choose a reproducible sample for the selection audit.
pub fn sample_mutants(mutants: &[Mutant], n: usize, seed: u64) -> Vec<Mutant> {
    use rand::seq::SliceRandom;
    use rand::{Rng, SeedableRng};
    let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
    let mut v = mutants.to_vec();
    v.shuffle(&mut rng);
    if n == 0 || n >= v.len() {
        return v;
    }
    v.truncate(n);
    let _ = rng.gen::<u64>();
    v
}

#[cfg(test)]
pub(crate) mod selection_tests {
    use super::*;

    pub(crate) fn test(package: &str, duration: f64) -> TestInfo {
        TestInfo {
            id: package.into(),
            name: package.into(),
            package: package.into(),
            binary_id: String::new(),
            binary_name: String::new(),
            binary_rel: String::new(),
            cwd_rel: String::new(),
            duration_secs: duration,
            cpu_secs: None,
        }
    }

    pub(crate) fn mutant(package: &str) -> Mutant {
        Mutant {
            id: package.into(),
            package: package.into(),
            path: "file".into(),
            fqn: "f".into(),
            start_byte: 0,
            end_byte: 1,
            body_start_byte: 0,
            body_end_byte: 1,
            start_line: 1,
            end_line: 1,
            replacement: "{}".into(),
            return_kind: String::new(),
        }
    }

    pub(crate) fn planned(selector: &dyn TestSelector, package: &str) -> Vec<String> {
        let baseline: BaselineReport = serde_json::from_value(serde_json::json!({
            "suite_secs": 0.0, "tests": [], "package_costs": [], "preflight_recompiled": null
        }))
        .unwrap();
        let result = plan(&[mutant(package)], selector, &baseline, None, 1);
        assert!(result.not_covered.is_empty());
        result.batches[0].mutants[0]
            .tests
            .iter()
            .map(|t| t.id.clone())
            .collect()
    }
}
