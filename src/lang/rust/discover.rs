use crate::cargo_cmd::{mutable_scope_for, MutableScope};
use crate::discover::{diff_lines, disambiguate_ids, file_globset, mutant_id, DiffSelection};
use crate::lang::rust::scan::scan_crate_for;
use crate::types::Mutant;
use crate::util::{line_col_to_offset, rel_slash};
use anyhow::{Context, Result};
use quote::ToTokens;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use syn::spanned::Spanned;
use syn::{Block, ImplItemFn, ItemFn, ReturnType, Type};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnKind {
    Unit,
    Bool,
    Number,
    Stringy,
    Option,
    Result,
    Vec,
    /// `-> !`. No replacements; skipped at discovery.
    Never,
    /// `&T` / `&mut T` other than `&str`. Structurally unviable under schemata.
    Ref,
    /// `-> impl Trait`. Structurally unviable under schemata.
    ImplTrait,
    /// `-> dyn Trait` (and `-> &dyn Trait` is Ref wrapping dyn; this is the
    /// bare trait object). Structurally unviable under schemata.
    Dyn,
    Other,
}

impl ReturnKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unit => "unit",
            Self::Bool => "bool",
            Self::Number => "number",
            Self::Stringy => "string",
            Self::Option => "option",
            Self::Result => "result",
            Self::Vec => "vec",
            Self::Never => "never",
            Self::Ref => "ref",
            Self::ImplTrait => "impl_trait",
            Self::Dyn => "dyn",
            Self::Other => "other",
        }
    }

    /// v2 pre-filter: these kinds cannot typecheck a `return Default::default()`
    /// (or any of our operators) in the inserted prologue.
    pub fn schema_prefiltered(self) -> bool {
        matches!(self, Self::Ref | Self::ImplTrait | Self::Dyn)
    }

    pub fn replacements(self) -> &'static [&'static str] {
        match self {
            Self::Unit => &["{}"],
            Self::Bool => &["{ true }", "{ false }"],
            Self::Number => &["{ 0 }", "{ 1 }"],
            Self::Stringy => &[r#"{ String::new() }"#, r#"{ "xyzzy".into() }"#],
            Self::Option => &["{ None }", "{ Some(Default::default()) }"],
            Self::Result => &["{ Ok(Default::default()) }"],
            Self::Vec => &["{ vec![] }"],
            Self::Never => &[],
            Self::Ref | Self::ImplTrait | Self::Dyn | Self::Other => &["{ Default::default() }"],
        }
    }
}

pub fn kind_is_schema_prefiltered(label: &str) -> bool {
    matches!(label, "ref" | "impl_trait" | "dyn")
}

#[derive(Debug, Clone)]
pub struct DiscoverFilter {
    pub mutation_target: crate::lang::rust::production::Selection,
    pub cargo_features: crate::features::CargoFeatures,
    pub packages: Vec<String>,
    pub files: Vec<String>,
    pub in_diff: Option<String>,
}

pub fn discover(root: &Path, filter: &DiscoverFilter) -> Result<Vec<Mutant>> {
    let diff = match &filter.in_diff {
        Some(spec) => Some(diff_lines(root, spec)?),
        None => None,
    };
    expand(scan_functions(root, filter, diff.as_ref(), None)?)
}

/// `--in-diff` discovery: `discover` with the filter's diff, which selects
/// a function when a hunk of `git diff -U0 <spec>` overlaps its lines.
pub fn discover_in_diff(root: &Path, filter: &DiscoverFilter) -> Result<Vec<Mutant>> {
    filter
        .in_diff
        .as_deref()
        .context("discover_in_diff needs --in-diff")?;
    discover(root, filter)
}

/// One function with a body, as discovery sees it before any filter that
/// decides whether the built-in generator mutates it.
#[derive(Debug, Clone)]
pub struct FnDecl {
    pub package: String,
    /// Repository-relative path using forward slashes.
    pub path: String,
    pub fqn: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
    /// Absolute byte range of the body, braces included.
    pub body_start_byte: usize,
    pub body_end_byte: usize,
    pub return_kind: ReturnKind,
    pub unsafe_fn: bool,
    pub const_fn: bool,
    /// Carries `#[quicksilver::skip]` or `#[mutants::skip]`.
    pub skip: bool,
    /// Empty, or a single `todo!()`-style placeholder.
    pub boring_body: bool,
    /// The return type mentions `impl Trait`, so every return must have the
    /// same concrete type.
    pub opaque_return: bool,
    /// The `cfg` that is false on this target (the function is not
    /// compiled here, so no test can reach it).
    pub cfg_off: Option<String>,
    /// A method of an `impl Trait for Type`, called through the trait.
    pub trait_impl: bool,
    /// Why this looks like test scaffolding rather than production code.
    pub scaffolding: Option<String>,
    pub original_body: String,
}

