//! The map: every function that carries a runtime switch, every test, and
//! which functions each test enters. `cargo quicksilver map` writes it;
//! `build` and `test` read it.

use crate::discover::FnDecl;
use crate::schema::{assign_unique_u32, default_site_hash, site_seed};
use crate::types::{Paths, TestInfo};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// Version 11 pins the optional Cargo compilation profile.
// Version 10 pins explicit production target selection.
// Version 9 supports tracked shared production sources outside the workspace.
// Version 8 pins Cargo features; version 7 predates feature selection and
// remains usable under Cargo defaults. Older binaries refuse newer maps.
pub const MAP_VERSION: u32 = 12;

/// (path, fqn, why) for a function without a site.
pub type Dropped = (String, String, String);

/// One function with a prologue. The site id is what `QS_MUTANT` and
/// `QS_RECORD_SITES` speak; byte offsets describe the baseline file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MapSite {
    pub site_id: u32,
    pub salt: u32,
    pub package: String,
    pub path: String,
    pub fqn: String,
    pub fn_start_byte: usize,
    pub body_start_byte: usize,
    pub body_end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
    /// The function returns `impl Trait`: its edited mutants are built one
    /// per build instead of as schema arms.
    #[serde(default)]
    pub opaque_return: bool,
    /// A method of an `impl Trait for Type`, called through the trait.
    #[serde(default)]
    pub trait_impl: bool,
    /// Why the function looks like test scaffolding, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaffolding: Option<String>,
}

/// Standard type spellings shadowed by declarations in a Swift target.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SwiftShadows {
    pub names: Vec<String>,
    pub generics: BTreeMap<String, Vec<String>>,
    pub aliases: Vec<String>,
}

/// Keep the exact resolution with its coverage, including when the package
/// has no committed lockfile. The fingerprint also covers these bytes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwiftInputs {
    pub shadows: BTreeMap<String, SwiftShadows>,
    /// Verified ordinary method name-token UTF-8 offsets, keyed by target and relative file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ordinary_methods: BTreeMap<String, BTreeMap<String, Vec<usize>>>,
    pub execution_digest: String,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
}

