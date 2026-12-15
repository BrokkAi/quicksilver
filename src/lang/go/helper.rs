//! Embedded Go helper built against the selected host toolchain.
use super::toolchain::ResolvedGoEnv;
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
};

const SOURCES: &[(&str, &str)] = &[
    ("go.mod", include_str!("go.mod")),
    ("helper.go", include_str!("helper.go")),
    ("mutations.go", include_str!("mutations.go")),
];
const PROTOCOL_VERSION: u64 = 2;
static NEXT: AtomicU64 = AtomicU64::new(0);

pub struct GoHelper {
    binary: PathBuf,
    built: bool,
}
struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl GoHelper {
    pub(crate) fn for_config(cfg: &crate::config::Config) -> Result<Self> {
        let root = crate::worktree::repo_of(&cfg.repo_root)?.toplevel;
        let mut overrides: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString> = cfg
            .build_env
            .iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        overrides.insert("GOENV".into(), "off".into());
        let env = super::toolchain::ResolvedGoEnv::resolve(
            &root,
            &cfg.repo_root,
            super::toolchain::WorkspaceMode::detect(&cfg.repo_root),
            &overrides,
        )?;
        Self::ensure(&cfg.paths().session, &env)
    }
    pub fn ensure(session: &Path, env: &ResolvedGoEnv) -> Result<Self> {
        Self::ensure_mode(session, env, false)
    }
    /// Build the dedicated helper used by the differential negative-control test.
    #[doc(hidden)]
    pub fn ensure_for_tests(session: &Path, env: &ResolvedGoEnv) -> Result<Self> {
        Self::ensure_mode(session, env, true)
    }
    fn ensure_mode(session: &Path, env: &ResolvedGoEnv, test_mode: bool) -> Result<Self> {
        let get = |key: &str| {
            env.values
                .get(key)
                .with_context(|| format!("missing Go env {key}"))
        };
        let mut hash = Sha256::new();
        for (name, contents) in SOURCES {
            hash.update(name.as_bytes());
            hash.update(contents.as_bytes());
        }
        for value in [get("GOVERSION")?, get("GOHOSTOS")?, get("GOHOSTARCH")?] {
            hash.update(value.as_bytes());
        }
        hash.update(PROTOCOL_VERSION.to_be_bytes());
        if test_mode {
            hash.update(b"test-helper");
        }
        let key = format!("{:x}", hash.finalize());
        let bin = session.join("bin");
        std::fs::create_dir_all(&bin)?;
        let binary = bin.join(format!(
            "qs-go-helper-{}{}",
            &key[..16],
            if cfg!(windows) { ".exe" } else { "" }
        ));
        if binary.is_file() {
            return Ok(Self {
                binary,
                built: false,
            });
        }
        let tmp_root = session.join("tmp");
        std::fs::create_dir_all(&tmp_root)?;
        let tmp = loop {
            let path = tmp_root.join(format!(
                "helper-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => break TempDir(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.into()),
            }
        };
        for (name, contents) in SOURCES {
            std::fs::write(tmp.0.join(name), contents)?;
        }
        let tmp_bin = tmp.0.join("helper-bin");
        let mut command = env.command(&tmp.0);
        command
            .env("GOTOOLCHAIN", "local")
            .env("GOWORK", "off")
            .env("GOENV", "off")
            .env("GO111MODULE", "on")
            .env("GOFLAGS", "")
            .env("GOOS", get("GOHOSTOS")?)
            .env("GOARCH", get("GOHOSTARCH")?)
            .env("CGO_ENABLED", "0")
            .arg("build")
            .arg("-buildvcs=false");
        if test_mode {
            command.arg("-ldflags=-X=main.qsIdentityTestMode=enabled");
        }
        let output = command.arg("-o").arg(&tmp_bin).arg(".").output()?;
        if !output.status.success() {
            bail!(
                "Go helper build failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::fs::rename(tmp_bin, &binary)?;
        Ok(Self {
            binary,
            built: true,
        })
    }
    pub(crate) fn build_invocations(&self) -> u64 {
        u64::from(self.built)
    }
    fn call(&self, mut request: serde_json::Value) -> Result<serde_json::Value> {
        request
            .as_object_mut()
            .context("helper request must be an object")?
            .insert("version".into(), PROTOCOL_VERSION.into());
        let mut child = std::process::Command::new(&self.binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("missing helper stdin")?
            .write_all(&serde_json::to_vec(&request)?)?;
        let output = child.wait_with_output()?;
        if !output.status.success() {
            bail!("helper failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        let response: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        anyhow::ensure!(
            response.get("version").and_then(|v| v.as_u64()) == Some(PROTOCOL_VERSION),
            "Go helper protocol version mismatch"
        );
        if response.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            bail!(
                "helper: {}",
                response.get("error").unwrap_or(&serde_json::Value::Null)
            );
        }
        Ok(response)
    }
}

impl GoHelper {
    pub fn locate_all(&self, source: &str) -> Result<Vec<crate::locate::Located>> {
        self.locate(source, "")
    }
    pub fn locate(&self, source: &str, fqn: &str) -> Result<Vec<crate::locate::Located>> {
        #[derive(serde::Deserialize)]
        struct Location {
            name: String,
            line: usize,
            start: usize,
            end: usize,
        }
        let response =
            self.call(serde_json::json!({"cmd":"locate", "source":source, "fqn":fqn}))?;
        let locations: Vec<Location> = serde_json::from_value(
            response
                .get("locations")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([])),
        )?;
        Ok(locations
            .into_iter()
            .map(|v| crate::locate::Located {
                name: v.name,
                line: v.line,
                body: v.start..v.end,
            })
            .collect())
    }
}

impl GoHelper {
    fn call_command<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        command: &str,
        request: &T,
    ) -> Result<R> {
        let mut request = serde_json::to_value(request)?;
        request
            .as_object_mut()
            .context("helper request must be an object")?
            .insert("cmd".to_owned(), command.into());
        Ok(serde_json::from_value(self.call(request)?)?)
    }
    pub fn scan(&self, request: &ScanRequest) -> Result<ScanResponse> {
        self.call_command("scan", request)
    }
    pub fn scan_discovery(&self, request: &ScanRequest) -> Result<ScanResponse> {
        let scan: ScanResponse = self.call_command("scan-discovery", request)?;
        anyhow::ensure!(
            scan.functions.iter().all(|f| f.builtin_variants.is_some()),
            "Go discovery omitted builtin variants"
        );
        Ok(scan)
    }
    pub fn callers(&self, request: &CallersRequest) -> Result<CallersResponse> {
        self.call_command("callers", request)
    }
    pub fn catalog_tests(&self, request: &CatalogTestsRequest) -> Result<CatalogTestsResponse> {
        self.call_command("catalog-tests", request)
    }
    pub fn render_file_schema(
        &self,
        request: &RenderSchemaRequest,
    ) -> Result<RenderSchemaResponse> {
        self.call_command("render-file-schema", request)
    }
}

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoHelperPackage {
    pub import_path: String,
    pub dir: PathBuf,
    #[serde(default)]
    pub go_files: Vec<String>,
    #[serde(default)]
    pub cgo_files: Vec<String>,
    #[serde(default)]
    pub test_files: Vec<String>,
    #[serde(default)]
    pub test_go_files: Vec<String>,
    #[serde(default)]
    pub x_test_go_files: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanRequest {
    pub workspace_root: PathBuf,
    #[serde(default)]
    pub include_generated: bool,
    #[serde(default)]
    pub import_names: BTreeMap<String, String>,
    pub packages: Vec<GoHelperPackage>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoReturn {
    pub type_src: String,
    pub kind: String,
    pub named: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScannedGoFn {
    #[serde(default)]
    pub builtin_variants: Option<Vec<GoBuiltinVariant>>,
    pub package: String,
    pub rel_path: PathBuf,
    pub fqn: String,
    pub fn_start_byte: usize,
    pub fn_end_byte: usize,
    pub body_start_byte: usize,
    pub body_end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub void: bool,
    pub var_init_reachable: bool,
    #[serde(default)]
    pub trivial_body: String,
    #[serde(default)]
    pub returns: Vec<GoReturn>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoBuiltinVariant {
    pub replacement: String,
    pub builtin_assignments: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DroppedGoFn {
    pub path: PathBuf,
    pub fqn: String,
    pub reason: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoGenericParam {
    pub name: String,
    pub constraint: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoGenericType {
    pub source_rel_path: String,
    pub params: Vec<GoGenericParam>,
    pub source_imports: BTreeMap<String, String>,
    pub source_dot_import: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanResponse {
    #[serde(default)]
    pub import_names: BTreeMap<String, String>,
    #[serde(default)]
    pub package_generic_types: BTreeMap<String, BTreeMap<String, GoGenericType>>,
    #[serde(default)]
    pub functions: Vec<ScannedGoFn>,
    #[serde(default)]
    pub dropped: Vec<DroppedGoFn>,
    #[serde(default)]
    pub test_lines: BTreeMap<PathBuf, [usize; 2]>,
    #[serde(default)]
    pub package_symbols: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub shadowed_predeclared: BTreeMap<String, Vec<String>>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogTestsRequest {
    pub packages: Vec<GoHelperPackage>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogTestsResponse {
    #[serde(default)]
    pub tests: BTreeMap<String, Vec<String>>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CallerCandidate {
    pub name: String,
    pub fqn: String,
    pub rel_path: PathBuf,
    pub fn_start_byte: usize,
    pub fn_end_byte: usize,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CallersRequest {
    pub workspace_root: PathBuf,
    pub files: Vec<PathBuf>,
    pub candidates: Vec<CallerCandidate>,
    #[serde(default)]
    pub include_tests: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CallersResponse {
    #[serde(default)]
    pub callers: BTreeMap<String, Vec<PathBuf>>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoVariantRequest {
    pub index: i32,
    pub mutant_id: String,
    pub kind: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub assignments: Vec<String>,
    #[serde(default)]
    pub return_stmts: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoSiteRequest {
    pub site_id: u32,
    pub slot: usize,
    pub fqn: String,
    pub body_start_byte: usize,
    pub body_end_byte: usize,
    pub identity_variant: Option<i32>,
    #[serde(default)]
    pub variants: Vec<GoVariantRequest>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RenderSchemaRequest {
    #[serde(default)]
    pub import_names: BTreeMap<String, String>,
    #[serde(default)]
    pub package_generic_types: BTreeMap<String, GoGenericType>,
    pub workspace_root: PathBuf,
    pub rel_path: PathBuf,
    #[serde(default)]
    pub package_files: Vec<PathBuf>,
    pub clean_sha256: String,
    #[serde(default)]
    pub package_symbols: Vec<String>,
    #[serde(default)]
    pub package_shadowed_predeclared: Vec<String>,
    #[serde(default)]
    pub sites: Vec<GoSiteRequest>,
    #[serde(default)]
    pub allow_recover_for_test: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppliedGoVariant {
    pub index: i32,
    pub mutant_id: String,
    pub call_start: usize,
    pub call_end: usize,
    pub helper_start: usize,
    pub helper_end: usize,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppliedGoSite {
    pub site_id: u32,
    pub prologue_start: usize,
    pub prologue_end: usize,
    #[serde(default)]
    pub variants: Vec<AppliedGoVariant>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RejectedGoVariant {
    pub site_id: u32,
    pub variant: i32,
    pub mutant_id: String,
    pub reason: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RenderSchemaResponse {
    pub patched_source: String,
    #[serde(default)]
    pub applied_sites: Vec<AppliedGoSite>,
    #[serde(default)]
    pub rejected_variants: Vec<RejectedGoVariant>,
    #[serde(default)]
    pub needs_physical_compile_check: Vec<RejectedGoVariant>,
}
