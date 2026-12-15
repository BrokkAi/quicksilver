use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn write(root: &Path, name: &str, content: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn success(output: Output, action: &str) -> Output {
    assert!(
        output.status.success(),
        "{action}: {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

const MODEL: &str = r#"import Contracts

struct Item: Codable {
    var value: Int
    func isEmpty() -> Bool { value == 0 }
    func `class`() -> Bool { value == 0 }
    func `ordinary`() -> Int { value }
#if os(macOS)
#else
    func conditional() -> Bool { value == 0 }
#endif
#if !os(macOS)
#else
    func conditional() -> Bool { value == 0 }
#endif
    func localHelper() { _ = value }
}
class Base {}
class Child: Base {
    func childFlag() -> Bool { true }
    func childHelper() { _ = 1 }
}
struct Local: Buildable {
    func single() -> Int { 3 }
    func multi() -> Int { 1; 2 }
    func explicit() -> Int { return 7 }
}
struct Cross {}
struct Escaped: EscapedBuildable {
    func `witness`() -> Int { 1; 2 }
}
func safeFallback() -> Bool { true }
#if canImport(SwiftUI)
import SwiftUI
struct MyStyle: TextFieldStyle { func _body(configuration: TextField<Self._Label>) -> some View { configuration } }
#endif
"#;
const EXTENSION: &str = r#"import Contracts
extension Item {
    func extensionFlag() -> Bool { value == 0 }
    func extensionHelper() { _ = value }
}
extension Cross: Buildable {
    func single() -> Int { 3 }
    func multi() -> Int { 1; 2 }
    func explicit() -> Int { return 7 }
    func ordinary() -> Bool { true }
}
"#;

#[test]
fn indexed_builder_witnesses_and_ordinary_methods_through_cli() {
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
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&temp).unwrap();
    write(
        &root,
        "Package.swift",
        r#"// swift-tools-version: 6.0
import PackageDescription
let package = Package(name: "IndexFixture", platforms: [.macOS(.v13)],
    products: [.library(name: "Contracts", targets: ["Contracts"])], targets: [
    .target(name: "Contracts"),
    .target(name: "Fixture-Model", dependencies: ["Contracts"], path: "Sources/Fixture"),
    .testTarget(name: "FixtureTests", dependencies: ["Fixture-Model", "Contracts"]),
])
"#,
    );
    write(
        &root,
        "Sources/Contracts/Contracts.swift",
        r#"@resultBuilder public struct SumBuilder {
    public static func buildBlock(_ args: Int...) -> Int { args.reduce(10, +) }
}
public protocol EscapedBuildable {
    @SumBuilder func `witness`() -> Int
}
public protocol Buildable {
    @SumBuilder func single() -> Int
    @SumBuilder func multi() -> Int
    @SumBuilder func explicit() -> Int
}
"#,
    );
    write(
        &root,
        "Sources/Contracts/Helpers.swift",
        "public struct Other: Codable { public static func isEmpty() -> Bool { 2 == 1 } }\n",
    );
    write(&root, "Sources/Fixture/Model.swift", MODEL);
    write(&root, "Sources/Fixture/Extension.swift", EXTENSION);
    write(
        &root,
        "Tests/FixtureTests/FixtureTests.swift",
        r#"import XCTest
import Contracts
@testable import Fixture_Model
final class FixtureTests: XCTestCase {
    func testBehaviors() {
        XCTAssertTrue(safeFallback())
        XCTAssertFalse(Other.isEmpty())
        let item = Item(value: 1)
        XCTAssertFalse(item.isEmpty())
        XCTAssertFalse(item.`class`())
        XCTAssertEqual(item.`ordinary`(), 1)
        XCTAssertFalse(item.conditional())
        item.localHelper()
        XCTAssertFalse(item.extensionFlag())
        item.extensionHelper()
        XCTAssertTrue(Child().childFlag())
        Child().childHelper()
        XCTAssertTrue(Cross().ordinary())
        XCTAssertEqual(Escaped().`witness`(), 13)
        XCTAssertEqual(Local().single(), 13)
        XCTAssertEqual(Local().multi(), 13)
        XCTAssertEqual(Cross().single(), 13)
        XCTAssertEqual(Cross().multi(), 13)
        XCTAssertEqual(Local().explicit(), 7)
        XCTAssertEqual(Cross().explicit(), 7)
    }
}
"#,
    );
    for args in [
        &["init", "-q"][..],
        &["add", "."][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "fixture",
        ][..],
    ] {
        success(
            Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap(),
            "git fixture",
        );
    }
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(&root)
            .env("HOME", &home)
            .env("TMPDIR", &temp)
            .env_remove("QS_MUTANT")
            .env_remove("QS_RECORD_SITES")
            .args([
                "--lang",
                "swift",
                "--file",
                "Sources/Fixture/*.swift",
                "--file",
                "Sources/Contracts/Helpers.swift",
            ])
            .args(args)
            .output()
            .unwrap()
    };
    let must = |args: &[&str]| success(run(args), &format!("quicksilver {args:?}"));
    let list_path = tmp.path().join("list.json");
    must(&["--json", list_path.to_str().unwrap(), "list"]);
    let listed: Value = serde_json::from_slice(&fs::read(list_path).unwrap()).unwrap();
    let mutants = listed.as_array().unwrap();
    let expected = [
        "Item.isEmpty()",
        "Item.`class`()",
        "Item.`ordinary`()",
        "Item.conditional()",
        "Item.localHelper()",
        "Item.extensionFlag()",
        "Item.extensionHelper()",
        "Child.childFlag()",
        "Child.childHelper()",
        "Cross.ordinary()",
        "Local.explicit()",
        "Cross.explicit()",
        "safeFallback()",
    ];
    for name in expected {
        assert!(
            mutants
                .iter()
                .any(|m| m["fqn"].as_str().is_some_and(|f| f.contains(name))),
            "missing {name}: {listed}"
        );
    }
    for replacement in ["true", "false"] {
        assert!(
            mutants.iter().any(|m| m["fqn"]
                .as_str()
                .is_some_and(|f| f.contains("Item.isEmpty()"))
                && m["replacement"]
                    .as_str()
                    .is_some_and(|r| r.contains(replacement))),
            "{listed}"
        );
    }
    for replacement in ["true", "false"] {
        assert!(
            mutants.iter().any(|m| m["package"] == "Contracts"
                && m["path"] == "Sources/Contracts/Helpers.swift"
                && m["fqn"]
                    .as_str()
                    .is_some_and(|f| f.contains("Other.static isEmpty()"))
                && m["replacement"]
                    .as_str()
                    .is_some_and(|r| r.contains(replacement))),
            "missing Contracts variant {replacement}: {listed}"
        );
    }
    assert!(
        !mutants
            .iter()
            .any(|m| m["path"] == "Sources/Contracts/Contracts.swift"),
        "{listed}"
    );
    let witnesses = [
        "Escaped.`witness`()",
        "Local.single()",
        "Local.multi()",
        "Cross.single()",
        "Cross.multi()",
        // SwiftSyntax visits both active and inactive #if branches. When
        // SwiftUI is available, IndexStore may omit this witness relation.
        "MyStyle._body(",
    ];
    for name in witnesses {
        assert!(
            !mutants
                .iter()
                .any(|m| m["fqn"].as_str().is_some_and(|f| f.contains(name))),
            "{listed}"
        );
    }
    let map_path = tmp.path().join("map.json");
    must(&["--json", map_path.to_str().unwrap(), "map"]);
    let map: Value = serde_json::from_slice(&fs::read(map_path).unwrap()).unwrap();
    let sites = map["sites"].as_array().unwrap();
    let listed_names: std::collections::BTreeSet<_> =
        mutants.iter().map(|m| m["fqn"].as_str().unwrap()).collect();
    let mapped_names: std::collections::BTreeSet<_> = sites
        .iter()
        .map(|site| site["fqn"].as_str().unwrap())
        .collect();
    assert_eq!(listed_names, mapped_names, "list and map disagree: {map}");
    assert!(
        sites.iter().any(|site| site["package"] == "Contracts"
            && site["path"] == "Sources/Contracts/Helpers.swift"
            && site["fqn"]
                .as_str()
                .is_some_and(|f| f.contains("Other.static isEmpty()"))),
        "missing Contracts site: {map}"
    );
    let conditional_sites: Vec<_> = sites
        .iter()
        .filter(|s| {
            s["fqn"]
                .as_str()
                .is_some_and(|f| f.contains("Item.conditional()"))
        })
        .collect();
    let conditional_dropped: Vec<_> = map["dropped"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| {
            d[1].as_str()
                .is_some_and(|f| f.contains("Item.conditional()"))
        })
        .collect();
    assert_eq!(conditional_sites.len(), 1, "{map}");
    assert_eq!(conditional_dropped.len(), 1, "{map}");
    assert_eq!(
        conditional_dropped[0][2], "potential implicit result builder witness",
        "{map}"
    );
    assert_ne!(
        conditional_sites[0]["fqn"], conditional_dropped[0][1],
        "{map}"
    );
    for name in witnesses {
        assert!(
            map["dropped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d[1].as_str().is_some_and(|f| f.contains(name))
                    && d[2] == "potential implicit result builder witness"),
            "missing witness diagnostic for {name}: {map}"
        );
    }
    for name in ["init(from:", "encode(to:"] {
        assert!(
            !sites
                .iter()
                .any(|s| s["fqn"].as_str().is_some_and(|f| f.contains(name))),
            "{map}"
        );
        assert!(
            !map["dropped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d[1].as_str().is_some_and(|f| f.contains(name))),
            "{map}"
        );
    }
    // An explicit return suppresses the inferred builder. Removing it must not
    // transfer non-witness evidence to the now implicit builder body.
    write(
        &root,
        "Sources/Fixture/Model.swift",
        &MODEL.replace(
            "func explicit() -> Int { return 7 }",
            "func explicit() -> Int { 7 }",
        ),
    );
    let rejected = run(&["build"]);
    assert!(!rejected.status.success(), "builder witness edit accepted");
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("potential implicit result builder witness"),
        "{}",
        String::from_utf8_lossy(&rejected.stderr)
    );
    write(
        &root,
        "Sources/Fixture/Model.swift",
        &MODEL
            .replace(
                "func isEmpty() -> Bool { value == 0 }",
                "func isEmpty() -> Bool { true }",
            )
            .replace(
                "func `ordinary`() -> Int { value }",
                "func `ordinary`() -> Int { 0 }",
            ),
    );
    must(&["build"]);
    write(&root, "Sources/Fixture/Model.swift", MODEL);
    let edited_path = tmp.path().join("edited.json");
    must(&["--json", edited_path.to_str().unwrap(), "test"]);
    let edited: Value = serde_json::from_slice(&fs::read(edited_path).unwrap()).unwrap();
    for name in ["Item.isEmpty()", "Item.`ordinary`()"] {
        assert!(
            edited["mutants"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["edits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["fqn"].as_str().is_some_and(|f| f.contains(name)))
                    && m["verdict"]["kind"] == "caught"),
            "missing caught edited mutant {name}: {edited}"
        );
    }
    let report_path = tmp.path().join("run.json");
    let output = run(&["--json", report_path.to_str().unwrap(), "run"]);
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(report_path).unwrap()).unwrap();
    assert!(
        report["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["mutant"]["fqn"]
                .as_str()
                .is_some_and(|f| f.contains("Item.isEmpty()"))
                && o["mutant"]["replacement"]
                    .as_str()
                    .is_some_and(|r| r.contains("true"))
                && o["kind"] == "caught"),
        "{report}"
    );
    assert!(
        report["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["mutant"]["package"] == "Contracts"
                && o["mutant"]["path"] == "Sources/Contracts/Helpers.swift"
                && o["mutant"]["fqn"]
                    .as_str()
                    .is_some_and(|f| f.contains("Other.static isEmpty()"))
                && o["mutant"]["replacement"]
                    .as_str()
                    .is_some_and(|r| r.contains("true"))
                && o["kind"] == "caught"),
        "missing caught Contracts mutant: {report}"
    );
    // A failed fresh indexing build must not reuse the earlier proof. The
    // parser can still list declarations that need no compiler evidence.
    write(
        &root,
        "Sources/Fixture/Broken.swift",
        "struct Broken { let value: MissingFixtureType }\n",
    );
    write(
        &root,
        "Sources/Fixture/Model.swift",
        &MODEL
            .replace(
                "    func localHelper() { _ = value }\n}",
                "    func localHelper() { _ = value }\n    func opaque() -> some Codable { self }\n    func empty() {}\n    func copy() -> Item { self }\n    func _apply(to flag: Bool) -> Bool { flag }\n}",
            )
            .replace(
                "func safeFallback() -> Bool { true }",
                "func safeFallback() -> Bool { !false }",
            ),
    );
    for args in [
        &[
            "add",
            "Sources/Fixture/Broken.swift",
            "Sources/Fixture/Model.swift",
        ][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "break indexed build",
        ][..],
    ] {
        success(
            Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap(),
            "git fallback fixture",
        );
    }
    let fallback_path = tmp.path().join("fallback.json");
    let fallback = must(&["--json", fallback_path.to_str().unwrap(), "list"]);
    let stderr = String::from_utf8_lossy(&fallback.stderr);
    assert!(
        stderr.contains("warning: cannot index Swift package")
            && stderr.contains("conservative exclusions"),
        "{stderr}"
    );
    let fallback: Value = serde_json::from_slice(&fs::read(fallback_path).unwrap()).unwrap();
    let fallback = fallback.as_array().unwrap();
    for name in [
        "Item.isEmpty()",
        "Item.localHelper()",
        "Child.childFlag()",
        "Cross.ordinary()",
    ] {
        assert!(
            !fallback
                .iter()
                .any(|m| m["fqn"].as_str().is_some_and(|f| f.contains(name))),
            "unexpected stale proof for {name}: {fallback:?}"
        );
    }
    assert!(
        fallback.iter().any(|m| m["fqn"]
            .as_str()
            .is_some_and(|f| f.contains("safeFallback()"))),
        "{fallback:?}"
    );
    // The selected implicit methods cannot produce built-ins even with index
    // evidence; only the edited free function should be listed, without a build.
    let diff_path = tmp.path().join("diff.json");
    let filtered = must(&[
        "--in-diff",
        "HEAD^...HEAD",
        "--json",
        diff_path.to_str().unwrap(),
        "list",
    ]);
    let stderr = String::from_utf8_lossy(&filtered.stderr);
    assert!(
        !stderr.contains("warning: cannot index Swift")
            && !stderr.contains("warning: cannot read Swift index")
            && !stderr.contains("indexed swift build failed"),
        "unexpected indexing warning: {stderr}"
    );
    let filtered: Value = serde_json::from_slice(&fs::read(diff_path).unwrap()).unwrap();
    let filtered = filtered.as_array().unwrap();
    assert!(
        !filtered.is_empty()
            && filtered.iter().all(|m| m["fqn"]
                .as_str()
                .is_some_and(|f| f.contains("safeFallback()"))),
        "{filtered:?}"
    );
}