impl SwiftInputs {
    pub fn ordinary(&self, target: &str, path: &str) -> &[usize] {
        self.ordinary_methods
            .get(target)
            .and_then(|files| files.get(path))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteMap {
    #[serde(default)]
    pub language: crate::lang::Language,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_provenance: Option<crate::lang::GoProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swift_inputs: Option<SwiftInputs>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub go_runtime_targets: Vec<crate::lang::GoRuntimeTarget>,
    #[serde(default)]
    pub mutation_target: crate::production::Selection,
    #[serde(default)]
    pub cargo_features: crate::features::CargoFeatures,
    #[serde(default)]
    pub cargo_profile: crate::cargo_profile::CargoProfile,
    pub version: u32,
    /// Random per `map` run. The mutant state records which map it was built
    /// against, so a new map invalidates old `Built` records.
    pub map_id: String,
    /// The commit the map was built from. QS's worktree is checked out there,
    /// and original file text comes from it.
    pub commit: String,
    /// The workspace's path below the repository top level, empty or ending
    /// in `/`; git paths are `<prefix><path>`.
    pub prefix: String,
    pub repo_root: PathBuf,
    /// The target triple the map was built and recorded for.
    #[serde(default)]
    pub target: String,
    /// Every tracked file of the checkout and its SHA-256 when the map was
    /// made. `build` compares the checkout against this.
    pub files: BTreeMap<String, String>,
    pub sites: Vec<MapSite>,
    /// Lines of test code per file, so `uncovered` can tell a function used
    /// only by its own file's tests from one used elsewhere.
    #[serde(default)]
    pub test_lines: crate::discover::TestLines,
    /// (path, fqn, why) for functions that have no site.
    pub dropped: Vec<Dropped>,
    /// package -> crate root source file, repository-relative.
    pub crate_roots: BTreeMap<String, String>,
    /// The packages whose tests were built and recorded; empty means the
    /// workspace. `build` compiles the same set.
    pub test_packages: Vec<String>,
    /// `[build-env]` when the map was built, such as a `RUSTFLAGS` with
    /// `--cfg` for tests that exist only under a cfg.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub build_env: BTreeMap<String, String>,
    /// The catalogued tests with their durations under the schema binary.
    pub tests: Vec<TestInfo>,
    /// test id -> site ids the test entered with no mutant active.
    pub hits: BTreeMap<String, Vec<u32>>,
    /// Test id -> CPU seconds of its green site recording.
    #[serde(default)]
    pub cpu_secs_by_test: BTreeMap<String, f64>,
    /// Tests that did not pass under the schema binary, with why.
    pub not_green: Vec<(String, String)>,
    /// Tolerated failures of the original suite, excluded before recording.
    #[serde(default)]
    pub baseline_failures: Vec<crate::types::BaselineFailure>,
    /// Tests excluded by configuration or explicitly skipped by Swift.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_tests: Vec<String>,
    /// The end of each not-green test's output (stdout, then stderr).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub not_green_output: BTreeMap<String, String>,
    /// Ids of the tests that are proptest properties.
    #[serde(default)]
    pub property_tests: std::collections::BTreeSet<String>,
    /// The worker tree the map was built in; `build` rebuilds there.
    pub worker: PathBuf,
    /// Staged binaries of the map build (the recording run).
    pub run_dir: PathBuf,
    pub map_secs: f64,
}

impl SiteMap {
    pub fn path(paths: &Paths) -> PathBuf {
        paths.index.join("sitemap.json")
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        crate::util::write_atomic(&Self::path(paths), serde_json::to_vec_pretty(self)?)
    }

    pub fn load(paths: &Paths) -> Result<Option<SiteMap>> {
        let p = Self::path(paths);
        if !p.is_file() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?;
        let raw: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("parse {}", p.display()))?;
        let map: SiteMap =
            serde_json::from_str(&text).with_context(|| format!("parse {}", p.display()))?;
        anyhow::ensure!(
            map.version == MAP_VERSION
                || map.version == 11
                || (map.cargo_profile.is_default()
                    && (map.version == 10
                        || (map.mutation_target.is_default()
                            && (matches!(map.version, 8 | 9)
                                || (map.version == 7
                                    && map.cargo_features == Default::default()))))),
            "{} is map version {}, this build reads {}; run `cargo quicksilver map` again",
            p.display(),
            map.version,
            MAP_VERSION
        );
        if map.version == MAP_VERSION {
            anyhow::ensure!(
                raw.get("language").is_some(),
                "{}: map version 12 requires language",
                p.display()
            );
        } else {
            anyhow::ensure!(
                map.language == crate::lang::Language::Rust
                    && map.go_provenance.is_none()
                    && map.go_runtime_targets.is_empty(),
                "{}: legacy maps cannot claim Go provenance",
                p.display()
            );
        }
        anyhow::ensure!(
            (map.language == crate::lang::Language::Go) == map.go_provenance.is_some(),
            "{}: map language and Go provenance disagree",
            p.display()
        );
        anyhow::ensure!(
            (map.language == crate::lang::Language::Swift) == map.swift_inputs.is_some(),
            "map language and Swift build inputs disagree"
        );
        for target in &map.go_runtime_targets {
            let path = std::path::Path::new(&target.generated_rel_path);
            anyhow::ensure!(
                !path.as_os_str().is_empty()
                    && path
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_))),
                "invalid Go runtime target path: {}",
                target.generated_rel_path
            );
        }
        for path in map
            .files
            .keys()
            .chain(map.sites.iter().map(|s| &s.path))
            .chain(map.crate_roots.values())
        {
            crate::worktree::repository_path(&map.prefix, path)?;
        }
        Ok(Some(map))
    }

    pub fn site(&self, id: u32) -> Option<&MapSite> {
        self.sites.iter().find(|s| s.site_id == id)
    }

    /// Functions with a site that no green test entered, by path and line.
    /// Functions without a site (`const fn`, skipped, nested) are not here:
    /// the map cannot say whether tests reach them.
    pub fn unentered(&self) -> Vec<&MapSite> {
        let entered: std::collections::HashSet<u32> =
            self.hits.values().flatten().copied().collect();
        let mut out: Vec<&MapSite> = self
            .sites
            .iter()
            .filter(|s| !entered.contains(&s.site_id))
            .collect();
        out.sort_by(|a, b| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)));
        out
    }

    /// Tests that entered `site`, cheapest first, with their recorded
    /// durations.
    pub fn tests_entering(&self, sites: &[u32]) -> Vec<TestInfo> {
        let mut out: Vec<TestInfo> = Vec::new();
        for t in &self.tests {
            let entered = self
                .hits
                .get(&t.id)
                .is_some_and(|hit| sites.iter().any(|s| hit.contains(s)));
            if entered && !out.iter().any(|x| x.id == t.id) {
                let mut t = t.clone();
                t.cpu_secs = self.cpu_secs_by_test.get(&t.id).copied();
                out.push(t);
            }
        }
        out.sort_by(|a, b| {
            a.duration_secs
                .partial_cmp(&b.duration_secs)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.id.cmp(&b.id))
        });
        out
    }
}

/// The sites among `sites` whose name appears nowhere in the repository's
/// Rust sources at the map's commit except in their own definition and in
/// their own file's test code: candidates for deletion rather than tests.
/// Committed blobs are scanned once, dropping names as soon as all sites
/// with that name have a caller. Methods of trait impls (called through the
/// trait) and `main` are never candidates. A name shared with another
/// function counts as used, so the hint errs toward "has callers".
pub fn without_callers(
    map: &SiteMap,
    repo_dir: &Path,
    sites: &[&MapSite],
) -> Result<std::collections::HashSet<u32>> {
    Ok(scan_callers(map, repo_dir, sites)?.0)
}

