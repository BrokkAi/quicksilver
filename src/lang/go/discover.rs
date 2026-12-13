//! Built-in result-only Go mutations. The assignments are consumed by the Go
//! schema renderer; they never refer to a function's parameter names.
use super::helper::ScannedGoFn;
use crate::types::Mutant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoBuiltinVariant {
    pub replacement: String,
    pub builtin_assignments: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GoDiscoveredMutant {
    pub mutant: Mutant,
    pub builtin_assignments: Vec<String>,
}

/// Expand one scanned signature. `shadowed` contains package-level names;
/// the scanner's return kinds already account for type parameter shadowing.
pub fn variants(f: &ScannedGoFn, shadowed: &[String]) -> Vec<GoBuiltinVariant> {
    let available = |names: &[&str]| names.iter().all(|n| !shadowed.iter().any(|s| s == n));
    let mut out = Vec::new();
    let mut add = |replacement: &str, assignment: Option<&str>| {
        out.push(GoBuiltinVariant {
            replacement: replacement.into(),
            builtin_assignments: assignment.into_iter().map(str::to_owned).collect(),
        });
    };
    match f.returns.as_slice() {
        [] => add("{}", None),
        [r] => match r.kind.as_str() {
            "bool" if available(&["bool", "true", "false"]) => {
                add("{ return true }", Some("__qs_r0 = true"));
                add("{ return false }", None);
            }
            "signed_int" | "float" => {
                add("{ return 0 }", None);
                add("{ return 1 }", Some("__qs_r0 = 1"));
                add("{ return -1 }", Some("__qs_r0 = -1"));
            }
            "unsigned_int" => {
                add("{ return 0 }", None);
                add("{ return 1 }", Some("__qs_r0 = 1"));
            }
            "string" => {
                add("{ return \"\" }", None);
                add("{ return \"xyzzy\" }", Some("__qs_r0 = \"xyzzy\""));
            }
            "error" if available(&["error", "nil"]) => {
                add("{ return nil }", None);
                add("{ return __qs_rt_err() }", Some("__qs_r0 = __qs_rt_err()"));
            }
            "nilable" if available(&["nil"]) => add("{ return nil }", None),
            _ => add("{ return }", None),
        },
        [first, second] if second.kind == "error" && available(&["error", "nil"]) => {
            add("{ return }", None);
            add(
                "{ __qs_r1 = __qs_rt_err(); return }",
                Some("__qs_r1 = __qs_rt_err()"),
            );
            match first.kind.as_str() {
                "bool" if available(&["bool", "true", "false"]) => {
                    add("{ __qs_r0 = true; return }", Some("__qs_r0 = true"))
                }
                "signed_int" | "unsigned_int" | "float" => {
                    add("{ __qs_r0 = 1; return }", Some("__qs_r0 = 1"))
                }
                "string" => add(
                    "{ __qs_r0 = \"xyzzy\"; return }",
                    Some("__qs_r0 = \"xyzzy\""),
                ),
                _ => (),
            }
        }
        [_, second] if second.kind == "bool" && available(&["bool", "true", "false"]) => {
            add("{ return }", None);
            add("{ __qs_r1 = true; return }", Some("__qs_r1 = true"));
        }
        _ => add("{ return }", None),
    }
    out
}

// Conservative lexical comparison: malformed or ambiguous text never suppresses a mutant.
fn lexical_tokens(s: &str) -> Option<Vec<&str>> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut tokens = Vec::new();
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        match b[i] {
            b'"' | b'\'' | b'`' => {
                let quote = b[i];
                i += 1;
                let mut closed = false;
                while i < b.len() {
                    if b[i] == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if quote != b'`' && b[i] == b'\\' {
                        i += 1;
                        if i == b.len() {
                            return None;
                        }
                    }
                    if quote != b'`' && b[i] == b'\n' {
                        return None;
                    }
                    i += 1;
                }
                if !closed {
                    return None;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && &b[i..i + 2] != b"*/" {
                    i += 1;
                }
                if i + 1 >= b.len() {
                    return None;
                }
                i += 2;
            }
            c if c.is_ascii_alphanumeric() || c == b'_' || !c.is_ascii() => {
                i += 1;
                while i < b.len()
                    && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || !b[i].is_ascii())
                {
                    i += 1;
                }
                // Numeric literals can absorb a following dot or exponent sign.
                // Keep the mutant when that boundary needs a full Go lexer.
                if c.is_ascii_digit()
                    && (b.get(i) == Some(&b'.')
                        || (matches!(b.get(i.wrapping_sub(1)), Some(b'e' | b'E' | b'p' | b'P'))
                            && matches!(b.get(i), Some(b'+' | b'-'))))
                {
                    return None;
                }
            }
            c if b"+-*/%&|^<>=!:".contains(&c) => {
                i += 1;
                while i < b.len() && b"+-*/%&|^<>=!:".contains(&b[i]) {
                    i += 1;
                }
                // Preserve adjacency of minus to preceding tokens conservatively.
                if c == b'-' && start > 0 && !b[start - 1].is_ascii_whitespace() {
                    return None;
                }
            }
            c if b"()[]{}.,;".contains(&c) => {
                if c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    return None;
                }
                i += 1;
            }
            _ => return None,
        }
        tokens.push(s.get(start..i)?);
    }
    Some(tokens)
}