/// Every function with a body in the workspace, outside test code and
/// test-like paths, in mutable (non proc-macro) packages.
pub fn scan_workspace(root: &Path, filter: &DiscoverFilter) -> Result<Vec<FnDecl>> {
    scan_functions(root, filter, None, None)
}

/// Test-code line ranges per workspace-relative file.
pub type TestLines = BTreeMap<String, Vec<(usize, usize)>>;

/// [`scan_workspace`], also returning where each file's test code is.
pub fn scan_workspace_with_tests(
    root: &Path,
    filter: &DiscoverFilter,
) -> Result<(Vec<FnDecl>, TestLines)> {
    let mut lines = TestLines::new();
    let fns = scan_functions(root, filter, None, Some(&mut lines))?;
    Ok((fns, lines))
}

/// Module names that hold test helpers rather than production code.
const SCAFFOLD_MODULES: &[&str] = &[
    "test_support",
    "test_utils",
    "test_util",
    "testutils",
    "testutil",
    "test_helpers",
    "testing",
    "fixtures",
    "mock",
    "mocks",
];

/// Why a function looks like test scaffolding: a helper module in its
/// path or name, a `*_for_test` name, or a `cfg` that mentions `test`
/// without requiring it.
pub fn scaffolding(rel: &str, fqn: &str, cfg_maybe_test: Option<&str>) -> Option<String> {
    let path_parts = rel
        .trim_end_matches(".rs")
        .split('/')
        .map(|p| p.replace('-', "_"));
    let mut fqn_parts: Vec<String> = fqn.split('.').map(str::to_string).collect();
    let name = fqn_parts.pop().unwrap_or_default();
    if let Some(m) = path_parts
        .chain(fqn_parts)
        .find(|p| SCAFFOLD_MODULES.contains(&p.as_str()))
    {
        return Some(format!("in module `{m}`"));
    }
    for suffix in ["_for_test", "_for_tests", "_for_testing"] {
        if name.ends_with(suffix) {
            return Some(format!("named `*{suffix}`"));
        }
    }
    cfg_maybe_test.map(|c| format!("under `{c}`"))
}

/// The built-in generator: one mutant per replacement of the return kind.
fn expand(fns: Vec<FnDecl>) -> Result<Vec<Mutant>> {
    let mut mutants = Vec::new();
    for f in &fns {
        if f.skip || f.unsafe_fn || f.const_fn || f.boring_body || f.cfg_off.is_some() {
            continue;
        }
        for repl in f.return_kind.replacements() {
            if collapse_ws(repl) == collapse_ws(&f.original_body) {
                continue;
            }
            let id = mutant_id(&f.package, &f.path, &f.fqn, repl);
            mutants.push(Mutant {
                id,
                package: f.package.clone(),
                path: f.path.clone(),
                fqn: f.fqn.clone(),
                start_byte: f.start_byte,
                end_byte: f.end_byte,
                start_line: f.start_line,
                end_line: f.end_line,
                body_start_byte: f.body_start_byte,
                body_end_byte: f.body_end_byte,
                replacement: (*repl).to_string(),
                return_kind: f.return_kind.label().to_string(),
            });
        }
    }
    mutants.sort_by(|a, b| {
        (&a.package, &a.path, a.start_byte, &a.replacement).cmp(&(
            &b.package,
            &b.path,
            b.start_byte,
            &b.replacement,
        ))
    });
    disambiguate_ids(&mut mutants);
    tracing::info!("discovery: {} mutants", mutants.len());
    Ok(mutants)
}

/// The scope with every path canonicalized, so it compares with the
/// canonical paths the module walk produces.
fn canonical_scope(scope: MutableScope) -> MutableScope {
    let canon = |p: PathBuf| p.canonicalize().unwrap_or(p);
    MutableScope {
        root_dir: canon(scope.root_dir),
        root_file: canon(scope.root_file),
        other_targets: scope.other_targets.into_iter().map(canon).collect(),
        proc_macro: scope.proc_macro,
    }
}

