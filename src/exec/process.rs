use anyhow::{Context, Result};
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TestExecKind {
    #[default]
    RustLibtest,
    GoTest {
        short: bool,
        race: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Passed,
    /// libtest assertion failure (exit 101). This is the only Caught signal.
    Failed,
    /// Non-101 nonzero exit (dynamic linker 127, abort, …). Not Caught.
    Error {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Timeout,
    Skipped,
    HarnessFault,
}

impl RunStatus {
    pub fn describe(self, wall: Duration) -> String {
        match self {
            Self::Passed => "exit 0".into(),
            Self::Skipped => "Go test skipped".into(),
            Self::HarnessFault => "Go test harness fault".into(),
            Self::Failed => format!("exit {LIBTEST_FAILURE_CODE}"),
            Self::Error { code, signal } => crate::types::describe_exit(code, signal),
            Self::Timeout => format!(
                "timed out after {:.2} s (stopped by quicksilver)",
                wall.as_secs_f64()
            ),
        }
    }
}

pub enum WaitResult {
    Exited(ExitStatus),
    Timeout,
}

/// libtest reports test failures with this code. Anything else is infrastructure.
pub const LIBTEST_FAILURE_CODE: i32 = 101;

pub fn run_command_timeout(mut cmd: Command, timeout: Duration) -> Result<WaitResult> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().context("spawn")?;
    Ok(wait_measured(&mut child, timeout)?.0)
}

/// Exactly one waiter owns the pid. Never call Child::wait after wait4.
#[cfg(unix)]
fn wait_measured(child: &mut std::process::Child, timeout: Duration) -> Result<(WaitResult, f64)> {
    use std::os::unix::process::ExitStatusExt;
    let pid = child.id() as libc::pid_t;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut status = 0;
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        let result = loop {
            let rc = unsafe { libc::wait4(pid, &mut status, 0, &mut usage) };
            if rc >= 0 {
                break Ok((
                    ExitStatus::from_raw(status),
                    usage.ru_utime.tv_sec as f64
                        + usage.ru_utime.tv_usec as f64 / 1e6
                        + usage.ru_stime.tv_sec as f64
                        + usage.ru_stime.tv_usec as f64 / 1e6,
                ));
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                break Err(err);
            }
        };
        let _ = tx.send(result);
    });
    match rx.recv_timeout(timeout) {
        Ok(result) => {
            let (status, cpu) = result?;
            Ok((WaitResult::Exited(status), cpu))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            #[cfg(target_os = "linux")]
            let snapshot = group_cpu_secs(pid);
            kill_tree(child);
            let (_, cpu) = rx.recv().context("wait4 reaper stopped")??;
            // Without the snapshot, the reaped CPU still counts the test
            // process and the children it had waited for.
            #[cfg(target_os = "linux")]
            let cpu = snapshot.map_or(cpu, |s| s.max(cpu));
            Ok((WaitResult::Timeout, cpu))
        }
        Err(err) => Err(err).context("wait4 reaper stopped"),
    }
}

#[cfg(not(unix))]
fn wait_measured(child: &mut std::process::Child, timeout: Duration) -> Result<(WaitResult, f64)> {
    use wait_timeout::ChildExt;
    match child.wait_timeout(timeout)? {
        Some(status) => Ok((WaitResult::Exited(status), 0.0)),
        None => {
            kill_tree(child);
            let _ = child.wait();
            Ok((WaitResult::Timeout, 0.0))
        }
    }
}

/// Include live descendants as well as CPU already reaped by group members.
#[cfg(target_os = "linux")]
fn group_cpu_secs(group: libc::pid_t) -> Result<f64> {
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    anyhow::ensure!(ticks > 0, "could not read process CPU clock rate");
    let mut total = 0.0;
    for entry in std::fs::read_dir("/proc")?.flatten() {
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // comm can contain spaces and parentheses; fields begin after its last ')'.
        let Some((_, fields)) = stat.rsplit_once(')') else {
            continue;
        };
        let fields: Vec<_> = fields.split_whitespace().collect();
        if fields.get(2).and_then(|s| s.parse::<i32>().ok()) != Some(group) {
            continue;
        }
        for i in [11, 12, 13, 14] {
            total += fields
                .get(i)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
        }
    }
    Ok(total / ticks as f64)
}

