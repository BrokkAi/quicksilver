use anyhow::{Context, Result};
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TestExecKind {
    #[default]
    RustLibtest,
    SwiftTest,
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
            Self::Skipped => "test skipped".into(),
            Self::HarnessFault => "test harness fault".into(),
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
    wait_measured_unix(child, timeout, false, None)
}

#[cfg(all(unix, test))]
fn wait_swift_measured(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Result<(WaitResult, f64)> {
    wait_measured_unix(child, timeout, true, None)
}

#[cfg(unix)]
fn wait_measured_unix(
    child: &mut std::process::Child,
    timeout: Duration,
    interrupt_swift: bool,
    mut service: Option<&mut dyn FnMut(Instant) -> Result<()>>,
) -> Result<(WaitResult, f64)> {
    use std::os::unix::process::ExitStatusExt;
    let pid = child.id() as libc::pid_t;
    let deadline = Instant::now() + timeout;
    let mut status = 0;
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let mut timed_out = false;
    let mut interrupt_deadline = None;
    #[cfg(target_os = "linux")]
    let mut snapshot = None;
    loop {
        let flags = if timed_out && interrupt_deadline.is_none() {
            0
        } else {
            libc::WNOHANG
        };
        let rc = unsafe { libc::wait4(pid, &mut status, flags, &mut usage) };
        if rc == pid {
            break;
        }
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if interrupt_swift && err.raw_os_error() != Some(libc::ECHILD) {
                cleanup_swift_unreaped(child);
            }
            return Err(err.into());
        }
        if !timed_out && Instant::now() >= deadline {
            #[cfg(target_os = "linux")]
            {
                snapshot = group_cpu_secs(pid).ok();
            }
            timed_out = true;
            if interrupt_swift {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    // SwiftPM keeps test runners in other process groups.
                    // Kill verified direct children while the parent is still
                    // unreaped, then allow it to reap them before fallback.
                    kill_swift_children(pid);
                    interrupt_deadline = Some(Instant::now() + Duration::from_millis(250));
                }
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                {
                    unsafe {
                        libc::kill(-pid, libc::SIGINT);
                    }
                    interrupt_deadline = Some(Instant::now() + Duration::from_secs(1));
                }
            } else {
                kill_tree(child);
            }
        } else if interrupt_deadline.is_some_and(|end| Instant::now() >= end) {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if interrupt_swift {
                kill_swift_children(pid);
            }
            // The group might have vanished or SwiftPM might have left it.
            // Signal the owned child directly as well before the sole wait4.
            kill_tree(child);
            let _ = child.kill();
            interrupt_deadline = None;
        } else {
            let until = interrupt_deadline.unwrap_or(deadline);
            if let Some(service) = service.as_mut() {
                if let Err(err) = service(until) {
                    cleanup_swift_unreaped(child);
                    return Err(err);
                }
            } else {
                std::thread::sleep(
                    until
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(10)),
                );
            }
        }
    }
    let cpu = usage.ru_utime.tv_sec as f64
        + usage.ru_utime.tv_usec as f64 / 1e6
        + usage.ru_stime.tv_sec as f64
        + usage.ru_stime.tv_usec as f64 / 1e6;
    #[cfg(target_os = "linux")]
    let cpu = snapshot.map_or(cpu, |s| s.max(cpu));
    Ok((
        if timed_out {
            WaitResult::Timeout
        } else {
            WaitResult::Exited(ExitStatus::from_raw(status))
        },
        cpu,
    ))
}

/// Only call while this process still owns the unreaped SwiftPM child.
#[cfg(unix)]
fn cleanup_swift_unreaped(child: &mut std::process::Child) {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    kill_swift_children(child.id() as libc::pid_t);
    kill_tree(child);
    let _ = child.kill();
    let mut status = 0;
    loop {
        let rc = unsafe {
            libc::wait4(
                child.id() as libc::pid_t,
                &mut status,
                0,
                std::ptr::null_mut(),
            )
        };
        if rc >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }
}

// The caller has just verified this is a direct SwiftPM child. Defer the
// owned parent group until all other direct child groups are addressed.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn kill_verified_swift_child(pid: libc::pid_t, parent: libc::pid_t) -> bool {
    if pid <= 1 {
        return false;
    }
    let group = unsafe { libc::getpgid(pid) };
    if group <= 0 {
        return false;
    }
    if group == parent {
        return true;
    }
    unsafe {
        if group == pid {
            libc::kill(-pid, libc::SIGKILL);
        } else {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    false
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn kill_swift_parent_group(parent: libc::pid_t, inherited: bool) {
    // SwiftPM is started as group leader by process_group(0). Recheck that
    // identity immediately before addressing the entire owned group.
    if inherited && parent > 1 && unsafe { libc::getpgid(parent) } == parent {
        unsafe {
            libc::kill(-parent, libc::SIGKILL);
        }
    }
}

/// Find runner groups through verified direct children of SwiftPM. The list
/// API takes a byte capacity but returns a count of pid_t entries.
#[cfg(target_os = "macos")]
fn kill_swift_children(parent: libc::pid_t) {
    let mut pids = vec![0 as libc::pid_t; 64];
    loop {
        let bytes = pids.len() * std::mem::size_of::<libc::pid_t>();
        let count = unsafe {
            libc::proc_listchildpids(parent, pids.as_mut_ptr().cast(), bytes as libc::c_int)
        };
        if count <= 0 {
            return;
        }
        let count = count as usize;
        if count >= pids.len() && pids.len() < 65536 {
            pids.resize(pids.len() * 2, 0);
            continue;
        }
        let mut inherited = false;
        for pid in pids.into_iter().take(count) {
            if pid <= 0 {
                continue;
            }
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::proc_bsdinfo>();
            let read = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    (&mut info as *mut libc::proc_bsdinfo).cast(),
                    size as libc::c_int,
                )
            };
            if read == size as libc::c_int && info.pbi_ppid == parent as u32 {
                inherited |= kill_verified_swift_child(pid, parent);
            }
        }
        kill_swift_parent_group(parent, inherited);
        return;
    }
}

