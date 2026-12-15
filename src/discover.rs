//! Shared discovery utilities and compatibility exports for Rust discovery.

pub use crate::lang::rust::discover::{
    classify_return, classify_type, discover, discover_in_diff, kind_is_schema_prefiltered,
    mutants_from_snippet, returns_opaque, scaffolding, scan_workspace, scan_workspace_with_tests,
    DiscoverFilter, FnDecl, ReturnKind, TestLines,
};
use crate::types::Mutant;
use crate::util::hex;
use anyhow::{bail, Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

/// Two functions in one file can share an fqn (`impl Display for Version`
/// and `impl Debug for Version` both give `semver.Version.fmt`). Their
/// mutants then hash to one id, and the executor, which finds a mutant's
/// schema site by id, gives one mutant the other's verdict. The first in
/// source order keeps the plain id, so existing state stays valid; later
/// ones hash in their ordinal, which is stable when lines shift.
pub fn disambiguate_ids(mutants: &mut [Mutant]) {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for m in mutants.iter_mut() {
        let n = seen.entry(m.id.clone()).or_insert(0);
        if *n > 0 {
            m.id = mutant_id(
                &m.package,
                &m.path,
                &m.fqn,
                &format!("{}\0#{}", m.replacement, n),
            );
        }
        *n += 1;
    }
}

pub fn mutant_id(package: &str, path: &str, fqn: &str, replacement: &str) -> String {
    let mut h = Sha256::new();
    h.update(package.as_bytes());
    h.update([0]);
    h.update(path.as_bytes());
    h.update([0]);
    h.update(fqn.as_bytes());
    h.update([0]);
    h.update(replacement.as_bytes());
    hex(&h.finalize())[..16].to_string()
}

pub(crate) fn file_globset(patterns: &[String]) -> Result<Option<GlobSet>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        b.add(Glob::new(p).with_context(|| format!("invalid glob {p}"))?);
    }
    Ok(Some(b.build()?))
}

/// Which functions a diff selects: per changed file, the lines of the
/// checked-out version that `git diff -U0` touches. A function is selected
/// when its line range overlaps one of them, as cargo-mutants does.
pub(crate) struct DiffSelection(BTreeMap<String, Vec<Hunk>>);

/// One hunk of a `-U0` diff on the new side, in 1-based lines.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Hunk {
    /// Lines `first..=last` were added or changed.
    Lines(usize, usize),
    /// Lines were only removed, between line `after` and the next one.
    RemovedAfter(usize),
}

impl Hunk {
    fn overlaps(self, start_line: usize, end_line: usize) -> bool {
        match self {
            Hunk::Lines(first, last) => first <= end_line && start_line <= last,
            Hunk::RemovedAfter(after) => start_line <= after && after < end_line,
        }
    }
}

impl DiffSelection {
    pub(crate) fn touches_file(&self, rel: &str) -> bool {
        self.0.contains_key(rel.trim_start_matches("./"))
    }

    pub(crate) fn selects(&self, rel: &str, start_line: usize, end_line: usize) -> bool {
        self.0
            .get(rel.trim_start_matches("./"))
            .is_some_and(|hunks| hunks.iter().any(|h| h.overlaps(start_line, end_line)))
    }
}

pub(crate) fn diff_lines(root: &Path, spec: &str) -> Result<DiffSelection> {
    Ok(DiffSelection(git_diff_lines(root, spec)?))
}