/// Construct physical locations and stable IDs for a scanned function.
pub fn expand(f: &ScannedGoFn, shadowed: &[String], source: &str) -> Vec<GoDiscoveredMutant> {
    let path = crate::util::rel_slash(&f.rel_path);
    let body = source.get(f.body_start_byte..f.body_end_byte).unwrap_or("");
    let original_tokens = lexical_tokens(body);
    variants(f, shadowed)
        .into_iter()
        .filter(
            |v| match (&original_tokens, lexical_tokens(&v.replacement)) {
                (Some(original), Some(replacement)) => *original != replacement,
                _ => true,
            },
        )
        .map(|v| {
            let replacement = v.replacement;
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
                builtin_assignments: v.builtin_assignments,
            }
        })
        .collect()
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
        let source = std::fs::read_to_string(module.join(&f.rel_path))?;
        let shadows = scan
            .shadowed_predeclared
            .get(&f.package)
            .map(Vec::as_slice)
            .unwrap_or_default();
        out.extend(expand(f, shadows, &source));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::go::helper::GoReturn;
    fn function(kinds: &[&str]) -> ScannedGoFn {
        ScannedGoFn {
            void: kinds.is_empty(),
            returns: kinds
                .iter()
                .map(|k| GoReturn {
                    kind: (*k).into(),
                    type_src: (*k).into(),
                    named: false,
                })
                .collect(),
            ..Default::default()
        }
    }
    #[test]
    fn result_variants_cover_signatures_and_shadowing() {
        for (kinds, count) in [
            (&[][..], 1),
            (&["bool"][..], 2),
            (&["signed_int"][..], 3),
            (&["float"][..], 3),
            (&["unsigned_int"][..], 2),
            (&["string"][..], 2),
            (&["error"][..], 2),
            (&["other", "error"][..], 2),
            (&["bool", "error"][..], 3),
            (&["other", "bool"][..], 2),
            (&["nilable"][..], 1),
            (&["other"][..], 1),
            (&["other", "other"][..], 1),
        ] {
            assert_eq!(variants(&function(kinds), &[]).len(), count, "{kinds:?}");
        }
        assert_eq!(variants(&function(&["error"]), &["nil".into()]).len(), 1);
        assert_eq!(
            variants(&function(&["other"]), &[])[0]
                .builtin_assignments
                .len(),
            0
        );
        assert!(!variants(&function(&["other"]), &[])[0]
            .replacement
            .contains("__qs_rt_err"));
    }
    #[test]
    fn builtin_payloads_match_result_only_helpers() {
        for (kind, assignments) in [
            ("bool", vec!["__qs_r0 = true", ""]),
            ("signed_int", vec!["", "__qs_r0 = 1", "__qs_r0 = -1"]),
            ("unsigned_int", vec!["", "__qs_r0 = 1"]),
            ("string", vec!["", "__qs_r0 = \"xyzzy\""]),
            ("error", vec!["", "__qs_r0 = __qs_rt_err()"]),
            ("nilable", vec![""]),
        ] {
            let got: Vec<_> = variants(&function(&[kind]), &[])
                .into_iter()
                .map(|v| v.builtin_assignments.join("; "))
                .collect();
            assert_eq!(got, assignments, "{kind}");
        }
        for name in ["true", "false", "bool"] {
            assert_eq!(variants(&function(&["bool"]), &[name.into()]).len(), 1);
        }
        assert_eq!(
            variants(&function(&["other", "error"]), &[])[1].builtin_assignments,
            ["__qs_r1 = __qs_rt_err()"]
        );
        assert_eq!(
            variants(&function(&["other", "bool"]), &[])[1].builtin_assignments,
            ["__qs_r1 = true"]
        );
    }
    #[test]
    fn suppresses_identical_trivial_body() {
        let mut f = function(&["bool"]);
        f.body_end_byte = "{ return true }".len();
        let found = expand(&f, &[], "{ return true }");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].mutant.replacement, "{ return false }");
    }
}

#[cfg(test)]
mod lexical_tests {
    use super::lexical_tokens;
    #[test]
    fn comparison_preserves_literal_contents_and_boundaries() {
        for (a, b) in [
            (r#""x y z z y""#, r#""xyzzy""#),
            (r#"" ""#, r#""""#),
            ("{ return true }", "{ returntrue }"),
            ("`a b`", "`ab`"),
        ] {
            assert_ne!(lexical_tokens(a), lexical_tokens(b));
        }
        assert_eq!(
            lexical_tokens("{return true}"),
            lexical_tokens("{\n\treturn true\n}")
        );
        assert!(lexical_tokens("return-1").is_none());
        assert!(lexical_tokens("\"unfinished").is_none());
    }
}