// /proc/<pid>/stat encloses the command in parentheses; it may itself
// contain spaces or closing parentheses. State and PPID follow the final ')'.
#[cfg(target_os = "linux")]
fn linux_stat_parent(stat: &str) -> Option<libc::pid_t> {
    let rest = stat.rsplit_once(')')?.1;
    let mut fields = rest.split_whitespace();
    fields.next()?; // state
    fields.next()?.parse().ok()
}

/// Look only at tasks belonging to this SwiftPM process. Linux records each
/// thread's direct children in that thread's children file.
#[cfg(target_os = "linux")]
fn kill_swift_children(parent: libc::pid_t) {
    let tasks = std::path::PathBuf::from(format!("/proc/{parent}/task"));
    let Ok(entries) = std::fs::read_dir(tasks) else {
        return;
    };
    let mut pids = std::collections::BTreeSet::new();
    for entry in entries.flatten() {
        let Ok(children) = std::fs::read_to_string(entry.path().join("children")) else {
            continue;
        };
        pids.extend(
            children
                .split_whitespace()
                .filter_map(|p| p.parse::<libc::pid_t>().ok())
                .filter(|p| *p > 1),
        );
    }
    let mut inherited = false;
    for pid in pids {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        if linux_stat_parent(&stat) == Some(parent) {
            inherited |= kill_verified_swift_child(pid, parent);
        }
    }
    kill_swift_parent_group(parent, inherited);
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

/// Run SwiftPM with a single listed test. Swift Testing appends a slash and
/// source location to the listed identifier, while XCTest matches the ID.
#[cfg(unix)]
pub fn run_swift_exact_with_env(
    scratch: &Path,
    test_name: &str,
    cwd: &Path,
    timeout: Duration,
    extra_env: &[(String, String)],
) -> Result<(RunStatus, Duration, f64, String)> {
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
    let filter = format!("^{escaped}($|/)");
    let mut cmd = crate::lang::swift::environment::current()?.command("swift");
    if cwd.join("Package.resolved").is_file() {
        cmd.args(["test", "--force-resolved-versions"]);
    } else {
        cmd.arg("test");
    }
    cmd.current_dir(cwd)
        .args(["--skip-build", "--scratch-path"])
        .arg(scratch)
        .arg("--filter")
        .arg(filter)
        .env_remove("QS_MUTANT")
        .env_remove("QS_RECORD_SITES")
        .env_remove("CARGO_TARGET_DIR")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _sandbox = sandbox(&mut cmd)?;
    if let Some(sandbox) = _sandbox.as_ref() {
        set_swift_cache_default(&mut cmd, sandbox.dir(), extra_env);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    run_swift_command(&mut cmd, test_name, timeout)
}

#[cfg(unix)]
fn set_swift_cache_default(cmd: &mut Command, sandbox: &Path, extra_env: &[(String, String)]) {
    let key = "CLANG_MODULE_CACHE_PATH";
    let configured = cmd
        .get_envs()
        .any(|(name, value)| name == key && value.is_some());
    if !configured && !extra_env.iter().any(|(name, _)| name == key) {
        cmd.env(key, sandbox.join("tmp").join("clang-cache"));
    }
}

#[cfg(unix)]
fn run_swift_command(
    cmd: &mut Command,
    test_name: &str,
    timeout: Duration,
) -> Result<(RunStatus, Duration, f64, String)> {
    let started = Instant::now();
    let mut child = cmd.spawn().context("spawn swift test")?;
    let mut evidence = SwiftEvidence::new(test_name);
    let mut pipes = match crate::exec::pipes::Pipes::new(&mut child) {
        Ok(pipes) => pipes,
        Err(err) => {
            cleanup_swift_unreaped(&mut child);
            return Err(err.into());
        }
    };
    let (wait, cpu) = wait_measured_unix(
        &mut child,
        timeout,
        true,
        Some(&mut |deadline| {
            if pipes.is_open() {
                pipes.poll(deadline, |stream, bytes| evidence.push(stream, bytes))?;
            } else {
                std::thread::sleep(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(10)),
                );
            }
            Ok(())
        }),
    )?;
    // The leader is reaped. Snapshot pending pipe bytes without waiting for
    // descendants that inherited the write handles.
    pipes.drain_pending(|stream, bytes| evidence.push(stream, bytes))?;
    evidence.finish();
    let elapsed = started.elapsed();
    let [out, err] = pipes.into_tails();
    let mut output = String::from_utf8_lossy(&out).into_owned();
    output.push('\n');
    output.push_str(&String::from_utf8_lossy(&err));
    let result = match wait {
        _ if evidence.fault => RunStatus::HarnessFault,
        WaitResult::Timeout => RunStatus::Timeout,
        WaitResult::Exited(exit) => evidence.classify(exit),
    };
    Ok((result, elapsed, cpu, output))
}

#[cfg(not(unix))]
pub fn run_swift_exact_with_env(
    _scratch: &Path,
    _test_name: &str,
    _cwd: &Path,
    _timeout: Duration,
    _extra_env: &[(String, String)],
) -> Result<(RunStatus, Duration, f64, String)> {
    anyhow::bail!("Swift test execution requires Unix")
}

// Each stream is parsed independently. Candidate lines are bounded; an
// oversized candidate is ambiguous and fails closed, while arbitrary long
// user output is discarded without retaining it. Markers are recognized over
// the complete byte stream, including across reads and oversized lines.
const SWIFT_LINE_CAP: usize = 64 * 1024;
#[derive(Default)]
struct SwiftStream {
    overlap: Vec<u8>,
    line: Vec<u8>,
    overflow: bool,
}

struct SwiftEvidence<'a> {
    name: &'a str,
    xctest: bool,
    apple: String,
    corelibs: String,
    selected_events: usize,
    selected_starts: usize,
    corelibs_starts: usize,
    all_starts: usize,
    modern_starts: usize,
    passed: usize,
    failed: usize,
    skipped: usize,
    summaries: usize,
    one_summaries: usize,
    signals: usize,
    signal: Option<i32>,
    bare_signal: bool,
    invalid_signal: bool,
    fault: bool,
    streams: [SwiftStream; 2],
}

