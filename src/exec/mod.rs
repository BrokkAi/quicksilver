use crate::types::Outcome;
use anyhow::Result;
use std::fs::{self, OpenOptions};
use std::io::Write;

pub use crate::lang::rust::build;
pub mod edited;
#[cfg(unix)]
mod pipes;
pub mod process;
pub mod schema;
pub mod test;

pub struct ExecResult {
    pub outcomes: Vec<Outcome>,
    /// Real `cargo` invocations, not per-mutant Outcome.build flags.
    pub cargo_invocations: u64,
    /// Selected tests for each executed mutant, used for proptest survivor notes.
    pub(crate) selected_test_ids: std::collections::HashMap<String, Vec<String>>,
}

pub(crate) fn append_outcome(path: &std::path::Path, outcome: &Outcome) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut f, outcome)?;
    f.write_all(b"\n")?;
    Ok(())
}

pub(crate) fn load_resume(path: &std::path::Path) -> Result<Vec<Outcome>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path)?;
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        out.push(serde_json::from_str(line)?);
    }
    Ok(out)
}

/// Bind built-in run's append-only verdicts to a compilation profile before
/// reading them. Start a new log before publishing a changed profile, so a
/// stopped run cannot label older verdicts as belonging to the new build.
pub(crate) fn prepare_outcomes(
    path: &std::path::Path,
    profile: &crate::cargo_profile::CargoProfile,
    resume: bool,
) -> Result<Vec<Outcome>> {
    let provenance = path.with_extension("profile.json");
    let go_sidecar = path.with_extension("go.json");
    if resume && path.is_file() {
        anyhow::ensure!(
            !go_sidecar.is_file(),
            "saved outcomes belong to Go; start a new run without --resume"
        );
    } else if go_sidecar.is_file() {
        fs::remove_file(&go_sidecar)?;
    }
    let outcomes = if resume && path.is_file() {
        let prior: crate::cargo_profile::CargoProfile = if provenance.is_file() {
            serde_json::from_slice(&fs::read(&provenance)?)?
        } else {
            Default::default()
        };
        anyhow::ensure!(prior == *profile,
            "Cargo compilation profile differs from the built-in run's saved outcomes; start a new run without --resume");
        load_resume(path)?
    } else {
        if path.is_file() {
            fs::remove_file(path)?;
        }
        Vec::new()
    };
    crate::util::write_atomic(&provenance, serde_json::to_vec(profile)?)?;
    Ok(outcomes)
}

/// Bind Go built-in outcomes to their canonical provenance in a separate sidecar.
pub(crate) struct GoRunResumeSpec<'a> {
    pub provenance: &'a crate::lang::GoProvenance,
    pub commit: &'a str,
    pub candidate_digest: &'a str,
    pub exec_policy_digest: &'a str,
    pub green_tests_digest: &'a str,
    pub identity_sample: usize,
    pub schema_batch_size: usize,
}

pub(crate) fn prepare_go_outcomes(
    path: &std::path::Path,
    spec: &GoRunResumeSpec<'_>,
    resume: bool,
) -> Result<Vec<Outcome>> {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq)]
    struct GoRunIdentity {
        commit: String,
        provenance: crate::lang::GoProvenance,
        candidate_digest: String,
        #[serde(default)]
        exec_policy_digest: Option<String>,
        #[serde(default)]
        green_tests_digest: Option<String>,
        #[serde(default)]
        identity_sample: Option<usize>,
        #[serde(default)]
        schema_batch_size: Option<usize>,
    }
    let current = GoRunIdentity {
        commit: spec.commit.to_owned(),
        provenance: spec.provenance.clone(),
        candidate_digest: spec.candidate_digest.to_owned(),
        exec_policy_digest: Some(spec.exec_policy_digest.to_owned()),
        green_tests_digest: Some(spec.green_tests_digest.to_owned()),
        identity_sample: Some(spec.identity_sample),
        schema_batch_size: Some(spec.schema_batch_size),
    };
    let sidecar = path.with_extension("go.json");
    let outcomes = if resume && (path.is_file() || sidecar.is_file()) {
        anyhow::ensure!(
            sidecar.is_file(),
            "Go outcomes have no provenance; start a new run without --resume"
        );
        let bytes = fs::read(&sidecar)?;
        let prior: GoRunIdentity = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            prior == current,
            "Go commit, provenance, execution policy, green test suite, or candidate set differs from saved outcomes; start a new run without --resume"
        );
        load_resume(path)?
    } else {
        if path.is_file() {
            fs::remove_file(path)?;
        }
        Vec::new()
    };
    crate::util::write_atomic(&sidecar, serde_json::to_vec(&current)?)?;
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_resume_refuses_identity_drift_without_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("outcomes.jsonl");
        let sidecar = path.with_extension("go.json");
        let provenance = crate::lang::GoProvenance::default();
        let mut spec = GoRunResumeSpec {
            provenance: &provenance,
            commit: "a",
            candidate_digest: "b",
            exec_policy_digest: "c",
            green_tests_digest: "d",
            identity_sample: 0,
            schema_batch_size: 2,
        };
        prepare_go_outcomes(&path, &spec, false).unwrap();
        fs::write(&path, b"journal").unwrap();
        let current = fs::read(&sidecar).unwrap();
        let mut legacy: serde_json::Value = serde_json::from_slice(&current).unwrap();
        for key in [
            "exec_policy_digest",
            "green_tests_digest",
            "identity_sample",
            "schema_batch_size",
        ] {
            legacy.as_object_mut().unwrap().remove(key);
        }
        fs::write(&sidecar, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let old = fs::read(&sidecar).unwrap();
        assert!(prepare_go_outcomes(&path, &spec, true).is_err());
        assert_eq!(fs::read(&sidecar).unwrap(), old);
        assert_eq!(fs::read(&path).unwrap(), b"journal");
        fs::write(&sidecar, &current).unwrap();
        for i in 0..4 {
            match i {
                0 => spec.exec_policy_digest = "changed",
                1 => spec.green_tests_digest = "changed",
                2 => spec.identity_sample = 1,
                _ => spec.schema_batch_size = 1,
            }
            assert!(prepare_go_outcomes(&path, &spec, true).is_err());
            assert_eq!(fs::read(&sidecar).unwrap(), current);
            assert_eq!(fs::read(&path).unwrap(), b"journal");
            spec.exec_policy_digest = "c";
            spec.green_tests_digest = "d";
            spec.identity_sample = 0;
            spec.schema_batch_size = 2;
        }
    }
    #[test]
    fn run_resume_refuses_profile_drift_without_relabeling_old_verdicts() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("outcomes.jsonl");
        fs::write(&log, "old verdict data").unwrap();
        let profile = crate::cargo_profile::CargoProfile(Some("measure".into()));
        let error = prepare_outcomes(&log, &profile, true).err().unwrap();
        assert!(error
            .to_string()
            .contains("Cargo compilation profile differs"));
        assert_eq!(fs::read_to_string(&log).unwrap(), "old verdict data");
        assert!(!log.with_extension("profile.json").exists());
        assert!(prepare_outcomes(&log, &profile, false).unwrap().is_empty());
        assert!(!log.exists());
        fs::write(&log, "").unwrap();
        assert!(prepare_outcomes(&log, &Default::default(), true).is_err());
        assert!(prepare_outcomes(&log, &profile, true).unwrap().is_empty());
        fs::remove_file(log.with_extension("profile.json")).unwrap();
        assert!(prepare_outcomes(&log, &Default::default(), true)
            .unwrap()
            .is_empty());
    }
}
