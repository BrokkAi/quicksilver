use cargo_quicksilver::lang::go::toolchain::{ResolvedGoEnv, WorkspaceMode};
use std::{collections::BTreeMap, fs};

#[test]
fn workspace_lists_each_main_module_and_rejects_escaping_use() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    for name in ["moda", "modb"] {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("go.mod"),
            format!("module example.com/{name}\n\ngo 1.20\n"),
        )
        .unwrap();
        fs::write(
            dir.join("value.go"),
            format!("package {name}\nfunc Value() int {{ return 1 }}\n"),
        )
        .unwrap();
    }
    fs::write(
        root.join("go.work"),
        "go 1.20\nuse (\n ./moda\n ./modb\n)\n",
    )
    .unwrap();
    let mut env =
        ResolvedGoEnv::resolve(&root, &root, WorkspaceMode::detect(&root), &BTreeMap::new())
            .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let wrapper = root.join("go-wrapper");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nif [ \"$1\" = list ]; then echo list >> '{}'; fi\nexec '{}' \"$@\"\n",
                root.join("list-count").display(),
                env.go.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        env.go = wrapper;
    }
    let packages = env
        .load_packages(&root, &["./...".into()], &[], false, "readonly")
        .unwrap();
    #[cfg(unix)]
    assert_eq!(
        fs::read_to_string(root.join("list-count"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    for name in ["example.com/moda", "example.com/modb"] {
        assert_eq!(packages.iter().filter(|p| p.import_path == name).count(), 1);
    }
    fs::write(root.join("go.work"), "go 1.20\nuse /tmp\n").unwrap();
    let err = ResolvedGoEnv::resolve(&root, &root, WorkspaceMode::detect(&root), &BTreeMap::new())
        .unwrap_err();
    assert!(format!("{err:#}").contains("workspace use escapes managed root"));
}

#[test]
fn workspace_cli_map_build_and_test() {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for name in ["moda", "modb"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(
        root.join("go.work"),
        "go 1.20\nuse (\n ./moda\n ./modb\n)\n",
    )
    .unwrap();
    fs::write(
        root.join("moda/go.mod"),
        "module example.com/moda\n\ngo 1.20\n",
    )
    .unwrap();
    fs::write(
        root.join("modb/go.mod"),
        "module example.com/modb\n\ngo 1.20\nrequire example.com/moda v0.0.0\n",
    )
    .unwrap();
    let source = "package moda\nfunc Value() int { return 1 }\n";
    fs::write(root.join("moda/value.go"), source).unwrap();
    fs::write(
        root.join("modb/value.go"),
        "package modb\nimport \"example.com/moda\"\nfunc Value() int { return moda.Value() }\n",
    )
    .unwrap();
    fs::write(root.join("modb/value_test.go"), "package modb\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value() != 1 { t.Fatal(\"bad\") } }\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "fixture",
    ]);
    let sentinels = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let path = sentinels.path().join(name);
            fs::write(&path, "#!/bin/sh\nexit 88\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sentinels.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(root)
            .env("PATH", &path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            (out.status.success()
                || (args.last() == Some(&"run")
                    && String::from_utf8_lossy(&out.stderr).contains("decided "))),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let forbidden = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .current_dir(root)
        .env("PATH", &path)
        .args(["--go-mod", "mod", "list"])
        .output()
        .unwrap();
    assert!(!forbidden.status.success());
    assert!(String::from_utf8_lossy(&forbidden.stderr).contains("go.work workspace"));
    let forbidden_env = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .current_dir(root)
        .env("PATH", &path)
        .env("GOFLAGS", "-mod=mod")
        .arg("list")
        .output()
        .unwrap();
    assert!(!forbidden_env.status.success());
    assert!(String::from_utf8_lossy(&forbidden_env.stderr).contains("GOFLAGS=-mod=mod"));
    run(&["map"]);
    fs::write(
        root.join("moda/value.go"),
        source.replace("return 1", "return 2"),
    )
    .unwrap();
    run(&["build"]);
    run(&["test"]);
    git(&["checkout", "--", "moda/value.go"]);
    run(&["list"]);
    run(&["uncovered"]);
    run(&["run"]);
    run(&["pending"]);
    run(&["survivors"]);
    run(&["audit-selection", "--sample", "1"]);
    run(&["clean"]);
}

#[test]
fn bin_target_is_staged_and_tampering_is_rejected() {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("cmd/app")).unwrap();
    let probe = tempfile::tempdir().unwrap();
    let probe_log = probe.path().join("runs");
    fs::write(
        root.join("go.mod"),
        "module example.com/binfixture\n\ngo 1.20\n",
    )
    .unwrap();
    fs::write(
        root.join("quicksilver.toml"),
        format!(
            "[test-env]\nPATH = '/usr/bin:/bin'\nPROBE_LOG = '{}'\n",
            probe_log.display()
        ),
    )
    .unwrap();
    let source = "package main\nimport \"fmt\"\nfunc value() int { return 1 }\nfunc main() { fmt.Print(value()) }\n";
    fs::write(root.join("cmd/app/main.go"), source).unwrap();
    fs::write(root.join("main_test.go"), r#"package integration
import ("fmt"; "os"; "os/exec"; "testing")
func TestCLI(t *testing.T) {
 f, err := os.OpenFile(os.Getenv("PROBE_LOG"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0600); if err != nil { t.Fatal(err) }; fmt.Fprintf(f, "%s|%s\n", os.Getenv("QUICKSILVER_BIN_EXE_APP"), os.Getenv("QS_MUTANT")); f.Close()
 for _, name := range []string{os.Getenv("QUICKSILVER_BIN_EXE_APP"), "app"} {
  if name == "" { t.Fatal("missing staged binary") }
  out, err := exec.Command(name).CombinedOutput(); if err != nil || string(out) != "1" { t.Fatalf("%s: %s %v", name, out, err) }
 }
}
"#).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "fixture",
    ]);
    let sentinels = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let p = sentinels.path().join(name);
            fs::write(&p, "#!/bin/sh\nexit 88\n").unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sentinels.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(root)
            .env("PATH", &path)
            .args(["--bin", "./cmd/app"])
            .args(args)
            .output()
            .unwrap()
    };
    let must = |args: &[&str]| {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    must(&["map"]);
    fs::write(
        root.join("cmd/app/main.go"),
        source.replace("return 1", "return 2"),
    )
    .unwrap();
    must(&["build"]);
    let run_dir = root.join(".git/quicksilver-go/root");
    let manifest = walk_manifest(&run_dir);
    let bin = manifest.parent().unwrap().join("bin/app");
    assert!(bin.is_file(), "{}", bin.display());
    let saved = fs::read(&bin).unwrap();
    fs::write(&bin, b"tampered").unwrap();
    let failure = run(&["test"]);
    assert!(!failure.status.success());
    assert!(
        String::from_utf8_lossy(&failure.stderr).contains("child executable"),
        "{}",
        String::from_utf8_lossy(&failure.stderr)
    );
    fs::write(&bin, saved).unwrap();
    fs::write(&probe_log, "").unwrap();
    let report = root.join("report.json");
    must(&["--json", report.to_str().unwrap(), "test"]);
    let observations = fs::read_to_string(&probe_log).unwrap();
    let bin_text = bin.to_string_lossy();
    assert!(
        observations
            .lines()
            .any(|line| line == format!("{bin_text}|")),
        "{observations}"
    );
    assert!(observations.lines().any(|line| line.starts_with(&format!("{bin_text}|")) && line != format!("{bin_text}|")), "{observations}");
    let value: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert!(
        value["mutants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["verdict"]["kind"] == "caught"),
        "{value}"
    );
    git(&["checkout", "--", "cmd/app/main.go"]);
    let builtins = root.join("builtins.json");
    must(&["--json", builtins.to_str().unwrap(), "run"]);
    let value: serde_json::Value = serde_json::from_slice(&fs::read(builtins).unwrap()).unwrap();
    assert!(
        value["counts"]["caught"].as_u64().unwrap_or_default() > 0,
        "{value}"
    );
}

fn walk_manifest(root: &std::path::Path) -> std::path::PathBuf {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(path);
            } else if entry.file_name() == "manifest.json"
                && path
                    .parent()
                    .unwrap()
                    .file_name()
                    .is_some_and(|s| s.to_string_lossy().starts_with("gen-"))
            {
                return path;
            }
        }
    }
    panic!("generation manifest missing")
}

#[test]
fn vendored_module_runs_completely_offline() {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("vendor/example.com/dep")).unwrap();
    fs::write(
        root.join("go.mod"),
        "module example.com/offline\n\ngo 1.20\n\nrequire example.com/dep v1.0.0\n",
    )
    .unwrap();
    fs::write(
        root.join("vendor/modules.txt"),
        "# example.com/dep v1.0.0\n## explicit; go 1.20\nexample.com/dep\n",
    )
    .unwrap();
    fs::write(
        root.join("vendor/example.com/dep/dep.go"),
        "package dep\nfunc Value() int { return 1 }\n",
    )
    .unwrap();
    let source =
        "package offline\nimport \"example.com/dep\"\nfunc Value() int { return dep.Value() }\n";
    fs::write(root.join("value.go"), source).unwrap();
    fs::write(root.join("value_test.go"), "package offline\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value() != 1 { t.Fatal(\"bad\") } }\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "fixture",
    ]);
    let cache = tempfile::tempdir().unwrap();
    let sentinels = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let p = sentinels.path().join(name);
            fs::write(&p, "#!/bin/sh\nexit 88\n").unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sentinels.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(root)
            .env("PATH", &path)
            .env("GOPROXY", "off")
            .env("GOMODCACHE", cache.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            (out.status.success()
                || (args.last() == Some(&"run")
                    && String::from_utf8_lossy(&out.stderr).contains("decided "))),
            "{args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["list"]);
    run(&["map"]);
    fs::write(
        root.join("value.go"),
        source.replace("return dep.Value()", "return dep.Value() + 1"),
    )
    .unwrap();
    run(&["build"]);
    run(&["test"]);
    git(&["checkout", "--", "value.go"]);
    run(&["run"]);
    run(&["--go-mod", "vendor", "list"]);
    run(&["--go-mod", "vendor", "map"]);
    fs::write(
        root.join("value.go"),
        source.replace("return dep.Value()", "return dep.Value() + 1"),
    )
    .unwrap();
    run(&["--go-mod", "vendor", "build"]);
    run(&["--go-mod", "vendor", "test"]);
    git(&["checkout", "--", "value.go"]);
    run(&["--go-mod", "vendor", "run"]);
}

