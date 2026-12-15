//! Mutant schemata: insert a dispatch prologue, leave the original body intact.
//!
//! Insertion (not wrapping the body in a `match`) is load-bearing: moving a
//! body into a match arm can change drop order and NLL on the unmutated path.

use super::discover::kind_is_schema_prefiltered;
use crate::schema::group_sites;
pub use crate::schema::{Site, SiteVariant};
use crate::types::Mutant;
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

pub const QS_RT_SRC: &str = r#"
#[doc(hidden)]
#[allow(dead_code)]
pub mod __qs_rt {
    use std::sync::LazyLock;
    static ACTIVE: LazyLock<Vec<(u32, u32)>> = LazyLock::new(|| {
        fn number(s: &str) -> Option<u32> {
            s.strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .map(|digits| u32::from_str_radix(digits, 16).ok())
                .unwrap_or_else(|| s.parse().ok())
        }
        let mut active: Vec<(u32, u32)> = std::env::var("QS_MUTANT")
            .ok()
            .into_iter()
            .flat_map(|value| {
                value.split(';').filter_map(|entry| {
                    let (site, variant) = entry.split_once(':')?;
                    Some((number(site)?, number(variant)?))
                }).collect::<Vec<_>>()
            })
            .collect();
        active.sort_unstable_by_key(|&(site, _)| site);
        active.dedup_by_key(|entry| entry.0);
        active
    });
    // QS_RECORD_SITES=<file>: append each site id the first time this
    // process enters it. QS creates the file; children inherit the variable
    // and append to the same file, one write per line.
    struct Recorder {
        seen: std::sync::Mutex<std::collections::HashSet<u32>>,
        file: std::sync::Mutex<std::fs::File>,
    }
    static RECORD: LazyLock<Option<Recorder>> = LazyLock::new(|| {
        let path = std::env::var_os("QS_RECORD_SITES")?;
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap_or_else(|err| panic!("QS_RECORD_SITES {path:?}: {err}"));
        Some(Recorder {
            seen: std::sync::Mutex::new(std::collections::HashSet::new()),
            file: std::sync::Mutex::new(file),
        })
    });
    thread_local! {
        static LOCAL: std::cell::RefCell<std::collections::HashSet<u32>> =
            std::cell::RefCell::new(std::collections::HashSet::new());
    }
    #[cold]
    fn record(recorder: &Recorder, site: u32) {
        let fresh = LOCAL
            .try_with(|local| local.borrow_mut().insert(site))
            .unwrap_or(true);
        if !fresh {
            return;
        }
        let first = match recorder.seen.lock() {
            Ok(mut seen) => seen.insert(site),
            Err(poisoned) => poisoned.into_inner().insert(site),
        };
        if first {
            use std::io::Write;
            let line = format!("{site}\n");
            let mut file = match recorder.file.lock() {
                Ok(file) => file,
                Err(poisoned) => poisoned.into_inner(),
            };
            let _ = file.write_all(line.as_bytes());
        }
    }
    // The runtime allocates and reads the environment. A site reached from
    // that work, such as the methods of a #[global_allocator], must not
    // re-enter it: a nested force of RECORD or ACTIVE waits on its own Once
    // forever. A nested call reports no mutant and records nothing. The flag
    // is a const thread-local, so reading it allocates nothing.
    thread_local! {
        static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    struct Busy;
    impl Drop for Busy {
        fn drop(&mut self) {
            let _ = BUSY.try_with(|busy| busy.set(false));
        }
    }
    #[inline(always)]
    pub fn active(site: u32) -> Option<u32> {
        // Thread-locals are gone during thread teardown: report no mutant.
        if !BUSY.try_with(|busy| !busy.replace(true)).unwrap_or(false) {
            return None;
        }
        let _busy = Busy;
        if let Some(recorder) = RECORD.as_ref() {
            record(recorder, site);
        }
        ACTIVE
            .binary_search_by_key(&site, |&(active, _)| active)
            .ok()
            .map(|index| ACTIVE[index].1)
    }
}
"#;

pub fn replacement_to_return(repl: &str) -> String {
    let inner = repl.trim();
    let inner = inner
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(inner)
        .trim();
    if inner.is_empty() {
        "return".to_string()
    } else {
        format!("return {inner}")
    }
}

/// Group mutants into sites. Pre-filtered kinds (`ref`, `impl_trait`, `dyn`)
/// are returned separately and never injected.
pub fn build_sites(mutants: &[Mutant]) -> Result<(Vec<Site>, Vec<Mutant>)> {
    let mut prefiltered = Vec::new();
    let sites = group_sites(mutants.iter().filter_map(|m| {
        if kind_is_schema_prefiltered(&m.return_kind) {
            prefiltered.push(m.clone());
            None
        } else {
            Some((m, replacement_to_return(&m.replacement)))
        }
    }))?;
    Ok((sites, prefiltered))
}

pub fn render_prologue(site: &Site) -> String {
    render_prologue_with_ranges(site).0
}

pub fn render_prologue_with_ranges(site: &Site) -> (String, Vec<(u32, String, usize, usize)>) {
    let mut s = format!(" match crate::__qs_rt::active({:#010x}) {{ ", site.site_id);
    let mut ranges = Vec::new();
    for v in &site.variants {
        let return_stmt = &v.payload;
        let arm = format!(
            "::core::option::Option::Some({}) => {}, ",
            v.index, return_stmt
        );
        let start = s.len();
        s.push_str(&arm);
        ranges.push((v.index, v.mutant_id.clone(), start, s.len()));
    }
    s.push_str(&format!(
        "::core::option::Option::Some({}) => {{}}, ",
        site.identity_variant
    ));
    s.push_str("_ => {} } ");
    (s, ranges)
}

#[derive(Debug, Clone)]
pub struct AppliedVariant {
    pub site_id: u32,
    pub variant: u32,
    pub mutant_id: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone)]
