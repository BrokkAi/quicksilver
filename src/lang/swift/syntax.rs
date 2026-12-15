//! SwiftSyntax-based discovery and source instrumentation.
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    },
};

const SOURCE: &str = include_str!("helper.swift");
static TOOLCHAIN: OnceLock<std::result::Result<Toolchain, String>> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(0);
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
fn toolchain() -> Result<&'static Toolchain> {
    TOOLCHAIN
        .get_or_init(|| {
            (|| -> Result<Toolchain> {
                let output = Command::new("swiftc")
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
                hash.update(SOURCE.as_bytes());
                hash.update(&output.stdout);
                hash.update(
                    std::env::var_os("PATH")
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_bytes(),
                );
                Ok(Toolchain {
                    host,
                    key: format!("{:x}", hash.finalize()),
                })
            })()
            .map_err(|e| format!("{e:#}"))
        })
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
}
struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn helper(session: &Path) -> Result<PathBuf> {
    let tc = toolchain()?;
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
    let mut child = Command::new(helper(session)?)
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
