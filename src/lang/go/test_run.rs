//! Parsing of the framed output emitted by Go's `-test.v=test2json` mode.

mod harness;
pub(crate) use harness::run_go_command;
pub use harness::run_go_exact_with_env;
use std::process::ExitStatus;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GoFrameEvidence {
    pub saw_run: bool,
    pub saw_pass: bool,
    pub saw_fail: bool,
    pub saw_skip: bool,
    pub run_count: usize,
    pub pass_count: usize,
    pub fail_count: usize,
    pub skip_count: usize,
    pub malformed: bool,
    pub saw_qs_fatal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoTestOutcome {
    Passed,
    Failed,
    Crash {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Skipped,
    HarnessFault {
        reason: String,
    },
    Timeout,
}

impl From<GoTestOutcome> for crate::exec::process::RunStatus {
    fn from(outcome: GoTestOutcome) -> Self {
        use crate::exec::process::RunStatus;
        match outcome {
            GoTestOutcome::Passed => RunStatus::Passed,
            GoTestOutcome::Failed => RunStatus::Failed,
            GoTestOutcome::Crash { code, signal } => RunStatus::Error { code, signal },
            GoTestOutcome::Timeout => RunStatus::Timeout,
            GoTestOutcome::Skipped => RunStatus::Skipped,
            GoTestOutcome::HarnessFault { .. } => RunStatus::HarnessFault,
        }
    }
}

/// Feed raw stdout chunks. Framing is independent of user-output line breaks.
pub struct GoFrameParser {
    test: String,
    frame: Option<Vec<u8>>,
    evidence: GoFrameEvidence,
}

impl GoFrameParser {
    pub fn new(test: impl Into<String>) -> Self {
        Self {
            test: test.into(),
            frame: None,
            evidence: GoFrameEvidence::default(),
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == 0x16 {
                if self.frame.take().is_some() {
                    self.evidence.malformed = true;
                }
                self.frame = Some(Vec::new());
            } else if let Some(frame) = &mut self.frame {
                if byte == b'\n' {
                    let frame = self.frame.take().unwrap_or_default();
                    self.record(&frame);
                } else if frame.len() < 8192 {
                    frame.push(byte);
                } else {
                    self.frame = None;
                    self.evidence.malformed = true;
                }
            }
        }
    }

    fn record(&mut self, frame: &[u8]) {
        let Ok(line) = std::str::from_utf8(frame) else {
            self.evidence.malformed = true;
            return;
        };
        let line = line.trim_end_matches('\r');
        let line = if line.trim_start().starts_with("--- ") {
            line.trim_start()
        } else {
            line
        };
        if let Some(name) = line.strip_prefix("=== RUN   ") {
            if name == self.test {
                self.evidence.saw_run = true;
                self.evidence.run_count += 1;
            }
            return;
        }
        for (prefix, kind) in [("--- PASS: ", 0), ("--- FAIL: ", 1), ("--- SKIP: ", 2)] {
            if let Some(rest) = line.strip_prefix(prefix) {
                let Some((name, _)) = rest.split_once(" (") else {
                    self.evidence.malformed = true;
                    return;
                };
                if name.trim() == self.test {
                    match kind {
                        0 => {
                            self.evidence.saw_pass = true;
                            self.evidence.pass_count += 1;
                        }
                        1 => {
                            self.evidence.saw_fail = true;
                            self.evidence.fail_count += 1;
                        }
                        _ => {
                            self.evidence.saw_skip = true;
                            self.evidence.skip_count += 1;
                        }
                    }
                }
                return;
            }
        }
        // Go also frames global PASS/FAIL and pause/continue notifications.
        if !(line == "PASS"
            || line == "FAIL"
            || line == "SKIP"
            || line.starts_with("=== ATTR  ")
            || line.starts_with("=== PAUSE ")
            || line.starts_with("=== CONT  ")
            || line.starts_with("=== NAME  "))
        {
            self.evidence.malformed = true;
        }
    }

    pub fn finish(mut self) -> GoFrameEvidence {
        if self.frame.is_some() {
            self.evidence.malformed = true;
        }
        self.evidence
    }
}

pub fn classify_go_attempt(status: ExitStatus, evidence: &GoFrameEvidence) -> GoTestOutcome {
    if evidence.saw_qs_fatal || evidence.malformed {
        return GoTestOutcome::HarnessFault {
            reason: "recording failure or malformed Go test frame".into(),
        };
    }
    if status.success() {
        let runs = if evidence.run_count > 0 {
            evidence.run_count
        } else {
            usize::from(evidence.saw_run)
        };
        let passes = if evidence.pass_count > 0 {
            evidence.pass_count
        } else {
            usize::from(evidence.saw_pass)
        };
        let fails = if evidence.fail_count > 0 {
            evidence.fail_count
        } else {
            usize::from(evidence.saw_fail)
        };
        let skips = if evidence.skip_count > 0 {
            evidence.skip_count
        } else {
            usize::from(evidence.saw_skip)
        };
        if runs > 0 && fails == 0 && passes + skips == runs {
            if passes > 0 {
                GoTestOutcome::Passed
            } else {
                GoTestOutcome::Skipped
            }
        } else {
            GoTestOutcome::HarnessFault {
                reason: "missing passing top-level Go test frame".into(),
            }
        }
    } else if status.code() == Some(1) {
        GoTestOutcome::Failed
    } else {
        #[cfg(unix)]
        let signal = {
            use std::os::unix::process::ExitStatusExt;
            status.signal()
        };
        #[cfg(not(unix))]
        let signal = None;
        GoTestOutcome::Crash {
            code: status.code(),
            signal,
        }
    }
}

/// Parse a recording without discarding corrupt or unknown entries.
pub fn read_recorded_sites(
    text: &str,
    known: &std::collections::BTreeSet<u32>,
) -> anyhow::Result<std::collections::BTreeSet<u32>> {
    use anyhow::{bail, Context};
    let mut result = std::collections::BTreeSet::new();
    for line in text.lines() {
        if line.is_empty() || !line.bytes().all(|b| b.is_ascii_digit()) {
            bail!("malformed site recording: {line:?}");
        }
        let id = line.parse::<u32>().context("site recording out of range")?;
        if !known.contains(&id) {
            bail!("unknown site ID {id}");
        }
        result.insert(id);
    }
    Ok(result)
}

/// Compile explicit production packages without writing a binary into the project.
pub fn compile_production(
    env: &super::toolchain::ResolvedGoEnv,
    dir: &std::path::Path,
    packages: &[String],
    attempt: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::bail;
    if packages.is_empty() {
        return Ok(());
    }
    let output = if cfg!(unix) {
        std::path::PathBuf::from("/dev/null")
    } else {
        attempt.join("discard.exe")
    };
    let result = env
        .command(dir)
        .args(["build", "-o"])
        .arg(output)
        .args(packages)
        .output()?;
    if !result.status.success() {
        bail!("go build: {}", String::from_utf8_lossy(&result.stderr));
    }
    Ok(())
}

/// Compile each package under a digest name so Go's DefaultExecName cannot collide.
pub fn compile_test_binary(
    env: &super::toolchain::ResolvedGoEnv,
    dir: &std::path::Path,
    package: &str,
    attempt: &std::path::Path,
) -> anyhow::Result<std::path::PathBuf> {
    use anyhow::bail;
    use sha2::{Digest, Sha256};
    std::fs::create_dir_all(attempt)?;
    let hash = format!("{:x}", Sha256::digest(package.as_bytes()));
    let exe = env.values.get("GOEXE").map(String::as_str).unwrap_or("");
    let path = attempt.join(format!("{}.test{exe}", &hash[..16]));
    let output = env
        .command(dir)
        .args(["test", "-c", "-vet=off", "-o"])
        .arg(&path)
        .arg(package)
        .output()?;
    if !output.status.success() {
        bail!(
            "go test -c {package}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(path)
}

#[derive(Debug)]
pub struct GoAttempt {
    pub outcome: GoTestOutcome,
    pub evidence: GoFrameEvidence,
    pub diagnostic_tail: Vec<u8>,
}

/// Execute one test directly, preserving the binary's own exit status.
pub fn run_test(
    binary: &std::path::Path,
    name: &str,
    short: bool,
    budget: std::time::Duration,
    env: &super::toolchain::ResolvedGoEnv,
    dir: &std::path::Path,
) -> anyhow::Result<GoAttempt> {
    let mut command = std::process::Command::new(binary);
    command
        .current_dir(dir)
        .env_clear()
        .envs(&env.env)
        .arg(format!("-test.run=^{}$", escape_test_name(name)))
        .args(["-test.count=1", "-test.paniconexit0", "-test.v=test2json"])
        .arg(format!(
            "-test.timeout={}ns",
            budget
                .saturating_add(std::time::Duration::from_secs(5))
                .as_nanos()
        ));
    if short {
        command.arg("-test.short");
    }
    Ok(crate::exec::process::run_go_command(command, name, budget)?.0)
}

fn escape_test_name(name: &str) -> String {
    let mut result = String::new();
    for c in name.chars() {
        if ".+*?()|[]{}^$\\".contains(c) {
            result.push('\\');
        }
        result.push(c);
    }
    result
}

#[cfg(all(test, unix))]
mod classification_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn multiple_top_level_frames_are_counted() {
        for (runs, passes, skips, expected) in [
            (2, 2, 0, Some(GoTestOutcome::Passed)),
            (2, 1, 1, Some(GoTestOutcome::Passed)),
            (2, 0, 2, Some(GoTestOutcome::Skipped)),
            (1, 1, 1, None),
            (2, 1, 0, None),
        ] {
            let evidence = GoFrameEvidence {
                run_count: runs,
                pass_count: passes,
                skip_count: skips,
                ..Default::default()
            };
            let outcome = classify_go_attempt(ExitStatus::from_raw(0), &evidence);
            if let Some(expected) = expected {
                assert_eq!(outcome, expected);
            } else {
                assert!(matches!(outcome, GoTestOutcome::HarnessFault { .. }));
            }
        }
    }

    #[test]
    fn skip_requires_success_and_unambiguous_run() {
        let skip = GoFrameEvidence {
            saw_run: true,
            saw_skip: true,
            ..Default::default()
        };
        assert_eq!(
            classify_go_attempt(ExitStatus::from_raw(0), &skip),
            GoTestOutcome::Skipped
        );
        assert_eq!(
            classify_go_attempt(ExitStatus::from_raw(1 << 8), &skip),
            GoTestOutcome::Failed
        );
        assert_eq!(
            classify_go_attempt(ExitStatus::from_raw(2 << 8), &skip),
            GoTestOutcome::Crash {
                code: Some(2),
                signal: None
            }
        );
        assert_eq!(
            classify_go_attempt(ExitStatus::from_raw(libc::SIGKILL), &skip),
            GoTestOutcome::Crash {
                code: None,
                signal: Some(libc::SIGKILL)
            }
        );
        let contradictory = GoFrameEvidence {
            saw_pass: true,
            ..skip.clone()
        };
        assert!(matches!(
            classify_go_attempt(ExitStatus::from_raw(0), &contradictory),
            GoTestOutcome::HarnessFault { .. }
        ));
        let missing_run = GoFrameEvidence {
            saw_run: false,
            ..skip
        };
        assert!(matches!(
            classify_go_attempt(ExitStatus::from_raw(0), &missing_run),
            GoTestOutcome::HarnessFault { .. }
        ));
    }
}