fn scan_functions(
    root: &Path,
    filter: &DiscoverFilter,
    diff: Option<&DiffSelection>,
    mut test_lines: Option<&mut TestLines>,
) -> Result<Vec<FnDecl>> {
    filter.mutation_target.validate(&filter.packages)?;
    let meta = crate::cargo_cmd::load_metadata_with_features(root, &filter.cargo_features)?;
    let globset = file_globset(&filter.files)?;
    let scan_started = std::time::Instant::now();
    let root_abs = PathBuf::from(meta.workspace_root.as_str());
    let root_abs = root_abs.canonicalize().unwrap_or(root_abs);
    let repo = crate::worktree::repo_of(&root_abs)?;
    let repo_top = repo.toplevel.canonicalize()?;
    let tracked = crate::worktree::tracked_paths(&repo)?;
    let mut skipped_proc_macro: BTreeSet<String> = BTreeSet::new();
    let target = crate::lang::rust::target::Target::probe_or_unknown(root);

    let mut fns = Vec::new();
    for pkg in meta.workspace_packages() {
        let package = pkg.name.to_string();
        if !filter.packages.is_empty() && !filter.packages.iter().any(|p| p == &package) {
            continue;
        }
        let Some(scope) = mutable_scope_for(&meta, &package, &filter.mutation_target)? else {
            continue;
        };
        if scope.proc_macro {
            skipped_proc_macro.insert(package);
            continue;
        }
        let crate_name = filter
            .mutation_target
            .target(&meta, &package)?
            .map(|t| filter.mutation_target.fqn_root(&package, t))
            .unwrap_or_else(|| package.replace('-', "_"));
        let scope = canonical_scope(scope);
        let scanned = scan_crate_for(&crate_name, &scope.root_file, &target)?;
        let production: BTreeSet<_> = scanned
            .iter()
            .filter(|f| !f.in_test)
            .map(|f| &f.path)
            .collect();
        for file in &scanned {
            // A test alias must not label every line of a production source
            // as test-only. Its production instance carries inner test ranges.
            if file.in_test && production.contains(&file.path) {
                continue;
            }
            let Ok(top) = file.path.strip_prefix(&repo_top) else {
                tracing::warn!(
                    "skipping source outside the Git repository: {}",
                    file.path.display()
                );
                continue;
            };
            let top = rel_slash(top);
            if !file.path.starts_with(&root_abs) && !tracked.contains(&top) {
                tracing::warn!("skipping untracked shared source: {top}");
                continue;
            }
            let rel = crate::worktree::workspace_path(&repo.prefix, &top)?;
            if let Some(lines) = test_lines.as_deref_mut() {
                lines
                    .entry(rel.clone())
                    .or_default()
                    .extend(file.test_lines.iter().copied());
            }
            if let Some(diff) = diff {
                if !diff.touches_file(&rel) {
                    continue;
                }
            }
            if let Some(gs) = &globset {
                if !gs.is_match(&rel) {
                    continue;
                }
            }
            for f in &file.functions {
                if f.in_test {
                    continue;
                }
                if let Some(diff) = diff {
                    if !diff.selects(&rel, f.start_line, f.end_line) {
                        continue;
                    }
                }
                if f.body_end_byte > file.source.len() || f.body_start_byte >= f.body_end_byte {
                    continue;
                }
                fns.push(FnDecl {
                    package: package.clone(),
                    path: rel.clone(),
                    fqn: f.fqn.clone(),
                    start_byte: f.start_byte,
                    end_byte: f.end_byte,
                    start_line: f.start_line,
                    end_line: f.end_line,
                    body_start_byte: f.body_start_byte,
                    body_end_byte: f.body_end_byte,
                    return_kind: classify_return(&f.sig.output),
                    unsafe_fn: f.sig.unsafety.is_some(),
                    const_fn: f.sig.constness.is_some(),
                    skip: has_skip(&f.attrs),
                    boring_body: boring_body(&f.block),
                    opaque_return: returns_opaque(&f.sig.output),
                    cfg_off: f.cfg_off.clone(),
                    trait_impl: f.trait_impl,
                    scaffolding: scaffolding(&rel, &f.fqn, f.cfg_maybe_test.as_deref()),
                    original_body: file.source[f.body_start_byte..f.body_end_byte].to_string(),
                });
            }
        }
    }
    fns.sort_by(|a, b| {
        (&a.package, &a.path, a.start_byte).cmp(&(&b.package, &b.path, b.start_byte))
    });
    tracing::info!(
        "discovery: {:.2}s module walk, {} functions",
        scan_started.elapsed().as_secs_f64(),
        fns.len()
    );
    if !skipped_proc_macro.is_empty() {
        eprintln!(
            "skipping proc-macro crates (their code runs inside rustc at build time, so run-time mutant switching cannot test it): {}",
            skipped_proc_macro.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    Ok(fns)
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct ParsedFn {
    kind: ReturnKind,
    unsafe_fn: bool,
    const_fn: bool,
    skip: bool,
    boring_body: bool,
    body_start: usize,
    body_end: usize,
}

fn parse_fn(snippet: &str) -> Result<ParsedFn> {
    if let Ok(item) = syn::parse_str::<ItemFn>(snippet) {
        return from_item_fn(snippet, &item);
    }
    if let Ok(item) = syn::parse_str::<ImplItemFn>(snippet) {
        return from_impl_fn(snippet, &item);
    }
    anyhow::bail!("not a function")
}

fn from_item_fn(snippet: &str, item: &ItemFn) -> Result<ParsedFn> {
    let kind = classify_return(&item.sig.output);
    let (body_start, body_end) = block_offsets(snippet, &item.block)?;
    Ok(ParsedFn {
        kind,
        unsafe_fn: item.sig.unsafety.is_some(),
        const_fn: item.sig.constness.is_some(),
        skip: has_skip(&item.attrs),
        boring_body: boring_body(&item.block),
        body_start,
        body_end,
    })
}

fn from_impl_fn(snippet: &str, item: &ImplItemFn) -> Result<ParsedFn> {
    let kind = classify_return(&item.sig.output);
    let (body_start, body_end) = block_offsets(snippet, &item.block)?;
    Ok(ParsedFn {
        kind,
        unsafe_fn: item.sig.unsafety.is_some(),
        const_fn: item.sig.constness.is_some(),
        skip: has_skip(&item.attrs),
        boring_body: boring_body(&item.block),
        body_start,
        body_end,
    })
}

fn block_offsets(snippet: &str, block: &Block) -> Result<(usize, usize)> {
    let span = block.span();
    let start = span.start();
    let end = span.end();
    let body_start = line_col_to_offset(snippet, start.line, start.column);
    let body_end = line_col_to_offset(snippet, end.line, end.column);
    if body_start >= body_end || body_end > snippet.len() {
        anyhow::bail!("body span out of range");
    }
    Ok((body_start, body_end))
}

fn has_skip(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        let segs: Vec<String> = a
            .path()
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        segs == ["quicksilver", "skip"] || segs == ["mutants", "skip"]
    })
}

fn boring_body(block: &Block) -> bool {
    if block.stmts.is_empty() {
        return true;
    }
    if block.stmts.len() != 1 {
        return false;
    }
    match &block.stmts[0] {
        syn::Stmt::Macro(m) => is_placeholder_macro(&m.mac.path),
        syn::Stmt::Expr(syn::Expr::Macro(m), _) => is_placeholder_macro(&m.mac.path),
        syn::Stmt::Expr(syn::Expr::Verbatim(_), _) => false,
        _ => false,
    }
}

fn is_placeholder_macro(path: &syn::Path) -> bool {
    path.segments
        .last()
        .map(|s| {
            matches!(
                s.ident.to_string().as_str(),
                "panic" | "todo" | "unimplemented" | "unreachable"
            )
        })
        .unwrap_or(false)
}

/// Whether a return type contains `impl Trait` anywhere, such as
/// `impl Iterator` or `Option<impl Fn()>`.
pub fn returns_opaque(output: &ReturnType) -> bool {
    fn has_impl(tokens: proc_macro2::TokenStream) -> bool {
        tokens.into_iter().any(|t| match t {
            proc_macro2::TokenTree::Ident(i) => i == "impl",
            proc_macro2::TokenTree::Group(g) => has_impl(g.stream()),
            _ => false,
        })
    }
    match output {
        ReturnType::Default => false,
        ReturnType::Type(_, ty) => has_impl(ty.to_token_stream()),
    }
}

pub fn classify_return(output: &ReturnType) -> ReturnKind {
    match output {
        ReturnType::Default => ReturnKind::Unit,
        ReturnType::Type(_, ty) => classify_type(ty),
    }
}

pub fn classify_type(ty: &Type) -> ReturnKind {
    match ty {
        Type::Tuple(t) if t.elems.is_empty() => ReturnKind::Unit,
        Type::Paren(p) => classify_type(&p.elem),
        Type::Group(g) => classify_type(&g.elem),
        Type::Never(_) => ReturnKind::Never,
        Type::ImplTrait(_) => ReturnKind::ImplTrait,
        Type::TraitObject(_) => ReturnKind::Dyn,
        Type::Reference(r) => {
            let inner = r.elem.to_token_stream().to_string().replace(' ', "");
            if inner == "str" {
                ReturnKind::Stringy
            } else {
                ReturnKind::Ref
            }
        }
        Type::Path(p) => classify_path(p),
        _ => ReturnKind::Other,
    }
}

fn classify_path(p: &syn::TypePath) -> ReturnKind {
    let last = match p.path.segments.last() {
        Some(s) => s,
        None => return ReturnKind::Other,
    };
    match last.ident.to_string().as_str() {
        "bool" => ReturnKind::Bool,
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128"
        | "usize" | "f32" | "f64" => ReturnKind::Number,
        "String" => ReturnKind::Stringy,
        "Option" => ReturnKind::Option,
        "Result" => ReturnKind::Result,
        "Vec" => ReturnKind::Vec,
        _ => ReturnKind::Other,
    }
}

/// Parse a standalone function snippet. Used by unit tests without loading a workspace.
pub fn mutants_from_snippet(
    package: &str,
    path: &str,
    fqn: &str,
    snippet: &str,
    start_byte: usize,
    start_line: usize,
) -> Result<Vec<Mutant>> {
    let parsed = parse_fn(snippet)?;
    if parsed.skip || parsed.unsafe_fn || parsed.const_fn || parsed.boring_body {
        return Ok(Vec::new());
    }
    let original_body = &snippet[parsed.body_start..parsed.body_end];
    let mut out = Vec::new();
    for repl in parsed.kind.replacements() {
        if collapse_ws(repl) == collapse_ws(original_body) {
            continue;
        }
        out.push(Mutant {
            id: mutant_id(package, path, fqn, repl),
            package: package.into(),
            path: path.into(),
            fqn: fqn.into(),
            start_byte,
            end_byte: start_byte + snippet.len(),
            start_line,
            end_line: start_line,
            body_start_byte: start_byte + parsed.body_start,
            body_end_byte: start_byte + parsed.body_end,
            replacement: (*repl).to_string(),
            return_kind: parsed.kind.label().to_string(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffolding_is_named_by_module_name_or_cfg() {
        assert_eq!(
            scaffolding("src/test_support/git.rs", "k.test_support.git.init", None).as_deref(),
            Some("in module `test_support`")
        );
        assert_eq!(
            scaffolding("../test-support/git.rs", "k.git.init", None).as_deref(),
            Some("in module `test_support`")
        );
        assert_eq!(
            scaffolding("src/lib.rs", "k.Store.open_for_test", None).as_deref(),
            Some("named `*_for_test`")
        );
        assert_eq!(
            scaffolding("src/lib.rs", "k.f", Some("cfg(any(test, feature = \"t\"))")).as_deref(),
            Some("under `cfg(any(test, feature = \"t\"))`")
        );
        assert_eq!(scaffolding("src/testing_utils.rs", "k.f", None), None);
        assert_eq!(scaffolding("src/lib.rs", "k.attest", None), None);
    }

    #[test]
    fn bool_replacements() {
        let m = mutants_from_snippet(
            "pkg",
            "src/lib.rs",
            "pkg::flag",
            "pub fn flag() -> bool { true }",
            0,
            1,
        )
        .unwrap();
        let bodies: Vec<_> = m.iter().map(|x| x.replacement.as_str()).collect();
        assert!(bodies.contains(&"{ false }"));
        assert!(!bodies.contains(&"{ true }"));
    }

    #[test]
    fn skips_empty_and_todo() {
        assert!(mutants_from_snippet("p", "a.rs", "p::e", "fn e() {}", 0, 1)
            .unwrap()
            .is_empty());
        assert!(
            mutants_from_snippet("p", "a.rs", "p::t", "fn t() { todo!() }", 0, 1)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn skips_unsafe_and_const() {
        assert!(
            mutants_from_snippet("p", "a.rs", "p::u", "unsafe fn u() -> i32 { 1 }", 0, 1)
                .unwrap()
                .is_empty()
        );
        assert!(
            mutants_from_snippet("p", "a.rs", "p::c", "const fn c() -> i32 { 1 }", 0, 1)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn skips_quicksilver_attr() {
        let s = "#[quicksilver::skip]\nfn x() -> i32 { 1 }";
        assert!(mutants_from_snippet("p", "a.rs", "p::x", s, 0, 1)
            .unwrap()
            .is_empty());
        let s = "#[mutants::skip]\nfn x() -> i32 { 1 }";
        assert!(mutants_from_snippet("p", "a.rs", "p::x", s, 0, 1)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn ids_ignore_line_numbers() {
        let a = mutant_id("p", "src/lib.rs", "p::add", "{ 0 }");
        let b = mutant_id("p", "src/lib.rs", "p::add", "{ 0 }");
        assert_eq!(a, b);
        let c = mutant_id("p", "src/lib.rs", "p::add", "{ 1 }");
        assert_ne!(a, c);
    }

    #[test]
    fn option_and_result() {
        let m = mutants_from_snippet(
            "p",
            "a.rs",
            "p::o",
            "fn o() -> Option<i32> { Some(1) }",
            0,
            1,
        )
        .unwrap();
        assert!(m.iter().any(|x| x.replacement.contains("None")));
        let m = mutants_from_snippet(
            "p",
            "a.rs",
            "p::r",
            "fn r() -> Result<i32, ()> { Ok(1) }",
            0,
            1,
        )
        .unwrap();
        assert!(m
            .iter()
            .any(|x| x.replacement.contains("Ok(Default::default())")));
    }

    #[test]
    fn classifies_ref_impl_trait_dyn_never() {
        let r = mutants_from_snippet(
            "p",
            "a.rs",
            "p::as_ref",
            "fn as_ref(x: &i32) -> &i32 { x }",
            0,
            1,
        )
        .unwrap();
        assert_eq!(r[0].return_kind, "ref");
        let m = mutants_from_snippet(
            "p",
            "a.rs",
            "p::as_mut",
            "fn as_mut(x: &mut i32) -> &mut i32 { x }",
            0,
            1,
        )
        .unwrap();
        assert_eq!(m[0].return_kind, "ref");
        let i = mutants_from_snippet(
            "p",
            "a.rs",
            "p::as_impl",
            "fn as_impl() -> impl std::fmt::Display { 1 }",
            0,
            1,
        )
        .unwrap();
        assert_eq!(i[0].return_kind, "impl_trait");
        let d = mutants_from_snippet(
            "p",
            "a.rs",
            "p::as_dyn",
            "fn as_dyn() -> &'static dyn std::fmt::Debug { &() }",
            0,
            1,
        )
        .unwrap();
        assert_eq!(d[0].return_kind, "ref");
        let bare = mutants_from_snippet(
            "p",
            "a.rs",
            "p::box_dyn",
            "fn box_dyn() -> Box<dyn std::fmt::Debug> { Box::new(()) }",
            0,
            1,
        )
        .unwrap();
        // Box<dyn ...> is a path ending in Box, not a bare trait object.
        assert_eq!(bare[0].return_kind, "other");
        let n = mutants_from_snippet(
            "p",
            "a.rs",
            "p::diverge",
            "fn diverge() -> ! { loop {} }",
            0,
            1,
        )
        .unwrap();
        assert!(n.is_empty(), "-> ! is skipped");
        assert!(kind_is_schema_prefiltered("ref"));
        assert!(kind_is_schema_prefiltered("impl_trait"));
        assert!(kind_is_schema_prefiltered("dyn"));
        assert!(!kind_is_schema_prefiltered("number"));
    }

    #[test]
    fn async_fn_is_not_skipped() {
        let m = mutants_from_snippet(
            "p",
            "a.rs",
            "p::add_async",
            "async fn add_async(a: i32, b: i32) -> i32 { a + b }",
            0,
            1,
        )
        .unwrap();
        assert!(m.iter().any(|x| x.replacement.contains('0')));
    }

    #[test]
    fn body_span_keeps_closing_brace_after_multibyte() {
        let snippet = "fn f() -> bool { let x = \"café\"; x.is_empty() }";
        let m = mutants_from_snippet("p", "a.rs", "p::f", snippet, 0, 1).unwrap();
        assert!(!m.is_empty());
        let body = &snippet[m[0].body_start_byte..m[0].body_end_byte];
        assert!(body.starts_with('{'), "body={body:?}");
        assert!(body.ends_with('}'), "body={body:?}");
    }
}
