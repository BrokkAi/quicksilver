use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const SOURCE: &str = r#"import Sibling

public struct Store {
    public init() {}
    @MainActor public func flag() async throws -> Bool {
        switch siblingValue() {
        case 7: return true
        default: return false
        }
    }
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
"#;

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
let package = Package(
    name: "Fixture",
    platforms: [.macOS(.v15)],
    products: [.library(name: "Fixture", targets: ["Fixture"])],
    dependencies: [.package(path: "../sibling")],
    targets: [
        .target(name: "Fixture", dependencies: [.product(name: "Sibling", package: "sibling")]),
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
    let source_path = "nested/Sources/Fixture/Fixture.swift";
    write(&root, source_path, SOURCE);
    write(
        &root,
        "nested/Tests/FixtureTests/FixtureTests.swift",
        r#"import XCTest
import Testing
@testable import Fixture

final class FixtureTests: XCTestCase {
    @MainActor func testFlag() async throws {
        let result = try await Store().flag()
        XCTAssertTrue(result)
        _ = platformFlag()
    }
}

@Test("custom display name") func checksCounter() async throws {
    let result = try await Counter().value()
    #expect(result == 7)
}

@Test(.disabled("regression fixture")) func disabledFailure() {
    #expect(Bool(false))
}
"#,
    );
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
            .args(["--lang", "swift", "--manifest-path", "nested/Package.swift"])
            .args(args)
            .output()
            .unwrap()
    };
    let must = |args: &[&str]| success(run(args), &format!("quicksilver {args:?}"));
    let list = must(&["list"]);
    let list = String::from_utf8_lossy(&list.stdout);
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

    must(&["map"]);
    let map_path = find_sitemap(&root.join(".git")).expect("Swift sitemap missing");
    let map = json(&map_path);
    let sites = map["sites"].as_array().unwrap();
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
