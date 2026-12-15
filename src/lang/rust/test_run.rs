//! Execution of individual tests using the Rust libtest harness.
use anyhow::Result;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use crate::exec::process::{run_captured_command, sandbox, RunStatus, WaitResult};

/// libtest reports test failures with this code. Anything else is infrastructure.
pub const LIBTEST_FAILURE_CODE: i32 = 101;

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

    let (wait, elapsed, cpu, stdout, stderr) = run_captured_command(cmd, binary, timeout)?;
    let status = match wait {
        WaitResult::Exited(st) => classify_exit(st),
        WaitResult::Timeout => RunStatus::Timeout,
    };
    Ok((status, elapsed, cpu, stdout, stderr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::process::{run_command_timeout, STDERR_CAP};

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
