use crate::exec::process::RunStatus;
#[cfg(all(test, unix))]
use crate::exec::process::STDERR_CAP;
#[cfg(unix)]
use crate::exec::process::{
    cleanup_swift_unreaped, sandbox, wait_measured_unix, Pipes, WaitResult,
};
#[cfg(unix)]
use anyhow::Context;
use anyhow::Result;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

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
    let mut pipes = match Pipes::new(&mut child) {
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
