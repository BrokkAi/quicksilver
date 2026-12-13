//! Parsing of the framed output emitted by Go's `-test.v=test2json` mode.
use std::process::ExitStatus;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GoFrameEvidence {
    pub saw_run: bool,
    pub saw_pass: bool,
    pub saw_fail: bool,
    pub saw_skip: bool,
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
                        0 => self.evidence.saw_pass = true,
                        1 => self.evidence.saw_fail = true,
                        _ => self.evidence.saw_skip = true,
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
    if evidence.saw_skip {
        return GoTestOutcome::Skipped;
    }
    if status.success() {
        if evidence.saw_pass && !evidence.saw_fail {
            GoTestOutcome::Passed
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
    use std::{
        io::Read,
        process::Stdio,
        sync::mpsc,
        time::{Duration, Instant},
    };
    let mut command = std::process::Command::new(binary);
    command
        .current_dir(dir)
        .env_clear()
        .envs(&env.env)
        .arg(format!("-test.run=^{}$", escape_test_name(name)))
        .args(["-test.count=1", "-test.paniconexit0", "-test.v=test2json"])
        .arg(format!(
            "-test.timeout={}ns",
            budget.saturating_add(Duration::from_secs(5)).as_nanos()
        ))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if short {
        command.arg("-test.short");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (tx, rx) = mpsc::sync_channel(16);
    let mut readers = Vec::new();
    for (is_stdout, mut stream) in [
        (true, Box::new(stdout) as Box<dyn Read + Send>),
        (false, Box::new(stderr) as Box<dyn Read + Send>),
    ] {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send((is_stdout, buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        }));
    }
    drop(tx);
    let deadline = Instant::now() + budget;
    let mut parser = GoFrameParser::new(name);
    let mut tail = std::collections::VecDeque::with_capacity(32768);
    let mut fatal_tails = [Vec::new(), Vec::new()];
    let mut saw_fatal = false;
    let mut status = None;
    let mut timed_out = false;
    let mut pipes_closed = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok((stdout, data)) => {
                if stdout {
                    parser.push(&data);
                }
                {
                    let fatal_tail = &mut fatal_tails[usize::from(stdout)];
                    fatal_tail.extend_from_slice(&data);
                    if fatal_tail
                        .windows(b"__qs_rt_fatal:".len())
                        .any(|w| w == b"__qs_rt_fatal:")
                    {
                        saw_fatal = true;
                    }
                    if fatal_tail.len() > 64 {
                        fatal_tail.drain(..fatal_tail.len() - 64);
                    }
                }
                for b in data {
                    if tail.len() == 32768 {
                        tail.pop_front();
                    }
                    tail.push_back(b);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                pipes_closed = true;
                if status.is_some() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
        if status.is_none() {
            status = child.try_wait()?;
        }
        if !timed_out && Instant::now() >= deadline && (!pipes_closed || status.is_none()) {
            timed_out = true;
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            #[cfg(not(unix))]
            child.kill()?;
            if status.is_none() {
                status = Some(child.wait()?);
            }
        }
    }
    for reader in readers {
        reader
            .join()
            .map_err(|_| anyhow::anyhow!("Go output reader panicked"))?;
    }
    let mut evidence = parser.finish();
    evidence.saw_qs_fatal = saw_fatal;
    let outcome = if timed_out && saw_fatal {
        GoTestOutcome::HarnessFault {
            reason: "recording failure or malformed Go test frame".into(),
        }
    } else if timed_out {
        GoTestOutcome::Timeout
    } else {
        classify_go_attempt(status.expect("child reaped"), &evidence)
    };
    Ok(GoAttempt {
        outcome,
        evidence,
        diagnostic_tail: tail.into(),
    })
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
