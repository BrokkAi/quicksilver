use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const SOURCE: &str = r##"import Sibling

// #column #line #sourceLocation in a comment are not source-location expressions.
private let columnText = "#column #line #sourceLocation"

func close(_ fd: Int32) -> Int32 {
    fatalError("package close should never be called by the recorder")
}

public struct Store {
    public init() {}
    @MainActor public func flag() async throws -> Bool {
        switch siblingValue() {
        case 7: return true
        default: return false
        }
    }
}

public func identity<Int>(_ value: Int) -> Int { value }

public struct GenericBox<Bool> {
    private let item: Bool
    public init(_ item: Bool) { self.item = item }
    public func unwrap() -> Bool { item }
}

@resultBuilder struct SumBuilder {
    static func buildBlock(_ args: Int...) -> Int { args.reduce(10, +) }
}
protocol BuilderProtocol {
    @SumBuilder func builderMulti() -> Int
    @SumBuilder func builderSingle() -> Int
}
struct BuilderWitness {}

struct Outer<Int> {
    struct Inner { let value: Int }
}

public func platformFlag() -> Bool {
    #if os(macOS)
    siblingValue() == 7
    #else
    false
    #endif
}

#if os(macOS)
public func platformValue() -> Int { 7 }
#else
public func platformValue() -> Int { 8 }
#endif

public actor Counter {
    public init() {}
    public func value() async throws -> Int {
        return siblingValue()
    }
}
"##;

