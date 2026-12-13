//! Read-only Go management analysis against an isolated copy of the mapped commit.
use super::helper::{CallerCandidate, CallersRequest, GoHelper};
use super::toolchain::{ResolvedGoEnv, WorkspaceMode};
use crate::{
    config::Config,
    sitemap::{MapSite, SiteMap},
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::{BTreeSet, HashSet},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

struct Snapshot(PathBuf);
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Snapshot {
    fn new(root: &Path, commit: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "qs-go-management-{}-{}",
            std::process::id(),
            crate::sitemap::random_id()
        ));
        std::fs::create_dir(&path)?;
        let snapshot = Self(path);
        let archive = Command::new("git")
            .current_dir(root)
            .args(["archive", "--format=tar", commit])
            .output()?;
        ensure!(
            archive.status.success(),
            "git archive: {}",
            String::from_utf8_lossy(&archive.stderr)
        );
        let mut tar = Command::new("tar")
            .args(["-xf", "-"])
            .current_dir(&snapshot.0)
            .stdin(Stdio::piped())
            .spawn()?;
        tar.stdin
            .take()
            .context("tar stdin")?
            .write_all(&archive.stdout)?;
        ensure!(tar.wait()?.success(), "extract committed tree failed");
        Ok(snapshot)
    }
}

type Analysis = (HashSet<u32>, Vec<(String, usize)>);

pub(crate) fn analyze(
    cfg: &Config,
    map: &SiteMap,
    sites: &[&MapSite],
    mapped: &[String],
) -> Result<Analysis> {
    ensure!(
        map.language == crate::lang::Language::Go && cfg.language == map.language,
        "expected Go map"
    );
    ensure!(map.go_provenance.is_some(), "Go map lacks provenance");
    let snapshot = Snapshot::new(&cfg.repo_root, &map.commit)?;
    let module = crate::worktree::under(&snapshot.0, &map.prefix);
    let mut overrides: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString> = cfg
        .build_env
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    overrides.insert("GOTOOLCHAIN".into(), "local".into());
    overrides.insert("GOENV".into(), "off".into());
    let env = ResolvedGoEnv::resolve(
        &snapshot.0,
        &module,
        WorkspaceMode::detect(&module),
        &overrides,
    )?;
    let helper = GoHelper::ensure(&cfg.paths().session, &env)?;
    let mut files = Vec::new();
    let listing = Command::new("git")
        .current_dir(&cfg.repo_root)
        .args(["ls-tree", "-r", "-z", "--name-only", &map.commit])
        .output()?;
    ensure!(listing.status.success(), "git ls-tree failed");
    for name in listing.stdout.split(|b| *b == 0).filter(|x| !x.is_empty()) {
        let path = std::str::from_utf8(name)?;
        if let Some(path) = path.strip_prefix(&map.prefix) {
            if path.ends_with(".go")
                && std::fs::symlink_metadata(module.join(path))
                    .is_ok_and(|m| m.file_type().is_file())
            {
                files.push(PathBuf::from(path));
            }
        }
    }
    let candidates: Vec<_> = sites
        .iter()
        .filter_map(|site| {
            let local = site.fqn.rsplit_once("::")?.1;
            let name = local.rsplit('.').next()?;
            if name == "main" {
                return None;
            }
            Some(CallerCandidate {
                name: name.into(),
                fqn: site.fqn.clone(),
                rel_path: site.path.clone().into(),
                fn_start_byte: site.fn_start_byte,
                fn_end_byte: site.body_end_byte,
            })
        })
        .collect();
    let response = helper.callers(&CallersRequest {
        workspace_root: module.clone(),
        files: files.clone(),
        candidates: candidates.clone(),
        include_tests: false,
    })?;
    let uncalled = sites
        .iter()
        .filter(|s| {
            candidates.iter().any(|c| c.fqn == s.fqn) && !response.callers.contains_key(&s.fqn)
        })
        .map(|s| s.site_id)
        .collect();
    let packages = env.load_packages(
        &module,
        &["./...".into()],
        &cfg.go.tags,
        cfg.go.race,
        env.mod_mode(&cfg.go) == "vendor",
    )?;
    let packages: Vec<_> = packages
        .into_iter()
        .filter(|p| super::toolchain::is_workspace_package(p, &module))
        .collect();
    let mut reachable: BTreeSet<String> = mapped.iter().cloned().collect();
    loop {
        let before = reachable.len();
        for pkg in &packages {
            if pkg
                .imports
                .iter()
                .chain(&pkg.test_imports)
                .chain(&pkg.x_test_imports)
                .any(|i| reachable.contains(i))
            {
                reachable.insert(pkg.import_path.clone());
            }
        }
        if before == reachable.len() {
            break;
        }
    }
    let mut ranked = Vec::new();
    if !map.test_packages.is_empty() {
        for pkg in &packages {
            if !reachable.contains(&pkg.import_path)
                || map.test_packages.contains(&pkg.import_path)
                || (pkg.test_go_files.is_empty() && pkg.x_test_go_files.is_empty())
            {
                continue;
            }
            let dir = Path::new(&pkg.dir).strip_prefix(&module)?;
            let owned: Vec<_> = files
                .iter()
                .filter(|p| p.parent() == Some(dir))
                .cloned()
                .collect();
            let refs = helper.callers(&CallersRequest {
                workspace_root: module.clone(),
                files: owned,
                candidates: candidates.clone(),
                include_tests: true,
            })?;
            let count = sites
                .iter()
                .filter(|s| refs.callers.contains_key(&s.fqn))
                .count();
            ranked.push((pkg.import_path.clone(), count));
        }
    }
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok((uncalled, ranked))
}