/// The lines a diff touches in the checked-out files. The diff's target
/// must be what is checked out, or its line numbers would describe other
/// text.
fn git_diff_lines(root: &Path, spec: &str) -> Result<BTreeMap<String, Vec<Hunk>>> {
    let target = spec.split_once("...").map(|(_, target)| target);
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "core.quotePath=false",
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            "--no-relative",
            spec,
        ])
        .current_dir(root)
        .output()
        .context("git diff")?;
    if !out.status.success() {
        bail!(
            "git diff {spec} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let prefix = crate::worktree::repo_of(root)?.prefix;
    let files: BTreeMap<_, _> = parse_unified_zero(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .map(|(path, hunks)| Ok((crate::worktree::workspace_path(&prefix, &path)?, hunks)))
        .collect::<Result<_>>()?;
    if let Some(target) = target {
        if !files.is_empty() {
            let same = std::process::Command::new("git")
                .args(["diff", "--quiet", target, "--"])
                .args(files.keys())
                .current_dir(root)
                .status()
                .context("git diff --quiet")?;
            if !same.success() {
                bail!(
                    "--in-diff {spec}: {target} is not what is checked out in {}; check it out first",
                    root.display()
                );
            }
        }
    }
    Ok(files)
}

/// Parse `git diff -U0` output into new-side hunks per file. Deleted files
/// are left out: nothing in them can be mutated.
fn parse_unified_zero(diff: &str) -> BTreeMap<String, Vec<Hunk>> {
    let mut files: BTreeMap<String, Vec<Hunk>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in diff.lines() {
        if let Some(path) = line.strip_prefix("+++ ") {
            let path = path.trim_end_matches('\t');
            current = path.strip_prefix("b/").map(str::to_string);
            continue;
        }
        let Some(header) = line.strip_prefix("@@ ") else {
            continue;
        };
        let Some(file) = &current else { continue };
        let Some(new_side) = header.split_whitespace().find(|w| w.starts_with('+')) else {
            continue;
        };
        let mut parts = new_side[1..].splitn(2, ',');
        let Some(start) = parts.next().and_then(|n| n.parse::<usize>().ok()) else {
            continue;
        };
        let count = parts
            .next()
            .map_or(Some(1), |n| n.parse::<usize>().ok())
            .unwrap_or(1);
        let hunk = if count == 0 {
            Hunk::RemovedAfter(start)
        } else {
            Hunk::Lines(start, start + count - 1)
        };
        files.entry(file.clone()).or_default().push(hunk);
    }
    files
}

pub fn apply_mutant(root: &Path, mutant: &Mutant) -> Result<Vec<u8>> {
    let path = root.join(&mutant.path);
    let original = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let mut text = String::from_utf8(original.clone()).context("source is not utf-8")?;
    if mutant.body_end_byte > text.len() || mutant.body_start_byte > mutant.body_end_byte {
        anyhow::bail!("mutant body range out of date for {}", mutant.path);
    }
    text.replace_range(
        mutant.body_start_byte..mutant.body_end_byte,
        &mutant.replacement,
    );
    std::fs::write(&path, text.as_bytes())?;
    Ok(original)
}

pub fn restore_file(root: &Path, mutant: &Mutant, original: &[u8]) -> Result<()> {
    std::fs::write(root.join(&mutant.path), original)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_zero_diff_gives_new_side_hunks_per_file() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\n\
--- a/src/a.rs\n\
+++ b/src/a.rs\n\
@@ -3 +3 @@ fn a() {\n\
-    1\n\
+    2\n\
@@ -10,2 +11,0 @@\n\
-gone\n\
-gone\n\
@@ -20,0 +20,3 @@\n\
+new\n\
diff --git a/src/b.rs b/src/b.rs\n\
new file mode 100644\n\
--- /dev/null\n\
+++ b/src/b.rs\n\
@@ -0,0 +1,4 @@\n\
+fn b() {}\n\
diff --git a/src/c.rs b/src/c.rs\n\
deleted file mode 100644\n\
--- a/src/c.rs\n\
+++ /dev/null\n\
@@ -1,2 +0,0 @@\n\
-fn c() {}\n";
        let files = parse_unified_zero(diff);
        assert_eq!(
            files.get("src/a.rs").unwrap(),
            &vec![
                Hunk::Lines(3, 3),
                Hunk::RemovedAfter(11),
                Hunk::Lines(20, 22)
            ]
        );
        assert_eq!(files.get("src/b.rs").unwrap(), &vec![Hunk::Lines(1, 4)]);
        assert!(
            !files.contains_key("src/c.rs"),
            "deleted files have nothing to mutate"
        );
    }

    #[test]
    fn a_function_is_selected_when_a_hunk_touches_its_lines() {
        // A function on lines 10..=20.
        assert!(Hunk::Lines(10, 10).overlaps(10, 20));
        assert!(Hunk::Lines(20, 25).overlaps(10, 20));
        assert!(Hunk::Lines(5, 30).overlaps(10, 20));
        assert!(!Hunk::Lines(21, 22).overlaps(10, 20));
        assert!(!Hunk::Lines(1, 9).overlaps(10, 20));
        // Lines removed from inside the body.
        assert!(Hunk::RemovedAfter(10).overlaps(10, 20));
        assert!(Hunk::RemovedAfter(19).overlaps(10, 20));
        // Lines removed just before or just after it.
        assert!(!Hunk::RemovedAfter(9).overlaps(10, 20));
        assert!(!Hunk::RemovedAfter(20).overlaps(10, 20));
    }

    #[test]
    fn same_fqn_twice_in_a_file_gets_distinct_ids() {
        let m = |start: usize| crate::types::Mutant {
            id: mutant_id(
                "semver",
                "src/display.rs",
                "semver.Version.fmt",
                "{ Ok(Default::default()) }",
            ),
            package: "semver".into(),
            path: "src/display.rs".into(),
            fqn: "semver.Version.fmt".into(),
            start_byte: start,
            end_byte: start + 10,
            start_line: 1,
            end_line: 2,
            body_start_byte: start,
            body_end_byte: start + 10,
            replacement: "{ Ok(Default::default()) }".into(),
            return_kind: "result".into(),
        };
        let mut ms = vec![m(100), m(900)];
        let first = ms[0].id.clone();
        disambiguate_ids(&mut ms);
        assert_eq!(ms[0].id, first, "first keeps its id");
        assert_ne!(ms[0].id, ms[1].id);
    }
}
