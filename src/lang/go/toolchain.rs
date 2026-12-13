//! Resolve and invoke the target Go toolchain with a controlled workspace.
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) fn is_inherited_build_env_key(name: &str) -> bool {
    name.starts_with("CGO_")
        || matches!(
            name,
            "CC" | "CXX"
                | "AR"
                | "FC"
                | "PKG_CONFIG"
                | "GORACE"
                | "GOAMD64"
                | "GOARM"
                | "GOARM64"
                | "GO386"
                | "GOMIPS"
                | "GOMIPS64"
                | "GOPPC64"
                | "GORISCV64"
                | "GOWASM"
                | "GOLOONG64"
                | "GOFIPS140"
                | "GODEBUG"
                | "GOEXPERIMENT"
        )
}

#[derive(Debug, Clone)]
pub enum WorkspaceMode {
    Module,
}
impl WorkspaceMode {
    pub fn detect(_dir: &Path) -> Self {
        Self::Module
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedGoEnv {
    pub values: BTreeMap<String, String>,
    pub go: PathBuf,
    pub gorace: Option<OsString>,
    pub env: BTreeMap<OsString, OsString>,
    pub root: PathBuf,
    pub auto_vendor: bool,
}

pub fn is_workspace_package(pkg: &GoPackage, workspace: &Path) -> bool {
    let Ok(workspace) = workspace.canonicalize() else {
        return false;
    };
    let Ok(dir) = Path::new(&pkg.dir).canonicalize() else {
        return false;
    };
    let Ok(rel) = dir.strip_prefix(&workspace) else {
        return false;
    };
    !rel.components()
        .any(|component| component.as_os_str() == "vendor")
}

pub fn reverse_dependents(packages: &[GoPackage], seeds: &[String]) -> Vec<String> {
    let mut reachable: std::collections::BTreeSet<String> = seeds.iter().cloned().collect();
    loop {
        let before = reachable.len();
        for pkg in packages {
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
            return reachable.into_iter().collect();
        }
    }
}

pub fn select_packages(
    packages: &[GoPackage],
    patterns: &[String],
    workspace: &Path,
) -> Result<Vec<String>> {
    if patterns.is_empty() {
        return Ok(packages.iter().map(|p| p.import_path.clone()).collect());
    }
    let mut result = std::collections::BTreeSet::new();
    for pattern in patterns {
        let found: Vec<_> = packages
            .iter()
            .filter(|p| {
                if pattern == "." || pattern.starts_with("./") {
                    let subtree = pattern == "./..." || pattern.ends_with("/...");
                    let relative = if pattern == "./..." {
                        "."
                    } else {
                        pattern.strip_suffix("/...").unwrap_or(pattern)
                    };
                    let target = workspace.join(relative).canonicalize();
                    let dir = Path::new(&p.dir).canonicalize();
                    target.ok().zip(dir.ok()).is_some_and(|(target, dir)| {
                        if subtree {
                            dir.starts_with(target)
                        } else {
                            dir == target
                        }
                    })
                } else {
                    p.import_path == *pattern
                        || p.name == *pattern
                        || p.import_path.rsplit('/').next() == Some(pattern.as_str())
                }
            })
            .collect();
        if found.is_empty() {
            bail!("no workspace Go package matches {pattern}");
        }
        result.extend(found.into_iter().map(|p| p.import_path.clone()));
    }
    Ok(result.into_iter().collect())
}

pub fn resolve_binary<'a>(
    target: &str,
    packages: &'a [GoPackage],
    workspace: &Path,
) -> Result<&'a GoPackage> {
    let ids = select_packages(packages, &[target.to_owned()], workspace).unwrap_or_default();
    let matches: Vec<_> = packages
        .iter()
        .filter(|p| ids.contains(&p.import_path) && is_workspace_package(p, workspace))
        .collect();
    anyhow::ensure!(
        !matches.is_empty(),
        "Go binary target {target} does not match a workspace package"
    );
    anyhow::ensure!(
        matches.len() == 1,
        "Go binary target {target} is ambiguous; use its import path or directory"
    );
    let pkg = matches[0];
    anyhow::ensure!(
        pkg.name == "main",
        "Go binary target {target} is not a main package"
    );
    Ok(pkg)
}

