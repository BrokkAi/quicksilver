//! Built-in result-only Go mutations. The assignments are consumed by the Go
//! schema renderer; they never refer to a function's parameter names.
use super::helper::ScannedGoFn;
use crate::types::Mutant;

pub use super::helper::GoBuiltinVariant;

#[derive(Debug, Clone)]
pub struct GoDiscoveredMutant {
    pub mutant: Mutant,
    pub builtin_assignments: Vec<String>,
}

/// Attach physical locations and stable IDs to variants computed by native discovery.
pub fn expand(f: &ScannedGoFn) -> anyhow::Result<Vec<GoDiscoveredMutant>> {
    let variants = f
        .builtin_variants
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Go discovery omitted builtin variants"))?;
    let path = crate::util::rel_slash(&f.rel_path);
    Ok(variants
        .iter()
        .map(|v| {
            let replacement = v.replacement.clone();
            GoDiscoveredMutant {
                mutant: Mutant {
                    id: crate::discover::mutant_id(&f.package, &path, &f.fqn, &replacement),
                    package: f.package.clone(),
                    path: path.clone(),
                    fqn: f.fqn.clone(),
                    start_byte: f.fn_start_byte,
                    end_byte: f.fn_end_byte,
                    body_start_byte: f.body_start_byte,
                    body_end_byte: f.body_end_byte,
                    start_line: f.start_line,
                    end_line: f.end_line,
                    replacement,
                    return_kind: if f.void {
                        "void".into()
                    } else if f.returns.len() == 1 {
                        f.returns[0].kind.clone()
                    } else {
                        "tuple".into()
                    },
                },
                builtin_assignments: v.builtin_assignments.clone(),
            }
        })
        .collect())
}

/// Discover in a separate, refreshed worktree while preserving the live main tree.
pub fn discover(cfg: &crate::config::Config) -> anyhow::Result<Vec<GoDiscoveredMutant>> {
    use crate::worktree;
    let repo = worktree::repo_of(&cfg.repo_root)?;
    let lock = worktree::GoWorkspaceLock::acquire(&repo, &cfg.prefix)?;
    discover_locked(cfg, &lock)
}

/// Discover while the caller holds the workspace lock across a larger operation.
pub(crate) fn discover_locked(
    cfg: &crate::config::Config,
    _lock: &crate::worktree::GoWorkspaceLock,
) -> anyhow::Result<Vec<GoDiscoveredMutant>> {
    use super::{
        helper::{GoHelper, GoHelperPackage, ScanRequest},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use crate::worktree;
    let repo = worktree::repo_of(&cfg.repo_root)?;
    let commit = worktree::require_committed(&cfg.repo_root)?;
    let paths = cfg.paths();
    if !paths.main_tree().exists() {
        worktree::ensure_clean_in(&repo, &cfg.worktree_root, worktree::MAIN, &commit)?;
    }
    paths.ensure()?;
    let worker = worktree::ensure_clean_in(&repo, &cfg.worktree_root, "w01", &commit)?;
    let module = worktree::under(&worker, &cfg.prefix);
    let mut overrides: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString> = cfg
        .build_env
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    overrides.insert("GOENV".into(), "off".into());
    let env = ResolvedGoEnv::resolve(&worker, &module, WorkspaceMode::detect(&module), &overrides)?;
    let helper = GoHelper::ensure(&paths.session, &env)?;
    let packages: Vec<_> = env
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
    let selected = super::baseline::resolve_go_provenance(cfg, &worker, &commit, &env, &packages)?
        .mutation_packages;
    let scan = helper.scan_discovery(&ScanRequest {
        workspace_root: module.clone(),
        include_generated: cfg.go.include_generated,
        import_names: env.resolve_import_names(
            &module,
            &packages,
            &packages,
            &cfg.go.tags,
            cfg.go.race,
            env.mod_mode(&cfg.go),
        )?,
        packages: packages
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
    let diff = cfg
        .in_diff
        .as_deref()
        .map(|s| crate::discover::diff_lines(&cfg.repo_root, s))
        .transpose()?;
    let files = crate::discover::file_globset(&cfg.files)?;
    let mut candidates = std::collections::BTreeMap::<String, Vec<std::path::PathBuf>>::new();
    for f in &scan.functions {
        let path = crate::util::rel_slash(&f.rel_path);
        if selected.contains(&f.package)
            && !files.as_ref().is_some_and(|g| !g.is_match(&path))
            && !diff
                .as_ref()
                .is_some_and(|d| !d.selects(&path, f.start_line, f.end_line))
        {
            candidates
                .entry(f.package.clone())
                .or_default()
                .push(module.join(&f.rel_path));
        }
    }
    let conflicts = super::schema::find_embed_conflicting_packages(
        &env,
        &module,
        &packages,
        &candidates,
        &cfg.go.tags,
        cfg.go.race,
        env.mod_mode(&cfg.go),
    )?;
    let mut out = Vec::new();
    for f in &scan.functions {
        let path = crate::util::rel_slash(&f.rel_path);
        if conflicts.contains(&f.package)
            || !selected.contains(&f.package)
            || files.as_ref().is_some_and(|g| !g.is_match(&path))
            || diff
                .as_ref()
                .is_some_and(|d| !d.selects(&path, f.start_line, f.end_line))
        {
            continue;
        }
        out.extend(expand(f)?);
    }
    out.sort_by(|a, b| {
        (
            &a.mutant.package,
            &a.mutant.path,
            a.mutant.start_byte,
            &a.mutant.replacement,
        )
            .cmp(&(
                &b.mutant.package,
                &b.mutant.path,
                b.mutant.start_byte,
                &b.mutant.replacement,
            ))
    });
    Ok(out)
}