#[test]
fn polyglot_maps_and_clean_are_isolated() {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = 'polyglot_fixture'\nversion = '0.1.0'\nedition = '2021'\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n#[cfg(test)] mod tests { #[test] fn value() { assert_eq!(super::value(), 1); } }\n").unwrap();
    fs::write(
        root.join("go.mod"),
        "module example.com/polyglot\n\ngo 1.20\n",
    )
    .unwrap();
    let source = "package polyglot\nfunc Value() int { return 1 }\n";
    fs::write(root.join("value.go"), source).unwrap();
    fs::write(root.join("value_test.go"), "package polyglot\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value() != 1 { t.Fatal(\"bad\") } }\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "fixture",
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["map"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--lang"));
    let must = |args: &[&str]| {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    must(&["--lang", "rust", "map"]);
    let rust = root.join(".git/quicksilver");
    let rust_map = rust.join("main/.quicksilver/index/sitemap.json");
    let saved = fs::read(&rust_map).unwrap();
    must(&["--lang", "go", "map"]);
    fs::write(
        root.join("value.go"),
        source.replace("return 1", "return 2"),
    )
    .unwrap();
    must(&["--lang", "go", "build"]);
    must(&["--lang", "go", "test"]);
    assert_eq!(fs::read(&rust_map).unwrap(), saved);
    must(&["--lang", "go", "clean"]);
    assert!(!root.join(".git/quicksilver-go/root").exists());
    assert_eq!(fs::read(&rust_map).unwrap(), saved);
    must(&["--lang", "rust", "clean"]);
    assert!(!rust.exists());
    assert!(root.join(".git/quicksilver-go").exists());
}

#[test]
fn nested_workspace_prefix_maps_repo_relative_sources() {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    let root = repo.join("nested/project");
    fs::create_dir_all(root.join("module")).unwrap();
    fs::write(root.join("go.work"), "go 1.20\nuse ./module\n").unwrap();
    fs::write(
        root.join("module/go.mod"),
        "module example.com/nested\n\ngo 1.20\n",
    )
    .unwrap();
    let source = "package nested\nfunc Value() int { return 1 }\n";
    fs::write(root.join("module/value.go"), source).unwrap();
    fs::write(root.join("module/value_test.go"), "package nested\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value() != 1 { t.Fatal(\"bad\") } }\n").unwrap();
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
        let out = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let sentinels = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let p = sentinels.path().join(name);
            fs::write(&p, "#!/bin/sh\nexit 88\n").unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sentinels.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(&root)
            .env("PATH", &path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["map"]);
    fs::write(
        root.join("module/value.go"),
        source.replace("return 1", "return 2"),
    )
    .unwrap();
    run(&["build"]);
    run(&["test"]);
}

#[test]
fn binary_target_resolution_checks_names_and_main_packages() {
    use cargo_quicksilver::lang::go::toolchain::{resolve_binary, GoPackage};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["cmd/app", "other/app", "library"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let package = |dir: &str, import: &str, name: &str| -> GoPackage {
        serde_json::from_value(
            serde_json::json!({"Dir": root.join(dir), "ImportPath": import, "Name": name}),
        )
        .unwrap()
    };
    let packages = vec![
        package("cmd/app", "example.com/mod/cmd/app", "main"),
        package("library", "example.com/mod/library", "library"),
    ];
    for target in ["./cmd/app", "example.com/mod/cmd/app", "app"] {
        assert_eq!(
            resolve_binary(target, &packages, root).unwrap().import_path,
            "example.com/mod/cmd/app"
        );
    }
    assert!(format!(
        "{:#}",
        resolve_binary("missing", &packages, root).unwrap_err()
    )
    .contains("does not match"));
    assert!(format!(
        "{:#}",
        resolve_binary("library", &packages, root).unwrap_err()
    )
    .contains("not a main package"));
    let mut ambiguous = packages.clone();
    ambiguous.push(package("other/app", "example.com/mod/other/app", "main"));
    assert!(
        format!("{:#}", resolve_binary("app", &ambiguous, root).unwrap_err()).contains("ambiguous")
    );
}

#[test]
fn workspace_use_outside_prefix_is_refused_clearly() {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("project")).unwrap();
    fs::create_dir(root.join("moda")).unwrap();
    fs::write(root.join("project/go.work"), "go 1.20\nuse ../moda\n").unwrap();
    fs::write(
        root.join("moda/go.mod"),
        "module example.com/moda\n\ngo 1.20\n",
    )
    .unwrap();
    fs::write(
        root.join("moda/value.go"),
        "package moda\nfunc Value() int { return 1 }\n",
    )
    .unwrap();
    fs::write(root.join("moda/value_test.go"), "package moda\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value() != 1 { t.Fatal(\"bad\") } }\n").unwrap();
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
        assert!(Command::new("git")
            .current_dir(root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .current_dir(root.join("project"))
        .arg("map")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("lies outside workspace root") && err.contains("common ancestor"),
        "{err}"
    );
    assert!(!err.contains("no eligible Go tests"), "{err}");
}

#[test]
fn workspace_local_replace_may_reach_repo_sibling() {
    use cargo_quicksilver::lang::go::toolchain::validate_workspace;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("project/moda")).unwrap();
    fs::create_dir(root.join("shared")).unwrap();
    fs::write(
        root.join("shared/go.mod"),
        "module example.com/shared\n\ngo 1.20\n",
    )
    .unwrap();
    fs::write(
        root.join("project/moda/go.mod"),
        "module example.com/moda\n\ngo 1.20\nreplace example.com/shared => ../../shared\n",
    )
    .unwrap();
    fs::write(
        root.join("project/go.work"),
        "go 1.20\nuse ./moda\nreplace example.com/shared => ../shared\n",
    )
    .unwrap();
    validate_workspace(root, &root.join("project/go.work")).unwrap();
}

#[cfg(unix)]
#[test]
fn workspace_use_cannot_escape_via_symlinked_go_work() {
    use cargo_quicksilver::lang::go::toolchain::{ResolvedGoEnv, WorkspaceMode};
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    for dir in ["project", "elsewhere", "moda"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(root.join("elsewhere/go.work"), "go 1.20\nuse ../moda\n").unwrap();
    fs::write(
        root.join("moda/go.mod"),
        "module example.com/moda\n\ngo 1.20\n",
    )
    .unwrap();
    symlink("../elsewhere/go.work", root.join("project/go.work")).unwrap();
    let project = root.join("project");
    let err = ResolvedGoEnv::resolve(
        &root,
        &project,
        WorkspaceMode::detect(&project),
        &BTreeMap::new(),
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("lies outside workspace root"));
}
