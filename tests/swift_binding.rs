#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use std::{fs, path::Path, process::Command};

fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn ignored_binding_shadows_builtins_without_becoming_a_mutation_target() {
    let version = match Command::new("swift")
        .arg("--version")
        .env("TMPDIR", "/tmp")
        .output()
    {
        Ok(output) if output.status.success() => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        other => panic!("swift --version failed: {other:?}"),
    };
    let version = String::from_utf8_lossy(&version.stdout);
    let major = version
        .split("Swift version ")
        .nth(1)
        .and_then(|v| v.split('.').next())
        .and_then(|v| v.parse::<u32>().ok())
        .expect("unrecognized Swift version");
    if major < 6 {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let home = tmp.path().join("home");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&home).unwrap();
    write(
        &root,
        "Package.swift",
        r#"// swift-tools-version: 6.0
import PackageDescription
let package = Package(name: "Example", targets: [
    .binaryTarget(name: "Native", path: "Native.xcframework"),
    .target(name: "Example", dependencies: ["Native"]),
])
"#,
    );
    write(
        &root,
        "Sources/Example/Example.swift",
        "public func identity() -> Int { Int() }\npublic func flag() -> Swift.Bool { true }\n",
    );
    write(&root, "Sources/Example/Generated.swift", "public struct Int { public init() {} }\npublic func generatedFlag() -> Swift.Bool { true }\n");
    write(
        &root,
        ".gitignore",
        "/Sources/Example/Generated.swift\n/Native.xcframework/macos-arm64/libNative.a\n",
    );
    write(
        &root,
        "Native.xcframework/Info.plist",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>AvailableLibraries</key><array><dict>
<key>LibraryIdentifier</key><string>macos-arm64</string><key>LibraryPath</key><string>libNative.a</string>
<key>HeadersPath</key><string>Headers</string><key>SupportedArchitectures</key><array><string>arm64</string></array>
<key>SupportedPlatform</key><string>macos</string></dict></array><key>CFBundlePackageType</key><string>XFWK</string>
<key>XCFrameworkFormatVersion</key><string>1.0</string></dict></plist>
"#,
    );
    write(
        &root,
        "Native.xcframework/macos-arm64/Headers/module.modulemap",
        "module Native { header \"Native.h\" export * }\n",
    );
    write(
        &root,
        "Native.xcframework/macos-arm64/Headers/Native.h",
        "int native_value(void);\n",
    );
    // Discovery needs the artifact to exist but does not link it.
    write(
        &root,
        "Native.xcframework/macos-arm64/libNative.a",
        "placeholder\n",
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

    let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .current_dir(&root)
        .env("HOME", &home)
        .env("TMPDIR", "/tmp")
        .args(["--lang", "swift", "list"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let list = String::from_utf8(out.stdout).unwrap();
    assert!(
        list.contains("flag() -> Swift.Bool"),
        "tracked Bool mutations missing: {list}"
    );
    assert!(
        !list.contains("identity() -> Int"),
        "shadowed Int received mutations: {list}"
    );
    assert!(
        !list.contains("Generated.swift") && !list.contains("generatedFlag"),
        "binding became a mutation target: {list}"
    );
}
