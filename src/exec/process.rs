use anyhow::{Context, Result};
use std::io::Read;
use std::path::Path;
#[cfg(test)]
use std::process::Stdio;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

#[cfg(unix)]
pub(crate) use super::pipes::Pipes;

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
pub(crate) fn wait_measured(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Result<(WaitResult, f64)> {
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
pub(crate) fn wait_measured_unix(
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
pub(crate) fn cleanup_swift_unreaped(child: &mut std::process::Child) {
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
pub(crate) fn wait_measured(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Result<(WaitResult, f64)> {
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

/// Kill and reap a child after a pipe deadline, retaining its measured CPU.
#[cfg(unix)]
pub(crate) fn kill_and_wait_measured(child: &mut std::process::Child) -> Result<(WaitResult, f64)> {
    #[cfg(target_os = "linux")]
    let snapshot = group_cpu_secs(child.id() as libc::pid_t);
    kill_tree(child);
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
    Ok((WaitResult::Timeout, cpu))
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

/// Keep at most this much stderr and stdout from each stream.
pub const STDERR_CAP: usize = 64 * 1024;

/// Spawn a configured command, supervise it, and collect its bounded output.
pub(crate) fn run_captured_command(
    mut cmd: Command,
    binary: &Path,
    timeout: Duration,
) -> Result<(WaitResult, Duration, f64, String, String)> {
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
    Ok((wait, elapsed, cpu, stdout, stderr))
}

pub(crate) use crate::lang::go::test_run::run_go_command;
pub use crate::lang::go::test_run::run_go_exact_with_env;
pub use crate::lang::rust::test_run::{
    classify_exit, run_exact, run_exact_capture_output_with_env, run_exact_capture_with_env,
    run_exact_with_env, LIBTEST_FAILURE_CODE,
};
pub use crate::lang::swift::test_run::run_swift_exact_with_env;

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
pub(crate) fn sandbox(cmd: &mut Command) -> Result<Option<crate::sandbox::Sandbox>> {
    match crate::sandbox::current() {
        Some(settings) => settings.prepare(cmd),
        None => Ok(None),
    }
}

pub(crate) fn kill_tree(child: &mut std::process::Child) {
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
}
