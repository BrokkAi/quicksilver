pub mod apply;
mod artifacts;
pub mod baseline;
mod baseline_env;
pub mod capture;
pub mod cargo_cmd;
pub mod cargo_profile;
pub mod carry;
pub mod cli;
pub mod config;
pub mod discover;
pub mod engine;
pub mod exec;
pub mod features;
pub mod index;
pub mod lang;
pub mod linediff;
pub mod locate;
pub mod mbx_env;
pub mod outcome;
pub mod pending;
pub mod plan;
pub mod production;
pub mod progress;
pub mod proptest;
pub mod report;
pub mod sandbox;
pub mod scan;
pub mod schema;
pub mod scratch;
pub mod sitemap;
pub mod survivors;
pub mod target;
pub mod types;
pub mod util;
pub mod worktree;

use anyhow::Result;
use config::ConfigExtras;
use discover::discover;
use outcome::OutcomeCounts;
use plan::sample_mutants;
use types::VerdictKind;

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .try_init();
}

pub fn run_cli(cli: cli::Cli) -> Result<i32> {
    init_tracing();
    // The helper is already inside the mbx command whose lease we extend.
    if let cli::Command::ProtectedCargo(args) = cli.command {
        return artifacts::helper(&args.args, &args.helper_bin);
    }
    if matches!(cli.command, cli::Command::HoldTarget) {
        return artifacts::hold_target_helper();
    }
    if let cli::Command::BaselineEnv(args) = cli.command {
        return baseline_env::helper(args);
    }
    artifacts::remember_executable()?;
    // Before any thread starts: it changes this process's environment.
    mbx_env::leave_enclosing_session();
    let result = match cli.command {
        cli::Command::List(_) => cmd_list(&cli.common),
        cli::Command::Run(args) => cmd_run(&cli.common, args),
        cli::Command::AuditSelection(args) => cmd_audit_selection(&cli.common, args),
        cli::Command::Map(args) => cmd_map(&cli.common, args),
        cli::Command::Build(args) => cmd_build(&cli.common, args),
        cli::Command::Test(args) => cmd_test(&cli.common, args),
        cli::Command::Uncovered(args) => cmd_uncovered(&cli.common, args),
        cli::Command::Pending(args) => pending::run(&cli.common, args),
        cli::Command::Survivors(args) => survivors::run(&cli.common, args),
        cli::Command::Apply(args) => apply::run_apply(&cli.common, args),
        cli::Command::Prove(args) => apply::run_prove(&cli.common, args),
        cli::Command::Clean => cmd_clean(&cli.common),
        cli::Command::BaselineEnv(_) => unreachable!("handled before session restore"),
        cli::Command::HoldTarget => unreachable!("handled before session restore"),
        cli::Command::ProtectedCargo(_) => unreachable!("handled before session restore"),
    };
    if let Some(line) = sandbox::summary() {
        eprintln!("{line}");
    }
    result
}

fn cmd_map(common: &cli::CommonOpts, args: cli::MapArgs) -> Result<i32> {
    let extras = ConfigExtras {
        schema_max_rounds: args.schema_max_rounds,
        identity_sample: args.identity_sample,
        ..ConfigExtras::default()
    };
    let (cfg, _) = engine::config_from_cli_unconfigured(common, extras)?;
    let workspace_lock = lock_workspace(&cfg)?;
    if cfg.language == lang::Language::Go {
        exec::test::set_test_budgets(&cfg.test_budget);
    } else {
        engine::configure_execution(&cfg)?;
    }
    let paths = cfg.paths();
    let map = if cfg.language == lang::Language::Go {
        let lock = workspace_lock.as_ref().expect("Go lock");
        lang::go::edited::build_map(&cfg, &paths, lock)?
    } else if cfg.language == lang::Language::Swift {
        lang::swift::build_map(&cfg)?
    } else {
        exec::edited::build_map(&cfg, &paths)?
    };
    let entered: std::collections::BTreeSet<u32> = map.hits.values().flatten().copied().collect();
    let green = map.hits.len();
    eprintln!(
        "map: {} sites ({} functions without a site), {} tests ({} green), {} sites entered by at least one test, {:.1}s",
        map.sites.len(),
        map.dropped.len(),
        map.tests.len(),
        green,
        entered.len(),
        map.map_secs
    );
    if !map.skipped_tests.is_empty() && cfg.language == lang::Language::Swift {
        eprintln!(
            "{} test(s) skipped by configuration or Swift",
            map.skipped_tests.len()
        );
    } else if !map.skipped_tests.is_empty() {
        eprintln!(
            "{} test(s) left out by [map] skip-tests: not run, not counted as not green",
            map.skipped_tests.len()
        );
    }
    eprint!(
        "{}",
        types::baseline_failure_summary(&map.baseline_failures)
    );
    eprintln!(
        "map written to {}",
        sitemap::SiteMap::path(&paths).display()
    );
    let tool = if !cfg.language.uses_mbx() {
        "quicksilver"
    } else {
        "cargo quicksilver"
    };
    eprintln!(
        "next: edit function bodies in {}, then run `{tool} build`",
        cfg.repo_root.display()
    );
    if let Some(path) = &cfg.json {
        crate::util::write_atomic(path, serde_json::to_vec_pretty(&map)?)?;
    }
    Ok(0)
}