pub fn classify_exit(status: ExitStatus) -> RunStatus {
    if status.success() {
        RunStatus::Passed
    } else if status.code() == Some(LIBTEST_FAILURE_CODE) {
        RunStatus::Failed
    } else {
        #[cfg(unix)]
        let signal = {
            use std::os::unix::process::ExitStatusExt;
            status.signal()
        };
        #[cfg(not(unix))]
        let signal = None;
        RunStatus::Error {
            code: status.code(),
            signal,
        }
    }
}

pub fn run_exact(
    binary: &Path,
    test_name: &str,
    cwd: &Path,
    timeout: Duration,
) -> Result<RunStatus> {
    Ok(run_exact_with_env(binary, test_name, cwd, timeout, &[])?.0)
}

pub fn run_exact_with_env(
    binary: &Path,
    test_name: &str,
    cwd: &Path,
    timeout: Duration,
    extra_env: &[(String, String)],
) -> Result<(RunStatus, Duration, f64)> {
    let (status, wall, cpu, _, _) =
        run_capturing(binary, test_name, cwd, timeout, extra_env, false, false)?;
    Ok((status, wall, cpu))
}

/// Keep at most this much stderr. A panicking test prints its message and
/// backtrace last, so we keep the tail, not the head.
pub const STDERR_CAP: usize = 64 * 1024;

/// Like [`run_exact_with_env`], but stderr is piped and drained into a capped
/// buffer. Returns wall time, CPU seconds, and the captured tail (lossy UTF-8).
///
/// The reader thread drains continuously so the child never blocks on a full
/// pipe, including while the deadline is still counting down. After the wait
/// (and the tree kill on timeout) the write end is gone, the reader sees EOF,
/// and the join returns.
pub fn run_exact_capture_with_env(
    binary: &Path,
    test_name: &str,
    cwd: &Path,
    timeout: Duration,
    extra_env: &[(String, String)],
) -> Result<(RunStatus, Duration, f64, String)> {
    let (status, elapsed, cpu, _, stderr) =
        run_capturing(binary, test_name, cwd, timeout, extra_env, false, true)?;
    Ok((status, elapsed, cpu, stderr))
}

/// Like [`run_exact_capture_with_env`], but stdout is kept too, before
/// stderr: libtest prints a failing test's panic and output on stdout.
pub fn run_exact_capture_output_with_env(
    binary: &Path,
    test_name: &str,
    cwd: &Path,
    timeout: Duration,
    extra_env: &[(String, String)],
) -> Result<(RunStatus, Duration, f64, String)> {
    let (status, elapsed, cpu, stdout, stderr) =
        run_capturing(binary, test_name, cwd, timeout, extra_env, true, true)?;
    let mut output = stdout;
    if !output.is_empty() && !stderr.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(&stderr);
    Ok((status, elapsed, cpu, output))
}