// Return the number of blobs scanned as well, to verify early termination.
fn scan_callers(
    map: &SiteMap,
    repo_dir: &Path,
    sites: &[&MapSite],
) -> Result<(std::collections::HashSet<u32>, usize)> {
    use std::collections::{HashMap, HashSet};
    let mut pending: HashMap<&str, Vec<&MapSite>> = HashMap::new();
    let mut uncalled = HashSet::new();
    for &site in sites {
        let name = site.fqn.rsplit('.').next().unwrap_or("");
        if !site.trait_impl && name != "main" {
            pending.entry(name).or_default().push(site);
            uncalled.insert(site.site_id);
        }
    }
    if pending.is_empty() {
        return Ok((uncalled, 0));
    }

    let scanned = scan_rust_blobs(
        map,
        repo_dir,
        |_| true,
        |path, bytes| {
            let path = crate::worktree::workspace_path(&map.prefix, path)
                .unwrap_or_else(|_| path.to_string());
            let tests = map.test_lines.get(&path);
            let text = String::from_utf8_lossy(bytes);
            for (index, line) in text.lines().enumerate() {
                let lineno = index + 1;
                let in_tests = tests
                    .is_some_and(|ranges| ranges.iter().any(|(a, b)| *a <= lineno && lineno <= *b));
                for word in line.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                    let Some(candidates) = pending.get_mut(word) else {
                        continue;
                    };
                    candidates.retain(|site| {
                        let allowed = path == site.path
                            && (in_tests || (site.start_line <= lineno && lineno <= site.end_line));
                        if !allowed {
                            uncalled.remove(&site.site_id);
                        }
                        allowed
                    });
                    if candidates.is_empty() {
                        pending.remove(word);
                        if pending.is_empty() {
                            break;
                        }
                    }
                }
                if pending.is_empty() {
                    break;
                }
            }
            !pending.is_empty()
        },
    )?;
    Ok((uncalled, scanned))
}

/// Stream regular committed Rust blobs, with bounded pipes and early cleanup.
fn scan_rust_blobs(
    map: &SiteMap,
    repo_dir: &Path,
    mut include: impl FnMut(&str) -> bool,
    mut visit: impl FnMut(&str, &[u8]) -> bool,
) -> Result<usize> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};

    let tree = Command::new("git")
        .args(["ls-tree", "-r", "-z", "--full-tree", &map.commit])
        .current_dir(repo_dir)
        .output()
        .context("git ls-tree")?;
    anyhow::ensure!(
        tree.status.success(),
        "git ls-tree: {}",
        String::from_utf8_lossy(&tree.stderr).trim()
    );
    let mut blobs = Vec::new();
    for entry in tree.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let tab = entry
            .iter()
            .position(|b| *b == b'\t')
            .context("invalid git ls-tree entry")?;
        let (header, rest) = entry.split_at(tab);
        let path = &rest[1..];
        if !path.ends_with(b".rs") {
            continue;
        }
        let header = std::str::from_utf8(header).context("git ls-tree header")?;
        let mut fields = header.split_whitespace();
        let mode = fields.next();
        let kind = fields.next();
        let oid = fields.next().context("git ls-tree object id")?;
        if matches!(mode, Some("100644" | "100755")) && kind == Some("blob") {
            let path = String::from_utf8_lossy(path).into_owned();
            if include(&path) {
                blobs.push((oid.to_owned(), path));
            }
        }
    }

    let mut child = Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(repo_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("git cat-file --batch")?;
    let mut input = child.stdin.take().expect("piped stdin");
    let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
    let ids: Vec<String> = blobs.iter().map(|(oid, _)| oid.clone()).collect();
    // Writing requests and reading replies on the same thread can fill both
    // pipes. The writer owns stdin and closes it after the last request.
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        for oid in ids {
            writeln!(input, "{oid}")?;
        }
        Ok(())
    });
    let mut scanned = 0;
    let mut stopped = false;
    let scan = (|| -> Result<()> {
        let mut header = String::new();
        let mut bytes = Vec::new();
        for (oid, path) in &blobs {
            header.clear();
            output
                .read_line(&mut header)
                .context("read git cat-file header")?;
            let fields: Vec<_> = header.split_whitespace().collect();
            anyhow::ensure!(
                fields.len() == 3 && fields[0] == oid && fields[1] == "blob",
                "invalid git cat-file response: {header:?}"
            );
            let size = fields[2]
                .parse::<usize>()
                .context("git cat-file blob size")?;
            bytes.resize(size, 0);
            output
                .read_exact(&mut bytes)
                .context("read git cat-file blob")?;
            let mut terminator = [0];
            output
                .read_exact(&mut terminator)
                .context("read git cat-file terminator")?;
            anyhow::ensure!(terminator == *b"\n", "invalid git cat-file terminator");
            scanned += 1;
            if bytes[..bytes.len().min(8000)].contains(&0) {
                continue;
            }
            if !visit(path, &bytes) {
                stopped = true;
                break;
            }
        }
        Ok(())
    })();
    // On early completion or read failure, stop the producer before joining
    // the writer: it may be blocked in a pipe write. Always reap the child.
    let stopped = stopped || scan.is_err();
    if stopped {
        let _ = child.kill();
    }
    drop(output);
    let status = child.wait().context("wait for git cat-file");
    let written = writer.join();
    scan?;
    let status = status?;
    let written = written.map_err(|_| anyhow::anyhow!("git cat-file writer panicked"))?;
    if !stopped {
        written.context("write git cat-file requests")?;
        anyhow::ensure!(status.success(), "git cat-file failed: {status}");
    }
    Ok(scanned)
}

