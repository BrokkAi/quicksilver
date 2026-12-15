pub mod go;
pub mod rust;
mod session;
pub(crate) use session::Session;
pub(crate) mod swift;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub use go::{GoConfig, GoProvenance, GoRuntimeTarget, GoWorkspaceMode, GO_SCHEMA_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    Rust,
    Go,
    Swift,
}

impl Language {
    pub fn uses_mbx(self) -> bool {
        matches!(self, Language::Rust)
    }
}

pub fn workspace_key(prefix: &str) -> String {
    if prefix.is_empty() {
        "root".into()
    } else {
        crate::util::sha256_bytes(prefix.as_bytes())[..12].into()
    }
}

pub fn detect_language(
    project_root: &Path,
    cli_lang: Option<Language>,
    file_lang: Option<Language>,
) -> Result<Language> {
    if let Some(lang) = cli_lang.or(file_lang) {
        return Ok(lang);
    }
    let rust = project_root.join("Cargo.toml").is_file();
    let go = project_root.join("go.mod").is_file()
        || std::fs::symlink_metadata(project_root.join("go.work")).is_ok();
    if project_root.join("Package.swift").is_file() {
        if rust || go {
            bail!("multiple project manifests including Package.swift exist; select --lang or config language");
        }
        return Ok(Language::Swift);
    }
    match (rust, go) {
        (true, false) => Ok(Language::Rust),
        (false, true) => Ok(Language::Go),
        (true, true) => {
            bail!("both Cargo.toml and go.mod or go.work exist; select --lang or config language")
        }
        (false, false) => bail!(
            "no Cargo.toml, go.mod, go.work, or Package.swift found in {}",
            project_root.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_detection_and_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(detect_language(root, None, None).is_err());
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        assert_eq!(detect_language(root, None, None).unwrap(), Language::Rust);
        std::fs::write(root.join("go.mod"), "").unwrap();
        assert!(detect_language(root, None, None).is_err());
        assert_eq!(
            detect_language(root, None, Some(Language::Go)).unwrap(),
            Language::Go
        );
        assert_eq!(
            detect_language(root, Some(Language::Rust), Some(Language::Go)).unwrap(),
            Language::Rust
        );
        std::fs::remove_file(root.join("Cargo.toml")).unwrap();
        assert_eq!(detect_language(root, None, None).unwrap(), Language::Go);
        std::fs::remove_file(root.join("go.mod")).unwrap();
        std::fs::write(root.join("go.work"), "").unwrap();
        assert_eq!(detect_language(root, None, None).unwrap(), Language::Go);
        std::fs::write(root.join("Package.swift"), "").unwrap();
        assert!(detect_language(root, None, None).is_err());
        std::fs::remove_file(root.join("go.work")).unwrap();
        assert_eq!(detect_language(root, None, None).unwrap(), Language::Swift);
        assert_eq!(workspace_key(""), "root");
        assert_eq!(
            workspace_key("example/"),
            &crate::util::sha256_bytes(b"example/")[..12]
        );
    }
}
