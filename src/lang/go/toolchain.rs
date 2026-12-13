//! Resolve and invoke the target Go toolchain with a controlled workspace.
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone)]
pub enum WorkspaceMode {
    Module,
    Work(PathBuf),
}

impl WorkspaceMode {
    pub fn detect(dir: &Path) -> Self {
        let work = dir.join("go.work");
        if work.is_file() {
            Self::Work(work)
        } else {
            Self::Module
        }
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
            Some(("race", None | Some("true"))) => Some(true),
            Some(("race", Some("false"))) => Some(false),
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

/// Validate local replacements without following paths outside the managed tree.
/// A syntax we cannot confidently parse is refused rather than allowed through.
pub fn validate_replacements(root: &Path, module_dir: &Path) -> Result<()> {
    let root = root.canonicalize()?;
    let module_dir = module_dir.canonicalize()?;
    if !module_dir.starts_with(&root) {
        bail!("module escapes managed root");
    }
    let contents = std::fs::read_to_string(module_dir.join("go.mod"))?;
    let mut in_replace = false;
    for raw in contents.lines() {
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with("//") {
            continue;
        }
        // Go accepts raw strings and escape sequences that a shell lexer
        // interprets differently. Refuse them rather than misclassify a path.
        if (in_replace || raw.starts_with("replace")) && (raw.contains('`') || raw.contains('\\')) {
            bail!("unsupported go.mod replace quoting");
        }
        let line = raw.split("//").next().unwrap_or("").trim();
        if in_replace && line == ")" {
            in_replace = false;
            continue;
        }
        let directive = if in_replace {
            line
        } else if let Some(rest) = line.strip_prefix("replace") {
            if !rest.starts_with(char::is_whitespace) && !rest.starts_with('(') {
                continue;
            }
            let rest = rest.trim();
            if rest == "(" {
                in_replace = true;
                continue;
            }
            rest
        } else {
            continue;
        };
        let parts = shell_words::split(directive).context("invalid go.mod replace")?;
        let Some(pos) = parts.iter().position(|x| x == "=>") else {
            bail!("invalid go.mod replace");
        };
        if pos == 0 || pos + 1 >= parts.len() || parts.len() > pos + 3 {
            bail!("invalid go.mod replace");
        }
        let target = &parts[pos + 1];
        let path = Path::new(target);
        if path.is_absolute()
            || target.starts_with("./")
            || target.starts_with("../")
            || target == "."
            || target == ".."
        {
            let canonical = module_dir
                .join(path)
                .canonicalize()
                .with_context(|| format!("invalid local replace {target}"))?;
            if !canonical.starts_with(&root) {
                bail!("local replace escapes managed root: {target}");
            }
        }
    }
    if in_replace {
        bail!("unterminated go.mod replace block");
    }
    Ok(())
}

/// Validate every local workspace use and replacement before invoking Go.
pub fn validate_workspace(root: &Path, work: &Path) -> Result<()> {
    let root = root.canonicalize()?;
    let workspace_root = work
        .parent()
        .context("workspace has no parent")?
        .canonicalize()?;
    let work = work.canonicalize()?;
    if !work.starts_with(&root) {
        bail!("workspace escapes managed root");
    }
    let base = work.parent().context("workspace has no parent")?;
    let contents = std::fs::read_to_string(&work)?;
    let mut block: Option<&str> = None;
    let mut uses = 0usize;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        // Refuse escapes rather than guessing Go's quoted-string semantics.
        if line.contains('\\') || line.contains('`') {
            bail!("unsupported workspace quoting");
        }
        let line = line.split("//").next().unwrap_or("").trim();
        if line == ")" {
            if block.take().is_none() {
                bail!("unexpected workspace block end");
            }
            continue;
        }
        let (kind, directive) = if let Some(kind) = block {
            (kind, line)
        } else if let Some(rest) = line
            .strip_prefix("use")
            .filter(|s| s.starts_with(char::is_whitespace) || s.starts_with('('))
        {
            ("use", rest.trim())
        } else if let Some(rest) = line
            .strip_prefix("replace")
            .filter(|s| s.starts_with(char::is_whitespace) || s.starts_with('('))
        {
            ("replace", rest.trim())
        } else {
            continue;
        };
        if directive == "(" {
            if block.is_some() {
                bail!("nested workspace block");
            }
            block = Some(kind);
            continue;
        }
        let words = shell_words::split(directive).context("invalid workspace directive")?;
        if kind == "use" {
            if words.len() != 1 {
                bail!("invalid workspace use");
            }
            let target = base
                .join(&words[0])
                .canonicalize()
                .context("workspace use target")?;
            if !target.starts_with(&root) {
                bail!("workspace use escapes managed root");
            }
            if !target.starts_with(&workspace_root) {
                bail!("go.work use target '{}' lies outside workspace root '{}'; place go.work at the common ancestor or run from repository root", words[0], workspace_root.display());
            }
            validate_replacements(&root, &target)?;
            uses += 1;
        } else {
            let arrow = words
                .iter()
                .position(|s| s == "=>")
                .context("invalid workspace replace")?;
            if arrow == 0 || arrow + 1 >= words.len() || words.len() > arrow + 3 {
                bail!("invalid workspace replace");
            }
            let target = &words[arrow + 1];
            let path = Path::new(target);
            if path.is_absolute()
                || target.starts_with("./")
                || target.starts_with("../")
                || target == "."
                || target == ".."
            {
                let resolved = base
                    .join(path)
                    .canonicalize()
                    .context("workspace replace target")?;
                if !resolved.starts_with(&root) {
                    bail!("workspace replace escapes managed root");
                }
            }
        }
    }
    if block.is_some() {
        bail!("unterminated workspace block");
    }
    if uses == 0 {
        bail!("workspace contains no use directives");
    }
    Ok(())
}

impl ResolvedGoEnv {
    pub fn resolve(
        root: &Path,
        module_dir: &Path,
        mode: WorkspaceMode,
        overrides: &BTreeMap<OsString, OsString>,
    ) -> Result<Self> {
        let root = root.canonicalize()?;
        if !module_dir.canonicalize()?.starts_with(&root) {
            bail!("project directory escapes managed root");
        }
        if matches!(mode, WorkspaceMode::Module) {
            validate_replacements(&root, module_dir)?;
        }
        let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        env.extend(overrides.clone());
        env.insert("GO111MODULE".into(), "on".into());
        let flags = env
            .get(&OsString::from("GOFLAGS"))
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if matches!(mode, WorkspaceMode::Work(_))
            && split_goflags(&flags)?
                .iter()
                .any(|flag| goflag_name_value(flag) == Some(("mod", Some("mod"))))
        {
            bail!(
                "GOFLAGS=-mod=mod is not supported in a go.work workspace; use readonly or vendor"
            );
        }
        env.insert("GOFLAGS".into(), sanitized_flags(&flags)?.into());
        let work = match mode {
            WorkspaceMode::Module => OsString::from("off"),
            WorkspaceMode::Work(path) => {
                if !path.is_absolute() {
                    bail!("GOWORK must be absolute");
                }
                validate_workspace(&root, &path)?;
                let path = path.canonicalize()?;
                if !path.starts_with(&root) {
                    bail!("GOWORK escapes managed root");
                }
                path.into_os_string()
            }
        };
        env.insert("GOWORK".into(), work);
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
        let go = Path::new(get("GOROOT")?)
            .join("bin")
            .join(if cfg!(windows) { "go.exe" } else { "go" });
        Ok(Self {
            values,
            go,
            gorace,
            env,
            root,
            auto_vendor: module_dir.join("vendor/modules.txt").is_file(),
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
    pub fn load_packages(
        &self,
        dir: &Path,
        patterns: &[String],
        tags: &[String],
        race: bool,
        mod_mode: &str,
    ) -> Result<Vec<GoPackage>> {
        if patterns == ["./..."] {
            if let Some(work) = self.env.get(std::ffi::OsStr::new("GOWORK")) {
                if work != "off" {
                    let work = Path::new(work);
                    let output = self
                        .command(dir)
                        .args(["work", "edit", "-json"])
                        .output()
                        .context("go work edit -json")?;
                    if !output.status.success() {
                        bail!("go work edit: {}", String::from_utf8_lossy(&output.stderr));
                    }
                    #[derive(Deserialize)]
                    #[serde(rename_all = "PascalCase")]
                    struct Use {
                        disk_path: String,
                    }
                    // `Use` is a reserved Rust keyword, and its JSON spelling is exact.
                    #[derive(Deserialize)]
                    struct WorkFile {
                        #[serde(rename = "Use", default)]
                        uses: Vec<Use>,
                    }
                    let parsed: WorkFile = serde_json::from_slice(&output.stdout)?;
                    let dir = dir.canonicalize()?;
                    let mut module_patterns = Vec::new();
                    for entry in parsed.uses {
                        let module = work
                            .parent()
                            .context("workspace has no parent")?
                            .join(entry.disk_path)
                            .canonicalize()?;
                        let relative = module
                            .strip_prefix(&dir)
                            .context("workspace module escapes package root")?;
                        let relative = crate::util::rel_slash(relative);
                        module_patterns.push(if relative.is_empty() {
                            "./...".to_owned()
                        } else {
                            format!("./{relative}/...")
                        });
                    }
                    anyhow::ensure!(!module_patterns.is_empty(), "workspace has no modules");
                    let mut packages =
                        self.load_packages_one(&dir, &module_patterns, tags, race, mod_mode)?;
                    packages.sort_by(|a, b| a.import_path.cmp(&b.import_path));
                    return Ok(packages);
                }
            }
        }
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