#[cfg(test)]
fn without_callers_old(
    map: &SiteMap,
    repo_dir: &Path,
    sites: &[&MapSite],
) -> Result<std::collections::HashSet<u32>> {
    use std::collections::{HashMap, HashSet};
    let name_of = |s: &MapSite| s.fqn.rsplit('.').next().unwrap_or("").to_string();
    let candidates: Vec<&MapSite> = sites
        .iter()
        .copied()
        .filter(|s| !s.trait_impl && name_of(s) != "main")
        .collect();
    let names: HashSet<String> = candidates.iter().map(|s| name_of(s)).collect();
    if names.is_empty() {
        return Ok(HashSet::new());
    }
    let patterns =
        std::env::temp_dir().join(format!("qs-names-{}-{}", std::process::id(), random_id()));
    std::fs::write(
        &patterns,
        names.iter().cloned().collect::<Vec<_>>().join("\n") + "\n",
    )?;
    let out = std::process::Command::new("git")
        .args(["grep", "-n", "-w", "-F", "-I", "--no-color", "-f"])
        .arg(&patterns)
        .arg(&map.commit)
        .args(["--", "*.rs"])
        .current_dir(repo_dir)
        .output();
    let _ = std::fs::remove_file(&patterns);
    let out = out.context("git grep")?;
    // 1 means no match at all.
    if !out.status.success() && out.status.code() != Some(1) {
        anyhow::bail!("git grep: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let mut seen: HashMap<&str, Vec<(String, usize)>> = HashMap::new();
    let prefix = format!("{}:", map.commit);
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some(rest) = line.strip_prefix(&prefix) else {
            continue;
        };
        let mut parts = rest.splitn(3, ':');
        let (Some(path), Some(lineno), Some(text)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(lineno) = lineno.parse::<usize>() else {
            continue;
        };
        let path = crate::worktree::workspace_path(&map.prefix, path)?;
        for word in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            if let Some(name) = names.get(word) {
                seen.entry(name.as_str())
                    .or_default()
                    .push((path.to_string(), lineno));
            }
        }
    }
    let in_tests = |path: &str, line: usize| {
        map.test_lines
            .get(path)
            .is_some_and(|ranges| ranges.iter().any(|(a, b)| *a <= line && line <= *b))
    };
    Ok(candidates
        .into_iter()
        .filter(|s| {
            let name = name_of(s);
            seen.get(name.as_str()).is_none_or(|uses| {
                uses.iter().all(|(path, line)| {
                    *path == s.path
                        && ((s.start_line <= *line && *line <= s.end_line) || in_tests(path, *line))
                })
            })
        })
        .map(|s| s.site_id)
        .collect())
}

/// Plans built-in mutants against a map: a mutant's tests are the ones that
/// entered its function when the map was recorded. Mutants are matched to
/// sites by the site seed (package, path, name, body start), not by site id,
/// which depends on the order ids were assigned in.
pub struct MapSelector<'a> {
    map: &'a SiteMap,
    by_seed: std::collections::HashMap<String, u32>,
}

impl<'a> MapSelector<'a> {
    pub fn new(map: &'a SiteMap) -> Self {
        let by_seed = map
            .sites
            .iter()
            .map(|s| {
                (
                    site_seed(&s.package, &s.path, &s.fqn, s.body_start_byte),
                    s.site_id,
                )
            })
            .collect();
        Self { map, by_seed }
    }

    fn site_of(&self, m: &crate::types::Mutant) -> Option<u32> {
        self.by_seed
            .get(&site_seed(&m.package, &m.path, &m.fqn, m.body_start_byte))
            .copied()
    }
}

