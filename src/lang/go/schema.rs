//! Go package runtime generation and reversible worker changes.

const RUNTIME: &str = include_str!("runtime/recorder.go");

fn is_unicode_decimal_digit(c: char) -> bool {
    const RANGES: &[(u32, u32)] = &[
        (0x30, 0x39),
        (0x660, 0x669),
        (0x6F0, 0x6F9),
        (0x7C0, 0x7C9),
        (0x966, 0x96F),
        (0x9E6, 0x9EF),
        (0xA66, 0xA6F),
        (0xAE6, 0xAEF),
        (0xB66, 0xB6F),
        (0xBE6, 0xBEF),
        (0xC66, 0xC6F),
        (0xCE6, 0xCEF),
        (0xD66, 0xD6F),
        (0xDE6, 0xDEF),
        (0xE50, 0xE59),
        (0xED0, 0xED9),
        (0xF20, 0xF29),
        (0x1040, 0x1049),
        (0x1090, 0x1099),
        (0x17E0, 0x17E9),
        (0x1810, 0x1819),
        (0x1946, 0x194F),
        (0x19D0, 0x19D9),
        (0x1A80, 0x1A89),
        (0x1A90, 0x1A99),
        (0x1B50, 0x1B59),
        (0x1BB0, 0x1BB9),
        (0x1C40, 0x1C49),
        (0x1C50, 0x1C59),
        (0xA620, 0xA629),
        (0xA8D0, 0xA8D9),
        (0xA900, 0xA909),
        (0xA9D0, 0xA9D9),
        (0xA9F0, 0xA9F9),
        (0xAA50, 0xAA59),
        (0xABF0, 0xABF9),
        (0xFF10, 0xFF19),
        (0x104A0, 0x104A9),
        (0x10D30, 0x10D39),
        (0x10D40, 0x10D49),
        (0x11066, 0x1106F),
        (0x110F0, 0x110F9),
        (0x11136, 0x1113F),
        (0x111D0, 0x111D9),
        (0x112F0, 0x112F9),
        (0x11450, 0x11459),
        (0x114D0, 0x114D9),
        (0x11650, 0x11659),
        (0x116C0, 0x116C9),
        (0x116D0, 0x116E3),
        (0x11730, 0x11739),
        (0x118E0, 0x118E9),
        (0x11950, 0x11959),
        (0x11BF0, 0x11BF9),
        (0x11C50, 0x11C59),
        (0x11D50, 0x11D59),
        (0x11DA0, 0x11DA9),
        (0x11F50, 0x11F59),
        (0x16130, 0x16139),
        (0x16A60, 0x16A69),
        (0x16AC0, 0x16AC9),
        (0x16B50, 0x16B59),
        (0x16D70, 0x16D79),
        (0x1CCF0, 0x1CCF9),
        (0x1D7CE, 0x1D7FF),
        (0x1E140, 0x1E149),
        (0x1E2F0, 0x1E2F9),
        (0x1E4F0, 0x1E4F9),
        (0x1E5F1, 0x1E5FA),
        (0x1E950, 0x1E959),
        (0x1FBF0, 0x1FBF9),
    ];
    let value = c as u32;
    RANGES
        .binary_search_by(|&(start, end)| {
            if value < start {
                std::cmp::Ordering::Greater
            } else if value > end {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}
fn is_go_keyword(s: &str) -> bool {
    matches!(
        s,
        "break"
            | "default"
            | "func"
            | "interface"
            | "select"
            | "case"
            | "defer"
            | "go"
            | "map"
            | "struct"
            | "chan"
            | "else"
            | "goto"
            | "package"
            | "switch"
            | "const"
            | "fallthrough"
            | "if"
            | "range"
            | "type"
            | "continue"
            | "for"
            | "import"
            | "return"
            | "var"
    )
}
#[cfg(test)]
mod runtime_template_tests {
    use super::runtime_source;

    #[test]
    fn package_names_are_not_interpreted_as_template_markers() {
        for package in ["__QS_COUNT__", "__QS_PACKAGE__", "recorder"] {
            let source = runtime_source(package, 23).unwrap();
            assert!(source.contains(&format!("package {package}\n")));
            assert!(source.contains("[23]__qs_atomic.Uint32"));
            assert!(!source.contains("QS_SLOT_COUNT"));
        }
    }
}

pub fn runtime_source(package: &str, count: usize) -> anyhow::Result<String> {
    let mut chars = package.chars();
    let letter = |c: char| c == '_' || (c.is_alphabetic() && !c.is_numeric());
    let valid_package = package != "_"
        && !is_go_keyword(package)
        && chars.next().is_some_and(letter)
        && chars.all(|c| letter(c) || is_unicode_decimal_digit(c));
    if count == 0 || !valid_package {
        anyhow::bail!("invalid Go runtime package or site count");
    }
    // Replace fixed template locations before inserting user-controlled text.
    // The defaults keep recorder.go a standalone, testable Go package.
    const SLOT: &str = "[ /* QS_SLOT_COUNT */ 1]";
    const PACKAGE: &str = "package recorder\n";
    anyhow::ensure!(
        RUNTIME.matches(SLOT).count() == 1 && RUNTIME.matches(PACKAGE).count() == 1,
        "invalid Go runtime template"
    );
    let source = RUNTIME.replacen(SLOT, &format!("[{count}]"), 1);
    Ok(source.replacen(PACKAGE, &format!("package {package}\n"), 1))
}

use anyhow::{bail, Context, Result};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub enum SnapshotEntry {
    Tracked(Vec<u8>),
    Generated(Vec<u8>),
    GeneratedAbsent,
}

pub struct WorkerSnapshot {
    worker: PathBuf,
    entries: BTreeMap<PathBuf, SnapshotEntry>,
    kept_for_tests: bool,
}

impl WorkerSnapshot {
    pub fn new(worker: &Path) -> Result<Self> {
        Ok(Self {
            worker: worker.canonicalize()?,
            entries: BTreeMap::new(),
            kept_for_tests: false,
        })
    }
    /// Capture a tracked file before changing it. Never follow a final symlink.
    pub fn capture_tracked(&mut self, path: &Path) -> Result<()> {
        let path = self.checked_path(path)?;
        let relative = path.strip_prefix(&self.worker)?;
        let tracked = std::process::Command::new("git")
            .current_dir(&self.worker)
            .args(["ls-files", "--error-unmatch", "--"])
            .arg(relative)
            .output()?;
        if !tracked.status.success() {
            bail!("snapshot source is not tracked: {}", relative.display());
        }
        let metadata = std::fs::symlink_metadata(&path)?;
        if !metadata.file_type().is_file() {
            bail!("snapshot path is not a regular file");
        }
        if !self.entries.contains_key(&path) {
            self.entries
                .insert(path.clone(), SnapshotEntry::Tracked(std::fs::read(path)?));
        }
        Ok(())
    }
    /// Reserve an absent runtime pathname. Existing files are never overwritten.
    pub fn reserve_generated(&mut self, path: &Path) -> Result<()> {
        let path = self.checked_path(path)?;
        if path.file_name().and_then(|s| s.to_str()) != Some("zz_qs_rt_quicksilver.go") {
            bail!("invalid generated path");
        }
        let relative = path.strip_prefix(&self.worker)?;
        let tracked = std::process::Command::new("git")
            .current_dir(&self.worker)
            .args(["ls-files", "--error-unmatch", "--"])
            .arg(relative)
            .output()?;
        anyhow::ensure!(
            !tracked.status.success(),
            "runtime path is tracked: {}",
            relative.display()
        );
        match std::fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
            Ok(_) => bail!("runtime file already exists: {}", path.display()),
        }
        self.entries.insert(path, SnapshotEntry::GeneratedAbsent);
        Ok(())
    }
    /// Preserve an existing runtime owned by Quicksilver across a failed checkout.
    pub fn capture_generated(&mut self, path: &Path) -> Result<()> {
        let path = self.checked_path(path)?;
        anyhow::ensure!(
            path.file_name().and_then(|s| s.to_str()) == Some("zz_qs_rt_quicksilver.go"),
            "invalid generated path"
        );
        anyhow::ensure!(
            std::fs::symlink_metadata(&path)?.file_type().is_file(),
            "runtime path is not a regular file"
        );
        let contents = std::fs::read(&path)?;
        anyhow::ensure!(
            contents.starts_with(b"// Code generated by quicksilver; DO NOT EDIT.\n"),
            "runtime file is not owned by quicksilver"
        );
        self.entries
            .insert(path, SnapshotEntry::Generated(contents));
        Ok(())
    }
    fn checked_path(&self, path: &Path) -> Result<PathBuf> {
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.worker.join(path)
        };
        let parent = path.parent().context("missing parent")?.canonicalize()?;
        if !parent.starts_with(&self.worker) {
            bail!("snapshot path escapes worker");
        }
        Ok(parent.join(path.file_name().context("missing filename")?))
    }
    pub fn restore(&mut self) -> Result<()> {
        for (path, entry) in &self.entries {
            match entry {
                SnapshotEntry::Tracked(bytes) | SnapshotEntry::Generated(bytes) => {
                    let path = self.checked_path(path)?;
                    match std::fs::symlink_metadata(&path) {
                        Ok(metadata) if metadata.file_type().is_file() => (),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
                        Ok(_) => bail!("snapshot path is not a regular file: {}", path.display()),
                        Err(err) => return Err(err.into()),
                    }
                    std::fs::write(path, bytes)?
                }
                SnapshotEntry::GeneratedAbsent => match std::fs::remove_file(path) {
                    Ok(()) => (),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
                    Err(err) => return Err(err.into()),
                },
            }
        }
        self.entries.clear();
        Ok(())
    }
    pub fn keep_for_tests(&mut self) {
        self.kept_for_tests = true;
    }
}
impl Drop for WorkerSnapshot {
    fn drop(&mut self) {
        if !self.kept_for_tests {
            let _ = self.restore();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoCompilerError {
    pub path: PathBuf,
    pub start: usize,
    pub end: usize,
    pub message: String,
}

/// Resolve compiler locations to exact worker-relative files and UTF-8 byte spans.
pub fn parse_go_compiler_errors(worker: &Path, output: &str) -> Result<Vec<GoCompilerError>> {
    let root = worker.canonicalize()?;
    let mut result = Vec::new();
    for line in output.lines() {
        let mut components = line.splitn(4, ':');
        let (Some(path), Some(row), Some(next)) =
            (components.next(), components.next(), components.next())
        else {
            continue;
        };
        let Ok(row) = row.parse::<usize>() else {
            continue;
        };
        let (col, message) = if let Ok(col) = next.parse::<usize>() {
            (col, components.next().unwrap_or("").trim())
        } else {
            (1, line.splitn(3, ':').nth(2).unwrap_or("").trim())
        };
        if row == 0 || col == 0 {
            continue;
        }
        let path = Path::new(path);
        let joined = if path.is_absolute() {
            path.to_owned()
        } else {
            root.join(path)
        };
        let Ok(canonical) = joined.canonicalize() else {
            continue;
        };
        let Ok(relative) = canonical.strip_prefix(&root) else {
            continue;
        };
        let Ok(source) = std::fs::read_to_string(&canonical) else {
            continue;
        };
        let mut offset = 0;
        let mut selected = None;
        for (index, part) in source.split_inclusive('\n').enumerate() {
            if index + 1 == row {
                selected = Some(part);
                break;
            }
            offset += part.len();
        }
        let Some(part) = selected else { continue };
        let line = part.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        let mut column = (col - 1).min(line.len() - 1);
        while !line.is_char_boundary(column) {
            column -= 1;
        }
        let width = line[column..]
            .chars()
            .next()
            .expect("nonempty line")
            .len_utf8();
        result.push(GoCompilerError {
            path: relative.to_owned(),
            start: offset + column,
            end: offset + column + width,
            message: message.to_owned(),
        });
    }
    Ok(result)
}

/// Check all workspace consumers and batch-probe generated runtime files.
pub fn find_embed_conflicting_packages(
    env: &super::toolchain::ResolvedGoEnv,
    dir: &Path,
    workspace_packages: &[super::toolchain::GoPackage],
    candidates: &BTreeMap<String, Vec<PathBuf>>,
    tags: &[String],
    race: bool,
    mod_mode: &str,
) -> Result<std::collections::BTreeSet<String>> {
    use std::collections::BTreeSet;
    let mut conflicts = BTreeSet::new();
    let mut paths = BTreeMap::new();
    let mut safety = WorkerSnapshot::new(&env.root)?;
    for (name, files) in candidates {
        let package = workspace_packages
            .iter()
            .find(|p| &p.import_path == name)
            .context("missing candidate Go package")?;
        let runtime = Path::new(&package.dir).join("zz_qs_rt_quicksilver.go");
        safety.reserve_generated(&runtime)?;
        for file in files {
            let file = if file.is_absolute() {
                file.clone()
            } else {
                env.root.join(file)
            };
            paths.insert(file.canonicalize()?, name.clone());
        }
    }
    // Reservations do not create files. Drop only after validation.
    safety.restore()?;
    for pkg in workspace_packages {
        for file in pkg
            .embed_files
            .iter()
            .chain(&pkg.test_embed_files)
            .chain(&pkg.x_test_embed_files)
        {
            let path = Path::new(&pkg.dir).join(file).canonicalize()?;
            if let Some(owner) = paths.get(&path) {
                conflicts.insert(owner.clone());
            }
        }
    }
    let embedding: Vec<_> = workspace_packages
        .iter()
        .filter(|p| {
            !p.embed_patterns.is_empty()
                || !p.test_embed_patterns.is_empty()
                || !p.x_test_embed_patterns.is_empty()
        })
        .collect();
    let pending: Vec<_> = workspace_packages
        .iter()
        .filter(|p| {
            candidates.contains_key(&p.import_path)
                && !conflicts.contains(&p.import_path)
                && embedding
                    .iter()
                    .any(|e| Path::new(&p.dir).starts_with(&e.dir))
        })
        .collect();
    if pending.is_empty() {
        return Ok(conflicts);
    }
    let probe = |packages: &[&super::toolchain::GoPackage]| -> Result<BTreeSet<String>> {
        let mut snapshot = WorkerSnapshot::new(&env.root)?;
        let mut generated = BTreeMap::new();
        for pkg in packages {
            let path = Path::new(&pkg.dir).join("zz_qs_rt_quicksilver.go");
            snapshot.reserve_generated(&path)?;
            std::fs::write(&path, runtime_source(&pkg.name, 1)?)?;
            generated.insert(path, pkg.import_path.clone());
        }
        let result = env.load_packages(dir, &["./...".into()], tags, race, mod_mode);
        snapshot.restore()?;
        let loaded = result?;
        let mut found = BTreeSet::new();
        for pkg in loaded {
            for file in pkg
                .embed_files
                .iter()
                .chain(&pkg.test_embed_files)
                .chain(&pkg.x_test_embed_files)
            {
                if let Some(owner) = generated.get(&Path::new(&pkg.dir).join(file)) {
                    found.insert(owner.clone());
                }
            }
        }
        Ok(found)
    };
    match probe(&pending) {
        Ok(found) => conflicts.extend(found),
        Err(err) => {
            let msg = format!("{err:#}");
            if !is_embed_error(&msg) {
                return Err(err);
            }
            if pending.len() == 1 {
                conflicts.insert(pending[0].import_path.clone());
            } else {
                for pkg in pending {
                    match probe(&[pkg]) {
                        Ok(found) => conflicts.extend(found),
                        Err(err) => {
                            let msg = format!("{err:#}");
                            if is_embed_error(&msg) {
                                conflicts.insert(pkg.import_path.clone());
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(conflicts)
}

fn is_embed_error(message: &str) -> bool {
    message.contains("cannot embed")
        || message.contains("go:embed")
        || (message.contains("pattern ") && message.contains("no matching files found"))
}

/// Verify existing embedded inputs and probe the package graph with the runtime
/// present. The snapshot removes the runtime on both success and error.
pub struct EmbedProbe<'a> {
    pub dir: &'a Path,
    pub patterns: &'a [String],
    pub tags: &'a [String],
    pub race: bool,
    pub mod_mode: &'a str,
    pub generated: &'a [(&'a Path, &'a str, usize)],
    pub mutated: &'a [PathBuf],
}
pub fn verify_embed_compatibility(
    env: &super::toolchain::ResolvedGoEnv,
    probe: &EmbedProbe<'_>,
) -> Result<()> {
    let EmbedProbe {
        dir,
        patterns,
        tags,
        race,
        mod_mode,
        generated,
        mutated,
    } = *probe;
    let before = env.load_packages(dir, patterns, tags, race, mod_mode)?;
    let mutated = mutated
        .iter()
        .map(|p| {
            let path = if p.is_absolute() {
                p.clone()
            } else {
                env.root.join(p)
            };
            path.canonicalize()
                .with_context(|| format!("mutated file {}", path.display()))
        })
        .collect::<Result<std::collections::BTreeSet<_>>>()?;
    for pkg in &before {
        for file in pkg
            .embed_files
            .iter()
            .chain(&pkg.test_embed_files)
            .chain(&pkg.x_test_embed_files)
        {
            let path = Path::new(&pkg.dir).join(file).canonicalize()?;
            if mutated.contains(&path) {
                bail!("{} conflicts with //go:embed", pkg.import_path);
            }
        }
    }
    let mut snapshot = WorkerSnapshot::new(&env.root)?;
    for (path, name, count) in generated {
        snapshot.reserve_generated(path)?;
        let actual = if path.is_absolute() {
            path.to_path_buf()
        } else {
            env.root.join(path)
        };
        std::fs::write(actual, runtime_source(name, *count)?)?;
    }
    let after = env
        .load_packages(dir, patterns, tags, race, mod_mode)
        .context("generated runtime conflicts with //go:embed")?;
    type EmbedSets = BTreeMap<String, (Vec<String>, Vec<String>, Vec<String>)>;
    let embedded = |packages: &[super::toolchain::GoPackage]| -> EmbedSets {
        packages
            .iter()
            .map(|p| {
                (
                    p.import_path.clone(),
                    (
                        p.embed_files.clone(),
                        p.test_embed_files.clone(),
                        p.x_test_embed_files.clone(),
                    ),
                )
            })
            .collect()
    };
    let before = embedded(&before);
    let after = embedded(&after);
    if before
        .iter()
        .any(|(package, files)| after.get(package) != Some(files))
    {
        bail!("generated runtime conflicts with //go:embed");
    }
    snapshot.restore()?;
    Ok(())
}

/// Compile a physical mutant in isolation; always restore the original files.
pub fn verify_physical_variant(
    env: &super::toolchain::ResolvedGoEnv,
    dir: &Path,
    package: &str,
    edits: &[(PathBuf, Vec<u8>)],
    attempt: &Path,
) -> Result<bool> {
    verify_physical_variant_with_config(env, dir, package, edits, attempt, None)
}

pub fn verify_physical_variant_with_config(
    env: &super::toolchain::ResolvedGoEnv,
    dir: &Path,
    package: &str,
    edits: &[(PathBuf, Vec<u8>)],
    attempt: &Path,
    config: Option<&crate::lang::GoConfig>,
) -> Result<bool> {
    let mut snapshot = WorkerSnapshot::new(&env.root)?;
    for (path, body) in edits {
        snapshot.capture_tracked(path)?;
        let actual = if path.is_absolute() {
            path.clone()
        } else {
            env.root.join(path)
        };
        std::fs::write(actual, body)?;
    }
    let output_path = if cfg!(unix) {
        PathBuf::from("/dev/null")
    } else {
        attempt.join("discard.exe")
    };
    let mut command = env.command(dir);
    command.arg("build");
    if let Some(cfg) = config {
        command.arg(format!("-mod={}", env.mod_mode(cfg)));
        if cfg.race {
            command.arg("-race");
        }
        if !cfg.tags.is_empty() {
            command.arg(format!("-tags={}", cfg.tags.join(",")));
        }
    }
    let result = command.arg("-o").arg(output_path).arg(package).output();
    snapshot.restore()?;
    Ok(result
        .context("failed to invoke Go for physical variant")?
        .status
        .success())
}

#[derive(Clone, Debug)]
pub struct IsolationVariant {
    pub mutant_id: String,
    pub call: std::ops::Range<usize>,
    pub helper: std::ops::Range<usize>,
}
#[derive(Clone, Debug)]
pub struct IsolationSite {
    pub site_id: u32,
    pub package: String,
    pub path: PathBuf,
    pub slot: usize,
    pub variants: Vec<IsolationVariant>,
}
#[derive(Debug)]
pub struct IsolationResult {
    pub sites: Vec<IsolationSite>,
    pub unviable: Vec<String>,
    pub interactions: Vec<Vec<String>>,
    pub dropped_sites: Vec<u32>,
}

/// Keep identity sites, re-number package-local slots, and ask the caller to
/// render and compile each candidate. A mutant ID may occur at multiple sites.
pub fn isolate_go_schema<F>(sites: &[IsolationSite], mut compiles: F) -> Result<IsolationResult>
where
    F: FnMut(&[IsolationSite]) -> Result<bool>,
{
    Ok(isolate_go_schema_with_artifact(sites, |s| Ok(compiles(s)?.then_some(())))?.0)
}

pub fn isolate_go_schema_with_artifact<T, F>(
    sites: &[IsolationSite],
    mut build: F,
) -> Result<(IsolationResult, Option<T>)>
where
    F: FnMut(&[IsolationSite]) -> Result<Option<T>>,
{
    use std::collections::{BTreeMap, BTreeSet};
    type Ids = BTreeSet<String>;
    fn selected(sites: &[IsolationSite], ids: &Ids) -> Vec<IsolationSite> {
        let mut slots = BTreeMap::<String, usize>::new();
        sites
            .iter()
            .cloned()
            .map(|mut s| {
                s.variants.retain(|v| ids.contains(&v.mutant_id));
                let slot = slots.entry(s.package.clone()).or_default();
                s.slot = *slot;
                *slot += 1;
                s
            })
            .collect()
    }
    fn key(sites: &[IsolationSite], ids: &Ids) -> (Vec<u32>, Ids) {
        (sites.iter().map(|s| s.site_id).collect(), ids.clone())
    }
    fn attempt<T, F: FnMut(&[IsolationSite]) -> Result<Option<T>>>(
        sites: &[IsolationSite],
        ids: &Ids,
        last: &mut Option<(Vec<u32>, Ids, T)>,
        build: &mut F,
    ) -> Result<bool> {
        drop(last.take());
        if let Some(artifact) = build(&selected(sites, ids))? {
            let (s, i) = key(sites, ids);
            *last = Some((s, i, artifact));
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn matching<T>(
        sites: &[IsolationSite],
        ids: &Ids,
        last: &mut Option<(Vec<u32>, Ids, T)>,
    ) -> Option<T> {
        if last
            .as_ref()
            .is_some_and(|(s, i, _)| (s, i) == (&key(sites, ids).0, ids))
        {
            last.take().map(|x| x.2)
        } else {
            None
        }
    }
    fn bisect_sites<T, F: FnMut(&[IsolationSite]) -> Result<Option<T>>>(
        sites: &[IsolationSite],
        failed: bool,
        last: &mut Option<(Vec<u32>, Ids, T)>,
        build: &mut F,
        good: &mut Vec<IsolationSite>,
        dropped: &mut Vec<u32>,
    ) -> Result<()> {
        if sites.is_empty() {
            return Ok(());
        }
        if !failed && attempt(sites, &Ids::new(), last, build)? {
            good.extend_from_slice(sites);
        } else if sites.len() == 1 {
            dropped.push(sites[0].site_id);
        } else {
            let mid = sites.len() / 2;
            bisect_sites(&sites[..mid], false, last, build, good, dropped)?;
            bisect_sites(&sites[mid..], false, last, build, good, dropped)?;
        }
        Ok(())
    }
    fn bisect<T, F: FnMut(&[IsolationSite]) -> Result<Option<T>>>(
        sites: &[IsolationSite],
        ids: &[String],
        failed: bool,
        last: &mut Option<(Vec<u32>, Ids, T)>,
        build: &mut F,
        good: &mut Ids,
        bad: &mut Vec<String>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        if !failed && attempt(sites, &ids.iter().cloned().collect(), last, build)? {
            good.extend(ids.iter().cloned());
        } else if ids.len() == 1 {
            bad.push(ids[0].clone());
        } else {
            let mid = ids.len() / 2;
            bisect(sites, &ids[..mid], false, last, build, good, bad)?;
            bisect(sites, &ids[mid..], false, last, build, good, bad)?;
        }
        Ok(())
    }
    let all: Ids = sites
        .iter()
        .flat_map(|s| s.variants.iter().map(|v| v.mutant_id.clone()))
        .collect();
    let none = Ids::new();
    let mut retained = sites.to_vec();
    let mut dropped = Vec::new();
    let mut last = None;
    if attempt(&retained, &all, &mut last, &mut build)? {
        return Ok((
            IsolationResult {
                sites: selected(&retained, &all),
                unviable: vec![],
                interactions: vec![],
                dropped_sites: dropped,
            },
            last.map(|x| x.2),
        ));
    }
    if all.is_empty() || !attempt(&retained, &none, &mut last, &mut build)? {
        let mut good_sites = Vec::new();
        bisect_sites(
            &retained,
            true,
            &mut last,
            &mut build,
            &mut good_sites,
            &mut dropped,
        )?;
        retained = good_sites;
        if matching(&retained, &none, &mut last)
            .map(|a| {
                last = Some((key(&retained, &none).0, none.clone(), a));
            })
            .is_none()
            && !attempt(&retained, &none, &mut last, &mut build)?
        {
            let interactions = vec![retained
                .iter()
                .map(|s| format!("identity:{}", s.site_id))
                .collect()];
            return Ok((
                IsolationResult {
                    sites: selected(&retained, &none),
                    unviable: vec![],
                    interactions,
                    dropped_sites: dropped,
                },
                None,
            ));
        }
    }
    if all.is_empty() {
        let artifact = matching(&retained, &none, &mut last);
        return Ok((
            IsolationResult {
                sites: selected(&retained, &none),
                unviable: vec![],
                interactions: vec![],
                dropped_sites: dropped,
            },
            artifact,
        ));
    }
    let ids: Vec<_> = retained
        .iter()
        .flat_map(|s| s.variants.iter().map(|v| v.mutant_id.clone()))
        .collect::<Ids>()
        .into_iter()
        .collect();
    let mut good = Ids::new();
    let mut bad = Vec::new();
    bisect(
        &retained,
        &ids,
        dropped.is_empty(),
        &mut last,
        &mut build,
        &mut good,
        &mut bad,
    )?;
    let mut interactions = Vec::new();
    let mut artifact = matching(&retained, &good, &mut last);
    if artifact.is_none()
        && !(good == all && dropped.is_empty())
        && !attempt(&retained, &good, &mut last, &mut build)?
        && good.is_empty()
    {
        return Ok((
            IsolationResult {
                sites: selected(&retained, &good),
                unviable: bad,
                interactions: vec![vec![]],
                dropped_sites: dropped,
            },
            None,
        ));
    }
    if artifact.is_none() {
        artifact = matching(&retained, &good, &mut last);
    }
    if !good.is_empty() && artifact.is_none() {
        let mut failing = good.clone();
        for id in &good {
            let mut rest = failing.clone();
            rest.remove(id);
            if !rest.is_empty() && !attempt(&retained, &rest, &mut last, &mut build)? {
                failing = rest;
            }
        }
        interactions.push(failing.into_iter().collect());
    }
    Ok((
        IsolationResult {
            sites: selected(&retained, &good),
            unviable: bad,
            interactions,
            dropped_sites: dropped,
        },
        artifact,
    ))
}

/// Match a diagnostic to either generated span without path suffix matching.
pub fn variants_at_error<'a>(sites: &'a [IsolationSite], error: &GoCompilerError) -> Vec<&'a str> {
    sites
        .iter()
        .filter(|s| s.path == error.path)
        .flat_map(|s| &s.variants)
        .filter(|v| {
            let hit = |r: &std::ops::Range<usize>| r.start < error.end && error.start < r.end;
            hit(&v.call) || hit(&v.helper)
        })
        .map(|v| v.mutant_id.as_str())
        .collect()
}

/// Refuse a populated schema if the caller's clean test gate no longer passes.
/// This is necessary even for one variant: a new global-initializer dependency
/// can reorder package initialization while no mutant is active.
pub fn verify_populated_null_gate<F>(run_clean_tests: F) -> Result<()>
where
    F: FnOnce() -> Result<bool>,
{
    if !run_clean_tests()? {
        bail!("populated Go schema changes clean-test behavior");
    }
    Ok(())
}

/// Isolate compile failures, then require the populated schema to pass the
/// caller's clean-test gate before publishing it.
pub fn isolate_go_schema_with_null_gate<C, G>(
    sites: &[IsolationSite],
    compiles: C,
    mut clean_gate: G,
) -> Result<IsolationResult>
where
    C: FnMut(&[IsolationSite]) -> Result<bool>,
    G: FnMut(&[IsolationSite]) -> Result<bool>,
{
    let result = isolate_go_schema(sites, compiles)?;
    if result.interactions.is_empty() {
        verify_populated_null_gate(|| clean_gate(&result.sites))?;
    }
    Ok(result)
}

/// A rendered built-in schema and its reversible worker changes. Keep the
/// snapshot alive until every test using the rendered files has completed.
pub struct BuiltinSchema {
    pub snapshot: WorkerSnapshot,
    pub sites: Vec<IsolationSite>,
    pub runtime_targets: Vec<crate::lang::GoRuntimeTarget>,
}

/// Built-ins assign only to the helper's result variables.
pub type BuiltinSite = crate::schema::Site<Vec<String>>;

pub fn build_go_sites(mutants: &[super::discover::GoDiscoveredMutant]) -> Result<Vec<BuiltinSite>> {
    crate::schema::group_sites(
        mutants
            .iter()
            .map(|m| (&m.mutant, m.builtin_assignments.clone())),
    )
}

/// Render result-only Go variants into a disposable worker. Original imports
/// remain present because built-ins are abstract substitutions.
pub fn render_builtin_schema(
    worker: &Path,
    module: &Path,
    helper: &super::helper::GoHelper,
    packages: &[super::toolchain::GoPackage],
    scan: &super::helper::ScanResponse,
    sites: &[BuiltinSite],
) -> Result<BuiltinSchema> {
    use super::helper::{GoSiteRequest, GoVariantRequest, RenderSchemaRequest};
    use std::collections::BTreeMap;
    let mut snapshot = WorkerSnapshot::new(worker)?;
    let mut slots = BTreeMap::<String, usize>::new();
    let mut files = BTreeMap::<String, Vec<(&BuiltinSite, usize)>>::new();
    for site in sites {
        let slot = slots.entry(site.package.clone()).or_default();
        files
            .entry(site.path.clone())
            .or_default()
            .push((site, *slot));
        *slot += 1;
    }
    let mut runtime_targets = Vec::new();
    for (package, count) in &slots {
        let pkg = packages
            .iter()
            .find(|p| &p.import_path == package)
            .context("missing Go package for schema")?;
        let dir = Path::new(&pkg.dir);
        let file = dir.join("zz_qs_rt_quicksilver.go");
        snapshot.reserve_generated(&file)?;
        std::fs::write(&file, runtime_source(&pkg.name, *count)?)?;
        runtime_targets.push(crate::lang::GoRuntimeTarget {
            import_path: package.clone(),
            generated_rel_path: crate::util::rel_slash(file.strip_prefix(module)?),
        });
    }
    let mut isolated = Vec::new();
    for (rel, entries) in files {
        let path = module.join(&rel);
        snapshot.capture_tracked(&path)?;
        let contents = std::fs::read(&path)?;
        let package = &entries[0].0.package;
        let mut request = RenderSchemaRequest {
            workspace_root: module.to_path_buf(),
            rel_path: rel.clone().into(),
            package_files: Vec::new(),
            import_names: scan.import_names.clone(),
            package_generic_types: scan
                .package_generic_types
                .get(package)
                .cloned()
                .unwrap_or_default(),
            clean_sha256: crate::util::sha256_bytes(&contents),
            package_symbols: scan
                .package_symbols
                .get(package)
                .cloned()
                .unwrap_or_default(),
            package_shadowed_predeclared: scan
                .shadowed_predeclared
                .get(package)
                .cloned()
                .unwrap_or_default(),
            ..Default::default()
        };
        for (site, slot) in &entries {
            let mut variants = Vec::new();
            for variant in &site.variants {
                variants.push(GoVariantRequest {
                    index: variant.index.try_into()?,
                    mutant_id: variant.mutant_id.clone(),
                    kind: "builtin_result".into(),
                    assignments: variant.payload.clone(),
                    ..Default::default()
                });
            }
            request.sites.push(GoSiteRequest {
                site_id: site.site_id,
                slot: *slot,
                fqn: site.fqn.clone(),
                body_start_byte: site.body_start_byte,
                body_end_byte: site.body_end_byte,
                identity_variant: Some(site.identity_variant.try_into()?),
                variants,
            });
        }
        let result = helper.render_file_schema(&request)?;
        if let Some(rejected) = result.rejected_variants.first() {
            bail!(
                "Go variant rejected {}: {}",
                rejected.mutant_id,
                rejected.reason
            );
        }
        for entry in result.applied_sites {
            let (site, slot) = entries
                .iter()
                .find(|(s, _)| s.site_id == entry.site_id)
                .context("unexpected rendered Go site")?;
            isolated.push(IsolationSite {
                site_id: site.site_id,
                package: site.package.clone(),
                path: rel.clone().into(),
                slot: *slot,
                variants: entry
                    .variants
                    .into_iter()
                    .map(|v| IsolationVariant {
                        mutant_id: v.mutant_id,
                        call: v.call_start..v.call_end,
                        helper: v.helper_start..v.helper_end,
                    })
                    .collect(),
            });
        }
        std::fs::write(path, result.patched_source)?;
    }
    Ok(BuiltinSchema {
        snapshot,
        sites: isolated,
        runtime_targets,
    })
}

#[cfg(test)]
mod package_identifier_tests {
    #[test]
    fn accepts_unicode_and_rejects_invalid_names() {
        for name in [
            "café",
            "_hello",
            "p9",
            "p١",
            "codec٢",
            "p९",
            "pkg০",
            "日本語",
        ] {
            assert!(super::runtime_source(name, 1).is_ok(), "{name}");
        }
        for name in [
            "",
            "_",
            "9foo",
            "١foo",
            "Ⅻfoo",
            "func",
            "bad name",
            "p²",
            "p; panic()",
        ] {
            assert!(super::runtime_source(name, 1).is_err(), "{name}");
        }
    }
}