fn cmd_build(common: &cli::CommonOpts, args: cli::BuildArgs) -> Result<i32> {
    let extras = ConfigExtras {
        schema_max_rounds: args.schema_max_rounds,
        ..ConfigExtras::default()
    };
    let (cfg, _) = engine::config_from_cli_unconfigured(common, extras)?;
    let workspace_lock = lock_workspace(&cfg)?;
    if cfg.language == lang::Language::Go {
        exec::test::set_test_budgets(&cfg.test_budget);
    } else {
        engine::configure_execution(&cfg)?;
    }
    let paths = cfg.paths();
    if cfg.language != lang::Language::Go {
        paths.ensure()?;
    }
    let sources = exec::edited::CaptureSources {
        checkout: (!args.no_capture
            && !args.rebuild
            && args.patches.is_empty()
            && args.from.is_empty())
        .then(|| cfg.repo_root.clone()),
        patches: args.patches.clone(),
        from: args.from.clone(),
        rebuild: args.rebuild,
        verbose_intents: args.verbose_intents,
        options: capture::CaptureOptions {
            skip_outside_bodies: args.skip_outside_bodies,
        },
        intents: match &args.intents {
            Some(path) => exec::edited::read_intents(path)?,
            None => Default::default(),
        },
    };
    let report = if cfg.language == lang::Language::Go {
        let lock = workspace_lock.as_ref().expect("Go lock");
        lang::go::edited::build(&cfg, &paths, &sources, lock)?
    } else {
        exec::edited::build(&cfg, &paths, &sources)?
    };
    // The capture result and any rejection were printed by `build` before
    // it compiled anything.
    if !report.rejected.is_empty() {
        return Ok(2);
    }
    if let Some(path) = &cfg.json {
        let state = exec::edited::State::load(&paths)?;
        let mut json = serde_json::to_value(&state)?;
        json["import_rejected"] = serde_json::to_value(&report.import_rejected)?;
        crate::util::write_atomic(path, serde_json::to_vec_pretty(&json)?)?;
    }
    if report.results.is_empty() {
        eprintln!("nothing to build");
        return Ok(if report.import_rejected.is_empty() {
            0
        } else {
            2
        });
    }
    let mut unviable = 0usize;
    let mut new = 0usize;
    let mut untested = 0usize;
    for (m, status) in &report.results {
        match status {
            exec::edited::Status::Built { generation, .. } => {
                eprintln!("  COMPILED {} {}", m.id, m.fqns());
                if *generation == report.generation {
                    untested += 1;
                    if report.captured.iter().any(|captured| captured.id == m.id) {
                        new += 1;
                    }
                }
            }
            exec::edited::Status::Unviable { message } => {
                unviable += 1;
                eprintln!("  UNVIABLE {} {}", m.id, m.fqns());
                for line in message.lines().take(30) {
                    eprintln!("      {line}");
                }
            }
            other => eprintln!("  {:?} {} {}", other, m.id, m.fqns()),
        }
    }
    eprintln!(
        "build: {} new, {} untested in total, {} unviable (generation {}, {} {} invocation(s), {:.1}s)",
        new,
        untested,
        unviable,
        report.generation,
        report.builds,
        match cfg.language { lang::Language::Go => "Go build", lang::Language::Swift => "SwiftPM", lang::Language::Rust => "cargo" },
        report.secs
    );
    let tool = if !cfg.language.uses_mbx() {
        "quicksilver"
    } else {
        "cargo quicksilver"
    };
    eprintln!("next: run `{tool} test`");
    Ok(if !report.import_rejected.is_empty() {
        2
    } else if unviable > 0 {
        1
    } else {
        0
    })
}

