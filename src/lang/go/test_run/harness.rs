#[cfg(unix)]
use crate::exec::process::{kill_and_wait_measured, kill_tree, wait_measured, WaitResult};
use crate::exec::process::{sandbox, STDERR_CAP};
use anyhow::{Context, Result};
#[cfg(any(all(test, target_os = "linux"), not(unix)))]
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
    use crate::exec::process::Pipes;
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
        kill_and_wait_measured(&mut child)?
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
}