pub fn split_goflags(mut s: &str) -> Result<Vec<&str>> {
    let mut out = Vec::new();
    while !s.is_empty() {
        s = s.trim_start_matches([' ', '\t', '\n', '\r']);
        if s.is_empty() {
            break;
        }
        let first = s.as_bytes()[0];
        if first == b'\'' || first == b'"' {
            let end = s[1..]
                .find(first as char)
                .context("unterminated GOFLAGS quote")?
                + 1;
            out.push(&s[1..end]);
            s = &s[end + 1..];
        } else {
            let end = s.find([' ', '\t', '\n', '\r']).unwrap_or(s.len());
            out.push(&s[..end]);
            s = &s[end..];
        }
    }
    Ok(out)
}
pub fn join_goflags<S: AsRef<str>>(args: &[S]) -> Result<String> {
    let mut out = Vec::new();
    for arg in args {
        let arg = arg.as_ref();
        if !arg.is_empty()
            && !arg.contains([' ', '\t', '\n', '\r'])
            && !arg.starts_with(['\'', '"'])
        {
            out.push(arg.to_owned());
        } else if !arg.contains('\'') {
            out.push(format!("'{arg}'"));
        } else if !arg.contains('"') {
            out.push(format!("\"{arg}\""));
        } else {
            bail!("GOFLAGS token cannot be quoted");
        }
    }
    Ok(out.join(" "))
}
pub fn goflag_name_value(flag: &str) -> Option<(&str, Option<&str>)> {
    let flag = flag.strip_prefix('-')?;
    let flag = flag.strip_prefix('-').unwrap_or(flag);
    if flag.is_empty() || flag.starts_with(['-', '=']) {
        return None;
    }
    Some(match flag.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (flag, None),
    })
}
pub fn inherited_race(flags: &str) -> bool {
    split_goflags(flags)
        .unwrap_or_default()
        .iter()
        .filter_map(|flag| match goflag_name_value(flag) {
            Some(("race", None | Some("1" | "t" | "T" | "true" | "TRUE" | "True"))) => Some(true),
            Some(("race", Some("0" | "f" | "F" | "false" | "FALSE" | "False"))) => Some(false),
            _ => None,
        })
        .next_back()
        .unwrap_or(false)
}
fn sanitized_flags(flags: &str) -> Result<String> {
    let words = split_goflags(flags).context("invalid GOFLAGS")?;
    let mut kept = Vec::new();
    let mut iter = words.into_iter();
    while let Some(flag) = iter.next() {
        if let Some((name, value)) = goflag_name_value(flag) {
            if ["overlay", "modfile", "toolexec", "run", "skip"].contains(&name) {
                if value.is_none() {
                    iter.next().context("missing GOFLAGS argument")?;
                }
                continue;
            }
        }
        kept.push(flag);
    }
    join_goflags(&kept)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ModFile {
    go: Option<String>,
    #[serde(default)]
    replace: Option<Vec<ModReplace>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ModReplace {
    new: ModTarget,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ModTarget {
    path: String,
    #[serde(default)]
    version: String,
}

fn clean(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => (),
            std::path::Component::ParentDir => {
                result.pop();
            }
            c => result.push(c.as_os_str()),
        }
    }
    result
}

fn read_mod(
    go_bin: &Path,
    root: &Path,
    module_dir: &Path,
    env: &BTreeMap<OsString, OsString>,
) -> Result<ModFile> {
    let root = clean(&std::path::absolute(root)?);
    let module_dir = clean(&std::path::absolute(module_dir)?);
    let canonical_root = root.canonicalize()?;
    anyhow::ensure!(
        module_dir.starts_with(&root) && module_dir.canonicalize()?.starts_with(&canonical_root),
        "module escapes managed root"
    );
    let go_mod = module_dir.join("go.mod");
    std::fs::symlink_metadata(&go_mod).context("missing go.mod")?;
    let canonical_mod = go_mod.canonicalize().context("invalid go.mod")?;
    anyhow::ensure!(
        canonical_mod.starts_with(&canonical_root) && canonical_mod.is_file(),
        "go.mod is not a regular file inside managed root"
    );
    let mut cmd = Command::new(go_bin);
    cmd.args(["mod", "edit", "-json"])
        .arg(&go_mod)
        .current_dir(&module_dir)
        .env_clear()
        .envs(env);
    for (key, value) in [
        ("GOWORK", "off"),
        ("GOTOOLCHAIN", "local"),
        ("GOENV", "off"),
        ("GOFLAGS", ""),
        ("GOPROXY", "off"),
        ("GO111MODULE", "on"),
    ] {
        cmd.env(key, value);
    }
    let output = cmd.output().context("go mod edit -json")?;
    anyhow::ensure!(
        output.status.success(),
        "go mod edit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: ModFile =
        serde_json::from_slice(&output.stdout).context("invalid go mod edit JSON")?;
    for rep in parsed.replace.iter().flatten() {
        if !rep.new.version.is_empty() {
            continue;
        }
        let path = Path::new(&rep.new.path);
        let target = clean(&module_dir.join(path));
        anyhow::ensure!(
            target.starts_with(&root),
            "local replace escapes managed root: {}",
            rep.new.path
        );
        let canonical = target
            .canonicalize()
            .with_context(|| format!("invalid local replace {}", rep.new.path))?;
        anyhow::ensure!(
            canonical.starts_with(&canonical_root)
                && !canonical.starts_with(canonical_root.join(".git"))
                && !canonical.starts_with(canonical_root.join(".quicksilver")),
            "local replace escapes managed root: {}",
            rep.new.path
        );
    }
    Ok(parsed)
}

pub fn validate_replacements(root: &Path, module_dir: &Path) -> Result<()> {
    read_mod(
        Path::new("go"),
        root,
        module_dir,
        &std::env::vars_os().collect(),
    )
    .map(|_| ())
}

fn auto_vendor(module_dir: &Path, parsed: &ModFile) -> bool {
    let Some(version) = parsed.go.as_deref() else {
        return false;
    };
    let mut parts = version.split('.');
    let major = parts.next().and_then(|s| s.parse::<u64>().ok());
    let minor = parts.next().and_then(|s| {
        s.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u64>()
            .ok()
    });
    if !major.zip(minor).is_some_and(|v| v >= (1, 14)) || !module_dir.join("vendor").is_dir() {
        return false;
    }
    let workspace = std::fs::read_to_string(module_dir.join("vendor/modules.txt"))
        .ok()
        .and_then(|s| s.lines().next().map(str::to_owned))
        .is_some_and(|line| {
            line.strip_prefix("## ")
                .is_some_and(|annotations| annotations.split(';').any(|a| a.trim() == "workspace"))
        });
    !workspace
}

pub fn detect_nested_modules(
    repo_toplevel: &Path,
    commit: &str,
    prefix: &str,
) -> Result<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_toplevel)
        .args(["ls-tree", "-r", "-z", commit])
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "git ls-tree failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut result = Vec::new();
    for entry in output.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let header = &entry[..tab];
        if !(header.starts_with(b"100644 blob ") || header.starts_with(b"100755 blob ")) {
            continue;
        }
        let path = std::str::from_utf8(&entry[tab + 1..]).context("non-UTF-8 git path")?;
        let Some(relative) = path.strip_prefix(prefix) else {
            continue;
        };
        if !relative.ends_with("/go.mod") {
            continue;
        }
        if relative
            .split('/')
            .take_while(|c| *c != "go.mod")
            .any(|c| c == "vendor" || c == "testdata" || c.starts_with('.') || c.starts_with('_'))
        {
            continue;
        }
        result.push(path.to_owned());
    }
    result.sort();
    result.dedup();
    Ok(result)
}
pub fn warn_nested_modules(repo_toplevel: &Path, commit: &str, prefix: &str) {
    match detect_nested_modules(repo_toplevel, commit, prefix) {
        Ok(paths) if !paths.is_empty() => eprintln!("warning: nested Go module(s) are not enumerated independently as main modules in single-module mode: {}; run with --manifest-path <path> to test a nested module", paths.join(", ")),
        Err(err) => tracing::warn!("cannot inspect nested Go modules: {err:#}"),
        _ => (),
    }
}

