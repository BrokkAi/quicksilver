use anyhow::{ensure, Context, Result};

use crate::config::Config;
use crate::exec::test::{run_mutant_tests_policy, TestRunPolicy};
use crate::types::{Outcome, PlannedMutant, VerdictKind};

/// Run all built-in Swift replacements in one schema binary.
pub(crate) fn run(cfg: &Config, limit: usize) -> Result<i32> {
    ensure!(!cfg.resume, "Swift built-in runs do not support --resume");
    ensure!(
        cfg.shard.is_none(),
        "Swift built-in runs do not support --shard"
    );
    ensure!(
        cfg.diff_against.is_none(),
        "Swift built-in runs do not support --diff-against"
    );

    let (mut map, mutants) = super::discover(cfg, "builtin")?;
    let mut arms = Vec::with_capacity(mutants.len());
    let mut activations = std::collections::BTreeSet::new();
    for mutant in &mutants {
        ensure!(
            activations.insert(mutant.id.clone()),
            "duplicate Swift mutant id {}",
            mutant.id
        );
        let mut sites = map.sites.iter().filter(|site| {
            site.package == mutant.package
                && site.path == mutant.path
                && site.body_start_byte == mutant.body_start_byte
                && site.body_end_byte == mutant.body_end_byte
        });
        let site = sites
            .next()
            .with_context(|| format!("no Swift site for mutant {}", mutant.id))?;
        ensure!(
            sites.next().is_none(),
            "ambiguous Swift site for mutant {}",
            mutant.id
        );
        // Mutant IDs are stable and unique, and are passed verbatim through
        // the Swift runtime's environment switch.
        arms.push((site.site_id, mutant.id.clone(), mutant.replacement.clone()));
    }
    super::record(cfg, &mut map, &arms)?;

    let policy = TestRunPolicy {
        floor: cfg.timeout_floor,
        slowdown: 1.0,
        confirm: true,
        unusable: Default::default(),
    };
    crate::exec::test::set_test_budgets(&cfg.test_budget);
    let mut outcomes = Vec::new();
    let mut executed = 0usize;
    for (mutant, (site_id, activation, _)) in mutants.into_iter().zip(arms) {
        let tests = map.tests_entering(&[site_id]);
        if tests.is_empty() {
            outcomes.push(Outcome::not_covered(mutant));
            continue;
        }
        if limit != 0 && executed >= limit {
            continue;
        }
        executed += 1;
        let planned = PlannedMutant {
            mutant,
            estimated_cost_secs: tests.iter().map(|test| test.duration_secs).sum(),
            tests,
        };
        outcomes.push(run_mutant_tests_policy(
            &planned,
            &map.run_dir,
            &map.worker,
            &policy,
            &[("QS_MUTANT".into(), activation)],
        )?);
    }

    crate::report::print_outcomes_for_language(&outcomes, crate::lang::Language::Swift, 2);
    if let Some(path) = &cfg.json {
        crate::report::write_json_with_metadata(
            path,
            &outcomes,
            0,
            &cfg.cargo_profile,
            Some(crate::lang::Language::Swift),
            None,
            Some(2),
        )?;
    }
    Ok(i32::from(
        outcomes.iter().any(|o| o.kind == VerdictKind::Missed),
    ))
}