impl crate::plan::TestSelector for MapSelector<'_> {
    /// A mutant whose function has no site in the map (the map is from
    /// another commit, or the function was dropped) counts as covered: that
    /// is the cautious answer for a census of what needs no run.
    fn covers(&self, m: &crate::types::Mutant) -> bool {
        match self.site_of(m) {
            Some(site) => self.map.hits.values().any(|h| h.contains(&site)),
            None => true,
        }
    }
    fn tests_for(&self, m: &crate::types::Mutant) -> Vec<TestInfo> {
        match self.site_of(m) {
            Some(site) => self.map.tests_entering(&[site]),
            None => self.map.tests.clone(),
        }
    }
    fn catalog(&self) -> &[TestInfo] {
        &self.map.tests
    }
}

/// Which scanned functions get a site, and why the others do not. A nested
/// function (its range inside another kept function's body) is part of the
/// outer body and not its own site.
pub fn sites_from_functions(fns: &[FnDecl]) -> Result<(Vec<MapSite>, Vec<Dropped>)> {
    let mut kept: Vec<&FnDecl> = Vec::new();
    let mut dropped = Vec::new();
    let mut sorted: Vec<&FnDecl> = fns.iter().collect();
    sorted.sort_by(|a, b| (&a.path, a.start_byte).cmp(&(&b.path, b.start_byte)));
    for f in sorted {
        let why = if let Some(cfg) = &f.cfg_off {
            Some(format!(
                "compiled out on this target ({cfg}); no test here can reach it"
            ))
        } else if f.const_fn {
            Some("const fn: a const body cannot call the runtime switch".to_string())
        } else if f.skip {
            Some("carries a skip attribute".to_string())
        } else {
            None
        };
        if let Some(why) = why {
            dropped.push((f.path.clone(), f.fqn.clone(), why));
            continue;
        }
        // A function nested in another's body is a site of its own; an edit
        // inside it is that function's, an edit elsewhere in the outer body
        // is the outer function's (`capture::split_nested`).
        kept.push(f);
    }
    let seeds: Vec<String> = kept
        .iter()
        .map(|f| site_seed(&f.package, &f.path, &f.fqn, f.body_start_byte))
        .collect();
    let ids = assign_unique_u32(&seeds, default_site_hash)?;
    let sites = kept
        .iter()
        .zip(ids)
        .map(|(f, (site_id, salt))| MapSite {
            site_id,
            salt,
            package: f.package.clone(),
            path: f.path.clone(),
            fqn: f.fqn.clone(),
            fn_start_byte: f.start_byte,
            body_start_byte: f.body_start_byte,
            body_end_byte: f.body_end_byte,
            start_line: f.start_line,
            end_line: f.end_line,
            opaque_return: f.opaque_return,
            trait_impl: f.trait_impl,
            scaffolding: f.scaffolding.clone(),
        })
        .collect();
    Ok((sites, dropped))
}

/// SHA-256 of every tracked and untracked-but-not-ignored file under `root`
/// (`git ls-files --cached --others --exclude-standard`), keyed by
/// repository-relative path with forward slashes. `target/` is skipped.
pub fn tracked_file_hashes(root: &Path) -> Result<BTreeMap<String, String>> {
    tracked_file_hashes_except(root, is_cargo_target)
}

pub(crate) fn is_cargo_target(rel: &str) -> bool {
    rel == "target" || rel.starts_with("target/")
}