pub struct AppliedSite {
    pub site_id: u32,
    pub path: String,
    pub prologue_start: usize,
    pub prologue_end: usize,
    pub fn_start: usize,
    pub fn_end: usize,
    pub variants: Vec<AppliedVariant>,
}

/// Where a prologue goes in the body that opens at `open_brace`: after the
/// `{` and after any inner attributes (`#![allow(...)]`) that start the
/// body, because Rust accepts inner attributes only before the first
/// statement. Comments and whitespace between them are skipped too.
pub fn prologue_insert_at(src: &str, open_brace: usize) -> usize {
    let b = src.as_bytes();
    let mut at = open_brace + 1;
    let mut i = at;
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            let mut depth = 0usize;
            while i < b.len() {
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if b[i..].starts_with(b"#!") {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            match skip_bracketed(b, j) {
                Some(end) => {
                    i = end;
                    at = end;
                }
                None => return at,
            }
        } else {
            return at;
        }
    }
}

/// The index after the `]` that closes the `[` at `open`, skipping string and
/// character literals. `None` when `open` is not `[` or nothing closes it.
fn skip_bracketed(b: &[u8], open: usize) -> Option<usize> {
    if b.get(open) != Some(&b'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Insert prologues after each function's opening `{`, highest offset first
/// so original insert positions stay valid. Applied ranges are computed on
/// the *final* file: earlier inserts shift later sites forward.
pub fn apply_to_source(src: &str, sites: &[&Site]) -> Result<(String, Vec<AppliedSite>)> {
    let mut ordered: Vec<&Site> = sites.to_vec();
    ordered.sort_by_key(|s| std::cmp::Reverse(s.body_start_byte));
    // (site, insert offset, prologue text, variant ranges inside the prologue)
    type Prepared<'a> = (&'a Site, usize, String, Vec<(u32, String, usize, usize)>);
    let mut prepared: Vec<Prepared> = Vec::new();
    for site in &ordered {
        if site.body_start_byte >= src.len() {
            bail!("site {} body_start out of range", site.fqn);
        }
        if src.as_bytes()[site.body_start_byte] != b'{' {
            bail!(
                "site {} expected '{{' at body_start {}, found {:?}",
                site.fqn,
                site.body_start_byte,
                src.as_bytes()
                    .get(site.body_start_byte)
                    .copied()
                    .map(|c| c as char)
            );
        }
        let (prologue, rel) = render_prologue_with_ranges(site);
        let at = prologue_insert_at(src, site.body_start_byte);
        prepared.push((*site, at, prologue, rel));
    }
    let mut text = src.to_string();
    for (_, at, prologue, _) in &prepared {
        text.insert_str(*at, prologue);
    }
    // Where an original offset lands in the rewritten text: shifted by every
    // prologue inserted before it. Prologues of nested functions sit inside
    // the outer body, so an outer function's end moves by theirs too.
    let mut inserts: Vec<(usize, usize)> = prepared
        .iter()
        .map(|(_, at, prologue, _)| (*at, prologue.len()))
        .collect();
    inserts.sort_unstable();
    let shifted = |orig: usize| -> usize {
        orig + inserts
            .iter()
            .take_while(|(at, _)| *at < orig)
            .map(|(_, len)| len)
            .sum::<usize>()
    };
    prepared.sort_by_key(|(s, _, _, _)| s.body_start_byte);
    let mut applied = Vec::new();
    for (site, at, prologue, rel) in &prepared {
        let insert_at = shifted(*at);
        applied.push(AppliedSite {
            site_id: site.site_id,
            path: site.path.clone(),
            prologue_start: insert_at,
            prologue_end: insert_at + prologue.len(),
            fn_start: shifted(site.fn_start_byte),
            fn_end: shifted(site.body_end_byte),
            variants: rel
                .iter()
                .map(|(index, mutant_id, start, end)| AppliedVariant {
                    site_id: site.site_id,
                    variant: *index,
                    mutant_id: mutant_id.clone(),
                    start: insert_at + start,
                    end: insert_at + end,
                })
                .collect(),
        });
    }
    Ok((text, applied))
}

pub fn apply_schema_to_tree(
    root: &Path,
    sites: &[Site],
    crate_root: &Path,
) -> Result<Vec<AppliedSite>> {
    let mut by_file: BTreeMap<String, Vec<&Site>> = BTreeMap::new();
    for s in sites {
        by_file.entry(s.path.clone()).or_default().push(s);
    }
    let mut all_applied = Vec::new();
    for (rel, file_sites) in by_file {
        let path = root.join(&rel);
        let src =
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let (out, applied) = apply_to_source(&src, &file_sites)?;
        std::fs::write(&path, out.as_bytes())?;
        all_applied.extend(applied);
    }
    inject_runtime(crate_root)?;
    Ok(all_applied)
}

pub fn inject_runtime(crate_root: &Path) -> Result<()> {
    let mut src = std::fs::read_to_string(crate_root)
        .with_context(|| format!("read crate root {}", crate_root.display()))?;
    if src.contains("pub mod __qs_rt") {
        return Ok(());
    }
    if !src.ends_with('\n') {
        src.push('\n');
    }
    src.push_str(QS_RT_SRC);
    std::fs::write(crate_root, src.as_bytes())?;
    Ok(())
}

pub fn snapshot_sources(
    root: &Path,
    sites: &[Site],
    crate_root_rel: &str,
) -> Result<HashMap<String, Vec<u8>>> {
    let mut files: BTreeSet<String> = sites.iter().map(|s| s.path.clone()).collect();
    files.insert(crate_root_rel.to_string());
    let mut out = HashMap::new();
    for rel in files {
        let p = root.join(&rel);
        out.insert(
            rel.clone(),
            std::fs::read(&p).with_context(|| format!("read {}", p.display()))?,
        );
    }
    Ok(out)
}

pub fn restore_files(root: &Path, originals: &HashMap<String, Vec<u8>>) -> Result<()> {
    for (rel, bytes) in originals {
        std::fs::write(root.join(rel), bytes)?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct CompilerSpan {
    pub file: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub is_primary: bool,
    pub message: String,
    /// rustc's rendered text of the whole diagnostic the span belongs to.
    pub rendered: String,
}

pub fn parse_compiler_error_spans(stdout: &[u8]) -> Vec<CompilerSpan> {
    let mut out = Vec::new();
    for line in stdout.split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("reason").and_then(|r| r.as_str()) != Some("compiler-message") {
            continue;
        }
        if let Some(msg) = v.get("message") {
            let rendered = msg.get("rendered").and_then(|r| r.as_str()).unwrap_or("");
            collect_spans(msg, rendered, &mut out);
        }
    }
    out
}

fn collect_spans(msg: &serde_json::Value, rendered: &str, out: &mut Vec<CompilerSpan>) {
    let level = msg.get("level").and_then(|l| l.as_str()).unwrap_or("");
    let message = msg
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    if level == "error" {
        if let Some(spans) = msg.get("spans").and_then(|s| s.as_array()) {
            for sp in spans {
                let file = sp
                    .get("file_name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let byte_start =
                    sp.get("byte_start").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                let byte_end = sp.get("byte_end").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                let is_primary = sp
                    .get("is_primary")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                out.push(CompilerSpan {
                    file,
                    byte_start,
                    byte_end,
                    is_primary,
                    message: message.clone(),
                    rendered: rendered.to_string(),
                });
            }
        }
    }
    if let Some(children) = msg.get("children").and_then(|c| c.as_array()) {
        for c in children {
            collect_spans(c, rendered, out);
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Attributed {
    pub variant_ids: BTreeSet<String>,
    pub site_ids: BTreeSet<u32>,
    /// The rendered diagnostics that hit each variant or site, so an
    /// unviable mutant reports its own error, not the build's first one.
    pub variant_reasons: BTreeMap<String, BTreeSet<String>>,
    pub site_reasons: BTreeMap<u32, BTreeSet<String>>,
}

impl Attributed {
    pub fn is_empty(&self) -> bool {
        self.variant_ids.is_empty() && self.site_ids.is_empty()
    }
}

pub fn attribute_spans(
    applied: &[AppliedSite],
    spans: &[CompilerSpan],
    worker: &Path,
) -> Attributed {
    let mut attr = Attributed::default();
    let primary: Vec<&CompilerSpan> = spans.iter().filter(|s| s.is_primary).collect();
    let use_spans: Vec<&CompilerSpan> = if primary.is_empty() {
        spans.iter().collect()
    } else {
        primary
    };
    for sp in use_spans {
        if let Some(hit) = hit_for_span(applied, sp, worker) {
            match hit {
                SpanHit::Variant(id) => {
                    attr.variant_reasons
                        .entry(id.clone())
                        .or_default()
                        .insert(sp.rendered.clone());
                    attr.variant_ids.insert(id);
                }
                SpanHit::Site(id) => {
                    attr.site_reasons
                        .entry(id)
                        .or_default()
                        .insert(sp.rendered.clone());
                    attr.site_ids.insert(id);
                }
            }
        }
    }
    attr
}

enum SpanHit {
    Variant(String),
    Site(u32),
}

/// The variant a span falls in (the tightest), else the innermost site whose
/// prologue or function it overlaps: with nested functions, an error inside
/// the inner one also lies inside the outer one's range.
fn hit_for_span(applied: &[AppliedSite], sp: &CompilerSpan, worker: &Path) -> Option<SpanHit> {
    let in_file: Vec<&AppliedSite> = applied
        .iter()
        .filter(|a| span_matches_path(&sp.file, &a.path, worker))
        .collect();
    let variant = in_file
        .iter()
        .flat_map(|a| a.variants.iter())
        .filter(|v| overlaps(sp.byte_start, sp.byte_end, v.start, v.end))
        .min_by_key(|v| v.end - v.start);
    if let Some(v) = variant {
        return Some(SpanHit::Variant(v.mutant_id.clone()));
    }
    in_file
        .iter()
        .filter(|a| {
            overlaps(sp.byte_start, sp.byte_end, a.prologue_start, a.prologue_end)
                || overlaps(sp.byte_start, sp.byte_end, a.fn_start, a.fn_end)
        })
        .min_by_key(|a| a.fn_end - a.fn_start)
        .map(|a| SpanHit::Site(a.site_id))
}

fn span_matches_path(span_file: &str, rel: &str, worker: &Path) -> bool {
    let span = Path::new(span_file);
    if span == Path::new(rel) {
        return true;
    }
    if worker.join(rel) == span {
        return true;
    }
    let slash = crate::util::rel_slash(span);
    if slash == rel || slash.ends_with(rel) {
        return true;
    }
    if let Ok(stripped) = span.strip_prefix(worker) {
        return crate::util::rel_slash(stripped) == rel;
    }
    false
}

fn overlaps(a0: usize, a1: usize, b0: usize, b1: usize) -> bool {
    a0 < b1 && b0 < a1
}

/// Drop attributed variants / sites. Returns `(mutant_id, reason)` pairs.
pub fn disable_attributed(sites: &mut Vec<Site>, attr: &Attributed) -> Vec<(String, String)> {
    let mut out = Vec::new();
    sites.retain_mut(|site| {
        if attr.site_ids.contains(&site.site_id) {
            for v in &site.variants {
                out.push((
                    v.mutant_id.clone(),
                    format!(
                        "site {:#010x} ({}){}",
                        site.site_id,
                        site.fqn,
                        reasons_suffix(attr.site_reasons.get(&site.site_id))
                    ),
                ));
            }
            return false;
        }
        site.variants.retain(|v| {
            if attr.variant_ids.contains(&v.mutant_id) {
                out.push((
                    v.mutant_id.clone(),
                    format!(
                        "site {:#010x} variant {}{}",
                        site.site_id,
                        v.index,
                        reasons_suffix(attr.variant_reasons.get(&v.mutant_id))
                    ),
                ));
                false
            } else {
                true
            }
        });
        !site.variants.is_empty()
    });
    out
}

fn reasons_suffix(reasons: Option<&BTreeSet<String>>) -> String {
    reasons
        .into_iter()
        .flatten()
        .filter(|r| !r.is_empty())
        .map(|r| format!("\n{}", r.trim_end()))
        .collect()
}

pub fn disable_sites(sites: &mut Vec<Site>, ids: &BTreeSet<u32>) -> Vec<(String, String)> {
    let attr = Attributed {
        site_ids: ids.clone(),
        ..Attributed::default()
    };
    disable_attributed(sites, &attr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number_mutant(fqn: &str, body_start: usize, body_end: usize, repl: &str) -> Mutant {
        Mutant {
            id: format!("{fqn}:{repl}"),
            package: "p".into(),
            path: "src/lib.rs".into(),
            fqn: fqn.into(),
            start_byte: body_start.saturating_sub(20),
            end_byte: body_end,
            start_line: 1,
            end_line: 3,
            body_start_byte: body_start,
            body_end_byte: body_end,
            replacement: repl.into(),
            return_kind: "number".into(),
        }
    }

    #[test]
    fn nested_sites_get_offsets_into_the_rewritten_text() {
        let src = "fn outer() -> u32 {\n    fn inner() -> u32 { 1 }\n    inner()\n}\nfn after() -> u32 { 2 }\n";
        let site = |id: u32, fqn: &str, fn_start: usize, body_start: usize, body_end: usize| Site {
            site_id: id,
            salt: 0,
            package: "p".into(),
            path: "src/lib.rs".into(),
            fqn: fqn.into(),
            body_start_byte: body_start,
            body_end_byte: body_end,
            fn_start_byte: fn_start,
            identity_variant: 1,
            variants: vec![SiteVariant {
                index: 0,
                mutant_id: format!("m-{fqn}"),
                return_kind: "number".into(),
                payload: "return 7".into(),
            }],
        };
        let outer_start = src.find("fn outer").unwrap();
        let outer_body = src.find('{').unwrap();
        let outer_end = src.find("\n}\n").unwrap() + 2;
        let inner_start = src.find("fn inner").unwrap();
        let inner_body = src[inner_start..].find('{').unwrap() + inner_start;
        let inner_end = src[inner_start..].find('}').unwrap() + inner_start + 1;
        let after_start = src.find("fn after").unwrap();
        let after_body = src[after_start..].find('{').unwrap() + after_start;
        let sites = [
            site(1, "outer", outer_start, outer_body, outer_end),
            site(2, "outer.inner", inner_start, inner_body, inner_end),
            site(3, "after", after_start, after_body, src.len() - 1),
        ];
        let refs: Vec<&Site> = sites.iter().collect();
        let (text, applied) = apply_to_source(src, &refs).unwrap();
        for a in &applied {
            let f = &text[a.fn_start..a.fn_end];
            assert!(
                f.starts_with("fn ") && f.ends_with('}'),
                "{}: {f:?}",
                a.site_id
            );
            assert!(
                text[a.prologue_start..a.prologue_end].contains(&format!("{:#010x}", a.site_id)),
                "{}",
                a.site_id
            );
            for v in &a.variants {
                assert_eq!(
                    &text[v.start..v.end],
                    "::core::option::Option::Some(0) => return 7, "
                );
            }
        }
        let outer = applied.iter().find(|a| a.site_id == 1).unwrap();
        let inner = applied.iter().find(|a| a.site_id == 2).unwrap();
        assert!(outer.fn_start < inner.fn_start && inner.fn_end < outer.fn_end);
        // An error inside the inner function is the inner site's.
        let span = CompilerSpan {
            file: "src/lib.rs".into(),
            byte_start: inner.prologue_end,
            byte_end: inner.prologue_end + 1,
            is_primary: true,
            message: "e".into(),
            rendered: String::new(),
        };
        match hit_for_span(&applied, &span, Path::new("/w")) {
            Some(SpanHit::Site(id)) => assert_eq!(id, 2),
            _ => panic!("expected the inner site"),
        }
    }

    #[test]
    fn generated_dispatch_has_no_binding_patterns_that_can_capture_source_names() {
        let mutant = number_mutant("p.bump", 0, 8, "{ v + 2 }");
        let (sites, _) = build_sites(&[mutant]).unwrap();
        let prologue = render_prologue(&sites[0]);
        let block: syn::Block = syn::parse_str(&format!("{{ {prologue} }}")).unwrap();
        struct Bindings(Vec<String>);
        impl<'ast> syn::visit::Visit<'ast> for Bindings {
            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                self.0.push(pat.ident.to_string());
            }
        }
        let mut bindings = Bindings(Vec::new());
        syn::visit::Visit::visit_block(&mut bindings, &block);
        assert!(bindings.0.is_empty(), "generated names: {:?}", bindings.0);
        assert!(prologue.contains("::core::option::Option::Some(0)"));
    }

    #[test]
    fn replacement_strips_braces() {
        assert_eq!(replacement_to_return("{ 0 }"), "return 0");
        assert_eq!(replacement_to_return("{}"), "return");
        assert_eq!(
            replacement_to_return("{ Default::default() }"),
            "return Default::default()"
        );
    }

    #[test]
    fn insert_prologue_preserves_original_body() {
        let src = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
        let brace = src.find('{').unwrap();
        let end = src.rfind('}').unwrap() + 1;
        let m = number_mutant("p::add", brace, end, "{ 0 }");
        let (sites, pre) = build_sites(&[m]).unwrap();
        assert!(pre.is_empty());
        let refs: Vec<&Site> = sites.iter().collect();
        let (out, applied) = apply_to_source(src, &refs).unwrap();
        assert!(out.contains("a + b"), "original body lost: {out}");
        assert!(out.contains("__qs_rt::active"));
        assert!(out.contains("return 0"));
        assert_eq!(applied.len(), 1);
        assert!(out[applied[0].prologue_start..applied[0].prologue_end].contains("active"));
        let body = &out[brace..];
        assert!(body.contains("a + b"));
    }

    #[test]
    fn prologue_goes_after_inner_attributes() {
        // clap's Parser::is_new_arg starts its body with an inner attribute;
        // a prologue before it does not compile.
        let src = "fn f(x: bool) -> bool {\n    #![allow(clippy::needless_bool)] // why\n    /* c */ #![doc = \"]\"]\n\n    if x { true } else { false }\n}\n";
        let brace = src.find('{').unwrap();
        let end = src.rfind('}').unwrap() + 1;
        let m = number_mutant("p::f", brace, end, "{ false }");
        let (sites, _) = build_sites(&[m]).unwrap();
        let refs: Vec<&Site> = sites.iter().collect();
        let (out, applied) = apply_to_source(src, &refs).unwrap();
        let prologue = applied[0].prologue_start;
        assert!(
            out[..prologue].ends_with("#![doc = \"]\"]"),
            "prologue must follow the last inner attribute: {out}"
        );
        assert!(out[prologue..].contains("if x { true }"), "{out}");
        assert_eq!(prologue_insert_at("fn g() { 1 }", 7), 8);
        assert_eq!(prologue_insert_at("fn g() { // note\n 1 }", 7), 8);
    }

    #[test]
    fn descending_inserts_compose_across_sites() {
        let src = "fn a() -> i32 { 1 }\nfn b() -> i32 { 2 }\n";
        let a_brace = src.find('{').unwrap();
        let a_end = src.find('}').unwrap() + 1;
        let b_brace = src.rfind('{').unwrap();
        let b_end = src.rfind('}').unwrap() + 1;
        let ma = number_mutant("p::a", a_brace, a_end, "{ 0 }");
        let mb = number_mutant("p::b", b_brace, b_end, "{ 0 }");
        let (sites, _) = build_sites(&[ma, mb]).unwrap();
        let refs: Vec<&Site> = sites.iter().collect();
        let (out, applied) = apply_to_source(src, &refs).unwrap();
        assert_eq!(applied.len(), 2);
        assert!(out.contains("{ 1 }") || out.contains("1 }"), "{out}");
        assert!(out.contains("{ 2 }") || out.contains("2 }"), "{out}");
        assert_eq!(out.matches("__qs_rt::active").count(), 2);
        for a in &applied {
            let slice = &out[a.prologue_start..a.prologue_end];
            assert!(
                slice.contains("active"),
                "applied range must land on the final prologue, got {slice:?} in {out}"
            );
            assert!(
                slice.contains(&format!("{:#010x}", a.site_id)),
                "applied range for site {:#010x} points at a different prologue: {slice}",
                a.site_id
            );
        }
    }

    #[test]
    fn prefilter_drops_ref_impl_dyn() {
        let mut m = number_mutant("p::as_ref", 0, 10, "{ Default::default() }");
        m.return_kind = "ref".into();
        let mut n = number_mutant("p::add", 20, 30, "{ 0 }");
        n.body_start_byte = 20;
        let (sites, pre) = build_sites(&[m, n]).unwrap();
        assert_eq!(pre.len(), 1);
        assert_eq!(pre[0].fqn, "p::as_ref");
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].fqn, "p::add");
    }

    #[test]
    fn attribute_maps_span_inside_variant_arm() {
        let src = "fn a() -> i32 { 1 }";
        let brace = src.find('{').unwrap();
        let end = src.len();
        let m = number_mutant("p::a", brace, end, "{ 0 }");
        let (sites, _) = build_sites(&[m]).unwrap();
        let refs: Vec<&Site> = sites.iter().collect();
        let (_out, applied) = apply_to_source(src, &refs).unwrap();
        let v = &applied[0].variants[0];
        let spans = [CompilerSpan {
            file: "src/lib.rs".into(),
            byte_start: v.start + 1,
            byte_end: v.end.saturating_sub(1).max(v.start + 1),
            is_primary: true,
            message: "E0277".into(),
            rendered: "error[E0277]: in the arm".into(),
        }];
        let attr = attribute_spans(&applied, &spans, Path::new("/worker"));
        assert!(attr.variant_ids.contains(&v.mutant_id), "{attr:?}");
        assert!(attr.site_ids.is_empty());
        let mut sites = sites;
        let disabled = disable_attributed(&mut sites, &attr);
        assert_eq!(disabled.len(), 1, "{disabled:?}");
        assert!(
            disabled[0].1.ends_with("\nerror[E0277]: in the arm"),
            "the variant's own diagnostic: {disabled:?}"
        );
    }
}