/// Run one test with stderr, and with `stdout` also stdout, drained into
/// capped buffers. Returns the status, wall time, stdout tail and stderr
/// tail.
fn run_capturing(
    binary: &Path,
    test_name: &str,
    cwd: &Path,
    timeout: Duration,
    extra_env: &[(String, String)],
    stdout: bool,
    capture: bool,
) -> Result<(RunStatus, Duration, f64, String, String)> {
    let mut cmd = Command::new(binary);
    cmd.current_dir(cwd);
    cmd.arg("--exact").arg(test_name);
    cmd.stdout(if stdout {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stderr(if capture {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    // Never inherit a mutant from the parent; an empty extra_env means
    // "no mutant active", which is what the null runs depend on.
    cmd.env_remove("QS_MUTANT");
    cmd.env_remove("QS_RECORD_SITES");
    // Neither nextest nor QS's own builds give tests CARGO_TARGET_DIR; a
    // test that runs cargo builds into its tree's `target/`, as cargo finds
    // it from the working directory. `[test-env]` can still set it.
    cmd.env_remove("CARGO_TARGET_DIR");
    let _sandbox = sandbox(&mut cmd)?;
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let start = Instant::now();
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawn {}", binary.display()))?;
    let reader = child.stderr.take().map(drain_tail);
    let out_reader = child.stdout.take().map(drain_tail);

    let (wait, cpu) = wait_measured(&mut child, timeout)?;
    let elapsed = start.elapsed();
    let text = |h: Option<std::thread::JoinHandle<Vec<u8>>>| {
        let bytes = h.map(|h| h.join().unwrap_or_default()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let (stderr, stdout) = (text(reader), text(out_reader));
    let status = match wait {
        WaitResult::Exited(st) => classify_exit(st),
        WaitResult::Timeout => RunStatus::Timeout,
    };
    Ok((status, elapsed, cpu, stdout, stderr))
}

/// Run a single Go test with framed output and bounded diagnostics.
pub fn run_go_exact_with_env(
    binary: &Path,
    test_name: &str,
    cwd: &Path,
    timeout: Duration,
    extra_env: &[(String, String)],
    short: bool,
) -> Result<(
    crate::lang::go::test_run::GoTestOutcome,
    Duration,
    f64,
    String,
)> {
    use crate::lang::go::test_run::{classify_go_attempt, GoFrameParser, GoTestOutcome};
    let escaped: String = test_name
        .chars()
        .flat_map(|c| {
            if ".+*?()|[]{}^$\\".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect();
    let mut cmd = Command::new(binary);
    cmd.current_dir(cwd)
        .arg(format!("-test.run=^{escaped}$"))
        .args(["-test.count=1", "-test.paniconexit0", "-test.v=test2json"])
        .arg(format!(
            "-test.timeout={}s",
            timeout.as_secs().saturating_add(5)
        ))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if short {
        cmd.arg("-test.short");
    }
    cmd.env_remove("QS_MUTANT")
        .env_remove("QS_RECORD_SITES")
        .env_remove("CARGO_TARGET_DIR");
    let _sandbox = sandbox(&mut cmd)?;
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    // Go test binaries live in <generation>/bins. Apply the staged child
    // environment after the sandbox and test overrides have set PATH.
    if let Some(generation) = binary.parent().and_then(Path::parent) {
        let manifest_path = generation.join("manifest.json");
        if manifest_path.is_file() {
            let manifest: crate::exec::test::BinariesManifest =
                serde_json::from_slice(&std::fs::read(manifest_path)?)?;
            if manifest.language == crate::lang::Language::Go && !manifest.children.is_empty() {
                let bin = generation.join("bin");
                let path = cmd
                    .get_envs()
                    .find(|(k, _)| *k == "PATH")
                    .and_then(|(_, v)| v.map(std::ffi::OsStr::to_os_string))
                    .or_else(|| std::env::var_os("PATH"));
                cmd.env(
                    "PATH",
                    std::env::join_paths(
                        std::iter::once(bin.clone()).chain(
                            path.as_deref()
                                .into_iter()
                                .flat_map(std::env::split_paths)
                                .filter(|p| p != &bin),
                        ),
                    )?,
                );
                for child in &manifest.children {
                    let name = child
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .context("invalid Go child executable name")?;
                    let name = if cfg!(windows) {
                        name.strip_suffix(".exe").unwrap_or(name)
                    } else {
                        name
                    };
                    let normalized: String = name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() {
                                c.to_ascii_uppercase()
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    cmd.env(
                        format!("QUICKSILVER_BIN_EXE_{normalized}"),
                        generation.join(&child.path),
                    );
                }
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let start = Instant::now();
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawn {}", binary.display()))?;
    let stdout = child.stdout.take().context("Go test stdout")?;
    let stderr = child.stderr.take().context("Go test stderr")?;
    let name = test_name.to_owned();
    let (out_tx, out_rx) = std::sync::mpsc::sync_channel(1);
    let (err_tx, err_rx) = std::sync::mpsc::sync_channel(1);
    let out = std::thread::spawn(move || {
        let mut parser = GoFrameParser::new(name);
        let (tail, fatal) = drain_go(stdout, |chunk| parser.push(chunk));
        let _ = out_tx.send((tail, fatal, parser.finish()));
    });
    let err = std::thread::spawn(move || {
        let _ = err_tx.send(drain_go(stderr, |_| {}));
    });
    let (wait, cpu) = wait_measured(&mut child, timeout)?;
    let mut timed_out = matches!(wait, WaitResult::Timeout);
    let drain_budget = if timed_out {
        Duration::from_millis(100)
    } else {
        timeout.saturating_sub(start.elapsed())
    };
    let drain_start = Instant::now();
    let mut stdout_result = out_rx.recv_timeout(drain_budget).ok();
    let mut stderr_result = err_rx
        .recv_timeout(drain_budget.saturating_sub(drain_start.elapsed()))
        .ok();
    if stdout_result.is_none() || stderr_result.is_none() {
        timed_out = true;
        kill_tree(&child);
    }
    if stdout_result.is_none() {
        stdout_result = out_rx.recv().ok();
    }
    if stderr_result.is_none() {
        stderr_result = err_rx.recv().ok();
    }
    out.join()
        .map_err(|_| anyhow::anyhow!("Go stdout reader panicked"))?;
    err.join()
        .map_err(|_| anyhow::anyhow!("Go stderr reader panicked"))?;
    let (stdout, fatal_out, mut evidence) = stdout_result.context("Go stdout reader failed")?;
    let (stderr, fatal_err) = stderr_result.context("Go stderr reader failed")?;
    evidence.saw_qs_fatal = fatal_out || fatal_err;
    let elapsed = start.elapsed();
    let outcome = if timed_out {
        if evidence.saw_qs_fatal {
            GoTestOutcome::HarnessFault {
                reason: "recording failure or malformed Go test frame".into(),
            }
        } else {
            GoTestOutcome::Timeout
        }
    } else if let WaitResult::Exited(status) = wait {
        classify_go_attempt(status, &evidence)
    } else {
        unreachable!()
    };
    let mut output = stdout;
    output.extend_from_slice(&stderr);
    if output.len() > STDERR_CAP {
        output.drain(..output.len() - STDERR_CAP);
    }
    Ok((
        outcome,
        elapsed,
        cpu,
        String::from_utf8_lossy(&output).into_owned(),
    ))
}

fn drain_go(mut pipe: impl Read, mut feed: impl FnMut(&[u8])) -> (Vec<u8>, bool) {
    const MARKER: &[u8] = b"__qs_rt_fatal:";
    let mut tail = Vec::new();
    let mut overlap = Vec::new();
    let mut fatal = false;
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let bytes = &chunk[..n];
                feed(bytes);
                overlap.extend_from_slice(bytes);
                fatal |= overlap.windows(MARKER.len()).any(|w| w == MARKER);
                if overlap.len() >= MARKER.len() {
                    overlap.drain(..overlap.len() - MARKER.len() + 1);
                }
                tail.extend_from_slice(bytes);
                if tail.len() > STDERR_CAP * 2 {
                    tail.drain(..tail.len() - STDERR_CAP);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if tail.len() > STDERR_CAP {
        tail.drain(..tail.len() - STDERR_CAP);
    }
    (tail, fatal)
}

/// Read `pipe` to its end on a new thread, keeping the last [`STDERR_CAP`]
/// bytes.
fn drain_tail(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    // Amortized trim: only copy once per CAP bytes read.
                    if buf.len() > STDERR_CAP * 2 {
                        let drop_to = buf.len() - STDERR_CAP;
                        buf.drain(..drop_to);
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if buf.len() > STDERR_CAP {
            let drop_to = buf.len() - STDERR_CAP;
            buf.drain(..drop_to);
        }
        buf
    })
}

/// The configured sandbox and `[test-env]` for one test process. The
/// sandbox is deleted when the guard drops, after the process (and, on a
/// timeout, its process group) is gone.
fn sandbox(cmd: &mut Command) -> Result<Option<crate::sandbox::Sandbox>> {
    match crate::sandbox::current() {
        Some(settings) => settings.prepare(cmd),
        None => Ok(None),
    }
}

fn kill_tree(child: &std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id() as i32;
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn go_frames_and_fatal_stderr_are_distinct() {
        use crate::lang::go::test_run::GoTestOutcome;
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let run = |name: &str, body: &str| {
            let script = dir.path().join(name);
            let mut file = std::fs::File::create(&script).unwrap();
            file.write_all(body.as_bytes()).unwrap();
            file.sync_all().unwrap();
            drop(file);
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut retries = 0;
            loop {
                match run_go_exact_with_env(
                    &script,
                    "TestA",
                    dir.path(),
                    Duration::from_secs(2),
                    &[],
                    false,
                ) {
                    Ok((status, ..)) => break status,
                    Err(err)
                        if retries < 20
                            && err.chain().any(|e| {
                                e.downcast_ref::<std::io::Error>()
                                    .is_some_and(|e| e.raw_os_error() == Some(libc::ETXTBSY))
                            }) =>
                    {
                        retries += 1;
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("{err:#}"),
                }
            }
        };
        assert_eq!(
            run(
                "pass",
                "#!/bin/sh\nprintf '\\026=== RUN   TestA\\n\\026--- PASS: TestA (0.00s)\\n'\n"
            ),
            GoTestOutcome::Passed
        );
        assert_eq!(
            run(
                "skip",
                "#!/bin/sh\nprintf '\\026=== RUN   TestA\\n\\026--- SKIP: TestA (0.00s)\\n'\n"
            ),
            GoTestOutcome::Skipped
        );
        assert!(matches!(run("fatal", "#!/bin/sh\nprintf '__qs_rt_fatal: broken' >&2\nprintf '\\026=== RUN   TestA\\n\\026--- PASS: TestA (0.00s)\\n'\n"), GoTestOutcome::HarnessFault { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn go_output_inherited_by_background_child_times_out() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("background");
        std::fs::write(&script, "#!/bin/sh\nsleep 60 &\necho $! > child.pid\nprintf '\\026=== RUN   TestA\\n\\026--- PASS: TestA (0.00s)\\n'\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let start = Instant::now();
        let (outcome, _, _, _) = run_go_exact_with_env(
            &script,
            "TestA",
            dir.path(),
            Duration::from_millis(300),
            &[],
            false,
        )
        .unwrap();
        assert_eq!(outcome, crate::lang::go::test_run::GoTestOutcome::Timeout);
        assert!(start.elapsed() < Duration::from_secs(5));
        let pid: i32 = std::fs::read_to_string(dir.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // A killed child may briefly remain as a zombie awaiting reaping.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        assert!(
            stat.is_empty() || stat.split_whitespace().nth(2) == Some("Z"),
            "{stat}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn timed_out_partial_go_frame_remains_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("timeout");
        std::fs::write(&script, "#!/bin/sh\nprintf '\\026=== RUN'\nsleep 3\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut retries = 0;
        let (status, _, _, _) = loop {
            match run_go_exact_with_env(
                &script,
                "TestA",
                dir.path(),
                Duration::from_millis(200),
                &[],
                false,
            ) {
                Ok(result) => break result,
                Err(err)
                    if retries < 20
                        && err.chain().any(|e| {
                            e.downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.raw_os_error() == Some(libc::ETXTBSY))
                        }) =>
                {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("{err:#}"),
            }
        };
        assert_eq!(status, crate::lang::go::test_run::GoTestOutcome::Timeout);
    }

    #[test]
    fn exit_1_is_error_not_failed() {
        let mut cmd = Command::new("/bin/false");
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        match run_command_timeout(cmd, Duration::from_secs(5)).unwrap() {
            WaitResult::Exited(st) => {
                assert_eq!(
                    classify_exit(st),
                    RunStatus::Error {
                        code: Some(1),
                        signal: None
                    }
                )
            }
            WaitResult::Timeout => panic!("false timed out"),
        }
    }

    #[test]
    fn exit_0_is_passed() {
        let mut cmd = Command::new("/bin/true");
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        match run_command_timeout(cmd, Duration::from_secs(5)).unwrap() {
            WaitResult::Exited(st) => assert_eq!(classify_exit(st), RunStatus::Passed),
            WaitResult::Timeout => panic!("true timed out"),
        }
    }

    #[test]
    fn extra_args_do_not_change_false() {
        let status = run_exact(
            Path::new("/bin/false"),
            "some::test",
            Path::new("/"),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            status,
            RunStatus::Error {
                code: Some(1),
                signal: None
            }
        );
    }

    #[test]
    fn capture_output_keeps_stdout_then_stderr() {
        let script = &format!("/tmp/qs_output_probe_{}.sh", std::process::id());
        std::fs::write(
            script,
            "#!/bin/sh\necho 'panicked at src/lib.rs:3'\necho 'a warning' >&2\nexit 101\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut result = None;
        for _ in 0..50 {
            match run_exact_capture_output_with_env(
                Path::new(script),
                "ignored",
                Path::new("/"),
                Duration::from_secs(30),
                &[],
            ) {
                Ok(r) => {
                    result = Some(r);
                    break;
                }
                Err(e) if format!("{e:#}").contains("Text file busy") => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("spawn failed for a non-ETXTBSY reason: {e:#}"),
            }
        }
        let (status, _dur, _cpu, output) = result.expect("script stayed ETXTBSY after 50 tries");
        let _ = std::fs::remove_file(script);
        assert_eq!(status, RunStatus::Failed);
        assert_eq!(output, "panicked at src/lib.rs:3\na warning\n");
    }

    #[test]
    fn capture_keeps_the_stderr_tail() {
        // `--exact <name>` is appended to the argv, so use a script that
        // ignores its arguments.
        // Unique per process: another `cargo test` may be running on this box.
        let script = &format!("/tmp/qs_capture_probe_{}.sh", std::process::id());
        std::fs::write(
            script,
            "#!/bin/sh\nfor i in $(seq 1 20000); do echo \"line $i\" >&2; done\nexit 101\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // A sibling test's fork can briefly hold this script's write fd open,
        // so the first exec can hit ETXTBSY. Retry until the fd is gone.
        let mut result = None;
        for _ in 0..50 {
            match run_exact_capture_with_env(
                Path::new(script),
                "ignored",
                Path::new("/"),
                Duration::from_secs(30),
                &[],
            ) {
                Ok(r) => {
                    result = Some(r);
                    break;
                }
                Err(e) if format!("{e:#}").contains("Text file busy") => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("spawn failed for a non-ETXTBSY reason: {e:#}"),
            }
        }
        let (status, _dur, _cpu, err) = result.expect("script stayed ETXTBSY after 50 tries");
        assert_eq!(status, RunStatus::Failed);
        assert!(err.len() <= STDERR_CAP, "cap not applied: {}", err.len());
        assert!(err.trim_end().ends_with("line 20000"), "kept head not tail");
        let _ = std::fs::remove_file(script);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn deadline_counts_cpu_of_a_live_busy_child() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sh -c 'while :; do :; done' & wait"]);
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = cmd.spawn().unwrap();
        let (status, cpu) = wait_measured(&mut child, Duration::from_secs(1)).unwrap();
        assert!(matches!(status, WaitResult::Timeout));
        // Assert CPU accounting, never elapsed wall time on this shared host.
        assert!(cpu > 0.0, "live descendant CPU was omitted: {cpu}");
    }

    #[cfg(unix)]
    #[test]
    fn normal_exit_counts_waited_child_cpu() {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "sh -c 'i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done' & wait",
        ]);
        cmd.process_group(0);
        let mut child = cmd.spawn().unwrap();
        let (status, cpu) = wait_measured(&mut child, Duration::from_secs(60)).unwrap();
        assert!(matches!(status, WaitResult::Exited(st) if st.success()));
        assert!(cpu > 0.0);
    }

    #[cfg(unix)]
    #[test]
    fn outside_kill_and_abort_are_named_errors() {
        for (number, name) in [(libc::SIGKILL, "SIGKILL"), (libc::SIGABRT, "SIGABRT")] {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", &format!("ulimit -c 0; kill -{number} $$")]);
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
            match run_command_timeout(cmd, Duration::from_secs(30)).unwrap() {
                WaitResult::Exited(st) => {
                    let status = classify_exit(st);
                    assert_eq!(
                        status,
                        RunStatus::Error {
                            code: None,
                            signal: Some(number)
                        }
                    );
                    assert_eq!(
                        status.describe(Duration::ZERO),
                        format!("killed by signal {number} ({name})")
                    );
                }
                WaitResult::Timeout => panic!("outside signal should exit"),
            }
        }
    }

    #[test]
    fn deadline_kill_is_a_timeout_stopped_by_quicksilver() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let script = dir.path().join("sleeps.sh");
        let mut file = std::fs::File::create(&script).unwrap();
        file.write_all(b"#!/bin/sh\nsleep 30\n").unwrap();
        file.sync_all().unwrap();
        drop(file);
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut retries = 0;
        let (status, wall, _) = loop {
            match run_exact_with_env(
                &script,
                "ignored",
                Path::new("/"),
                Duration::from_millis(100),
                &[],
            ) {
                Ok(result) => break result,
                Err(err)
                    if retries < 20
                        && err.chain().any(|e| {
                            e.downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.raw_os_error() == Some(libc::ETXTBSY))
                        }) =>
                {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("{err:#}"),
            }
        };
        assert_eq!(status, RunStatus::Timeout);
        assert!(status.describe(wall).contains("(stopped by quicksilver)"));
        assert_eq!(
            status.describe(Duration::from_secs(3)),
            "timed out after 3.00 s (stopped by quicksilver)"
        );
    }
}