pub(crate) fn tracked_file_hashes_except(
    root: &Path,
    skip: impl Fn(&str) -> bool,
) -> Result<BTreeMap<String, String>> {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "core.quotePath=false",
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .context("git ls-files")?;
    anyhow::ensure!(
        out.status.success(),
        "git ls-files in {} failed: {}",
        root.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let mut files = BTreeMap::new();
    for rel in out.stdout.split(|b| *b == 0) {
        if rel.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(rel).into_owned();
        if skip(&rel) {
            continue;
        }
        let path = root.join(&rel);
        if !path.is_file() {
            continue;
        }
        files.insert(rel, crate::util::sha256_file(&path)?);
    }
    Ok(files)
}

pub fn random_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    crate::util::hex(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover::ReturnKind;

    #[test]
    fn swift_ordinary_evidence_is_optional_and_scoped_to_target_and_file() {
        let legacy = r#"{"shadows":{},"execution_digest":"e","fingerprint":"f"}"#;
        let mut inputs: SwiftInputs = serde_json::from_str(legacy).unwrap();
        assert!(inputs.ordinary("A", "a.swift").is_empty());
        assert!(serde_json::to_value(&inputs)
            .unwrap()
            .get("ordinary_methods")
            .is_none());
        inputs.ordinary_methods.insert(
            "A".into(),
            BTreeMap::from([("a.swift".into(), vec![4, 17])]),
        );
        assert_eq!(inputs.ordinary("A", "a.swift"), &[4, 17]);
        assert!(inputs.ordinary("B", "a.swift").is_empty());
        assert!(inputs.ordinary("A", "b.swift").is_empty());
        let roundtrip: SwiftInputs =
            serde_json::from_value(serde_json::to_value(inputs).unwrap()).unwrap();
        assert_eq!(roundtrip.ordinary("A", "a.swift"), &[4, 17]);
    }

    fn decl(path: &str, fqn: &str, start: usize, end: usize, body: usize) -> FnDecl {
        FnDecl {
            package: "p".into(),
            path: path.into(),
            fqn: fqn.into(),
            start_byte: start,
            end_byte: end,
            start_line: 1,
            end_line: 1,
            body_start_byte: body,
            body_end_byte: end,
            return_kind: ReturnKind::Unit,
            unsafe_fn: false,
            const_fn: false,
            skip: false,
            boring_body: false,
            opaque_return: false,
            cfg_off: None,
            trait_impl: false,
            scaffolding: None,
            original_body: "{}".into(),
        }
    }

    #[test]
    fn const_and_skipped_functions_get_no_site_but_nested_ones_do() {
        let mut inner = decl("a.rs", "outer::inner", 20, 40, 30);
        inner.fqn = "inner".into();
        let mut k = decl("a.rs", "k", 100, 120, 110);
        k.const_fn = true;
        let mut s = decl("b.rs", "s", 0, 10, 5);
        s.skip = true;
        let fns = vec![
            decl("a.rs", "outer", 0, 60, 10),
            inner,
            k,
            decl("a.rs", "next", 70, 90, 80),
            s,
        ];
        let (sites, dropped) = sites_from_functions(&fns).unwrap();
        let kept: Vec<&str> = sites.iter().map(|s| s.fqn.as_str()).collect();
        assert_eq!(kept, vec!["outer", "inner", "next"]);
        let why: Vec<(&str, &str)> = dropped
            .iter()
            .map(|(_, fqn, why)| (fqn.as_str(), why.split(':').next().unwrap()))
            .collect();
        assert_eq!(
            why,
            vec![("k", "const fn"), ("s", "carries a skip attribute"),]
        );
        let ids: std::collections::BTreeSet<u32> = sites.iter().map(|s| s.site_id).collect();
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn the_map_selector_matches_mutants_to_sites_by_seed() {
        use crate::plan::TestSelector;
        let site = |id: u32, fqn: &str, body: usize| MapSite {
            site_id: id,
            salt: 0,
            package: "p".into(),
            path: "src/lib.rs".into(),
            fqn: fqn.into(),
            fn_start_byte: body - 5,
            body_start_byte: body,
            body_end_byte: body + 5,
            start_line: 1,
            end_line: 1,
            opaque_return: false,
            trait_impl: false,
            scaffolding: None,
        };
        let t = |id: &str| TestInfo {
            id: id.into(),
            name: id.into(),
            package: "p".into(),
            binary_id: "p".into(),
            binary_name: String::new(),
            binary_rel: String::new(),
            cwd_rel: String::new(),
            duration_secs: 0.1,
            cpu_secs: None,
        };
        let map = SiteMap {
            language: Default::default(),
            go_provenance: None,
            swift_inputs: None,
            go_runtime_targets: Vec::new(),
            mutation_target: Default::default(),
            cargo_features: Default::default(),
            cargo_profile: Default::default(),
            version: MAP_VERSION,
            map_id: "x".into(),
            commit: String::new(),
            prefix: String::new(),
            repo_root: PathBuf::new(),
            target: String::new(),
            files: BTreeMap::new(),
            test_lines: Default::default(),
            sites: vec![site(7, "p.entered", 10), site(8, "p.untouched", 40)],
            dropped: Vec::new(),
            crate_roots: BTreeMap::new(),
            test_packages: Vec::new(),
            build_env: BTreeMap::new(),
            tests: vec![t("p::t1")],
            hits: [("p::t1".to_string(), vec![7])].into_iter().collect(),
            cpu_secs_by_test: Default::default(),
            not_green: Vec::new(),
            baseline_failures: Vec::new(),
            skipped_tests: Vec::new(),
            not_green_output: Default::default(),
            property_tests: Default::default(),
            worker: PathBuf::new(),
            run_dir: PathBuf::new(),
            map_secs: 0.0,
        };
        let mutant = |fqn: &str, body: usize| crate::types::Mutant {
            id: fqn.into(),
            package: "p".into(),
            path: "src/lib.rs".into(),
            fqn: fqn.into(),
            start_byte: body - 5,
            end_byte: body + 5,
            start_line: 1,
            end_line: 1,
            body_start_byte: body,
            body_end_byte: body + 5,
            replacement: "{ 0 }".into(),
            return_kind: "number".into(),
        };
        let unentered: Vec<&str> = map.unentered().iter().map(|s| s.fqn.as_str()).collect();
        assert_eq!(unentered, vec!["p.untouched"]);
        let sel = MapSelector::new(&map);
        assert!(sel.covers(&mutant("p.entered", 10)));
        assert_eq!(sel.tests_for(&mutant("p.entered", 10)).len(), 1);
        assert!(!sel.covers(&mutant("p.untouched", 40)));
        // A function the map does not know (moved since) counts as covered.
        assert!(sel.covers(&mutant("p.entered", 11)));
    }

    #[test]
    fn tests_entering_are_cheapest_first_and_unique() {
        let t = |id: &str, secs: f64| TestInfo {
            id: id.into(),
            name: id.into(),
            package: "p".into(),
            binary_id: "p".into(),
            binary_name: String::new(),
            binary_rel: String::new(),
            cwd_rel: String::new(),
            duration_secs: secs,
            cpu_secs: None,
        };
        let mut map = SiteMap {
            language: Default::default(),
            go_provenance: None,
            swift_inputs: None,
            go_runtime_targets: Vec::new(),
            mutation_target: Default::default(),
            cargo_features: Default::default(),
            cargo_profile: Default::default(),
            version: MAP_VERSION,
            map_id: "x".into(),
            commit: String::new(),
            prefix: String::new(),
            repo_root: PathBuf::new(),
            target: String::new(),
            files: BTreeMap::new(),
            test_lines: Default::default(),
            sites: Vec::new(),
            dropped: Vec::new(),
            crate_roots: BTreeMap::new(),
            test_packages: Vec::new(),
            build_env: BTreeMap::new(),
            tests: vec![t("slow", 2.0), t("fast", 0.1), t("other", 0.5)],
            cpu_secs_by_test: Default::default(),
            hits: [
                ("slow".to_string(), vec![1, 2]),
                ("fast".to_string(), vec![2]),
                ("other".to_string(), vec![3]),
            ]
            .into_iter()
            .collect(),
            not_green: Vec::new(),
            baseline_failures: Vec::new(),
            skipped_tests: Vec::new(),
            not_green_output: Default::default(),
            property_tests: Default::default(),
            worker: PathBuf::new(),
            run_dir: PathBuf::new(),
            map_secs: 0.0,
        };
        let ids: Vec<String> = map
            .tests_entering(&[1, 2])
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, vec!["fast", "slow"]);
        map.cpu_secs_by_test.insert("slow".into(), 0.25);
        assert_eq!(map.tests_entering(&[1])[0].cpu_secs, Some(0.25));
        let mut old = serde_json::to_value(&map).unwrap();
        old.as_object_mut().unwrap().remove("cpu_secs_by_test");
        let old: SiteMap = serde_json::from_value(old).unwrap();
        assert_eq!(old.tests_entering(&[1])[0].cpu_secs, None);
        assert_eq!(old.tests_entering(&[1])[0].duration_secs, 2.0);
        assert!(map.tests_entering(&[9]).is_empty());
    }
}

#[cfg(test)]
#[path = "sitemap/caller_tests.rs"]
mod caller_tests;

/// Workspace dependents whose tests were omitted from a package-limited map.
/// Metadata failure is deliberately silent: this hint must not block reporting.
pub fn omitted_test_dependents(root: &Path, mapped: &[String], tested: &[String]) -> Vec<String> {
    if tested.is_empty() {
        return Vec::new();
    }
    let Ok(meta) = crate::cargo_cmd::load_metadata(root) else {
        return Vec::new();
    };
    crate::cargo_cmd::reverse_dependents(&meta, mapped)
        .into_iter()
        .filter(|p| !tested.contains(p))
        .collect()
}

/// Count listed sites whose whole name appears in each omitted package's code.
/// Paths in the tree are relative to the repository, including the map prefix.
/// A file belongs to the package with the deepest directory that holds it,
/// so a package at the workspace root does not count its members' files
/// (the mapped package's own sources among them).
pub(crate) fn rank_test_dependents(
    root: &Path,
    map: &SiteMap,
    sites: &[&MapSite],
    omitted: &[String],
) -> Result<Vec<(String, usize)>> {
    use std::collections::{HashMap, HashSet};

    let meta = crate::cargo_cmd::load_metadata(root)?;
    // Every workspace package's directory, deepest first, with its index in
    // `omitted` when it is one of them.
    let mut owners: Vec<(PathBuf, Option<usize>)> = Vec::new();
    for package in meta.workspace_packages() {
        let dir = package
            .manifest_path
            .as_std_path()
            .parent()
            .context("package manifest directory")?
            .strip_prefix(root)?;
        let index = omitted.iter().position(|n| n == package.name.as_str());
        owners.push((PathBuf::from(&map.prefix).join(dir), index));
    }
    anyhow::ensure!(
        (0..omitted.len()).all(|i| owners.iter().any(|(_, o)| *o == Some(i))),
        "omitted package missing from metadata"
    );
    owners.sort_by_key(|(dir, _)| std::cmp::Reverse(dir.components().count()));
    let owner = |path: &str| {
        owners
            .iter()
            .find(|(dir, _)| Path::new(path).starts_with(dir))
            .and_then(|(_, i)| *i)
    };
    let mut names: HashMap<&str, usize> = HashMap::new();
    for site in sites {
        let name = site.fqn.rsplit('.').next().unwrap_or("");
        if !site.trait_impl && name != "main" {
            *names.entry(name).or_default() += 1;
        }
    }
    let mut found = vec![HashSet::new(); omitted.len()];
    if !names.is_empty() && !omitted.is_empty() {
        scan_rust_blobs(
            map,
            root,
            |path| owner(path).is_some(),
            |path, bytes| {
                let Some(i) = owner(path) else {
                    return true;
                };
                let text = String::from_utf8_lossy(bytes);
                for word in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                    if let Some((&name, _)) = names.get_key_value(word) {
                        found[i].insert(name);
                    }
                }
                true
            },
        )?;
    }
    let mut ranked: Vec<_> = omitted
        .iter()
        .cloned()
        .zip(
            found
                .iter()
                .map(|set| set.iter().map(|name| names[name]).sum::<usize>()),
        )
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(ranked)
}

