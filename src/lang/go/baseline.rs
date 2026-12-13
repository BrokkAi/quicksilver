//! Preparation of a clean single-module Go baseline.
use super::{
    build,
    helper::{CatalogTestsRequest, GoHelper, GoHelperPackage},
    test_run::GoTestOutcome,
    toolchain::{GoPackage, ResolvedGoEnv, WorkspaceMode},
};
use crate::{
    config::Config,
    lang::{GoProvenance, GoWorkspaceMode, Language, GO_SCHEMA_EPOCH},
    types::{BaselineFailure, BaselineFailureKind, BaselineReport, Paths, TestInfo},
    worktree::{self, GoWorkspaceLock},
};
use anyhow::{bail, Context, Result};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

pub type GoListPackage = GoPackage;
pub type GoSandboxEnv = BTreeMap<OsString, OsString>;
pub struct GoWorkspaceContext {
    pub env: ResolvedGoEnv,
    pub helper: GoHelper,
    pub packages: Vec<GoListPackage>,
    pub provenance: GoProvenance,
    pub go_sandbox_env: GoSandboxEnv,
}

fn merge_baseline_failure(
    current: Option<BaselineFailureKind>,
    next: BaselineFailureKind,
) -> Option<BaselineFailureKind> {
    if current == Some(BaselineFailureKind::Timeout) {
        current
    } else {
        Some(next)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GoExecPolicyScope {
    Baseline,
    Resume,
}

fn resolve_nearest_existing(path: &Path) -> PathBuf {
    let mut ancestor = path;
    while !ancestor.exists() {
        match ancestor.parent() {
            Some(parent) if parent != ancestor => ancestor = parent,
            _ => break,
        }
    }
    let resolved = ancestor
        .canonicalize()
        .unwrap_or_else(|_| ancestor.to_path_buf());
    resolved.join(path.strip_prefix(ancestor).unwrap_or(Path::new("")))
}

fn os_bytes(value: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        value.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        value.to_string_lossy().as_bytes().to_vec()
    }
}

pub(crate) fn go_exec_policy_digest(
    cfg: &Config,
    scope: GoExecPolicyScope,
) -> Result<Option<String>> {
    go_exec_policy_digest_from(cfg, scope, std::env::vars_os(), std::env::temp_dir())
}

fn go_exec_policy_digest_from(
    cfg: &Config,
    scope: GoExecPolicyScope,
    ambient: impl IntoIterator<Item = (OsString, OsString)>,
    default_temp_dir: PathBuf,
) -> Result<Option<String>> {
    let floor = match scope {
        GoExecPolicyScope::Baseline => cfg.timeout_floor.max(Duration::from_secs(60)),
        GoExecPolicyScope::Resume => cfg.timeout_floor,
    };
    let budgets: BTreeMap<&str, (u64, u32)> = cfg
        .test_budget
        .iter()
        .map(|(k, secs)| {
            let d = crate::util::duration_from_secs(*secs);
            (k.as_str(), (d.as_secs(), d.subsec_nanos()))
        })
        .collect();
    let sandbox_identity = if cfg.sandbox {
        let parent = cfg.sandbox_dir.clone().unwrap_or(default_temp_dir);
        (
            true,
            Some((
                os_bytes(parent.as_os_str()),
                os_bytes(resolve_nearest_existing(&parent).as_os_str()),
            )),
            BTreeMap::new(),
        )
    } else {
        let values: BTreeMap<String, Vec<u8>> = ambient
            .into_iter()
            .filter_map(|(k, v)| {
                let key = k.to_str()?;
                (crate::sandbox::SANDBOX_ENV_KEYS.contains(&key) && !cfg.test_env.contains_key(key))
                    .then(|| (key.to_owned(), os_bytes(&v)))
            })
            .collect();
        (false, None, values)
    };
    let tag = match scope {
        GoExecPolicyScope::Baseline => "baseline",
        GoExecPolicyScope::Resume => "resume",
    };
    digest(&(
        tag,
        (floor.as_secs(), floor.subsec_nanos()),
        budgets,
        sandbox_identity,
    ))
}

fn digest<T: serde::Serialize>(value: &T) -> Result<Option<String>> {
    Ok(Some(crate::util::sha256_bytes(&serde_json::to_vec(value)?)))
}

fn effective_build_env_digest_from(
    explicit: &BTreeMap<String, String>,
    ambient: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<Option<String>> {
    let mut effective = BTreeMap::<String, Vec<u8>>::new();
    for (key, value) in ambient {
        if let Some(key) = key.to_str() {
            if super::toolchain::is_inherited_build_env_key(key) && !explicit.contains_key(key) {
                #[cfg(unix)]
                let bytes = {
                    use std::os::unix::ffi::OsStrExt;
                    value.as_os_str().as_bytes().to_vec()
                };
                #[cfg(not(unix))]
                let bytes = value.to_string_lossy().as_bytes().to_vec();
                effective.insert(key.to_owned(), bytes);
            }
        }
    }
    for (key, value) in explicit {
        if super::toolchain::is_inherited_build_env_key(key) {
            effective.insert(key.clone(), value.as_bytes().to_vec());
        }
    }
    digest(&(explicit, effective))
}

fn effective_build_env_digest(explicit: &BTreeMap<String, String>) -> Result<Option<String>> {
    effective_build_env_digest_from(explicit, std::env::vars_os())
}

fn go_env_digest(values: &BTreeMap<String, String>) -> Result<Option<String>> {
    digest(
        &values
            .iter()
            .filter(|(key, _)| {
                !key.starts_with("GOTELEMETRY")
                    && !matches!(
                        key.as_str(),
                        "GOMOD"
                            | "GOWORK"
                            | "GOTOOLDIR"
                            | "GOGCCFLAGS"
                            | "GOCACHE"
                            | "GOMODCACHE"
                            | "GOPATH"
                            | "GOROOT"
                            | "GOTMPDIR"
                            | "GOENV"
                            | "GOBIN"
                            | "GOTOOLCHAIN"
                            | "GOCACHEPROG"
                            | "GOHOSTOS"
                            | "GOHOSTARCH"
                            | "GOEXE"
                            | "GOINSECURE"
                            | "GOTELEMETRY"
                            | "GOTELEMETRYDIR"
                            | "GOPROXY"
                            | "GOPRIVATE"
                            | "GONOPROXY"
                            | "GONOSUMDB"
                            | "GOSUMDB"
                            | "GOAUTH"
                            | "GOVCS"
                            | "NETRC"
                            | "GCCGO"
                    )
            })
            .collect::<BTreeMap<_, _>>(),
    )
}

/// Check the explicit, secret-free settings pinned by the map before state changes.
pub fn verify_config_pins(cfg: &Config, pinned: &GoProvenance) -> Result<()> {
    let raw_flags = cfg
        .build_env
        .get("GOFLAGS")
        .cloned()
        .or_else(|| std::env::var("GOFLAGS").ok())
        .unwrap_or_default();
    let matches = cfg.go.tags == pinned.tags
        && (cfg.go.race || super::toolchain::inherited_race(&raw_flags)) == pinned.race
        && cfg.go.short == pinned.short
        && cfg.go.mod_mode == pinned.mod_mode
        && cfg.go.include_generated == pinned.include_generated
        && cfg.go.bin_target == pinned.bin_target
        && effective_build_env_digest(&cfg.build_env)? == pinned.build_env_digest
        && cfg
            .build_env
            .get("GORACE")
            .cloned()
            .or_else(|| std::env::var("GORACE").ok())
            .filter(|v| !v.is_empty())
            == pinned.gorace
        && digest(&cfg.test_env)? == pinned.test_env_digest
        && digest(&raw_flags)? == pinned.goflags_digest;
    anyhow::ensure!(
        matches,
        "Go configuration differs from the map; run `quicksilver map` again"
    );
    Ok(())
}

/// Resolve the currently selected toolchain and package scope without checking
/// out, cleaning, or otherwise changing the live managed worktree.
pub fn verify_map_provenance(
    cfg: &Config,
    paths: &Paths,
    map: &crate::sitemap::SiteMap,
) -> Result<ResolvedGoEnv> {
    anyhow::ensure!(
        cfg.language == Language::Go && map.language == Language::Go,
        "expected a Go map; run `quicksilver map` again"
    );
    let pinned = map
        .go_provenance
        .as_ref()
        .context("Go map has no provenance; run `quicksilver map` again")?;
    verify_config_pins(cfg, pinned)?;
    anyhow::ensure!(
        worktree::head(&cfg.repo_root)? == map.commit,
        "Go map is not for HEAD; run `quicksilver map` again"
    );
    struct TemporaryTree {
        repo: worktree::Repo,
        path: PathBuf,
    }
    impl Drop for TemporaryTree {
        fn drop(&mut self) {
            worktree::remove_for(&self.repo, &self.path, false);
        }
    }
    let repo = worktree::repo_of(&cfg.repo_root)?;
    let name = format!(
        "provenance-{}{}",
        std::process::id(),
        crate::sitemap::random_id()
    );
    let tree = worktree::ensure_clean_in(&repo, &cfg.worktree_root, &name, &map.commit)?;
    let temporary = TemporaryTree { repo, path: tree };
    let worker = &temporary.path;
    let module = worktree::under(worker, &cfg.prefix);
    let mut overrides: BTreeMap<OsString, OsString> = cfg
        .build_env
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    overrides.insert("GOTOOLCHAIN".into(), "local".into());
    overrides.insert("GOENV".into(), "off".into());
    let mut env =
        ResolvedGoEnv::resolve(worker, &module, WorkspaceMode::detect(&module), &overrides)
            .context("resolve Go toolchain for mapped workspace")?;
    let mut packages: Vec<_> = env
        .load_packages(
            &module,
            &["./...".into()],
            &cfg.go.tags,
            cfg.go.race,
            env.mod_mode(&cfg.go),
        )?
        .into_iter()
        .filter(|p| super::toolchain::is_workspace_package(p, &module))
        .collect();
    packages.sort_by(|a, b| a.import_path.cmp(&b.import_path));
    let mut effective = cfg.clone();
    if effective.packages.is_empty() {
        effective.packages = pinned.mutation_packages.clone();
    }
    if effective.extra_tests.is_empty() {
        effective.extra_tests = pinned.extra_tests.clone();
    }
    let mut current = resolve_go_provenance(&effective, worker, &map.commit, &env, &packages)?;
    if cfg.packages.is_empty() && cfg.extra_tests.is_empty() && !cfg.reverse_dependents {
        current.test_packages = pinned.test_packages.clone();
    }
    anyhow::ensure!(
        &current == pinned,
        "Go toolchain or package scope differs from the map; run `quicksilver map` again"
    );
    env.values.insert(
        "GOMOD".into(),
        paths.baseline.join("go.mod").to_string_lossy().into_owned(),
    );
    env.root = paths.main_tree().canonicalize()?;
    Ok(env)
}

pub fn resolve_go_provenance(
    cfg: &Config,
    worker: &Path,
    commit: &str,
    env: &ResolvedGoEnv,
    packages: &[GoListPackage],
) -> Result<GoProvenance> {
    if let Some(target) = &cfg.go.bin_target {
        super::toolchain::resolve_binary(target, packages, &worktree::under(worker, &cfg.prefix))?;
    }
    let workspace = worktree::under(worker, &cfg.prefix);
    let mutations = super::toolchain::select_packages(packages, &cfg.packages, &workspace)?;
    let mut test_packages = mutations.clone();
    if !cfg.packages.is_empty() && cfg.reverse_dependents {
        test_packages.extend(super::toolchain::reverse_dependents(packages, &mutations));
    }
    if !cfg.extra_tests.is_empty() {
        test_packages.extend(super::toolchain::select_packages(
            packages,
            &cfg.extra_tests,
            &workspace,
        )?);
    }
    test_packages.sort();
    test_packages.dedup();
    let get = |key: &str| env.values.get(key).cloned().unwrap_or_default();
    let val = |key: &str| {
        env.env
            .get(std::ffi::OsStr::new(key))
            .map(|v| v.to_string_lossy().into_owned())
            .filter(|v| !v.is_empty())
    };
    let raw_flags = cfg
        .build_env
        .get("GOFLAGS")
        .cloned()
        .or_else(|| std::env::var("GOFLAGS").ok())
        .unwrap_or_default();
    Ok(GoProvenance {
        schema_epoch: GO_SCHEMA_EPOCH,
        workspace_mode: GoWorkspaceMode::Module,
        workspace_key: crate::lang::workspace_key(&cfg.prefix),
        prefix: cfg.prefix.clone(),
        commit: commit.into(),
        go_version: get("GOVERSION"),
        goos: get("GOOS"),
        goarch: get("GOARCH"),
        cgo_enabled: get("CGO_ENABLED"),
        tags: cfg.go.tags.clone(),
        race: env.effective_race(cfg.go.race),
        short: cfg.go.short,
        mod_mode: cfg.go.mod_mode.clone(),
        include_generated: cfg.go.include_generated,
        bin_target: cfg.go.bin_target.clone(),
        goexperiment: val("GOEXPERIMENT"),
        gorace: val("GORACE"),
        goflags_digest: digest(&raw_flags)?,
        go_env_digest: go_env_digest(&env.values)?,
        build_env_digest: effective_build_env_digest(&cfg.build_env)?,
        test_env_digest: digest(&cfg.test_env)?,
        mutation_packages: mutations,
        test_packages,
        extra_tests: cfg.extra_tests.clone(),
        skip_tests: cfg.skip_tests.clone(),
    })
}

pub(crate) fn sweep(root: &Path) -> Result<()> {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == ".git" || name == ".quicksilver" {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if kind.is_file() && name == "zz_qs_rt_quicksilver.go" {
                let bytes = std::fs::read(entry.path())?;
                if bytes.starts_with(b"// Code generated by quicksilver; DO NOT EDIT.\n") {
                    std::fs::remove_file(entry.path())?;
                }
            }
        }
    }
    Ok(())
}

pub fn prepare_go_baseline(
    cfg: &Config,
    paths: &Paths,
    _lock: &GoWorkspaceLock,
) -> Result<(GoWorkspaceContext, BaselineReport)> {
    prepare_go_baseline_in(cfg, paths, false)
}

/// Prepare built-in runs without touching a live edited generation in main.
/// The caller holds the Go workspace lock for the complete run.
pub fn prepare_go_builtin_baseline(
    cfg: &Config,
    paths: &Paths,
    _lock: &GoWorkspaceLock,
) -> Result<(GoWorkspaceContext, BaselineReport)> {
    prepare_go_baseline_in(cfg, paths, true)
}

fn prepare_go_baseline_in(
    cfg: &Config,
    paths: &Paths,
    builtin: bool,
) -> Result<(GoWorkspaceContext, BaselineReport)> {
    anyhow::ensure!(cfg.language == Language::Go, "expected Go configuration");
    let commit = worktree::require_committed(&cfg.repo_root)?;
    let repo = worktree::repo_of(&cfg.repo_root)?;
    let worker = if builtin {
        if !paths.main_tree().exists() {
            worktree::ensure_clean_in(&repo, &cfg.worktree_root, worktree::MAIN, &commit)?;
        }
        worktree::ensure_clean_in(&repo, &cfg.worktree_root, "w01", &commit)?
    } else {
        worktree::ensure_clean_in(&repo, &cfg.worktree_root, worktree::MAIN, &commit)?
    };
    paths.ensure()?;
    sweep(&worker)?;
    let module = worktree::under(&worker, &cfg.prefix);
    let mut overrides: BTreeMap<OsString, OsString> = cfg
        .build_env
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    overrides.insert("GOTOOLCHAIN".into(), "local".into());
    overrides.insert("GOENV".into(), "off".into());
    let env = ResolvedGoEnv::resolve(&worker, &module, WorkspaceMode::detect(&module), &overrides)?;
    let helper = GoHelper::ensure(&paths.session, &env)?;
    let mut packages: Vec<_> = env
        .load_packages(
            &module,
            &["./...".into()],
            &cfg.go.tags,
            cfg.go.race,
            env.mod_mode(&cfg.go),
        )?
        .into_iter()
        .filter(|p| super::toolchain::is_workspace_package(p, &module))
        .collect();
    packages.sort_by(|a, b| a.import_path.cmp(&b.import_path));
    let provenance = resolve_go_provenance(cfg, &worker, &commit, &env, &packages)?;
    let mut sandbox_cfg = cfg.clone();
    sandbox_cfg.repo_root = module.clone();
    crate::sandbox::configure(&sandbox_cfg, paths)?;
    let go_sandbox_env = crate::sandbox::current()
        .context("missing Go sandbox configuration")?
        .go_environment()
        .iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
    let context = GoWorkspaceContext {
        env,
        helper,
        packages,
        provenance,
        go_sandbox_env,
    };
    let budget_digest = go_exec_policy_digest(cfg, GoExecPolicyScope::Baseline)?;
    if let Some(report) = crate::baseline::load_baseline_report(paths)? {
        if report.language == Some(Language::Go)
            && report.go_provenance.as_ref() == Some(&context.provenance)
            && report.go_exec_policy_digest == budget_digest
            && report.baseline_runs >= cfg.baseline_runs.max(1)
            && !report.tests.is_empty()
            && !report
                .failures
                .iter()
                .any(|f| f.kind == BaselineFailureKind::Timeout)
        {
            let blocking: Vec<_> = report
                .failures
                .iter()
                .filter(|failure| {
                    cfg.fail_on_extra_baseline
                        || failure.id.split_once("::").is_some_and(|(pkg, _)| {
                            context
                                .provenance
                                .mutation_packages
                                .iter()
                                .any(|p| p == pkg)
                        })
                })
                .map(|failure| failure.id.as_str())
                .collect();
            if !blocking.is_empty() {
                bail!("red baseline (cached): {}", blocking.join(", "));
            }
            let mut report = report;
            if builtin {
                report.build_invocations = Some(context.helper.build_invocations());
            }
            return Ok((context, report));
        }
    }
    let test_pkgs: Vec<_> = context
        .packages
        .iter()
        .filter(|p| context.provenance.test_packages.contains(&p.import_path))
        .cloned()
        .collect();
    let helper_packages = test_pkgs
        .iter()
        .map(|p| GoHelperPackage {
            import_path: p.import_path.clone(),
            dir: PathBuf::from(&p.dir),
            go_files: p.go_files.clone(),
            cgo_files: p.cgo_files.clone(),
            test_go_files: p.test_go_files.clone(),
            x_test_go_files: p.x_test_go_files.clone(),
            ..Default::default()
        })
        .collect();
    let catalog = context.helper.catalog_tests(&CatalogTestsRequest {
        packages: helper_packages,
    })?;
    if catalog.tests.values().all(Vec::is_empty) {
        bail!("no eligible Go tests found");
    }
    let attempt = build::compile_test_attempt(
        &paths.session,
        &worker,
        &cfg.prefix,
        &context.env,
        &cfg.go,
        &test_pkgs,
        &catalog.tests,
        &commit,
        "baseline",
        0,
        &context.provenance,
        &[],
    )?;
    let builds = build::compile_production_packages(
        &context.env,
        &cfg.go,
        &context.packages,
        &attempt.attempt_dir,
    )? + attempt.build_invocations
        + if builtin {
            context.helper.build_invocations()
        } else {
            0
        };
    let skip = crate::index::skip_globs(&cfg.skip_tests)?;
    let selected: Vec<_> = attempt
        .manifest
        .tests
        .iter()
        .filter(|test| !skip.as_ref().is_some_and(|g| g.is_match(&test.id)))
        .cloned()
        .collect();
    if selected.is_empty() {
        bail!("no eligible Go tests remain after exclusions");
    }
    let started = Instant::now();
    let index = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    // Preserve explicitly configured values for direct library callers too.
    // Placeholder expansion remains the sandbox's responsibility.
    let direct_env: Vec<_> = cfg
        .test_env
        .iter()
        .filter(|(_, v)| !v.contains(crate::sandbox::PLACEHOLDER))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    std::thread::scope(|scope| {
        for _ in 0..cfg.test_jobs.max(1).min(selected.len()) {
            scope.spawn(|| loop {
                let i = index.fetch_add(1, Ordering::Relaxed);
                let Some(test) = selected.get(i) else {
                    break;
                };
                let binary = attempt.attempt_dir.join(&test.binary);
                let cwd = module.join(&test.cwd_rel);
                let result = (0..cfg.baseline_runs.max(1))
                    .map(|_| {
                        crate::exec::process::run_go_exact_with_env(
                            &binary,
                            &test.name,
                            &cwd,
                            crate::exec::test::budget_for_config(
                                &cfg.test_budget,
                                &test.id,
                                &test.name,
                                cfg.timeout_floor.max(Duration::from_secs(60)),
                            ),
                            &direct_env,
                            cfg.go.short,
                        )
                    })
                    .collect::<Result<Vec<_>>>();
                results.lock().unwrap().push((i, result));
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|(i, _)| *i);
    let mut green = Vec::new();
    let mut skipped = Vec::new();
    let mut failures = Vec::new();
    for (i, result) in results {
        let test = &selected[i];
        let mut max_wall = 0.0_f64;
        let mut max_cpu = 0.0_f64;
        let mut was_skipped = false;
        let mut failure_kind: Option<BaselineFailureKind> = None;
        for (outcome, wall, cpu, output) in result? {
            max_wall = max_wall.max(wall.as_secs_f64());
            max_cpu = max_cpu.max(cpu);
            match outcome {
                GoTestOutcome::Passed => {}
                GoTestOutcome::Skipped => was_skipped = true,
                GoTestOutcome::HarnessFault { reason } => {
                    bail!("Go test harness fault in {}: {reason}\n{output}", test.id)
                }
                other => {
                    let kind = if other == GoTestOutcome::Timeout {
                        BaselineFailureKind::Timeout
                    } else {
                        BaselineFailureKind::Fail
                    };
                    if cfg.fail_on_extra_baseline
                        || context.provenance.mutation_packages.contains(&test.package)
                    {
                        bail!("red baseline: {}: {other:?}\n{output}", test.id);
                    }
                    failure_kind = merge_baseline_failure(failure_kind, kind);
                }
            }
        }
        if let Some(kind) = failure_kind {
            failures.push(BaselineFailure {
                id: test.id.clone(),
                kind,
            });
            continue;
        }
        if was_skipped {
            skipped.push(test.id.clone());
            continue;
        }
        green.push(TestInfo {
            id: test.id.clone(),
            name: test.name.clone(),
            package: test.package.clone(),
            binary_id: test.package.clone(),
            binary_name: test.binary.clone(),
            binary_rel: test.binary.clone(),
            cwd_rel: test.cwd_rel.clone(),
            duration_secs: max_wall,
            cpu_secs: Some(max_cpu),
        });
    }
    if green.is_empty() {
        bail!("no green Go tests remain after exclusions");
    }
    let report = BaselineReport {
        baseline_runs: cfg.baseline_runs.max(1),
        language: Some(Language::Go),
        go_provenance: Some(context.provenance.clone()),
        go_exec_policy_digest: budget_digest,
        build_invocations: Some(builds),
        mutation_target: cfg.mutation_target.clone(),
        cargo_features: cfg.cargo_features.clone(),
        cargo_profile: cfg.cargo_profile.clone(),
        suite_secs: started.elapsed().as_secs_f64(),
        tests: green,
        package_costs: Vec::new(),
        preflight_recompiled: None,
        failed_test_ids: failures.iter().map(|f| f.id.clone()).collect(),
        failures,
        skipped_tests: skipped,
    };
    crate::baseline::write_baseline_report(paths, &report).context("save Go baseline")?;
    Ok((context, report))
}

#[cfg(test)]
mod package_selection_tests {
    use super::*;
    #[test]
    fn relative_paths_are_anchored_at_workspace_root() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("cmd/app");
        let second = tmp.path().join("tools/cmd/app");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let package = |dir: &Path, import: &str| {
            serde_json::from_value::<GoPackage>(serde_json::json!({"Dir":dir,"ImportPath":import}))
                .unwrap()
        };
        let packages = vec![
            package(&first, "example/cmd/app"),
            package(&second, "example/tools/cmd/app"),
        ];
        assert_eq!(
            super::super::toolchain::select_packages(&packages, &["./cmd/app".into()], tmp.path())
                .unwrap(),
            ["example/cmd/app"]
        );
        assert!(super::super::toolchain::select_packages(
            &packages[1..],
            &["./cmd/app".into()],
            tmp.path()
        )
        .unwrap_err()
        .to_string()
        .contains("no workspace Go package matches ./cmd/app"));
    }
}

#[cfg(test)]
mod go_env_digest_tests {
    use super::*;
    #[test]
    fn repeated_baseline_failures_preserve_timeout() {
        let mut kind = None;
        kind = merge_baseline_failure(kind, BaselineFailureKind::Fail);
        assert_eq!(kind, Some(BaselineFailureKind::Fail));
        kind = merge_baseline_failure(kind, BaselineFailureKind::Timeout);
        assert_eq!(kind, Some(BaselineFailureKind::Timeout));
        kind = merge_baseline_failure(kind, BaselineFailureKind::Fail);
        assert_eq!(kind, Some(BaselineFailureKind::Timeout));
    }

    #[test]
    fn baseline_budget_digest_tracks_effective_floor_and_overrides() {
        let mut cfg = Config {
            repo_root: PathBuf::from("."),
            worktree_root: PathBuf::from("."),
            prefix: String::new(),
            language: Language::Go,
            go: Default::default(),
            mutation_target: Default::default(),
            cargo_features: Default::default(),
            cargo_profile: Default::default(),
            packages: Vec::new(),
            files: Vec::new(),
            in_diff: None,
            reverse_dependents: false,
            extra_tests: Vec::new(),
            skip_tests: Vec::new(),
            build_jobs: 1,
            test_jobs: 1,
            max_build_memory_frac: 0.7,
            max_scratch: None,
            sandbox: false,
            sandbox_dir: None,
            build_env: Default::default(),
            test_env: Default::default(),
            test_budget: Default::default(),
            nextest_profile: String::new(),
            fail_on_extra_baseline: false,
            baseline_runs: 1,
            json: None,
            resume: false,
            shard: None,
            timeout_floor: Duration::from_secs(10),
            strict_source_isolation: false,
            quiet: true,
            schema_max_rounds: 1,
            schema_batch_size: 1,
            diff_against: None,
            identity_sample: 0,
        };
        let hash = |cfg: &Config, scope, home: &str, tmp: &str, default: &str| {
            go_exec_policy_digest_from(
                cfg,
                scope,
                vec![
                    (OsString::from("HOME"), OsString::from(home)),
                    (OsString::from("TMPDIR"), OsString::from(tmp)),
                ],
                PathBuf::from(default),
            )
            .unwrap()
        };
        let baseline_10 = hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp");
        let resume_10 = hash(&cfg, GoExecPolicyScope::Resume, "a", "t", "/tmp");
        cfg.timeout_floor = Duration::from_secs(30);
        assert_eq!(
            baseline_10,
            hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp")
        );
        assert_ne!(
            resume_10,
            hash(&cfg, GoExecPolicyScope::Resume, "a", "t", "/tmp")
        );
        assert_ne!(
            baseline_10,
            hash(&cfg, GoExecPolicyScope::Baseline, "b", "t", "/tmp")
        );
        assert_ne!(
            baseline_10,
            hash(&cfg, GoExecPolicyScope::Baseline, "a", "u", "/tmp")
        );
        cfg.sandbox_dir = Some("ignored".into());
        assert_eq!(
            baseline_10,
            hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp")
        );
        cfg.test_env.insert("HOME".into(), "pinned".into());
        assert_eq!(
            hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp"),
            hash(&cfg, GoExecPolicyScope::Baseline, "b", "t", "/tmp")
        );
        cfg.test_env.clear();
        cfg.sandbox = true;
        cfg.sandbox_dir = None;
        assert_ne!(
            baseline_10,
            hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp")
        );
        assert_ne!(
            hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp/a"),
            hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp/b")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("a")).unwrap();
            std::fs::create_dir(dir.path().join("b")).unwrap();
            let link = dir.path().join("link");
            symlink(dir.path().join("a"), &link).unwrap();
            cfg.sandbox_dir = Some(link.join("missing"));
            let first = hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp");
            std::fs::remove_file(&link).unwrap();
            symlink(dir.path().join("b"), &link).unwrap();
            assert_ne!(
                first,
                hash(&cfg, GoExecPolicyScope::Baseline, "a", "t", "/tmp")
            );
        }
        cfg.sandbox = false;
        cfg.sandbox_dir = None;
        cfg.timeout_floor = Duration::from_secs(10);
        let default_60s = go_exec_policy_digest(&cfg, GoExecPolicyScope::Baseline).unwrap();
        cfg.timeout_floor = Duration::from_secs(60);
        assert_eq!(
            default_60s,
            go_exec_policy_digest(&cfg, GoExecPolicyScope::Baseline).unwrap()
        );
        cfg.timeout_floor = Duration::from_secs(90);
        let raised_floor = go_exec_policy_digest(&cfg, GoExecPolicyScope::Baseline).unwrap();
        assert_ne!(default_60s, raised_floor);
        cfg.timeout_floor = Duration::from_secs(60);
        cfg.test_budget.insert("TestSlow".into(), 95.0);
        let with_override = go_exec_policy_digest(&cfg, GoExecPolicyScope::Baseline).unwrap();
        assert_ne!(default_60s, with_override);
        cfg.test_budget.insert("TestSlow".into(), 75.0);
        assert_ne!(
            with_override,
            go_exec_policy_digest(&cfg, GoExecPolicyScope::Baseline).unwrap()
        );
        cfg.test_budget.clear();
        assert_eq!(
            default_60s,
            go_exec_policy_digest(&cfg, GoExecPolicyScope::Baseline).unwrap()
        );
    }

    #[test]
    fn effective_inherited_environment_tracks_changes_and_shadowing() {
        let empty = BTreeMap::new();
        let hash = |explicit: &BTreeMap<String, String>, vars: Vec<(&str, &str)>| {
            effective_build_env_digest_from(
                explicit,
                vars.into_iter().map(|(k, v)| (k.into(), v.into())),
            )
            .unwrap()
        };
        let base = hash(&empty, vec![]);
        for key in ["CGO_CFLAGS_ALLOW", "CGO_CFLAGS_DISALLOW", "AR", "FC"] {
            let first = hash(&empty, vec![(key, "one")]);
            assert_ne!(base, first);
            assert_ne!(first, hash(&empty, vec![(key, "two")]));
        }
        let explicit = BTreeMap::from([("CGO_CFLAGS_ALLOW".into(), "fixed".into())]);
        assert_eq!(
            hash(&explicit, vec![]),
            hash(&explicit, vec![("CGO_CFLAGS_ALLOW", "other")])
        );
        assert_eq!(
            base,
            hash(
                &empty,
                vec![("GOMOD", "x"), ("GOGCCFLAGS", "y"), ("GOTELEMETRYDIR", "z")]
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_inherited_values_are_distinct() {
        use std::os::unix::ffi::OsStringExt;
        let hash = |v| {
            effective_build_env_digest_from(
                &BTreeMap::new(),
                [(
                    OsString::from("CGO_CFLAGS_ALLOW"),
                    OsString::from_vec(vec![v]),
                )],
            )
            .unwrap()
        };
        assert_ne!(hash(0xff), hash(0xfe));
    }

    #[test]
    fn local_paths_and_random_build_paths_are_excluded_but_build_settings_are_pinned() {
        let mut values = BTreeMap::from([
            (String::from("GOMOD"), String::from("/tmp/main/go.mod")),
            (String::from("GOGCCFLAGS"), String::from("/tmp/go-build123")),
            (String::from("GOAMD64"), String::from("v1")),
            (String::from("CGO_CFLAGS"), String::from("-O2")),
        ]);
        let first = go_env_digest(&values).unwrap();
        values.insert("GOMOD".into(), "/tmp/verification-random/go.mod".into());
        values.insert("GOGCCFLAGS".into(), "/tmp/go-build999".into());
        values.insert("GOTELEMETRYFUTURE".into(), "/tmp/worker-local".into());
        assert_eq!(first, go_env_digest(&values).unwrap());
        values.insert("GOAMD64".into(), "v3".into());
        assert_ne!(first, go_env_digest(&values).unwrap());
        values.insert("GOAMD64".into(), "v1".into());
        values.insert("CGO_CFLAGS".into(), "-O3".into());
        assert_ne!(first, go_env_digest(&values).unwrap());
    }
}