impl ResolvedGoEnv {
    pub fn resolve(
        root: &Path,
        module_dir: &Path,
        _mode: WorkspaceMode,
        overrides: &BTreeMap<OsString, OsString>,
    ) -> Result<Self> {
        if std::fs::symlink_metadata(module_dir.join("go.work")).is_ok() {
            bail!("go.work multi-module workspaces are not yet supported; run Quicksilver against an individual module directory or pass --manifest-path <module>/go.mod");
        }
        let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        env.extend(overrides.clone());
        let lexical_root = clean(&std::path::absolute(root)?);
        let lexical_module = clean(&std::path::absolute(module_dir)?);
        let root = root.canonicalize()?;
        anyhow::ensure!(
            lexical_module.starts_with(&lexical_root)
                && module_dir.canonicalize()?.starts_with(&root),
            "module escapes managed root"
        );
        env.insert("GO111MODULE".into(), "on".into());
        let flags = env
            .get(&OsString::from("GOFLAGS"))
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        env.insert("GOFLAGS".into(), sanitized_flags(&flags)?.into());
        env.insert("GOWORK".into(), "off".into());
        let gorace = env.get(&OsString::from("GORACE")).cloned();
        let out = Command::new("go")
            .args(["env", "-json"])
            .current_dir(module_dir)
            .env_clear()
            .envs(&env)
            .output()
            .context("go env")?;
        if !out.status.success() {
            bail!("go env failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        let values: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&out.stdout)?;
        let values: BTreeMap<String, String> = values
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect();
        let get = |key: &str| {
            values
                .get(key)
                .map(String::as_str)
                .filter(|v| !v.is_empty())
                .with_context(|| format!("missing go env {key}"))
        };
        if get("GOOS")? != get("GOHOSTOS")? || get("GOARCH")? != get("GOHOSTARCH")? {
            bail!("cross-target Go testing is unsupported");
        }
        let goroot = get("GOROOT")?.to_owned();
        let go = Path::new(&goroot)
            .join("bin")
            .join(if cfg!(windows) { "go.exe" } else { "go" });
        env.insert("GOROOT".into(), goroot.into());
        env.insert("GOTOOLCHAIN".into(), "local".into());
        let parsed = read_mod(&go, &lexical_root, module_dir, &env)?;
        let auto_vendor = auto_vendor(module_dir, &parsed);
        Ok(Self {
            values,
            go,
            gorace,
            env,
            root,
            auto_vendor,
        })
    }
    pub fn mod_mode<'a>(&'a self, cfg: &'a crate::lang::GoConfig) -> &'a str {
        let flags = self
            .env
            .get(std::ffi::OsStr::new("GOFLAGS"))
            .and_then(|v| v.to_str())
            .unwrap_or_default();
        let inherited = split_goflags(flags)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|flag| match goflag_name_value(flag) {
                Some(("mod", Some(value))) => Some(value),
                _ => None,
            })
            .next_back();
        cfg.mod_mode
            .as_deref()
            .or(inherited)
            .unwrap_or(if self.auto_vendor {
                "vendor"
            } else {
                "readonly"
            })
    }
    pub fn effective_race(&self, configured: bool) -> bool {
        configured
            || self
                .env
                .get(std::ffi::OsStr::new("GOFLAGS"))
                .and_then(|v| v.to_str())
                .is_some_and(inherited_race)
    }
    pub fn command(&self, dir: &Path) -> Command {
        let mut c = Command::new(&self.go);
        c.current_dir(dir).env_clear().envs(&self.env);
        c
    }
    pub fn resolve_import_names(
        &self,
        dir: &Path,
        packages: &[GoPackage],
        workspace_packages: &[GoPackage],
        tags: &[String],
        race: bool,
        mod_mode: &str,
    ) -> Result<BTreeMap<String, String>> {
        let mut names: BTreeMap<_, _> = workspace_packages
            .iter()
            .map(|p| (p.import_path.clone(), p.name.clone()))
            .collect();
        let external: std::collections::BTreeSet<_> = packages
            .iter()
            .flat_map(|p| &p.imports)
            .filter(|p| p.as_str() != "C" && !names.contains_key(*p))
            .cloned()
            .collect();
        if !external.is_empty() {
            let mut cmd = self.command(dir);
            cmd.args(["list", "-e", "-f", "{{.ImportPath}}\t{{.Name}}"]);
            cmd.arg(format!("-mod={mod_mode}"));
            if race {
                cmd.arg("-race");
            }
            if !tags.is_empty() {
                cmd.arg(format!("-tags={}", tags.join(",")));
            }
            cmd.arg("--").args(external);
            let out = cmd.output().context("go list import names")?;
            if !out.status.success() {
                bail!(
                    "go list import names failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((path, name)) = line.split_once('\t') {
                    if !path.is_empty() && !name.is_empty() {
                        names.insert(path.to_owned(), name.to_owned());
                    }
                }
            }
        }
        Ok(names)
    }

    pub fn load_packages(
        &self,
        dir: &Path,
        patterns: &[String],
        tags: &[String],
        race: bool,
        mod_mode: &str,
    ) -> Result<Vec<GoPackage>> {
        self.load_packages_one(dir, patterns, tags, race, mod_mode)
    }

    fn load_packages_one(
        &self,
        dir: &Path,
        patterns: &[String],
        tags: &[String],
        race: bool,
        mod_mode: &str,
    ) -> Result<Vec<GoPackage>> {
        let mut cmd = self.command(dir);
        cmd.args(["list", "-json", "-deps"]);
        cmd.arg(format!("-mod={mod_mode}"));
        if race {
            cmd.arg("-race");
        }
        if !tags.is_empty() {
            cmd.arg(format!("-tags={}", tags.join(",")));
        }
        cmd.args(patterns);
        let out = cmd.output().context("go list")?;
        if !out.status.success() {
            bail!("go list failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        let packages: Vec<GoPackage> = serde_json::Deserializer::from_slice(&out.stdout)
            .into_iter()
            .collect::<std::result::Result<_, _>>()?;
        for pkg in &packages {
            if let Some(err) = &pkg.error {
                bail!("go list {}: {}", pkg.import_path, err);
            }
            if !pkg.deps_errors.is_empty() {
                bail!("go list {}: {:?}", pkg.import_path, pkg.deps_errors);
            }
        }
        Ok(packages)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GoPackage {
    #[serde(default)]
    pub import_path: String,
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub go_files: Vec<String>,
    #[serde(default)]
    pub cgo_files: Vec<String>,
    #[serde(default)]
    pub test_go_files: Vec<String>,
    #[serde(default)]
    pub x_test_go_files: Vec<String>,
    #[serde(default)]
    pub imports: Vec<String>,
    #[serde(default)]
    pub test_imports: Vec<String>,
    #[serde(default)]
    pub x_test_imports: Vec<String>,
    #[serde(default)]
    pub embed_files: Vec<String>,
    #[serde(default)]
    pub test_embed_files: Vec<String>,
    #[serde(default)]
    pub x_test_embed_files: Vec<String>,
    #[serde(default)]
    pub embed_patterns: Vec<String>,
    #[serde(default)]
    pub test_embed_patterns: Vec<String>,
    #[serde(default)]
    pub x_test_embed_patterns: Vec<String>,
    #[serde(default)]
    pub error: Option<serde_json::Value>,
    #[serde(default)]
    pub deps_errors: Vec<serde_json::Value>,
}

#[cfg(test)]
mod goflags_quoting_regression {
    use super::*;
    #[test]
    fn quoted_mod_mode() {
        let env = ResolvedGoEnv {
            values: BTreeMap::new(),
            go: PathBuf::new(),
            gorace: None,
            env: [("GOFLAGS".into(), "'--mod=vendor'".into())]
                .into_iter()
                .collect(),
            root: PathBuf::new(),
            auto_vendor: false,
        };
        assert_eq!(env.mod_mode(&crate::lang::GoConfig::default()), "vendor");
    }
    #[test]
    fn go_quoting_and_flag_names() {
        let raw = r#"'-ldflags=-X "example.com/m/pkg.Version=dev build"' "-x=it's fine" --overlay=bad --mod=vendor --race"#;
        let flags = split_goflags(raw).unwrap();
        assert_eq!(
            flags[0],
            r#"-ldflags=-X "example.com/m/pkg.Version=dev build""#
        );
        assert_eq!(flags[1], "-x=it's fine");
        assert_eq!(
            split_goflags(&join_goflags(&flags).unwrap()).unwrap(),
            flags
        );
        assert!(!sanitized_flags(raw).unwrap().contains("overlay"));
        assert!(inherited_race(raw));
        assert!(!inherited_race("--race --race=false"));
        assert_eq!(
            goflag_name_value("--mod=vendor"),
            Some(("mod", Some("vendor")))
        );
        assert_eq!(goflag_name_value("---mod"), None);
        assert!(split_goflags("'bad").is_err());
        assert!(join_goflags(&["both ' and \" "]).is_err());
    }
}