impl<'a> SwiftEvidence<'a> {
    fn new(name: &'a str) -> Self {
        let xctest = !name.ends_with(')') && name.contains('/');
        let (apple, corelibs) = if let Some((class, method)) = name.split_once('/') {
            let suite = class.rsplit('.').next().unwrap_or(class);
            (
                format!("Test Case '-[{class} {method}]' "),
                format!("Test Case '{suite}.{method}' "),
            )
        } else {
            (String::new(), String::new())
        };
        Self {
            name,
            xctest,
            apple,
            corelibs,
            selected_events: 0,
            selected_starts: 0,
            corelibs_starts: 0,
            all_starts: 0,
            modern_starts: 0,
            passed: 0,
            failed: 0,
            skipped: 0,
            summaries: 0,
            one_summaries: 0,
            signals: 0,
            signal: None,
            bare_signal: false,
            invalid_signal: false,
            fault: false,
            streams: Default::default(),
        }
    }

    fn candidate(&self, line: &[u8]) -> bool {
        [
            b"Test Case '".as_slice(),
            "◇ Test ".as_bytes(),
            "✔ Test ".as_bytes(),
            "✘ Test ".as_bytes(),
            "➜ Test ".as_bytes(),
            b"error: Process '",
            b"error: Exited with unexpected signal code ",
        ]
        .iter()
        .any(|p| line.starts_with(p))
    }

    fn push(&mut self, index: usize, bytes: &[u8]) {
        const MARKERS: [&[u8]; 2] = [b"__qs_rt_fatal:", b"No matching test cases were run"];
        let mut stream = std::mem::take(&mut self.streams[index]);
        stream.overlap.extend_from_slice(bytes);
        for marker in MARKERS {
            if stream
                .overlap
                .windows(marker.len())
                .any(|window| window == marker)
            {
                self.fault = true;
            }
        }
        let keep = MARKERS.iter().map(|m| m.len()).max().unwrap_or(1) - 1;
        if stream.overlap.len() > keep {
            stream.overlap.drain(..stream.overlap.len() - keep);
        }
        for &byte in bytes {
            if byte == b'\n' {
                if !stream.overflow {
                    self.line(&stream.line);
                }
                stream.line.clear();
                stream.overflow = false;
            } else if !stream.overflow {
                if stream.line.len() < SWIFT_LINE_CAP {
                    stream.line.push(byte);
                } else {
                    if self.candidate(&stream.line) {
                        self.fault = true;
                    }
                    stream.overflow = true;
                }
            }
        }
        self.streams[index] = stream;
    }

    fn finish_stream(&mut self, index: usize) {
        let stream = std::mem::take(&mut self.streams[index]);
        if !stream.overflow && !stream.line.is_empty() {
            self.line(&stream.line);
        }
    }

    fn finish(&mut self) {
        self.finish_stream(0);
        self.finish_stream(1);
    }

    fn line(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let line = text.trim_end_matches('\r');
        let is_start = |event: &str| {
            event == "started."
                || event
                    .strip_prefix("started at ")
                    .is_some_and(|t| !t.trim().is_empty())
        };
        let selected = if self.xctest {
            line.strip_prefix(&self.apple)
                .or_else(|| line.strip_prefix(&self.corelibs))
        } else {
            None
        };
        if let Some(event) = selected {
            self.selected_events = (self.selected_events + 1).min(2);
            if is_start(event) {
                self.selected_starts = (self.selected_starts + 1).min(2);
                if line.starts_with(&self.corelibs) && event.starts_with("started at ") {
                    self.corelibs_starts = (self.corelibs_starts + 1).min(2);
                }
            }
            match event.split_whitespace().next() {
                Some("passed") => self.passed = (self.passed + 1).min(2),
                Some("failed") => self.failed = (self.failed + 1).min(2),
                Some("skipped") => self.skipped = (self.skipped + 1).min(2),
                _ => {}
            }
        }
        let xstart = line.starts_with("Test Case '")
            && (line.contains("' started at ") || line.ends_with("' started."));
        let mstart = line.starts_with("◇ Test ")
            && line.ends_with(" started.")
            && line != "◇ Test run started."
            && !line.starts_with("◇ Test case ");
        if xstart || mstart {
            self.all_starts = (self.all_starts + 1).min(2);
        }
        if mstart {
            self.modern_starts = (self.modern_starts + 1).min(2);
        }
        let summary = ["✔ Test run with ", "✘ Test run with ", "➜ Test run with "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix));
        if let Some(rest) = summary {
            self.summaries = (self.summaries + 1).min(2);
            if rest.starts_with("1 test ") {
                self.one_summaries = (self.one_summaries + 1).min(2);
            }
        }
        if !self.xctest && summary.is_none() {
            if line.starts_with("✔ Test ") && line.contains(" passed after ") {
                self.passed = (self.passed + 1).min(2);
            }
            if line.starts_with("✘ Test ") && line.contains(" failed after ") {
                self.failed = (self.failed + 1).min(2);
            }
            if line.starts_with("➜ Test ") && line.contains(" skipped") {
                self.skipped = (self.skipped + 1).min(2);
            }
        }
        let bare = "error: Exited with unexpected signal code ";
        let process = "error: Process '";
        let number = if let Some(n) = line.strip_prefix(bare) {
            self.bare_signal = true;
            Some(n)
        } else if let Some(p) = line.strip_prefix(process) {
            match p.rsplit_once("' exited with unexpected signal code ") {
                Some((command, n)) => {
                    let runner = if self.xctest {
                        (command.contains("/xctest -XCTest ")
                            && command.contains(&format!("-XCTest {} ", self.name)))
                            || command
                                .strip_suffix(&format!(" {}", self.name))
                                .is_some_and(|p| p.starts_with('/') && p.ends_with(".xctest"))
                    } else {
                        command.contains("/swiftpm-testing-helper ")
                            && command.contains("--testing-library swift-testing")
                    };
                    if !runner {
                        self.invalid_signal = true;
                    }
                    Some(n)
                }
                None => {
                    self.invalid_signal = true;
                    None
                }
            }
        } else {
            None
        };
        if let Some(n) = number {
            self.signals = (self.signals + 1).min(2);
            self.signal = if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
                n.parse::<i32>().ok().filter(|v| (1..=127).contains(v))
            } else {
                None
            };
            if self.signal.is_none() {
                self.invalid_signal = true;
            }
        }
    }

    fn classify(&self, exit: ExitStatus) -> RunStatus {
        if self.fault {
            return RunStatus::HarnessFault;
        }
        let terminals = self.passed + self.failed + self.skipped;
        let crash_started = if self.xctest {
            self.selected_events == 1
                && self.selected_starts == 1
                && (!self.bare_signal || (self.corelibs_starts == 1 && self.all_starts == 1))
        } else {
            !self.bare_signal && self.modern_starts == 1 && self.summaries == 0 && terminals == 0
        };
        if exit.code() == Some(1) && crash_started && self.signals == 1 && !self.invalid_signal {
            if let Some(signal) = self.signal {
                return RunStatus::Error {
                    code: None,
                    signal: Some(signal),
                };
            }
        }
        if terminals != 1 || (!self.xctest && (self.one_summaries != 1 || self.summaries != 1)) {
            return RunStatus::HarnessFault;
        }
        if self.skipped == 1 && exit.success() {
            RunStatus::Skipped
        } else if self.passed == 1 && exit.success() {
            RunStatus::Passed
        } else if self.failed == 1 && exit.code() == Some(1) {
            RunStatus::Failed
        } else {
            RunStatus::HarnessFault
        }
    }
}

