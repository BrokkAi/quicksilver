//! Read-only Go management analysis against an isolated copy of the mapped commit.
use super::helper::{CallerCandidate, CallersRequest, GoHelper};
use super::toolchain::{ResolvedGoEnv, WorkspaceMode};
use crate::{
    config::Config,
    sitemap::{MapSite, SiteMap},
};
use anyhow::{ensure, Result};
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    process::Command,
};

struct Snapshot(PathBuf, PathBuf);
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Snapshot {
    fn new(root: &Path, commit: &str) -> Result<Self> {
        // Go reports physical package directories. Match them even when TMPDIR
        // contains a symlink, as it commonly does on macOS.
        let path = std::env::temp_dir().canonicalize()?.join(format!(
            "qs-go-management-{}-{}",
            std::process::id(),
            crate::sitemap::random_id()
        ));
        std::fs::create_dir(&path)?;
        let tree = path.join("tree");
        let snapshot = Self(path, tree);
        let clean = |cmd: &mut Command| {
            cmd.env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR");
        };
        let mut git = Command::new("git");
        clean(&mut git);
        let output = git
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "--absolute-git-dir"])
            .output()?;
        ensure!(
            output.status.success(),
            "git rev-parse: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let git_dir = PathBuf::from(std::str::from_utf8(&output.stdout)?.trim());
        let index = snapshot.0.join("index");
        let tree = snapshot.tree();
        std::fs::create_dir(tree)?;
        let mut read = Command::new("git");
        clean(&mut read);
        let output = read
            .arg(format!("--git-dir={}", git_dir.display()))
            .args(["read-tree", commit])
            .env("GIT_INDEX_FILE", &index)
            .output()?;
        ensure!(
            output.status.success(),
            "git read-tree: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut checkout = Command::new("git");
        clean(&mut checkout);
        let output = checkout
            .arg(format!("--git-dir={}", git_dir.display()))
            .arg(format!("--work-tree={}", tree.display()))
            .args(["checkout-index", "-a", "-f"])
            .env("GIT_INDEX_FILE", &index)
            .output()?;
        ensure!(
            output.status.success(),
            "git checkout-index: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(snapshot)
    }
    fn tree(&self) -> &Path {
        &self.1
    }
}

type Analysis = (HashSet<u32>, Vec<(String, usize)>);

pub(crate) struct CommittedWorkspace {
    snapshot: Snapshot,
    repo: PathBuf,
    module: PathBuf,
    env: ResolvedGoEnv,
    packages: Vec<super::toolchain::GoPackage>,
}
impl CommittedWorkspace {
    pub(crate) fn open(cfg: &Config, map: &SiteMap) -> Result<Self> {
        ensure!(
            map.language == crate::lang::Language::Go && cfg.language == map.language,
            "expected Go map"
        );
        ensure!(map.go_provenance.is_some(), "Go map lacks provenance");
        let repo = crate::worktree::repo_of(&cfg.repo_root)?.toplevel;
        let snapshot = Snapshot::new(&repo, &map.commit)?;
        let module = crate::worktree::under(snapshot.tree(), &map.prefix);
        let mut overrides: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString> = cfg
            .build_env
            .iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        overrides.insert("GOENV".into(), "off".into());
        let env = ResolvedGoEnv::resolve(
            snapshot.tree(),
            &module,
            WorkspaceMode::detect(&module),
            &overrides,
        )?;
        let packages = env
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
        Ok(Self {
            snapshot,
            repo,
            module,
            env,
            packages,
        })
    }
    pub(crate) fn select_packages(&self, patterns: &[String]) -> Result<Vec<String>> {
        super::toolchain::select_packages(&self.packages, patterns, &self.module)
    }
    pub(crate) fn analyze(
        &self,
        cfg: &Config,
        map: &SiteMap,
        sites: &[&MapSite],
        mapped: &[String],
    ) -> Result<Analysis> {
        let _snapshot = &self.snapshot;
        let module = &self.module;
        let env = &self.env;
        let packages = &self.packages;
        let helper = GoHelper::ensure(&cfg.paths().session, env)?;
        let mut files = Vec::new();
        let listing = Command::new("git")
            .current_dir(&self.repo)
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
            workspace_root: module.to_path_buf(),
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
        let reachable: BTreeSet<String> = super::toolchain::reverse_dependents(packages, mapped)
            .into_iter()
            .collect();
        let mut ranked = Vec::new();
        if !map.test_packages.is_empty() {
            for pkg in packages {
                if !reachable.contains(&pkg.import_path)
                    || map.test_packages.contains(&pkg.import_path)
                    || (pkg.test_go_files.is_empty() && pkg.x_test_go_files.is_empty())
                {
                    continue;
                }
                let dir = Path::new(&pkg.dir).strip_prefix(module)?;
                let owned: Vec<_> = files
                    .iter()
                    .filter(|p| p.parent() == Some(dir))
                    .cloned()
                    .collect();
                let refs = helper.callers(&CallersRequest {
                    workspace_root: module.to_path_buf(),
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
}
pub(crate) fn resolve_packages(cfg: &Config, map: &SiteMap) -> Result<Vec<String>> {
    CommittedWorkspace::open(cfg, map)?.select_packages(&cfg.packages)
}