/// Every test the map found not green: its id and why, then the end of its
/// output, indented.
fn not_green_report(map: &sitemap::SiteMap) -> String {
    let mut out = String::new();
    for (test, why) in &map.not_green {
        out.push_str(&format!("{test}: {why}\n"));
        if let Some(tail) = map.not_green_output.get(test) {
            for line in tail.lines() {
                out.push_str(&format!("    | {line}\n"));
            }
        }
    }
    out
}

fn cmd_uncovered(common: &cli::CommonOpts, args: cli::UncoveredArgs) -> Result<i32> {
    let (cfg, _) = engine::config_from_cli(common, ConfigExtras::default())?;
    let head = worktree::head(&cfg.repo_root)?;
    let map = exec::edited::map_at(&cfg.paths(), &head)?;
    map.cargo_features.require_match(&cfg.cargo_features)?;
    map.cargo_profile.require_match(&cfg.cargo_profile)?;
    map.mutation_target.require_match(&cfg.mutation_target)?;
    anyhow::ensure!(
        map.language == cfg.language,
        "map language differs from selected language"
    );
    if map.language == lang::Language::Go {
        lang::go::baseline::verify_config_pins(
            &cfg,
            map.go_provenance
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Go map lacks provenance"))?,
        )?;
    }
    if args.not_green {
        print!("{}", not_green_report(&map));
        eprintln!(
            "{} test(s) failed with no mutant active and select no mutants",
            map.not_green.len()
        );
        return Ok(0);
    }
    let go_ws = if map.language == lang::Language::Go {
        Some(lang::go::management::CommittedWorkspace::open(&cfg, &map)?)
    } else {
        None
    };
    let packages = if let Some(ws) = &go_ws {
        if cfg.packages.is_empty() {
            Vec::new()
        } else {
            ws.select_packages(&cfg.packages)?
        }
    } else {
        cfg.packages.clone()
    };
    let files = crate::discover::file_globset(&cfg.files)?;
    let in_scope = |s: &sitemap::MapSite| {
        (packages.is_empty() || packages.contains(&s.package))
            && files.as_ref().is_none_or(|g| g.is_match(&s.path))
    };
    let total = map.sites.iter().filter(|s| in_scope(s)).count();
    let unentered: Vec<&sitemap::MapSite> = map
        .unentered()
        .into_iter()
        .filter(|s| in_scope(s))
        .collect();
    let hidden = unentered
        .iter()
        .filter(|s| s.scaffolding.is_some() && !args.scaffolding)
        .count();
    let shown: Vec<&sitemap::MapSite> = unentered
        .iter()
        .copied()
        .filter(|s| args.scaffolding || s.scaffolding.is_none())
        .collect();
    let mapped: Vec<String> = map
        .sites
        .iter()
        .filter(|s| in_scope(s))
        .map(|s| s.package.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let (no_callers, go_ranked) = if let Some(ws) = &go_ws {
        ws.analyze(&cfg, &map, &shown, &mapped)?
    } else if map.language == lang::Language::Swift {
        Default::default()
    } else {
        (
            sitemap::without_callers(&map, &cfg.repo_root, &shown).unwrap_or_else(|err| {
                tracing::warn!("cannot look for callers: {err:#}");
                Default::default()
            }),
            Vec::new(),
        )
    };
    // The list is the command's output, on stdout; the summary is on stderr.
    for s in &shown {
        let mut marks = Vec::new();
        if no_callers.contains(&s.site_id) {
            marks.push("no callers".to_string());
        }
        if let Some(why) = &s.scaffolding {
            marks.push(format!("scaffolding: {why}"));
        }
        let marks = if marks.is_empty() {
            String::new()
        } else {
            format!("  [{}]", marks.join("; "))
        };
        println!("{}:{} {}{marks}", s.path, s.start_line, s.fqn);
    }
    eprintln!(
        "{} of {} functions are entered by no test (map at {}, target {})",
        unentered.len(),
        total,
        &map.commit[..12.min(map.commit.len())],
        if map.target.is_empty() {
            "unknown"
        } else {
            map.target.as_str()
        }
    );
    if !no_callers.is_empty() {
        eprintln!(
            "{} of them are named nowhere in the workspace except their own definition and their file's tests: check whether they are dead (public API can have callers elsewhere) before writing tests for them",
            no_callers.len()
        );
    }
    if hidden > 0 {
        eprintln!("{hidden} test-scaffolding function(s) not listed; --scaffolding lists them");
    }
    if !map.not_green.is_empty() {
        eprintln!(
            "{} test(s) failed without any mutant and count for nothing; a function only they reach is listed. `uncovered --not-green` lists them with why and the end of their output",
            map.not_green.len()
        );
    }
    if map.language == lang::Language::Go && !go_ranked.is_empty() {
        eprintln!(
            "{}",
            sitemap::format_ranked_dependents(&go_ranked).replace("Rust sources", "Go sources")
        );
    } else if map.language == lang::Language::Rust {
        let omitted = sitemap::omitted_test_dependents(&cfg.repo_root, &mapped, &map.test_packages);
        if !omitted.is_empty() {
            eprintln!(
                "{}",
                sitemap::dependent_hint(&cfg.repo_root, &map, &shown, &omitted)
            );
        }
    }
    if let Some(path) = &cfg.json {
        let rows: Vec<serde_json::Value> = shown
            .iter()
            .map(|s| {
                serde_json::json!({
                    "package": s.package, "path": s.path, "line": s.start_line, "fqn": s.fqn,
                    "no_callers": no_callers.contains(&s.site_id),
                    "scaffolding": s.scaffolding,
                })
            })
            .collect();
        crate::util::write_atomic(path, serde_json::to_vec_pretty(&rows)?)?;
    }
    Ok(0)
}

fn cmd_test(common: &cli::CommonOpts, args: cli::TestArgs) -> Result<i32> {
    let (cfg, _) = engine::config_from_cli_unconfigured(common, ConfigExtras::default())?;
    let workspace_lock = lock_workspace(&cfg)?;
    if cfg.language == lang::Language::Go {
        exec::test::set_test_budgets(&cfg.test_budget);
    } else {
        engine::configure_execution(&cfg)?;
    }
    let paths = cfg.paths();
    if cfg.language != lang::Language::Go {
        paths.ensure()?;
    }
    if let Some(map) = sitemap::SiteMap::load(&paths)? {
        eprint!(
            "{}",
            types::baseline_failure_summary(&map.baseline_failures)
        );
    }
    let results = if cfg.language == lang::Language::Go {
        let lock = workspace_lock.as_ref().expect("Go lock");
        lang::go::edited::test(
            &cfg,
            &paths,
            &args.mutants,
            args.proptest_cases,
            &args.again,
            lock,
        )?
    } else {
        exec::edited::test(
            &cfg,
            &paths,
            &args.mutants,
            args.proptest_cases,
            &args.again,
        )?
    };
    // Every verdict of this map, not only this run's: a run that continues
    // a stopped one still writes the whole set.
    let state = exec::edited::State::load(&paths)?;
    let mut tested: Vec<(&capture::EditedMutant, &exec::edited::Verdict)> = state
        .records
        .iter()
        .filter_map(|r| match &r.status {
            exec::edited::Status::Tested { verdict, .. } => Some((&r.mutant, verdict)),
            _ => None,
        })
        .collect();
    tested.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    if results.is_empty() {
        if tested.is_empty() {
            let tool = if !cfg.language.uses_mbx() {
                "quicksilver"
            } else {
                "cargo quicksilver"
            };
            eprintln!("no compiled mutants to test; run `{tool} build` first");
        } else {
            eprintln!(
                "every compiled mutant already has a verdict ({} in all)",
                tested.len()
            );
        }
    }
    if let Some(path) = &cfg.json {
        let map = sitemap::SiteMap::load(&paths)?;
        let rows: Vec<serde_json::Value> = tested
            .iter()
            .map(|(m, v)| {
                serde_json::json!({
                    "id": m.id,
                    "stable_id": m.stable_id(),
                    "intent": m.intent,
                    "edits": m.edits.iter().map(|e| serde_json::json!({
                        "fqn": e.fqn, "path": e.path, "line": e.line,
                        "original": e.original, "body": e.body,
                    })).collect::<Vec<_>>(),
                    "verdict": v,
                })
            })
            .collect();
        let report = serde_json::json!({
            "language": state.language,
            "go_provenance": state.go_provenance,
            "commit": map.as_ref().map(|m| m.commit.clone()),
            "target": map.as_ref().map(|m| m.target.clone()),
            "cargo_features": state.cargo_features,
            "cargo_profile": state.cargo_profile,
            "mutation_target": state.mutation_target,
            "baseline_failures": map.as_ref().map(|m| &m.baseline_failures),
            "mutants": rows,
        });
        crate::util::write_atomic(path, serde_json::to_vec_pretty(&report)?)?;
    }
    Ok(0)
}

fn lock_workspace(cfg: &config::Config) -> Result<Option<worktree::WorkspaceLock>> {
    if !cfg.language.uses_mbx() {
        let repo = worktree::repo_of(&cfg.repo_root)?;
        Ok(Some(worktree::WorkspaceLock::acquire_for(
            &repo,
            &cfg.prefix,
            cfg.language,
        )?))
    } else {
        Ok(None)
    }
}

fn cmd_clean(common: &cli::CommonOpts) -> Result<i32> {
    let (cfg, _) = engine::config_from_cli_unconfigured(common, ConfigExtras::default())?;
    let _workspace_lock = lock_workspace(&cfg)?;
    let repo = worktree::repo_of(&cfg.repo_root)?;
    if !cfg.language.uses_mbx() {
        let root = worktree::root_for(&repo, cfg.language, &cfg.prefix);
        for tree in worktree::list_ours_in(&repo, &root)? {
            worktree::remove_for(&repo, &tree, false);
            eprintln!("removed {}", tree.display());
        }
        if root.exists() {
            std::fs::remove_dir_all(&root)?;
        }
        return Ok(0);
    }
    engine::configure_execution(&cfg)?;
    let ours = worktree::list_ours(&repo)?;
    if ours.is_empty() {
        eprintln!("no QS worktrees for {}", repo.toplevel.display());
    }
    for tree in &ours {
        worktree::remove(&repo, tree);
        eprintln!("removed {}", tree.display());
    }
    let root = worktree::root(&repo);
    // Also forget trees that were deleted by hand; mbx's own collection is
    // not something to rely on.
    match std::process::Command::new("mbx")
        .arg("clean")
        .arg("--under")
        .arg(&root)
        .output()
    {
        Ok(out) if !out.status.success() => tracing::warn!(
            "mbx clean --under {}: {}",
            root.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(err) => tracing::warn!("mbx clean --under {}: {err}", root.display()),
        _ => {}
    }
    if root.exists() {
        let _ = std::fs::remove_dir_all(&root);
    }
    Ok(0)
}

fn cmd_list(common: &cli::CommonOpts) -> Result<i32> {
    let (cfg, _) = engine::config_from_cli(common, ConfigExtras::default())?;
    let mutants = if cfg.language == lang::Language::Swift {
        let _lock = lock_workspace(&cfg)?;
        lang::swift::discover(&cfg, "list")?.1
    } else if cfg.language == lang::Language::Go {
        let repo = worktree::repo_of(&cfg.repo_root)?;
        lang::go::toolchain::warn_nested_modules(
            &repo.toplevel,
            &worktree::head(&repo.toplevel)?,
            &cfg.prefix,
        );
        lang::go::discover::discover(&cfg)?
            .into_iter()
            .map(|m| m.mutant)
            .collect()
    } else {
        discover(&cfg.repo_root, &engine::discover_filter(&cfg))?
    };
    crate::report::print_list(&mutants, std::io::stdout())?;
    if let Some(path) = &cfg.json {
        crate::util::write_atomic(path, serde_json::to_vec_pretty(&mutants)?)?;
    }
    Ok(0)
}

fn cmd_run(common: &cli::CommonOpts, args: cli::RunArgs) -> Result<i32> {
    let extras = ConfigExtras {
        schema_max_rounds: args.schema_max_rounds,
        schema_batch_size: args.schema_batch_size,
        diff_against: args.diff_against.clone(),
        identity_sample: args.identity_sample,
        ..ConfigExtras::default()
    };
    let (cfg, _) = engine::config_from_cli(common, extras)?;
    if cfg.language == lang::Language::Swift {
        anyhow::ensure!(!args.skip_baseline, "Swift requires a green baseline");
        let _lock = lock_workspace(&cfg)?;
        return lang::swift::builtin::run(&cfg, args.limit);
    }
    if cfg.language == lang::Language::Go {
        let lock = lock_workspace(&cfg)?.expect("Go lock");
        let prepared = engine::prepare_go(cfg, &lock)?;
        let exec = exec::schema::execute_go(
            &prepared,
            prepared.plan.clone(),
            engine::install_ctrlc(),
            args.limit,
        )?;
        report::print_exhaustive(&exec.outcomes);
        let differential = if let Some(path) = &prepared.cfg.diff_against {
            let differences = crate::schema::gate_differential(path, &exec.outcomes)?;
            for d in &differences {
                eprintln!(
                    "  {}  {}  reference={:?} this run={:?}",
                    d.mutant_id, d.fqn, d.v1, d.v2
                );
            }
            if differences.is_empty() {
                eprintln!(
                    "differential gate: {} reference verdicts matched",
                    exec.outcomes.len()
                );
            } else {
                eprintln!(
                    "differential gate failed: {} disagreements",
                    differences.len()
                );
            }
            !differences.is_empty()
        } else {
            false
        };
        report::print_outcomes_for_language(
            &exec.outcomes,
            lang::Language::Go,
            exec.cargo_invocations + prepared.baseline.build_invocations.unwrap_or(0),
        );
        if let Some(path) = &prepared.cfg.json {
            report::write_json_with_metadata(
                path,
                &exec.outcomes,
                0,
                &prepared.cfg.cargo_profile,
                Some(lang::Language::Go),
                Some(prepared.context.provenance.clone()),
                Some(exec.cargo_invocations + prepared.baseline.build_invocations.unwrap_or(0)),
            )?;
        }
        return Ok(if differential {
            2
        } else if exec.outcomes.iter().any(|o| o.kind == VerdictKind::Missed) {
            1
        } else {
            0
        });
    }
    let prepared = engine::prepare(cfg, args.skip_baseline)?;
    let _ = engine::maybe_preflight(&prepared)?;
    let exec = engine::run_schema_detailed(&prepared, args.limit, None)?;
    let outcomes = &exec.outcomes;
    let cargo_invocations = exec.cargo_invocations;
    crate::report::print_exhaustive(outcomes);
    if let Some(path) = &prepared.cfg.diff_against {
        let diffs = crate::schema::gate_differential(path, outcomes)?;
        if !diffs.is_empty() {
            eprintln!("differential gate failed: {} disagreements", diffs.len());
            for d in &diffs {
                eprintln!(
                    "  {}  {}  reference={:?} this run={:?}",
                    d.mutant_id, d.fqn, d.v1, d.v2
                );
            }
            engine::write_outputs(&prepared.cfg, outcomes, cargo_invocations)?;
            return Ok(2);
        }
        eprintln!(
            "differential gate: {} reference verdicts matched",
            outcomes.len()
        );
    }
    engine::write_outputs(&prepared.cfg, outcomes, cargo_invocations)?;
    let missed = outcomes.iter().any(|o| o.kind == VerdictKind::Missed);
    Ok(if missed { 1 } else { 0 })
}

fn cmd_audit_selection(common: &cli::CommonOpts, args: cli::AuditSelectionArgs) -> Result<i32> {
    let extras = ConfigExtras {
        resume: false,
        ..ConfigExtras::default()
    };
    let (cfg, _) = engine::config_from_cli(common, extras)?;
    anyhow::ensure!(
        cfg.language != lang::Language::Swift,
        "audit-selection is unavailable for Swift"
    );
    if cfg.language == lang::Language::Go {
        let lock = lock_workspace(&cfg)?.expect("Go lock");
        let mut prepared = engine::prepare_go(cfg, &lock)?;
        prepared.cfg.resume = false;
        let audit = prepared.paths.session.join("audit");
        prepared.paths.state = audit.join("state");
        prepared.paths.runs = audit.join("runs");
        std::fs::create_dir_all(&prepared.paths.state)?;
        let standard: Vec<_> = prepared.mutants.iter().map(|m| m.mutant.clone()).collect();
        let sample = sample_mutants(&standard, args.sample, args.sample_seed);
        let selected_plan = crate::plan::plan(
            &sample,
            &prepared.selector,
            &prepared.baseline,
            prepared.cfg.shard,
            prepared.cfg.build_jobs,
        );
        let selected =
            exec::schema::execute_go(&prepared, selected_plan, engine::install_ctrlc(), 0)?;
        let full_plan = crate::plan::plan_full_suite(
            &sample,
            &prepared.selector,
            &prepared.baseline,
            prepared.cfg.shard,
            prepared.cfg.build_jobs,
        );
        let full = exec::schema::execute_go(&prepared, full_plan, engine::install_ctrlc(), 0)?;
        let mut result = report::audit_compare(&selected.outcomes, &full.outcomes);
        result.language = Some(lang::Language::Go);
        result.go_provenance = Some(prepared.context.provenance.clone());
        result.build_invocations = Some(
            prepared.baseline.build_invocations.unwrap_or(0)
                + selected.cargo_invocations
                + full.cargo_invocations,
        );
        report::print_audit(&result);
        if let Some(path) = &prepared.cfg.json {
            crate::util::write_atomic(path, serde_json::to_vec_pretty(&result)?)?;
        }
        return Ok(if result.lost_kills > 0 { 1 } else { 0 });
    }
    let mut prepared = engine::prepare(cfg, args.skip_baseline)?;
    if !args.skip_baseline {
        let _ = engine::maybe_preflight(&prepared)?;
    }
    let sample = sample_mutants(&prepared.mutants, args.sample, args.sample_seed);
    eprintln!(
        "audit-selection: {} mutants, each run with the selected tests and with every candidate test",
        sample.len()
    );
    prepared.cfg.resume = false;
    let audit = prepared.paths.session.join("audit");
    prepared.paths.state = audit.join("state");
    prepared.paths.runs = audit.join("runs");
    std::fs::create_dir_all(&prepared.paths.state)?;
    let (selected, _) = engine::run_schema(&prepared, 0, Some(&sample))?;
    let jsonl = prepared.paths.state.join("outcomes.jsonl");
    if jsonl.is_file() {
        let _ = std::fs::rename(&jsonl, prepared.paths.state.join("audit-selected.jsonl"));
    }
    let full_plan = crate::plan::plan_full_suite(
        &sample,
        prepared.selector(),
        &prepared.baseline,
        prepared.cfg.shard,
        prepared.cfg.build_jobs,
    );
    let cancel = engine::install_ctrlc();
    let full_exec =
        crate::exec::schema::execute(&prepared.cfg, &prepared.paths, full_plan, cancel, 0)?;
    let report = crate::report::audit_compare(&selected, &full_exec.outcomes);
    crate::report::print_audit(&report);
    if let Some(path) = &prepared.cfg.json {
        crate::util::write_atomic(path, serde_json::to_vec_pretty(&report)?)?;
    }
    Ok(if report.lost_kills > 0 { 1 } else { 0 })
}

pub fn counts(outcomes: &[types::Outcome]) -> OutcomeCounts {
    OutcomeCounts::from_outcomes(outcomes)
}

/// Shared entry point for the Cargo plugin and standalone executable.
pub fn cli_main() {
    let cli = cli::parse_cli();
    match run_cli(cli) {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::exit(2);
        }
    }
}