#[cfg(test)]
fn classify_swift_result(name: &str, exit: ExitStatus, output: &str) -> RunStatus {
    let mut evidence = SwiftEvidence::new(name);
    evidence.push(0, output.as_bytes());
    evidence.finish();
    evidence.classify(exit)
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
    let (attempt, elapsed, cpu) = run_go_command(cmd, test_name, timeout)?;
    Ok((
        attempt.outcome,
        elapsed,
        cpu,
        String::from_utf8_lossy(&attempt.diagnostic_tail).into_owned(),
    ))
}

/// Execute a configured Go test command with a single owner for both pipes.
#[cfg(unix)]
pub(crate) fn run_go_command(
    mut cmd: Command,
    name: &str,
    timeout: Duration,
) -> Result<(crate::lang::go::test_run::GoAttempt, Duration, f64)> {
    use crate::exec::pipes::Pipes;
    use crate::lang::go::test_run::{classify_go_attempt, GoAttempt, GoFrameParser, GoTestOutcome};
    use std::os::unix::process::CommandExt;
    cmd.process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let start = Instant::now();
    let deadline = start + timeout;
    let mut child = cmd.spawn().context("spawn Go test")?;
    let mut pipes = match Pipes::new(&mut child) {
        Ok(pipes) => pipes,
        Err(err) => {
            kill_tree(&mut child);
            let _ = child.wait();
            return Err(err.into());
        }
    };
    let mut parser = GoFrameParser::new(name);
    let mut overlaps = [Vec::new(), Vec::new()];
    let mut fatal = false;
    const MARKER: &[u8] = b"__qs_rt_fatal:";
    while pipes.is_open() && Instant::now() < deadline {
        if let Err(err) = pipes.poll(deadline, |i, data| {
            if i == 0 {
                parser.push(data);
            }
            overlaps[i].extend_from_slice(data);
            fatal |= overlaps[i].windows(MARKER.len()).any(|w| w == MARKER);
            if overlaps[i].len() >= MARKER.len() {
                let cut = overlaps[i].len() - MARKER.len() + 1;
                overlaps[i].drain(..cut);
            }
        }) {
            kill_tree(&mut child);
            let _ = child.wait();
            return Err(err.into());
        }
    }
    let (wait, cpu) = if pipes.is_open() {
        #[cfg(target_os = "linux")]
        let snapshot = group_cpu_secs(child.id() as libc::pid_t);
        kill_tree(&mut child);
        let mut status = 0;
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        loop {
            if unsafe { libc::wait4(child.id() as libc::pid_t, &mut status, 0, &mut usage) } >= 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err.into());
            }
        }
        let cpu = usage.ru_utime.tv_sec as f64
            + usage.ru_utime.tv_usec as f64 / 1e6
            + usage.ru_stime.tv_sec as f64
            + usage.ru_stime.tv_usec as f64 / 1e6;
        #[cfg(target_os = "linux")]
        let cpu = snapshot.map_or(cpu, |s| s.max(cpu));
        (WaitResult::Timeout, cpu)
    } else {
        wait_measured(
            &mut child,
            deadline.saturating_duration_since(Instant::now()),
        )?
    };
    let mut tails = pipes.into_tails();
    let mut evidence = parser.finish();
    evidence.saw_qs_fatal = fatal;
    let outcome = match wait {
        WaitResult::Timeout if fatal => GoTestOutcome::HarnessFault {
            reason: "recording failure or malformed Go test frame".into(),
        },
        WaitResult::Timeout => GoTestOutcome::Timeout,
        WaitResult::Exited(status) => classify_go_attempt(status, &evidence),
    };
    let mut output = std::mem::take(&mut tails[0]);
    output.extend_from_slice(&tails[1]);
    if output.len() > STDERR_CAP {
        output.drain(..output.len() - STDERR_CAP);
    }
    Ok((
        GoAttempt {
            outcome,
            evidence,
            diagnostic_tail: output,
        },
        start.elapsed(),
        cpu,
    ))
}