pub(crate) fn dependent_hint(
    root: &Path,
    map: &SiteMap,
    sites: &[&MapSite],
    omitted: &[String],
) -> String {
    let Ok(ranked) = rank_test_dependents(root, map, sites, omitted) else {
        return format!("hint: tests of {} may enter the listed functions; add them with --extra-tests or [package.<name>] extra-tests", omitted.join(", "));
    };
    format_ranked_dependents(&ranked)
}

pub(crate) fn format_ranked_dependents(ranked: &[(String, usize)]) -> String {
    let positive = ranked.iter().filter(|(_, n)| *n > 0).count();
    let mut packages = ranked
        .iter()
        .take(positive.min(5))
        .map(|(name, count)| format!("{name} ({count})"))
        .collect::<Vec<_>>()
        .join(", ");
    if positive > 5 {
        packages.push_str(&format!(" and {} more", positive - 5));
    }
    let zeros = ranked.len() - positive;
    if positive == 0 {
        let noun = if zeros == 1 {
            "dependent names"
        } else {
            "dependents name"
        };
        return format!("hint: {zeros} omitted {noun} none of the listed functions in Rust sources; add tests with --extra-tests or [package.<name>] extra-tests");
    }
    let zero_note = if zeros > 0 {
        format!("; {zeros} name none")
    } else {
        String::new()
    };
    format!("hint: tests of these dependents may enter the listed functions, ranked by the number of listed functions named in their Rust sources: {packages}{zero_note}. Add them with --extra-tests or [package.<name>] extra-tests")
}

