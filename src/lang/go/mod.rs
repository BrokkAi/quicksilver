//! Go toolchain adapter and the build inputs pinned to Go maps and runs.
pub mod baseline;
pub(crate) mod batch;
pub mod build;
pub mod builtin;
pub(crate) mod capture;
pub mod discover;
pub mod edited;
pub mod helper;
pub(crate) mod management;
pub mod schema;
pub mod selection;
pub mod test_run;
pub mod toolchain;

use serde::{Deserialize, Serialize};

pub const GO_SCHEMA_EPOCH: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoWorkspaceMode {
    #[default]
    Module,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub race: bool,
    #[serde(default)]
    pub short: bool,
    #[serde(default)]
    pub include_generated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin_target: Option<String>,
}

/// Canonical secret-free Go build/test provenance pinned across map,
/// state, baseline, staged binaries, reports, and built-in resume.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoProvenance {
    pub schema_epoch: u32,
    pub workspace_mode: GoWorkspaceMode,
    pub workspace_key: String,
    pub prefix: String,
    pub commit: String,
    pub go_version: String,
    pub goos: String,
    pub goarch: String,
    pub cgo_enabled: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub race: bool,
    #[serde(default)]
    pub short: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_mode: Option<String>,
    #[serde(default)]
    pub include_generated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goexperiment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gorace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goflags_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_env_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_env_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_env_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mutation_packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_tests: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip_tests: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoRuntimeTarget {
    pub import_path: String,
    pub generated_rel_path: String,
}