#[cfg(any(all(test, target_os = "linux"), not(unix)))]
fn run_go_command_fallback(
    mut cmd: Command,
    name: &str,
    timeout: Duration,
) -> Result<(crate::lang::go::test_run::GoAttempt, Duration, f64)> {
    use crate::lang::go::test_run::{classify_go_attempt, GoAttempt, GoFrameParser, GoTestOutcome};
    use std::sync::mpsc;
    use wait_timeout::ChildExt;
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let start = Instant::now();
    let deadline = start + timeout;
    let mut child = cmd.spawn().context("spawn Go test")?;
    let stdout = child.stdout.take().context("Go stdout")?;
    let stderr = child.stderr.take().context("Go stderr")?;
    let (tx, rx) = mpsc::sync_channel::<(usize, Option<Vec<u8>>)>(8);
    for (index, mut pipe) in [
        (0, Box::new(stdout) as Box<dyn Read + Send>),
        (1, Box::new(stderr) as Box<dyn Read + Send>),
    ] {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send((index, Some(buf[..n].to_vec()))).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = tx.send((index, None));
        });
    }
    drop(tx);
    let mut parser = GoFrameParser::new(name);
    let mut tails = [Vec::new(), Vec::new()];
    let mut overlaps = [Vec::new(), Vec::new()];
    let mut fatal = false;
    let mut open = 2;
    const MARKER: &[u8] = b"__qs_rt_fatal:";
    while open > 0 && Instant::now() < deadline {
        match rx.recv_timeout(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(10)),
        ) {
            Ok((_, None)) => open -= 1,
            Ok((index, Some(data))) => {
                if index == 0 {
                    parser.push(&data);
                }
                overlaps[index].extend_from_slice(&data);
                fatal |= overlaps[index].windows(MARKER.len()).any(|w| w == MARKER);
                if overlaps[index].len() >= MARKER.len() {
                    let cut = overlaps[index].len() - MARKER.len() + 1;
                    overlaps[index].drain(..cut);
                }
                tails[index].extend_from_slice(&data);
                if tails[index].len() > STDERR_CAP * 2 {
                    let cut = tails[index].len() - STDERR_CAP;
                    tails[index].drain(..cut);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(rx);
    let status = if open == 0 {
        child.wait_timeout(deadline.saturating_duration_since(Instant::now()))?
    } else {
        None
    };
    let mut evidence = parser.finish();
    evidence.saw_qs_fatal = fatal;
    let outcome = if let Some(status) = status {
        classify_go_attempt(status, &evidence)
    } else {
        let _ = child.kill();
        child.wait()?;
        if fatal {
            GoTestOutcome::HarnessFault {
                reason: "recording failure or malformed Go test frame".into(),
            }
        } else {
            GoTestOutcome::Timeout
        }
    };
    let mut output = std::mem::take(&mut tails[0]);
    output.extend_from_slice(&tails[1]);
    if output.len() > STDERR_CAP {
        output.drain(..output.len() - STDERR_CAP);
    }
    Ok((
        GoAttempt {
            outcome,
            evidence,
            diagnostic_tail: output,
        },
        start.elapsed(),
        0.0,
    ))
}

#[cfg(not(unix))]
pub(crate) fn run_go_command(
    cmd: Command,
    name: &str,
    timeout: Duration,
) -> Result<(crate::lang::go::test_run::GoAttempt, Duration, f64)> {
    run_go_command_fallback(cmd, name, timeout)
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

fn kill_tree(child: &mut std::process::Child) {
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
        let mut stat = String::new();
        for _ in 0..50 {
            stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            if stat.is_empty() || stat.split_whitespace().nth(2) == Some("Z") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            stat.is_empty() || stat.split_whitespace().nth(2) == Some("Z"),
            "{stat}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detached_writers_do_not_hold_runner_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for running in [false, true] {
            for mode in ["silent", "flood", "fatal"] {
                let script = dir.path().join("detached");
                let writer = match mode {
                    "flood" => "while :; do printf 1234567890; done",
                    "fatal" => "printf __qs_rt_fatal: >&2; printf boom >&2; sleep 20",
                    _ => "sleep 20",
                };
                let leader = if running { "sleep 20" } else { ":" };
                std::fs::write(&script, format!("#!/bin/sh\nsetsid sh -c 'echo $$ > detached.pid; {writer}' &\nwhile [ ! -f detached.pid ]; do sleep .01; done\n{leader}\n")).unwrap();
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
                let start = Instant::now();
                let result = run_go_exact_with_env(
                    &script,
                    "TestA",
                    dir.path(),
                    Duration::from_millis(200),
                    &[],
                    false,
                );
                let pid: i32 = std::fs::read_to_string(dir.path().join("detached.pid"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
                std::fs::remove_file(dir.path().join("detached.pid")).unwrap();
                let outcome = result.unwrap().0;
                if mode == "fatal" {
                    assert!(matches!(
                        outcome,
                        crate::lang::go::test_run::GoTestOutcome::HarnessFault { .. }
                    ));
                } else {
                    assert_eq!(outcome, crate::lang::go::test_run::GoTestOutcome::Timeout);
                }
                assert!(start.elapsed() < Duration::from_secs(5));
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portable_go_fallback_returns_without_waiting_for_detached_writers() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("sh");
        cmd.current_dir(dir.path()).args(["-c", "setsid sh -c 'echo $$ > detached.pid; printf __qs_rt_fatal:boom >&2; sleep 20' & while [ ! -f detached.pid ]; do sleep .01; done"]);
        let start = Instant::now();
        let result = run_go_command_fallback(cmd, "TestA", Duration::from_millis(200));
        let pid: i32 = std::fs::read_to_string(dir.path().join("detached.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        assert!(matches!(
            result.unwrap().0.outcome,
            crate::lang::go::test_run::GoTestOutcome::HarnessFault { .. }
        ));
        assert!(start.elapsed() < Duration::from_secs(5));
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
        let mut cmd = Command::new("false");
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
        let mut cmd = Command::new("true");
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
            Path::new("false"),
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

    #[cfg(target_os = "linux")]
    #[test]
    fn swift_linux_stat_parent_handles_parentheses_and_spaces() {
        assert_eq!(linux_stat_parent("123 (weird ) name) S 42 99 0"), Some(42));
        assert_eq!(linux_stat_parent("123 (name) S not-a-pid"), None);
        assert_eq!(linux_stat_parent("123 no-command S 42"), None);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn exercise_swift_runner_group(inherited: bool) {
        use std::os::unix::process::CommandExt;
        struct Cleanup {
            parent: std::process::Child,
            waited: bool,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if !self.waited {
                    // The parent is still owned and unreaped: never signal a
                    // remembered numeric child PID after its parent exits.
                    kill_swift_children(self.parent.id() as i32);
                    kill_tree(&mut self.parent);
                    let _ = self.parent.kill();
                    let _ = self.parent.wait();
                } else if std::thread::panicking() {
                    // Let a potentially orphaned bounded child exit naturally.
                    std::thread::sleep(Duration::from_secs(3));
                }
            }
        }
        fn identity(pid: i32) -> Option<(u64, u64, bool)> {
            #[cfg(target_os = "macos")]
            {
                let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
                let size = std::mem::size_of::<libc::proc_bsdinfo>();
                let n = unsafe {
                    libc::proc_pidinfo(
                        pid,
                        libc::PROC_PIDTBSDINFO,
                        0,
                        (&mut info as *mut libc::proc_bsdinfo).cast(),
                        size as libc::c_int,
                    )
                };
                (n == size as libc::c_int).then_some((
                    info.pbi_start_tvsec,
                    info.pbi_start_tvusec,
                    info.pbi_status != libc::SZOMB,
                ))
            }
            #[cfg(target_os = "linux")]
            {
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                let (_, tail) = stat.rsplit_once(')')?;
                let fields: Vec<_> = tail.split_whitespace().collect();
                Some((fields.get(19)?.parse().ok()?, 0, *fields.first()? != "Z"))
            }
        }
        fn same_running(pid: i32, original: (u64, u64, bool)) -> bool {
            identity(pid).is_some_and(|now| now.0 == original.0 && now.1 == original.1 && now.2)
        }
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let ready = dir.path().join("ready");
        let reaped = dir.path().join("reaped");
        let helper_file = dir.path().join("helper.pid");
        let runner = "trap '' INT TERM; /bin/sh -c 'trap \"\" INT TERM; echo ready > \"$1\"; exec /bin/sleep 3' sh \"$1\" & echo $! > \"$2\"; wait";
        let inherited_script = "trap 'exit 0' INT; /bin/sh -c \"$4\" sh \"$2\" \"$5\" & echo $! > \"$1\"; wait; echo reaped > \"$3\"";
        #[cfg(target_os = "macos")]
        let detached_script = "set -m; trap 'exit 0' INT; /bin/sh -c \"$4\" sh \"$2\" \"$5\" & echo $! > \"$1\"; wait; echo reaped > \"$3\"";
        #[cfg(target_os = "linux")]
        let detached_script = "trap 'exit 0' INT; setsid /bin/sh -c \"$4\" sh \"$2\" \"$5\" & echo $! > \"$1\"; wait; echo reaped > \"$3\"";
        let script = if inherited {
            inherited_script
        } else {
            detached_script
        };
        let parent = Command::new("/bin/sh")
            .args(["-c", script, "sh"])
            .arg(&pid_file)
            .arg(&ready)
            .arg(&reaped)
            .arg(runner)
            .arg(&helper_file)
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        let mut cleanup = Cleanup {
            parent,
            waited: false,
        };
        let pid = loop {
            let pid = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok());
            if let Some(pid) = pid {
                if ready.is_file()
                    && std::fs::read_to_string(&helper_file)
                        .ok()
                        .and_then(|s| s.trim().parse::<i32>().ok())
                        .is_some()
                {
                    break pid;
                }
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "child did not become ready"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let parent_group = unsafe { libc::getpgid(cleanup.parent.id() as i32) };
        let child_group = unsafe { libc::getpgid(pid) };
        let helper: i32 = std::fs::read_to_string(&helper_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let helper_group = unsafe { libc::getpgid(helper) };
        assert!(parent_group > 0 && child_group > 0);
        assert_eq!(
            parent_group == child_group,
            inherited,
            "unexpected runner process group"
        );
        assert_eq!(
            helper_group, child_group,
            "helper must share runner's group"
        );
        let child_identity = identity(pid).expect("runner identity");
        let helper_identity = identity(helper).expect("helper identity");
        let (result, _) =
            wait_swift_measured(&mut cleanup.parent, Duration::from_millis(100)).unwrap();
        cleanup.waited = true;
        assert!(matches!(result, WaitResult::Timeout));
        if !inherited {
            assert!(
                reaped.is_file(),
                "parent exited before reaping the resistant child"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while (same_running(pid, child_identity) || same_running(helper, helper_identity))
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!same_running(pid, child_identity), "runner survived");
        assert!(!same_running(helper, helper_identity), "helper survived");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn swift_timeout_stops_detached_runner_group_and_allows_reaping() {
        exercise_swift_runner_group(false);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn swift_timeout_stops_inherited_runner_group() {
        exercise_swift_runner_group(true);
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

#[cfg(all(test, unix))]
mod swift_result_tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::os::unix::process::ExitStatusExt;
    fn status(code: i32) -> ExitStatus {
        ExitStatus::from_raw(code << 8)
    }

    fn run_script(script: &str, timeout: Duration) -> (RunStatus, Duration, f64, String) {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script])
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        run_swift_command(&mut cmd, "Pkg.Legacy/testAsync", timeout).unwrap()
    }

    #[test]
    fn swift_pipes_drain_both_verbose_streams_and_keep_early_faults() {
        let terminal =
            "printf \"\\nTest Case '-[Pkg.Legacy testAsync]' passed (0.001 seconds).\\n\"";
        let flood = "head -c 150000 /dev/zero & head -c 150000 /dev/zero >&2; wait;";
        let (status, _, _, output) =
            run_script(&format!("{flood} {terminal}"), Duration::from_secs(15));
        assert_eq!(status, RunStatus::Passed);
        assert!(output.len() <= STDERR_CAP * 2 + 1);
        let (status, _, _, _) = run_script(
            &format!("printf '__qs_rt_fatal:early' >&2; {flood} {terminal}"),
            Duration::from_secs(15),
        );
        assert_eq!(status, RunStatus::HarnessFault);
    }

    #[test]
    fn swift_pipes_finish_after_leader_exit_with_inherited_writers() {
        let (status, elapsed, _, _) = run_script(
            "sleep 5 & printf \"Test Case '-[Pkg.Legacy testAsync]' passed (0.001 seconds).\"",
            Duration::from_secs(10),
        );
        assert_eq!(status, RunStatus::Passed);
        assert!(
            elapsed < Duration::from_secs(3),
            "waited for inherited pipe writers"
        );
    }

    #[test]
    fn swift_pipes_preserve_faults_and_timeouts_under_two_stream_flood() {
        let (status, elapsed, _, _) = run_script(
            "printf '__qs_rt_fatal:early' >&2; while :; do printf 'stdoutxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'; printf 'stderrxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' >&2; done",
            Duration::from_millis(200),
        );
        assert_eq!(status, RunStatus::HarnessFault);
        assert!(
            elapsed < Duration::from_secs(5),
            "flood prevented timeout cleanup"
        );
        let (status, _, _, _) = run_script(
            "while :; do printf 'stdoutxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'; printf 'stderrxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' >&2; done",
            Duration::from_millis(200),
        );
        assert_eq!(status, RunStatus::Timeout);
        let (status, _, _, _) = run_script(
            "printf \"Test Case '\"; head -c 70000 /dev/zero; while :; do printf x; done",
            Duration::from_secs(1),
        );
        assert_eq!(status, RunStatus::HarnessFault);
    }

    #[test]
    fn swift_cache_default_respects_build_test_and_extra_environment() {
        let key = "CLANG_MODULE_CACHE_PATH";
        let sandbox = Path::new("/tmp/swift-cache-sandbox");
        let configured = |cmd: &Command| {
            cmd.get_envs()
                .find(|(name, _)| *name == key)
                .and_then(|(_, value)| value)
                .unwrap()
                .to_os_string()
        };
        let mut cmd = Command::new("swift");
        cmd.env_clear();
        set_swift_cache_default(&mut cmd, sandbox, &[]);
        assert_eq!(configured(&cmd), sandbox.join("tmp/clang-cache"));

        let mut cmd = Command::new("swift");
        cmd.env_clear().env(key, "/build/cache");
        set_swift_cache_default(&mut cmd, sandbox, &[]);
        assert_eq!(configured(&cmd), "/build/cache");
        cmd.env(key, "/test/cache");
        set_swift_cache_default(&mut cmd, sandbox, &[]);
        assert_eq!(configured(&cmd), "/test/cache");

        let mut cmd = Command::new("swift");
        cmd.env_clear().env(key, "/build/cache");
        let extra = vec![(key.to_string(), "/extra/cache".to_string())];
        set_swift_cache_default(&mut cmd, sandbox, &extra);
        cmd.envs(extra.iter().map(|(key, value)| (key, value)));
        assert_eq!(configured(&cmd), "/extra/cache");

        let mut cmd = Command::new("swift");
        cmd.env_clear();
        set_swift_cache_default(&mut cmd, sandbox, &extra);
        assert!(!cmd.get_envs().any(|(name, _)| name == key));
        cmd.envs(extra.iter().map(|(key, value)| (key, value)));
        assert_eq!(configured(&cmd), "/extra/cache");
    }
    #[test]
    fn streaming_swift_evidence_handles_large_output_and_early_records() {
        let name = "Pkg.Legacy/testAsync";
        let passed = "Test Case '-[Pkg.Legacy testAsync]' passed (0.001 seconds).\n";
        let started = "Test Case '-[Pkg.Legacy testAsync]' started.\n";
        let crash = "error: Process '/Xcode/usr/bin/xctest -XCTest Pkg.Legacy/testAsync /tmp/Pkg.xctest' exited with unexpected signal code 5\n";
        let noise = format!("{}\n", "x".repeat(102400));
        let classify = |stdout: &str, stderr: &str, code| {
            let mut e = SwiftEvidence::new(name);
            e.push(0, stdout.as_bytes());
            e.push(1, stderr.as_bytes());
            e.finish();
            e.classify(status(code))
        };
        assert_eq!(
            classify(&format!("{noise}{passed}"), "", 0),
            RunStatus::Passed
        );
        assert_eq!(
            classify(&format!("{started}{noise}"), crash, 1),
            RunStatus::Error {
                code: None,
                signal: Some(5)
            }
        );
        assert_eq!(
            classify(&format!("__qs_rt_fatal:bad\n{noise}{passed}"), "", 0),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify(&format!("{passed}{noise}{passed}"), "", 0),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify(
                "Test Case '-[Pkg.Legacy ",
                "testAsync]' passed (0.001 seconds).\n",
                0
            ),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify(&format!("{passed}__qs_rt_"), "fatal:bad", 0),
            RunStatus::Passed
        );
    }

    #[test]
    fn streaming_swift_markers_cross_chunks_and_oversized_lines() {
        let passed = "Test Case '-[Pkg.Legacy testAsync]' passed (0.001 seconds).\n";
        for marker in ["__qs_rt_fatal:", "No matching test cases were run"] {
            let text = format!(
                "{}{}{}\n{passed}",
                "x".repeat(100000),
                marker,
                "y".repeat(100000)
            );
            let mut e = SwiftEvidence::new("Pkg.Legacy/testAsync");
            for chunk in text.as_bytes().chunks(3) {
                e.push(0, chunk);
            }
            e.finish();
            assert_eq!(e.classify(status(0)), RunStatus::HarnessFault);
        }
        let text = format!("{}\n{passed}", "x".repeat(100000));
        let mut e = SwiftEvidence::new("Pkg.Legacy/testAsync");
        for chunk in text.as_bytes().chunks(3) {
            e.push(0, chunk);
        }
        e.finish();
        assert_eq!(e.classify(status(0)), RunStatus::Passed);
        let mut e = SwiftEvidence::new("Pkg.example()");
        e.push(0, b"user text: Test run with 1 test in 0 suites\n\xe2\x9c\x94 Test example() passed after 0.1 seconds.\n");
        e.finish();
        assert_eq!(e.classify(status(0)), RunStatus::HarnessFault);
    }

    #[test]
    fn swift_terminal_results_and_empty_match() {
        let name = "Pkg.Suite/example()";
        assert_eq!(
            classify_swift_result(
                name,
                status(0),
                "✔ Test example() passed after 0.001 seconds.\n✔ Test run with 1 test in 1 suite passed after 0.001 seconds.\n"
            ),
            RunStatus::Passed
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(1),
                "✘ Test example() with 3 test cases failed after 0.001 seconds.\n✘ Test run with 1 test in 1 suite failed after 0.001 seconds.\n"
            ),
            RunStatus::Failed
        );
        assert_eq!(
            classify_swift_result(name, status(0), "➜ Test example() skipped: reason\n✔ Test run with 1 test in 1 suite passed after 0.001 seconds.\n"),
            RunStatus::Skipped
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(0),
                "warning: No matching test cases were run\n"
            ),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(0),
                "✔ Test example() passed after 0.001 seconds.\n__qs_rt_fatal:broken\n"
            ),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(1),
                "✔ Test example() passed after 0.001 seconds.\n✔ Test run with 1 test in 1 suite passed after 0.001 seconds.\n"
            ),
            RunStatus::HarnessFault
        );
    }
    #[test]
    fn swift_display_name_is_not_the_source_name() {
        let output = "◇ Test \"A nice display name\" started.\n✔ Test \"A nice display name\" passed after 0.001 seconds.\n✔ Test run with 1 test in 0 suites passed after 0.001 seconds.\n";
        assert_eq!(
            classify_swift_result("Pkg.example()", status(0), output),
            RunStatus::Passed
        );
    }
    #[test]
    fn xctest_crash_requires_selected_test_started_and_signal() {
        let name = "ProbeTests.LegacyTests/testFatalCrash";
        let started = "Test Case '-[ProbeTests.LegacyTests testFatalCrash]' started.\n";
        let signal = "error: Process '/Xcode/usr/bin/xctest -XCTest ProbeTests.LegacyTests/testFatalCrash /tmp/ProbeTests.xctest' exited with unexpected signal code 5\n";
        let output = format!("{started}{signal}");
        let crash = RunStatus::Error {
            code: None,
            signal: Some(5),
        };
        assert_eq!(classify_swift_result(name, status(1), &output), crash);
        assert_eq!(
            classify_swift_result(name, status(1), signal),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(name, status(1), started),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(name, status(0), &output),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result("ProbeTests.LegacyTests/testOther", status(1), &output),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(1),
                &format!("{output}__qs_rt_fatal: coverage broken\n")
            ),
            RunStatus::HarnessFault
        );
        assert_eq!(classify_swift_result(name, status(1), &format!("{started}Test Case '-[ProbeTests.LegacyTests testFatalCrash]' passed (0.01 seconds).\n{signal}")), RunStatus::HarnessFault);
    }
    #[test]
    fn linux_xctest_crashes_require_matching_started_test_and_runner() {
        let name = "Pkg.ExampleTests/testExample";
        let suite = "Test Suite 'ExamplePackageTests.xctest' started at 2025-01-01 12:00:00.000\n";
        let started = "Test Case 'ExampleTests.testExample' started at 2025-01-01 12:00:00.001\n";
        let process = "error: Process '/tmp/build path/ExamplePackageTests.xctest Pkg.ExampleTests/testExample' exited with unexpected signal code 4\n";
        let bare = "error: Exited with unexpected signal code 4\n";
        let crash = RunStatus::Error {
            code: None,
            signal: Some(4),
        };
        assert_eq!(
            classify_swift_result(name, status(1), &format!("{suite}{started}{process}")),
            crash
        );
        assert_eq!(
            classify_swift_result(name, status(1), &format!("{started}{bare}")),
            crash
        );
        for bad in [
            format!("{suite}{process}"),
            format!("{suite}{started}{}", process.replace("testExample'", "testOther'")),
            format!("{suite}{started}{}", process.replace("ExamplePackageTests.xctest", "not-a-test-binary")),
            format!("{suite}{started}{}", process.replace("signal code 4", "signal code 0")),
            format!("{suite}{started}{}", process.replace("signal code 4", "signal code 4 junk")),
            format!("{suite}{started}{process}{bare}"),
            format!("{suite}{started}Test Case 'ExampleTests.testExample' passed (0.01 seconds).\n{process}"),
            format!("{started}Test Case 'OtherTests.testOther' started at 2025-01-01 12:00:00.002\n{bare}"),
            format!("{started}◇ Test other() started.\n{bare}"),
            format!("{started}__qs_rt_fatal:bad recording\n{bare}"),
        ] { assert_eq!(classify_swift_result(name, status(1), &bad), RunStatus::HarnessFault, "{bad}"); }
    }

    #[test]
    fn swift_testing_crash_with_display_name_requires_runner_and_no_terminal() {
        let name = "ProbeTests.modernFatalCrash()";
        let started = "◇ Test run started.\n◇ Test \"Display name\" started.\n";
        let signal = "error: Process '/Xcode/swiftpm-testing-helper --test-bundle-path /tmp/bundle --testing-library swift-testing' exited with unexpected signal code 5\n";
        let output = format!("{started}{signal}");
        assert_eq!(
            classify_swift_result(name, status(1), &output),
            RunStatus::Error {
                code: None,
                signal: Some(5)
            }
        );
        assert_eq!(
            classify_swift_result(name, status(1), &format!("{started}✘ Test \"Display name\" recorded an issue at Probe.swift:1:2\n{signal}")),
            RunStatus::Error { code: None, signal: Some(5) }
        );
        assert_eq!(
            classify_swift_result(name, status(1), signal),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(name, status(1), started),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(1),
                &format!("{output}__qs_rt_fatal: coverage broken\n")
            ),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(1),
                &format!("{output}✔ Test \"Display name\" passed after 0.001 seconds.\n")
            ),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(1),
                &format!("{output}◇ Test second() started.\n")
            ),
            RunStatus::HarnessFault
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(1),
                &output.replace("signal code 5", "signal code 0")
            ),
            RunStatus::HarnessFault
        );
    }
    #[test]
    fn xctest_terminal_results() {
        let name = "Pkg.Legacy/testAsync";
        assert_eq!(
            classify_swift_result(
                name,
                status(0),
                "Test Case 'Legacy.testAsync' passed (0.001 seconds)."
            ),
            RunStatus::Passed
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(0),
                "Test Case '-[Pkg.Legacy testAsync]' passed (0.001 seconds).\n"
            ),
            RunStatus::Passed
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(1),
                "Test Case '-[Pkg.Legacy testAsync]' failed (0.001 seconds).\n"
            ),
            RunStatus::Failed
        );
        assert_eq!(
            classify_swift_result(
                name,
                status(0),
                "Test Case '-[Pkg.Legacy testAsync]' skipped (0.001 seconds).\n"
            ),
            RunStatus::Skipped
        );
    }
}