const LINE_SOURCE: &str = "public func sourceLine() -> Int { return #line }\n";
const LOCATION_SOURCE: &str = r#"#sourceLocation(file: "FixtureOriginal.swift", line: 700)
public func relocatedValue() -> Int { return 7 }
#sourceLocation()
"#;
const COLUMN_SOURCE: &str = "public func sourceColumn() -> Int { return #column }\npublic func excludedValue() -> Int { return 9 }\n";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn success(output: Output, action: &str) -> Output {
    assert!(
        output.status.success(),
        "{action}: status {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn git(root: &Path, args: &[&str]) -> Output {
    success(
        Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap(),
        &format!("git {args:?}"),
    )
}

fn find_sitemap(dir: &Path) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let path = entry.path();
        let ty = entry.file_type().ok()?;
        if ty.is_dir() {
            if let Some(found) = find_sitemap(&path) {
                return Some(found);
            }
        } else if entry.file_name() == "sitemap.json" {
            if let Ok(bytes) = fs::read(&path) {
                if serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| v["language"] == "swift") {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn swiftpm_cli_end_to_end() {
    // Swift Testing and the manifest require Swift 6. An absent toolchain is
    // normal on non-Swift hosts; a present but broken toolchain must fail.
    let version = match Command::new("swift")
        .arg("--version")
        .env("TMPDIR", "/tmp")
        .output()
    {
        Ok(output) if output.status.success() => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        other => panic!("swift --version failed: {other:?}"),
    };
    let version = String::from_utf8_lossy(&version.stdout);
    let major = version
        .split("Swift version ")
        .nth(1)
        .and_then(|v| v.split('.').next())
        .and_then(|v| v.parse::<u32>().ok())
        .expect("unrecognized swift --version output");
    if major < 6 {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let temp = tmp.path().join("tmp");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&temp).unwrap();
    write(
        &root,
        "Cargo.toml",
        "[package]\nname = 'polyglot'\nversion = '0.1.0'\nedition = '2021'\n",
    );
    write(&root, "src/lib.rs", "pub fn unrelated() {}\n");
    write(
        &root,
        "nested/Package.swift",
        r#"// swift-tools-version: 6.0
import PackageDescription
import Foundation
precondition(ProcessInfo.processInfo.environment["FIXTURE_INHERITED"] == nil)
precondition(ProcessInfo.processInfo.environment["FIXTURE_BUILD"] == "build-ok")
let package = Package(
    name: "Fixture",
    platforms: [.macOS(.v15)],
    products: [.library(name: "Fixture", targets: ["Fixture"])],
    dependencies: [.package(path: "../sibling")],
    targets: [
        .target(name: "Fixture", dependencies: [.product(name: "Sibling", package: "sibling")], path: "target"),
        .testTarget(name: "FixtureTests", dependencies: ["Fixture"]),
    ]
)
"#,
    );
    write(
        &root,
        "sibling/Package.swift",
        r#"// swift-tools-version: 6.0
import PackageDescription
let package = Package(name: "Sibling", platforms: [.macOS(.v15)],
    products: [.library(name: "Sibling", targets: ["Sibling"])],
    targets: [.target(name: "Sibling")])
"#,
    );
    write(
        &root,
        "sibling/Sources/Sibling/Sibling.swift",
        "public func siblingValue() -> Int { 7 }\n",
    );
    let source_path = "nested/target/Fixture.swift";
    write(&root, source_path, SOURCE);
    write(&root, "nested/target/Column.swift", COLUMN_SOURCE);
    write(&root, "nested/target/Line.swift", LINE_SOURCE);
    write(&root, "nested/target/Location.swift", LOCATION_SOURCE);
    write(
        &root,
        "nested/target/GenericExtension.swift",
        "public extension GenericBox { func extendedValue() -> Bool { unwrap() } }\nextension Outer.Inner { func nestedValue() -> Int { value } }\n",
    );
    write(
        &root,
        "nested/target/BuilderConformance.swift",
        "extension BuilderWitness: BuilderProtocol {\n    func builderMulti() -> Int { 1; 2 }\n    func builderSingle() -> Int { 3 }\n}\n",
    );
    write(
        &root,
        "nested/Tests/FixtureTests/FixtureTests.swift",
        &r#"import XCTest
import Testing
import Foundation
@testable import Fixture

final class FixtureTests: XCTestCase {
    @MainActor func testFlag() async throws {
        let logLine = String(repeating: "x", count: 99) + "\n"
        FileHandle.standardError.write(Data(String(repeating: logLine, count: 1024).utf8))
        try await Task.sleep(nanoseconds: 100_000_000)
        let result = try await Store().flag()
        XCTAssertTrue(result)
        _ = platformFlag()
        XCTAssertEqual(identity(7), 7)
        XCTAssertTrue(GenericBox(true).unwrap())
        XCTAssertTrue(GenericBox(true).extendedValue())
        XCTAssertEqual(Outer<Swift.Int>.Inner(value: 7).nestedValue(), 7)
        XCTAssertEqual(BuilderWitness().builderMulti(), 13)
        XCTAssertEqual(BuilderWitness().builderSingle(), 13)
        XCTAssertEqual(sourceLine(), __SOURCE_LINE__)
        XCTAssertEqual(sourceColumn(), __SOURCE_COLUMN__)
        XCTAssertEqual(relocatedValue(), 7)
        XCTAssertNil(ProcessInfo.processInfo.environment["FIXTURE_INHERITED"])
        XCTAssertEqual(ProcessInfo.processInfo.environment["FIXTURE_TEST"], "test-ok")
    }
}

@Test("custom display name") func checksCounter() async throws {
    let result = try await Counter().value()
    #expect(result == 7)
}

@Test(.disabled("regression fixture")) func disabledFailure() {
    #expect(Bool(false))
}
"#
        .replace(
            "__SOURCE_LINE__",
            &(LINE_SOURCE
                .lines()
                .position(|line| line.contains("#line"))
                .unwrap()
                + 1)
            .to_string(),
        )
        .replace(
            "__SOURCE_COLUMN__",
            &(COLUMN_SOURCE.find("#column").unwrap() + 1).to_string(),
        ),
    );
    let mut fixture_config = String::from("[build-env]\nFIXTURE_BUILD = 'build-ok'\n");
    // The helper must use the compiler selected by [build-env], both when
    // discovering the toolchain and when compiling the SwiftSyntax helper.
    #[cfg(unix)]
    let (compiler_log, swift_log, test_path_line) = {
        use std::os::unix::fs::PermissionsExt;
        let wrapper_dir = tmp.path().join("compiler-bin");
        fs::create_dir_all(&wrapper_dir).unwrap();
        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let mut logs = Vec::new();
        for executable in ["swiftc", "swift"] {
            let real = success(
                Command::new("which").arg(executable).output().unwrap(),
                &format!("which {executable}"),
            );
            let real = String::from_utf8(real.stdout).unwrap();
            let log = tmp.path().join(format!("{executable}-invocations"));
            let wrapper = wrapper_dir.join(executable);
            fs::write(
                &wrapper,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexec {} \"$@\"\n",
                    quote(log.to_str().unwrap()),
                    quote(real.trim()),
                ),
            )
            .unwrap();
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
            logs.push(log);
        }
        // This entry is relative to QS's invocation directory, not a Swift
        // worker or an individual test's sandbox.
        let path = std::env::join_paths(
            std::iter::once(PathBuf::from("../compiler-bin"))
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let path_line = format!(
            "PATH = {}\n",
            serde_json::to_string(path.to_str().unwrap()).unwrap()
        );
        fixture_config.push_str(&path_line);
        (logs.remove(0), logs.remove(0), path_line)
    };
    #[cfg(not(unix))]
    let test_path_line = String::new();
    fixture_config.push_str("[test-env]\nFIXTURE_TEST = 'test-ok'\n");
    fixture_config.push_str(&test_path_line);
    write(&root, "nested/quicksilver.toml", &fixture_config);
    git(&root, &["init", "-q"]);
    git(&root, &["add", "."]);
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "fixture",
        ],
    );

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(&root)
            .env("HOME", &home)
            .env("TMPDIR", &temp)
            .env("FIXTURE_INHERITED", "must-not-leak")
            .args(["--lang", "swift", "--manifest-path", "nested/Package.swift"])
            .args(args)
            .output()
            .unwrap()
    };
    let must = |args: &[&str]| success(run(args), &format!("quicksilver {args:?}"));
    // A test-only PATH cannot change the toolchain used by SwiftPM.
    write(
        &root,
        "nested/quicksilver.toml",
        &format!(
            "{}PATH = '/fixture/conflicting-path'\n",
            fixture_config.strip_suffix(&test_path_line).unwrap()
        ),
    );
    let conflict = run(&["map"]);
    assert!(
        !conflict.status.success(),
        "conflicting test PATH was accepted"
    );
    let stderr = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        stderr.contains("[test-env]") && stderr.contains("PATH") && stderr.contains("[build-env]"),
        "{stderr}"
    );
    write(&root, "nested/quicksilver.toml", &fixture_config);
    let list = must(&["list"]);
    #[cfg(unix)]
    {
        let invocations = fs::read_to_string(&compiler_log).unwrap();
        assert!(
            invocations
                .lines()
                .any(|line| line.contains("-print-target-info")),
            "{invocations}"
        );
        assert!(
            invocations
                .lines()
                .any(|line| line.contains("helper.swift")),
            "{invocations}"
        );
        fs::write(&compiler_log, "").unwrap();
        let invocations = fs::read_to_string(&swift_log).unwrap();
        assert!(
            invocations
                .lines()
                .any(|line| line.starts_with("package ") && line.contains("describe")),
            "{invocations}"
        );
        fs::write(&swift_log, "").unwrap();
    }
    let check_diagnostics = |out: &Output| {
        let stderr = String::from_utf8_lossy(&out.stderr);
        for (file, marker) in [
            ("Column.swift", "#column"),
            ("Line.swift", "#line"),
            ("Location.swift", "#sourceLocation"),
        ] {
            assert!(
                stderr.contains(&format!("skipping target/{file}: file contains {marker}")),
                "{stderr}"
            );
        }
    };
    check_diagnostics(&list);
    let list = String::from_utf8_lossy(&list.stdout);
    assert!(
        !list.contains("sourceColumn()")
            && !list.contains("excludedValue()")
            && !list.contains("sourceLine()")
            && !list.contains("relocatedValue()"),
        "{list}"
    );
    assert!(
        !list.contains("identity<")
            && !list.contains("GenericBox.unwrap()")
            && !list.contains("GenericBox.extendedValue()")
            && !list.contains("Outer.Inner.nestedValue()"),
        "generic shadowed types must not get literal replacements: {list}"
    );
    let platform_ids: std::collections::BTreeSet<_> = list
        .lines()
        .filter(|line| line.contains("platformValue()"))
        .filter_map(|line| line.split_once('\t').map(|(id, _)| id))
        .collect();
    assert_eq!(platform_ids.len(), 4, "{list}");
    for (name, replacement) in [
        ("Store.flag()", "true"),
        ("Store.flag()", "false"),
        ("Counter.value()", "0"),
        ("Counter.value()", "1"),
        ("platformFlag()", "false"),
    ] {
        assert!(
            list.lines()
                .any(|line| line.contains(name) && line.contains(replacement)),
            "{list}"
        );
    }

    let mapped = must(&["map"]);
    assert!(
        mapped.stdout.len() < 64 * 1024 && mapped.stderr.len() < 64 * 1024,
        "map diagnostics unexpectedly contain test output"
    );
    check_diagnostics(&mapped);
    #[cfg(unix)]
    {
        let invocations = fs::read_to_string(&compiler_log).unwrap();
        assert!(
            invocations
                .lines()
                .any(|line| line.contains("-print-target-info")),
            "{invocations}"
        );
    }
    #[cfg(unix)]
    {
        let invocations = fs::read_to_string(&swift_log).unwrap();
        assert!(
            invocations
                .lines()
                .any(|line| line.starts_with("test list ")),
            "{invocations}"
        );
        assert!(
            invocations.lines().any(|line| line.starts_with("test ")
                && line.contains("--skip-build")
                && line.contains("--filter")),
            "{invocations}"
        );
    }
    let map_path = find_sitemap(&root.join(".git")).expect("Swift sitemap missing");
    let map = json(&map_path);
    let sites = map["sites"].as_array().unwrap();
    assert!(
        !sites.iter().any(|s| s["path"].as_str().is_some_and(|p| [
            "Column.swift",
            "Line.swift",
            "Location.swift"
        ]
        .iter()
        .any(|file| p.ends_with(file)))),
        "{map}"
    );
    let site = |name: &str| {
        sites
            .iter()
            .find(|s| s["fqn"].as_str().is_some_and(|s| s.contains(name)))
            .unwrap_or_else(|| panic!("missing {name} in {map}"))["site_id"]
            .clone()
    };
    let flag = site("Store.flag()");
    let value = site("Counter.value()");
    let platform = site("platformFlag()");
    let hits = map["hits"].as_object().unwrap();
    let skipped = map["skipped_tests"]
        .as_array()
        .expect("missing skipped tests");
    let disabled = skipped
        .iter()
        .find_map(|id| id.as_str().filter(|id| id.contains("disabledFailure")))
        .unwrap_or_else(|| panic!("disabled test missing from skipped_tests: {map}"));
    assert!(
        !hits.contains_key(disabled),
        "disabled test recorded hits: {map}"
    );
    let includes = |test: &str, id: &Value| {
        hits.iter().any(|(name, ids)| {
            name.contains(test) && ids.as_array().is_some_and(|ids| ids.contains(id))
        })
    };
    assert!(
        includes("testFlag", &flag)
            && includes("testFlag", &platform)
            && !includes("testFlag", &value),
        "{map}"
    );
    assert!(
        includes("checksCounter", &value) && !includes("checksCounter", &flag),
        "{map}"
    );

    let location_edit =
        SOURCE.replace("return siblingValue()\n", "return siblingValue() + #line\n");
    write(&root, source_path, &location_edit);
    let refused = run(&["build"]);
    assert!(
        !refused.status.success(),
        "build accepted a location-sensitive edit"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("file contains #line"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    write(&root, source_path, SOURCE);

    // Build each edited mutant separately against the same committed baseline.
    let missed = SOURCE.replace("default: return false", "default: return true");
    write(
        &root,
        source_path,
        &format!("// outside the function\n{missed}"),
    );
    assert_eq!(run(&["build"]).status.code(), Some(2));
    let captured = must(&["build", "--skip-outside-bodies"]);
    assert!(String::from_utf8_lossy(&captured.stderr).contains("dropped:"));
    // Replace only the actor body, leaving the Bool function unchanged.
    let caught = SOURCE.replace("return siblingValue()\n", "return siblingValue() + 1\n");
    write(&root, source_path, &caught);
    must(&["build"]);
    write(&root, source_path, SOURCE);
    let stale = run(&["--timeout-floor-ms", "6001", "test"]);
    assert!(
        !stale.status.success(),
        "changed timeout must not reuse saved state: {}",
        String::from_utf8_lossy(&stale.stdout)
    );
    assert!(
        String::from_utf8_lossy(&stale.stderr)
            .contains("Swift environment or test settings changed"),
        "{}",
        String::from_utf8_lossy(&stale.stderr)
    );
    // A staged binary must not run against modified worker inputs.
    let session = map_path.parent().unwrap().parent().unwrap();
    let state = json(&session.join("state/edited.json"));
    let generation = state["generation"].as_u64().unwrap();
    let receipt = json(&session.join(format!(
        "runs/edited/gen-{generation}/swift-generation.json"
    )));
    let worker = Path::new(receipt["worker"].as_str().unwrap());
    let untracked = worker.join("fixture-untracked.txt");
    fs::write(&untracked, "changed input").unwrap();
    let tampered = run(&["test"]);
    assert!(!tampered.status.success(), "test accepted a changed worker");
    assert!(
        String::from_utf8_lossy(&tampered.stderr).contains("Swift generation worker changed"),
        "{}",
        String::from_utf8_lossy(&tampered.stderr)
    );
    fs::remove_file(untracked).unwrap();
    let edited_report = tmp.path().join("edited.json");
    must(&["--json", edited_report.to_str().unwrap(), "test"]);
    let edited = json(&edited_report);
    for (name, verdict) in [("Store.flag()", "missed"), ("Counter.value()", "caught")] {
        assert!(
            edited["mutants"].as_array().unwrap().iter().any(|m| {
                m["edits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["fqn"].as_str().is_some_and(|f| f.contains(name)))
                    && m["verdict"]["kind"] == verdict
            }),
            "{edited}"
        );
    }

    let run_report = tmp.path().join("run.json");
    let output = run(&["--json", run_report.to_str().unwrap(), "run"]);
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.len() < 64 * 1024 && output.stderr.len() < 64 * 1024,
        "run diagnostics unexpectedly contain test output"
    );
    let builtins = json(&run_report);
    for (name, replacement) in [("Store.flag()", "false"), ("Counter.value()", "0")] {
        assert!(
            builtins["outcomes"].as_array().unwrap().iter().any(|o| {
                o["mutant"]["fqn"]
                    .as_str()
                    .is_some_and(|f| f.contains(name))
                    && o["mutant"]["replacement"]
                        .as_str()
                        .is_some_and(|r| r.contains(replacement))
                    && o["kind"] == "caught"
            }),
            "{builtins}"
        );
    }
    assert_eq!(fs::read_to_string(root.join(source_path)).unwrap(), SOURCE);
    must(&["clean"]);
    assert!(!map_path.exists());
    assert_eq!(fs::read_to_string(root.join(source_path)).unwrap(), SOURCE);
    assert!(git(&root, &["status", "--porcelain"]).stdout.is_empty());
}