#[cfg(test)]
mod dependent_hint_tests {
    use super::*;

    #[test]
    fn hint_names_only_omitted_dependents_of_a_limited_map() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny");
        let mapped = vec!["tiny_a".into()];
        assert_eq!(
            omitted_test_dependents(&root, &mapped, &mapped),
            ["tiny_b", "tiny_c"]
        );
        assert_eq!(
            omitted_test_dependents(&root, &mapped, &["tiny_a".into(), "tiny_b".into()]),
            ["tiny_c"]
        );
        assert!(omitted_test_dependents(&root, &mapped, &[]).is_empty());
        assert!(omitted_test_dependents(&root.join("missing"), &mapped, &mapped).is_empty());
    }
}

#[cfg(test)]
mod language_version_tests {
    use super::*;
    #[test]
    fn load_preserves_legacy_and_requires_v12_language() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_tree(dir.path(), "", dir.path());
        std::fs::create_dir_all(&paths.index).unwrap();
        let mut value = serde_json::json!({
            "version": 12, "language": "rust", "map_id": "id", "commit": "c", "prefix": "",
            "repo_root": ".", "files": {}, "sites": [], "dropped": [], "crate_roots": {},
            "test_packages": [], "tests": [], "hits": {}, "not_green": [],
            "worker": ".", "run_dir": ".", "map_secs": 0.0
        });
        let write = |value: &serde_json::Value| {
            std::fs::write(SiteMap::path(&paths), serde_json::to_vec(value).unwrap()).unwrap()
        };
        for version in 7..=11 {
            value["version"] = version.into();
            value.as_object_mut().unwrap().remove("language");
            write(&value);
            assert!(SiteMap::load(&paths).unwrap().is_some(), "v{version}");
        }
        value["cargo_profile"] = serde_json::json!("release");
        write(&value);
        assert!(
            SiteMap::load(&paths).unwrap().is_some(),
            "v11 non-default profile"
        );
        value["version"] = 12.into();
        write(&value);
        assert!(SiteMap::load(&paths).is_err(), "v12 missing language");
        value["language"] = "rust".into();
        write(&value);
        assert!(SiteMap::load(&paths).unwrap().is_some());
        value["language"] = "go".into();
        write(&value);
        assert!(SiteMap::load(&paths).is_err(), "Go requires provenance");
        value["version"] = 11.into();
        write(&value);
        assert!(SiteMap::load(&paths).is_err(), "legacy Go is refused");
    }
}
