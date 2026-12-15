//! SwiftSyntax-based discovery and source instrumentation.
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
};

const SOURCE: &str = include_str!("helper.swift");
static TOOLCHAINS: OnceLock<Mutex<BTreeMap<String, Toolchain>>> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(0);
#[derive(Clone)]
struct Toolchain {
    host: PathBuf,
    key: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Function {
    pub name: String,
    pub start_byte: usize,
    pub body_start_byte: usize,
    pub body_end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub replacements: Vec<String>,
    pub dropped: Option<String>,
}
struct Environment {
    values: BTreeMap<OsString, OsString>,
    overrides: BTreeSet<OsString>,
}

fn effective_environment(
    mut values: BTreeMap<OsString, OsString>,
    overrides: impl IntoIterator<Item = (OsString, OsString)>,
) -> Environment {
    let mut names = BTreeSet::new();
    for (name, value) in overrides {
        names.insert(name.clone());
        values.insert(name, value);
    }
    Environment {
        values,
        overrides: names,
    }
}

/// CLI operations configure the sandbox before using SwiftSyntax. Standalone
/// callers without configured settings use the inherited environment.
fn environment() -> Environment {
    let overrides = crate::sandbox::current()
        .map(|settings| {
            settings
                .swift_environment()
                .iter()
                .map(|(k, v)| (OsString::from(k.as_str()), OsString::from(v.as_str())))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    effective_environment(std::env::vars_os().collect(), overrides)
}

fn environment_key(env: &Environment) -> String {
    let mut hash = Sha256::new();
    hash.update(SOURCE.as_bytes());
    for (key, value) in &env.values {
        let name = key.to_string_lossy();
        let toolchain_input = matches!(
            name.as_ref(),
            "PATH"
                | "DEVELOPER_DIR"
                | "TOOLCHAINS"
                | "SDKROOT"
                | "CC"
                | "CXX"
                | "CPATH"
                | "LIBRARY_PATH"
        ) || name.starts_with("SWIFT_")
            || name.starts_with("DYLD_")
            || name.starts_with("LD_");
        if !toolchain_input && !env.overrides.contains(key) {
            continue;
        }
        for part in [key.as_encoded_bytes(), value.as_encoded_bytes()] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part);
        }
    }
    format!("{:x}", hash.finalize())
}

fn toolchain(env: &Environment) -> Result<Toolchain> {
    let env_key = environment_key(env);
    let cache = TOOLCHAINS.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Some(tc) = cache.lock().unwrap().get(&env_key).cloned() {
        return Ok(tc);
    }
    let output = Command::new("swiftc")
        .env_clear()
        .envs(&env.values)
        .arg("-print-target-info")
        .output()
        .context("run swiftc -print-target-info")?;
    if !output.status.success() {
        bail!(
            "swiftc -print-target-info: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let info: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let resource = info
        .pointer("/paths/runtimeResourcePath")
        .and_then(|v| v.as_str())
        .context("missing Swift runtimeResourcePath")?;
    let host = Path::new(resource).join("host");
    let mut hash = Sha256::new();
    hash.update(env_key.as_bytes());
    hash.update(&output.stdout);
    let tc = Toolchain {
        host,
        key: format!("{:x}", hash.finalize()),
    };
    cache.lock().unwrap().insert(env_key, tc.clone());
    Ok(tc)
}
struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn helper(session: &Path, env: &Environment) -> Result<PathBuf> {
    let tc = toolchain(env)?;
    let bin = session.join("bin");
    std::fs::create_dir_all(&bin)?;
    let target = bin.join(format!("qs-swift-helper-{}", &tc.key[..24]));
    if target.is_file() {
        return Ok(target);
    }
    let tmp_root = session.join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    let dir = loop {
        let dir = tmp_root.join(format!(
            "swift-helper-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&dir) {
            Ok(()) => break TempDir(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let src = dir.0.join("helper.swift");
    let output_bin = dir.0.join("helper");
    std::fs::write(&src, SOURCE)?;
    let output = Command::new("swiftc")
        .env_clear()
        .envs(&env.values)
        .arg("-I")
        .arg(&tc.host)
        .arg("-L")
        .arg(&tc.host)
        .args(["-Xlinker", "-rpath", "-Xlinker"])
        .arg(&tc.host)
        .arg("-module-cache-path")
        .arg(dir.0.join("module-cache"))
        .arg(&src)
        .arg("-o")
        .arg(&output_bin)
        .output()
        .context("compile SwiftSyntax helper")?;
    if !output.status.success() {
        bail!(
            "SwiftSyntax helper compilation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::rename(&output_bin, &target)?;
    Ok(target)
}
fn call(session: &Path, request: serde_json::Value) -> Result<serde_json::Value> {
    let env = environment();
    let mut child = Command::new(helper(session, &env)?)
        .env_clear()
        .envs(&env.values)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start SwiftSyntax helper")?;
    child
        .stdin
        .take()
        .context("missing helper stdin")?
        .write_all(&serde_json::to_vec(&request)?)?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "SwiftSyntax helper failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let mut response: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("decode SwiftSyntax helper response")?;
    response
        .as_object_mut()
        .and_then(|v| v.remove("value"))
        .context("missing SwiftSyntax helper value")
}
pub(crate) fn scan(session: &Path, source: &str) -> Result<Vec<Function>> {
    Ok(serde_json::from_value(call(
        session,
        serde_json::json!({"cmd":"scan", "source":source}),
    )?)?)
}
pub(crate) type RenderArms = BTreeMap<usize, (u32, Vec<(String, String)>)>;

pub(crate) fn render(session: &Path, source: &str, arms: &RenderArms) -> Result<String> {
    let arms: Vec<_> = arms.iter().map(|(key, (site, variants))| serde_json::json!({"key":key,"site":site,"variants":variants})).collect();
    Ok(serde_json::from_value(call(
        session,
        serde_json::json!({"cmd":"render", "source":source, "arms":arms}),
    )?)?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn helper_uses_effective_environment_and_keys_cache_by_it() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("toolchain");
        std::fs::create_dir(&bin).unwrap();
        let compiler = bin.join("swiftc");
        std::fs::write(
            &compiler,
            r##"#!/bin/sh
printf '%s:%s\n' "$QS_SWIFT_TEST_SETTING" "$1" >> "$QS_SWIFT_TEST_TRACE"
if [ "$1" = '-print-target-info' ]; then
  printf '%s\n' '{"paths":{"runtimeResourcePath":"/fixture"}}'
  exit 0
fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = '-o' ]; then shift; printf 'helper' > "$1"; exit 0; fi
  shift
done
exit 1
"##,
        )
        .unwrap();
        std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o755)).unwrap();
        let trace = temp.path().join("trace");
        let mut values = BTreeMap::new();
        values.insert("PATH".into(), bin.into_os_string());
        values.insert("QS_SWIFT_TEST_TRACE".into(), trace.clone().into_os_string());
        let first_env = effective_environment(
            values.clone(),
            [("QS_SWIFT_TEST_SETTING".into(), "first".into())],
        );
        let first = helper(temp.path(), &first_env).unwrap();
        values.insert("UNRELATED_SESSION_VARIABLE".into(), "different".into());
        let same_env = effective_environment(
            values.clone(),
            [("QS_SWIFT_TEST_SETTING".into(), "first".into())],
        );
        assert_eq!(helper(temp.path(), &same_env).unwrap(), first);
        let second_env =
            effective_environment(values, [("QS_SWIFT_TEST_SETTING".into(), "second".into())]);
        let second = helper(temp.path(), &second_env).unwrap();
        assert_ne!(first, second);
        let log = std::fs::read_to_string(trace).unwrap();
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            [
                "first:-print-target-info",
                "first:-I",
                "second:-print-target-info",
                "second:-I"
            ]
        );
    }
}
