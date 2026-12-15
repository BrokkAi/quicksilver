use std::process::Command;

#[test]
fn clean_removes_only_go_workspace_without_mbx() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("go.mod"), "module example.com/test\n\ngo 1.20\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["add", "go.mod"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "fixture",
    ]);
    let managed = root.join(".git/quicksilver-go/root");
    std::fs::create_dir_all(&managed).unwrap();
    let worker = managed.join("main");
    git(&[
        "worktree",
        "add",
        "--detach",
        worker.to_str().unwrap(),
        "HEAD",
    ]);
    std::fs::write(managed.join("orphan"), "stale").unwrap();
    let rust = root.join(".git/quicksilver");
    std::fs::create_dir_all(&rust).unwrap();
    std::fs::write(rust.join("keep"), "rust").unwrap();
    let sentinels = root.join("sentinels");
    std::fs::create_dir(&sentinels).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = sentinels.join("mbx");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ntouch '{}'\nexit 1\n",
                root.join("mbx-called").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(sentinels).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .arg("clean")
        .current_dir(root)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!managed.exists());
    assert!(root.join(".git/quicksilver-go/.locks/root.lock").is_file());
    assert!(rust.join("keep").is_file());
    assert!(!root.join("mbx-called").exists());
    let listing = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&listing.stdout).contains(worker.to_str().unwrap()));
}

#[cfg(unix)]
#[test]
fn map_rejects_tracked_symlink_to_external_input() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/escape\n\ngo 1.20\n",
    )
    .unwrap();
    std::fs::write(root.join("main.go"), "package main\nfunc main() {}\n").unwrap();
    std::fs::write(
        root.join("main_test.go"),
        "package main\nimport \"testing\"\nfunc TestMainPackage(t *testing.T) {}\n",
    )
    .unwrap();
    let external = tmp.path().join("external.h");
    std::fs::write(&external, "#define VALUE 1\n").unwrap();
    symlink(&external, root.join("external.h")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&root)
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
    let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .current_dir(&root)
        .args(["map"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "map unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("external.h") && stderr.contains("outside managed tree"),
        "{stderr}"
    );
}

#[allow(dead_code)]
mod support;

#[test]
fn go_baseline_cache_and_attempt_publication() {
    use cargo_quicksilver::{
        lang::{
            go::{
                baseline::{prepare_go_baseline, verify_config_pins},
                build::{compile_test_attempt, compute_source_digest, verify_generation_source},
            },
            Language,
        },
        worktree,
    };
    use std::collections::BTreeMap;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/sample\n\ngo 1.20\n",
    )
    .unwrap();
    std::fs::write(
        root.join("sample.go"),
        "package sample\nfunc Value() int { return 1 }\n",
    )
    .unwrap();
    std::fs::write(root.join("sample_test.go"), "package sample\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value()!=1 { t.Fatal(\"wrong\") } }\nfunc TestSkip(t *testing.T) { t.Skip(\"skip\") }\nfunc TestSecond(t *testing.T) {}\n").unwrap();
    for dir in ["foo", "foo/v2"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(
            root.join(dir).join("foo.go"),
            "package foo\nfunc Value() int { return 1 }\n",
        )
        .unwrap();
        std::fs::write(
            root.join(dir).join("foo_test.go"),
            "package foo\nimport \"testing\"\nfunc TestFoo(t *testing.T) {}\n",
        )
        .unwrap();
    }
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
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
    let repo = worktree::repo_of(root).unwrap();
    let mut cfg = support::cfg_for(root);
    cfg.language = Language::Go;
    cfg.worktree_root = worktree::root_for(&repo, Language::Go, &repo.prefix);
    let paths = cfg.paths();
    let lock = worktree::GoWorkspaceLock::acquire(&repo, &repo.prefix).unwrap();
    let (ctx, mut report) = prepare_go_baseline(&cfg, &paths, &lock).unwrap();
    assert_eq!(report.tests.len(), 4);
    assert_eq!(report.skipped_tests.len(), 1);
    assert!(report.tests[0].duration_secs > 0.0);
    assert!(report.tests[0].cpu_secs.is_some());
    report.suite_secs = 12345.0;
    cargo_quicksilver::baseline::write_baseline_report(&paths, &report).unwrap();
    let (_, cached) = prepare_go_baseline(&cfg, &paths, &lock).unwrap();
    assert_eq!(cached.suite_secs, 12345.0);
    cfg.skip_tests = vec!["*TestSecond*".into()];
    let (_, skipped) = prepare_go_baseline(&cfg, &paths, &lock).unwrap();
    assert_ne!(skipped.suite_secs, 12345.0);
    assert!(!skipped.tests.iter().any(|t| t.id.contains("TestSecond")));
    cargo_quicksilver::baseline::write_baseline_report(&paths, &skipped).unwrap();
    cfg.skip_tests.clear();
    let (_, restored) = prepare_go_baseline(&cfg, &paths, &lock).unwrap();
    assert!(restored.tests.iter().any(|t| t.id.contains("TestSecond")));

    cfg.go.short = true;
    let (_, rebuilt) = prepare_go_baseline(&cfg, &paths, &lock).unwrap();
    assert_ne!(rebuilt.suite_secs, 12345.0);
    cfg.go.tags.push("example".into());
    let (ctx2, _) = prepare_go_baseline(&cfg, &paths, &lock).unwrap();
    assert_ne!(ctx.provenance, ctx2.provenance);
    verify_config_pins(&cfg, &ctx2.provenance).unwrap();
    let mut drifted = cfg.clone();
    drifted.go.short = false;
    assert!(verify_config_pins(&drifted, &ctx2.provenance)
        .unwrap_err()
        .to_string()
        .contains("quicksilver map"));
    let names = BTreeMap::from([(
        "example.com/sample".to_string(),
        vec!["TestValue".to_string()],
    )]);
    let worker = paths.main_tree();
    let attempt = compile_test_attempt(
        &paths.session,
        &worker,
        &cfg.prefix,
        &ctx2.env,
        &cfg.go,
        &ctx2.packages,
        &names,
        &ctx2.provenance.commit,
        "map",
        7,
        &ctx2.provenance,
        &[],
    )
    .unwrap();
    assert!(attempt.manifest.tests[0].binary.starts_with("bins/"));
    assert_eq!(
        std::fs::read_dir(attempt.attempt_dir.join("bins"))
            .unwrap()
            .count(),
        3
    );
    let disk: cargo_quicksilver::exec::test::BinariesManifest =
        serde_json::from_slice(&std::fs::read(attempt.attempt_dir.join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(disk.tests[0].binary, attempt.manifest.tests[0].binary);
    let digest = compute_source_digest(
        &worker,
        &cfg.prefix,
        &ctx2.provenance.commit,
        "map",
        7,
        &ctx2.provenance,
        &[],
    )
    .unwrap();
    assert_eq!(Some(&digest), disk.source_digest.as_ref());
    assert_ne!(
        digest,
        compute_source_digest(
            &worker,
            &cfg.prefix,
            &ctx2.provenance.commit,
            "map",
            8,
            &ctx2.provenance,
            &[]
        )
        .unwrap()
    );
    let embedded = worker.join("testdata");
    std::fs::create_dir(&embedded).unwrap();
    std::fs::write(embedded.join("fixture.txt"), "one").unwrap();
    let with_data = compute_source_digest(
        &worker,
        &cfg.prefix,
        &ctx2.provenance.commit,
        "map",
        7,
        &ctx2.provenance,
        &[],
    )
    .unwrap();
    std::fs::write(embedded.join("fixture.txt"), "two").unwrap();
    assert_ne!(
        with_data,
        compute_source_digest(
            &worker,
            &cfg.prefix,
            &ctx2.provenance.commit,
            "map",
            7,
            &ctx2.provenance,
            &[],
        )
        .unwrap()
    );
    std::fs::remove_dir_all(embedded).unwrap();
    let abandoned = attempt.attempt_dir.clone();
    drop(attempt);
    assert!(!abandoned.exists());
    let attempt = compile_test_attempt(
        &paths.session,
        &worker,
        &cfg.prefix,
        &ctx2.env,
        &cfg.go,
        &ctx2.packages,
        &names,
        &ctx2.provenance.commit,
        "map",
        7,
        &ctx2.provenance,
        &[],
    )
    .unwrap();
    let final_dir = paths.runs.join("published");
    attempt.publish(&final_dir).unwrap();
    assert!(final_dir.join("manifest.json").is_file());
    verify_generation_source(
        &final_dir,
        &worker,
        &cfg.prefix,
        &ctx2.provenance.commit,
        "map",
        7,
        &ctx2.provenance,
        &[],
    )
    .unwrap();
    let source = worker.join("sample.go");
    let original = std::fs::read(&source).unwrap();
    std::fs::write(&source, b"package sample\nfunc Value() int { return 2 }\n").unwrap();
    assert!(verify_generation_source(
        &final_dir,
        &worker,
        &cfg.prefix,
        &ctx2.provenance.commit,
        "map",
        7,
        &ctx2.provenance,
        &[]
    )
    .unwrap_err()
    .to_string()
    .contains("build --rebuild"));
    std::fs::write(&source, original).unwrap();
    let collision = compile_test_attempt(
        &paths.session,
        &worker,
        &cfg.prefix,
        &ctx2.env,
        &cfg.go,
        &ctx2.packages,
        &names,
        &ctx2.provenance.commit,
        "map",
        7,
        &ctx2.provenance,
        &[],
    )
    .unwrap();
    let collision_dir = collision.attempt_dir.clone();
    assert!(collision.publish(&final_dir).is_err());
    assert!(!collision_dir.exists());
    assert!(final_dir.join("manifest.json").is_file());

    std::fs::write(root.join("go.work"), "go 1.20\n\nuse /tmp\n").unwrap();
    git(&["add", "go.work"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "workspace",
    ]);
    let err = match prepare_go_baseline(&cfg, &paths, &lock) {
        Ok(_) => panic!("escaping go.work unexpectedly accepted"),
        Err(err) => err,
    };
    assert!(err
        .to_string()
        .contains("go.work multi-module workspaces are not yet supported"));
    std::fs::remove_file(root.join("go.work")).unwrap();
    std::fs::write(root.join("sample_test.go"), "package sample\n").unwrap();
    std::fs::write(root.join("foo/foo_test.go"), "package foo\n").unwrap();
    std::fs::write(root.join("foo/v2/foo_test.go"), "package foo\n").unwrap();
    git(&["add", "-u"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "no tests",
    ]);
    let err = match prepare_go_baseline(&cfg, &paths, &lock) {
        Ok(_) => panic!("empty test catalog unexpectedly accepted"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("no eligible Go tests"), "{err:#}");
}

#[test]
fn cli_maps_go_without_cargo_tools_and_restores_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("go.mod"), "module example.com/smoke\n\ngo 1.20\n").unwrap();
    let source = "package smoke\nfunc Value() int { return 42 }\n";
    std::fs::write(root.join("value.go"), source).unwrap();
    std::fs::write(root.join("value_test.go"), "package smoke\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value()!=42 { t.Fatal(\"bad\") } }\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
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
    let sentinel = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let path = sentinel.path().join(name);
            std::fs::write(&path, "#!/bin/sh\necho sentinel invoked >&2\nexit 88\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sentinel.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .args(["--manifest-path", root.to_str().unwrap(), "map"])
        .current_dir(root)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let main = root.join(".git/quicksilver-go/root/main");
    let mut map: serde_json::Value = serde_json::from_slice(
        &std::fs::read(main.join(".quicksilver/index/sitemap.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(map["version"], 12);
    assert_eq!(map["language"], "go");
    assert!(map["go_provenance"].is_object());
    assert!(
        map["go_runtime_targets"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "map: {map}"
    );
    assert!(!map["tests"].as_array().unwrap().is_empty());
    let site = map["sites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["fqn"].as_str().unwrap().ends_with("::Value"))
        .unwrap();
    assert!(map["hits"].as_object().unwrap().values().any(|ids| ids
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == &site["site_id"])));
    assert!(!main.join("zz_qs_rt_quicksilver.go").exists());
    assert_eq!(
        std::fs::read_to_string(main.join("value.go")).unwrap(),
        source
    );
    assert_eq!(
        std::fs::read_to_string(root.join("value.go")).unwrap(),
        source
    );
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(status.stdout.is_empty());
    let state_path = main.join(".quicksilver/state/edited.json");
    std::fs::write(&state_path, serde_json::to_vec(&serde_json::json!({
        "language":"go", "go_provenance":map["go_provenance"], "map_id":map["map_id"],
        "commit":map["commit"], "test_packages":map["test_packages"], "generation":1,
        "records":[{"mutant":{"id":"prior", "edits":[{"site_id":site["site_id"], "package":site["package"], "path":site["path"], "fqn":site["fqn"], "body":"{ return 0 }"}]}, "status":{"status":"built", "generation":1, "activation":[], "direct":false}, "captured_at":"now"}]
    })).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .args(["--manifest-path", root.to_str().unwrap(), "map"])
        .current_dir(root)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state_path).unwrap()).unwrap();
    assert_eq!(state["records"][0]["status"]["status"], "pending");
    map = serde_json::from_slice(
        &std::fs::read(main.join(".quicksilver/index/sitemap.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(state["map_id"], map["map_id"]);
    let instrumented = "package smoke\nfunc Value() int { return 99 }\n";
    let runtime = "// Code generated by quicksilver; DO NOT EDIT.\npackage smoke\n";
    std::fs::write(main.join("value.go"), instrumented).unwrap();
    std::fs::write(main.join("zz_qs_rt_quicksilver.go"), runtime).unwrap();
    std::fs::write(root.join("go.work"), "go 1.20\nuse /tmp\n").unwrap();
    git(&["add", "go.work"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "workspace",
    ]);
    let output = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .args(["--manifest-path", root.to_str().unwrap(), "map"])
        .current_dir(root)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("go.work multi-module workspaces are not yet supported"));
    assert_eq!(
        std::fs::read_to_string(main.join("value.go")).unwrap(),
        instrumented
    );
    assert_eq!(
        std::fs::read_to_string(main.join("zz_qs_rt_quicksilver.go")).unwrap(),
        runtime
    );
    let preserved: serde_json::Value = serde_json::from_slice(
        &std::fs::read(main.join(".quicksilver/index/sitemap.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(preserved["map_id"], map["map_id"]);
}

#[test]
fn cli_go_edited_workflow_caught_missed_uncovered_and_unviable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/workflow\n\ngo 1.20\n",
    )
    .unwrap();
    let source = "package workflow\nimport \"fmt\"\nfunc Caught() int { return 1 }\nfunc Clamp(v int) int { if v > 10 { return 10 }; return v }\nfunc Uncovered() int { return 2 }\nfunc Invalid() int { return 3 }\nfunc Sole() string { return fmt.Sprint(1) }\n";
    std::fs::write(root.join("value.go"), source).unwrap();
    std::fs::write(root.join("value_test.go"), "package workflow\nimport \"testing\"\nfunc TestValues(t *testing.T) { if Caught()!=1 || Clamp(5)!=5 || Invalid()!=3 { t.Fatal(\"wrong\") } }\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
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
            std::fs::write(&path, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sentinels.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .arg("--manifest-path")
            .arg(root)
            .args(args)
            .current_dir(root)
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let out = run(&["map"]);
    assert!(
        out.status.success(),
        "map: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for (before, after, ok) in [
        (
            "func Caught() int { return 1 }",
            "func Caught() int { return 0 }",
            true,
        ),
        (
            "func Clamp(v int) int { if v > 10 { return 10 }; return v }",
            "func Clamp(v int) int { return 5 }",
            true,
        ),
        (
            "func Uncovered() int { return 2 }",
            "func Uncovered() int { return 9 }",
            true,
        ),
        (
            "func Invalid() int { return 3 }",
            "func Invalid() int { return missingName }",
            false,
        ),
        (
            "func Sole() string { return fmt.Sprint(1) }",
            "func Sole() string { return \"x\" }",
            false,
        ),
    ] {
        std::fs::write(root.join("value.go"), source.replace(before, after)).unwrap();
        let out = run(&["build"]);
        assert_eq!(
            out.status.success(),
            ok,
            "build: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        git(&["checkout", "--", "value.go"]);
    }
    let report = root.join("result.json");
    let out = run(&["--json", report.to_str().unwrap(), "test"]);
    assert!(
        out.status.success(),
        "test: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(json["language"], "go");
    assert!(json["go_provenance"].is_object());
    let verdicts: Vec<_> = json["mutants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["verdict"]["kind"].as_str().unwrap())
        .collect();
    assert!(verdicts.contains(&"caught"), "{json}");
    assert!(verdicts.contains(&"missed"), "{json}");
    assert!(verdicts.contains(&"not_covered"), "{json}");
    let state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join(".git/quicksilver-go/root/main/.quicksilver/state/edited.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        state["records"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["status"]["status"] == "unviable")
            .count(),
        2,
        "{state}"
    );
    assert!(
        state["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["status"]["status"] == "unviable"),
        "{state}"
    );
    let out = run(&["--go-short", "test"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("quicksilver map"));
    let still: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join(".git/quicksilver-go/root/main/.quicksilver/state/edited.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(state, still);
    let mut timeout_state = state.clone();
    let tested = timeout_state["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["status"]["status"] == "tested")
        .unwrap();
    tested["status"]["verdict"]["kind"] = "timeout".into();
    tested["status"]["verdict"]["message"] = serde_json::Value::Null;
    let state_path = root.join(".git/quicksilver-go/root/main/.quicksilver/state/edited.json");
    std::fs::write(
        &state_path,
        serde_json::to_vec_pretty(&timeout_state).unwrap(),
    )
    .unwrap();
    let worker_source = root.join(".git/quicksilver-go/root/main/value.go");
    std::fs::write(&worker_source, "this is not valid Go").unwrap();
    let out = run(&["test", "--again", "errored"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(&["test", "--again", "timeouts"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("quicksilver build --rebuild"));
    let unchanged: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join(".git/quicksilver-go/root/main/.quicksilver/state/edited.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(timeout_state, unchanged);
    let out = run(&["build", "--rebuild"]);
    assert!(
        !out.status.success(),
        "unviable mutant should still be reported"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("UNVIABLE"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(&["clean"]);
    assert!(
        out.status.success(),
        "clean: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("value.go")).unwrap(),
        source
    );
}

#[test]
fn interacting_go_edits_remain_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/interaction\n\ngo 1.20\n",
    )
    .unwrap();
    let source = "package interaction\nvar A = f()\nvar B = g()\nfunc f() int { return 1 }\nfunc g() int { return 2 }\n";
    std::fs::write(root.join("value.go"), source).unwrap();
    std::fs::write(
        root.join("value_test.go"),
        "package interaction\nimport \"testing\"\nfunc TestOK(t *testing.T) {}\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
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
            let script = sentinels.path().join(name);
            std::fs::write(&script, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sentinels.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |cmd: &str| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .arg("--manifest-path")
            .arg(root)
            .arg(cmd)
            .current_dir(root)
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let out = run("map");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        root.join("value.go"),
        source
            .replace("return 1", "return B")
            .replace("return 2", "return A"),
    )
    .unwrap();
    let out = run("build");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("interact"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join(".git/quicksilver-go/root/main/.quicksilver/state/edited.json"))
            .unwrap(),
    )
    .unwrap();
    let records = state["records"].as_array().unwrap();
    assert_eq!(records.len(), 2, "{state}");
    assert!(
        records.iter().all(|r| r["status"]["status"] == "pending"),
        "{state}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".git/quicksilver-go/root/main/value.go")).unwrap(),
        source
    );
}

struct GoFixture {
    root: tempfile::TempDir,
    _sentinels: tempfile::TempDir,
    path: std::ffi::OsString,
}
impl GoFixture {
    fn new(files: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("go.mod"),
            "module example.com/fixture\n\ngo 1.20\n",
        )
        .unwrap();
        for (path, contents) in files {
            let dest = root.path().join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(dest, contents).unwrap();
        }
        let fixture = Self::git_init(root);
        fixture.git(&["add", "."]);
        fixture.git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "fixture",
        ]);
        fixture
    }
    fn git_init(root: tempfile::TempDir) -> Self {
        let sentinels = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["mbx", "cargo-nextest"] {
                let script = sentinels.path().join(name);
                std::fs::write(&script, "#!/bin/sh\necho forbidden >&2\nexit 88\n").unwrap();
                std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let path = std::env::join_paths(
            std::iter::once(sentinels.path().to_path_buf())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let fixture = Self {
            root,
            _sentinels: sentinels,
            path,
        };
        fixture.git(&["init", "-q"]);
        fixture
    }
    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(self.root.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn command(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .arg("--manifest-path")
            .arg(self.root.path())
            .args(args)
            .current_dir(self.root.path())
            .env("PATH", &self.path)
            .output()
            .unwrap()
    }
    fn must(&self, args: &[&str]) -> std::process::Output {
        let out = self.command(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
    fn replace(&self, path: &str, old: &str, new: &str) {
        let path = self.root.path().join(path);
        let source = std::fs::read_to_string(&path).unwrap();
        assert!(source.contains(old));
        std::fs::write(path, source.replacen(old, new, 1)).unwrap();
    }
    fn verdicts(&self) -> serde_json::Value {
        let json = self.root.path().join("out.json");
        self.must(&["--json", json.to_str().unwrap(), "test"]);
        serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap()
    }
}

#[test]
fn go_panic_and_pre_test_init_panic_are_caught() {
    let source = "package fixture\nvar Initial = Boot()\nfunc Boot() int { return 1 }\nfunc Normal() int { return 2 }\n";
    let f = GoFixture::new(&[("value.go", source), ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValues(t *testing.T) { if Initial != 1 || Normal() != 2 { t.Fatal(\"wrong\") } }\n")]);
    f.must(&["map"]);
    f.replace(
        "value.go",
        "func Boot() int { return 1 }",
        "func Boot() int { panic(\"early init\") }",
    );
    f.replace(
        "value.go",
        "func Normal() int { return 2 }",
        "func Normal() int { panic(\"test body\") }",
    );
    f.must(&["build"]);
    f.git(&["checkout", "--", "value.go"]);
    let report = f.verdicts();
    let rows = report["mutants"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{report}");
    for row in rows {
        assert_eq!(row["verdict"]["kind"], "caught", "{row}");
        assert!(
            row["verdict"]["message"]
                .as_str()
                .unwrap()
                .contains("crashed under the mutant"),
            "{row}"
        );
    }
}

#[test]
fn go_testdata_and_runtime_caller_are_preserved() {
    let source = "package fixture\nimport \"runtime\"\nfunc Location() (string, int) { _, f, n, _ := runtime.Caller(0); return f, n }\nfunc Value() int { return 1 }\n";
    let test = "package fixture\nimport (\"testing\"; \"os\"; \"path/filepath\")\nfunc TestPaths(t *testing.T) { data,err:=os.ReadFile(\"testdata/fixture.txt\"); if err!=nil || string(data)!=\"fixture\" { t.Fatalf(\"data %q %v\",data,err) }; file,line:=Location(); cwd,_:=os.Getwd(); if file!=filepath.Join(cwd,\"value.go\") || line!=3 { t.Fatalf(\"caller %s:%d\",file,line) }; if Value()!=1 { t.Fatal(\"value\") } }\n";
    let f = GoFixture::new(&[
        ("value.go", source),
        ("value_test.go", test),
        ("testdata/fixture.txt", "fixture"),
    ]);
    f.must(&["map"]);
    f.replace("value.go", "return 1", "return 2");
    f.must(&["build"]);
    f.git(&["checkout", "--", "value.go"]);
    let report = f.verdicts();
    assert_eq!(
        report["mutants"][0]["verdict"]["kind"], "caught",
        "{report}"
    );
}

#[test]
fn go_offline_tagged_child_run_records_and_kills() {
    let source = "//go:build integration\n\npackage fixture\nfunc Value() int { return 1 }\n";
    let test = "package fixture\nimport (\"testing\"; \"os/exec\")\nfunc TestChild(t *testing.T) { out,err:=exec.Command(\"go\",\"run\",\"./cmd/app\").CombinedOutput(); if err!=nil || string(out)!=\"1\\n\" { t.Fatalf(\"%s %v\",out,err) } }\n";
    let main = "package main\nimport (\"fmt\"; \"example.com/fixture\")\nfunc main(){ fmt.Println(fixture.Value()) }\n";
    let f = GoFixture::new(&[
        ("value.go", source),
        ("value_test.go", test),
        ("cmd/app/main.go", main),
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .arg("--manifest-path")
            .arg(f.root.path())
            .args(args)
            .current_dir(f.root.path())
            .env("PATH", &f.path)
            .env("GOPROXY", "off")
            .env("GOFLAGS", "-tags=integration")
            .output()
            .unwrap()
    };
    for args in [&["map"][..], &["build"][..]] {
        if args[0] == "build" {
            f.replace("value.go", "return 1", "return 9");
        }
        let out = run(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    f.git(&["checkout", "--", "value.go"]);
    let path = f.root.path().join("out.json");
    let out = run(&["--json", path.to_str().unwrap(), "test"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        report["mutants"][0]["verdict"]["kind"], "caught",
        "{report}"
    );
}

#[test]
fn go_race_mutant_is_caught_with_diagnostic() {
    let source = "package fixture\nfunc Value() int { return 0 }\n";
    let f = GoFixture::new(&[("value.go", source), ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value()!=0 { t.Fatal(\"wrong\") } }\n")]);
    f.must(&["--go-race", "map"]);
    f.replace("value.go", "{ return 0 }", "{ var x int; done:=make(chan bool,2); go func(){ x++; done<-true }(); go func(){ x++; done<-true }(); <-done; <-done; return 0 }");
    f.must(&["--go-race", "build"]);
    f.git(&["checkout", "--", "value.go"]);
    let path = f.root.path().join("race.json");
    f.must(&["--go-race", "--json", path.to_str().unwrap(), "test"]);
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        report["mutants"][0]["verdict"]["kind"], "caught",
        "{report}"
    );
    assert!(
        report["mutants"][0]["verdict"]["message"]
            .as_str()
            .unwrap()
            .contains("DATA RACE"),
        "{report}"
    );
}

#[test]
fn go_runaway_cpu_and_inconclusive_timeout_are_distinct() {
    let source = "package fixture\nimport \"time\"\nfunc Spin() int { time.Sleep(0); return 1 }\nfunc Load() int { time.Sleep(0); return 1 }\n";
    let test = "package fixture\nimport (\"testing\"; \"time\")\nfunc TestBoth(t *testing.T) { time.Sleep(10*time.Millisecond); if Spin()!=1 || Load()!=1 { t.Fatal(\"wrong\") } }\n";
    let f = GoFixture::new(&[("value.go", source), ("value_test.go", test)]);
    f.must(&["map"]);
    f.replace(
        "value.go",
        "func Spin() int { time.Sleep(0); return 1 }",
        "func Spin() int { for {} }",
    );
    f.replace("value.go", "func Load() int { time.Sleep(0); return 1 }", "func Load() int { for { start:=time.Now(); for time.Since(start)<20*time.Millisecond {}; time.Sleep(80*time.Millisecond) } }");
    f.must(&["build"]);
    f.git(&["checkout", "--", "value.go"]);
    let state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            f.root
                .path()
                .join(".git/quicksilver-go/root/main/.quicksilver/state/edited.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let records = state["records"].as_array().unwrap();
    let id = |name: &str| {
        records
            .iter()
            .find(|r| {
                r["mutant"]["edits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["fqn"].as_str().unwrap().ends_with(name))
            })
            .unwrap()["mutant"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let spin = id("::Spin");
    let load = id("::Load");
    f.must(&["--timeout-floor-ms", "2000", "test", "--mutant", &spin]);
    f.must(&["--timeout-floor-ms", "100", "test", "--mutant", &load]);
    let state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            f.root
                .path()
                .join(".git/quicksilver-go/root/main/.quicksilver/state/edited.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let row = |id: &str| {
        state["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["mutant"]["id"] == id)
            .unwrap()
    };
    assert_eq!(row(&spin)["status"]["verdict"]["kind"], "caught", "{state}");
    assert!(
        row(&spin)["status"]["verdict"]["message"]
            .as_str()
            .unwrap()
            .starts_with("timed out under the mutant"),
        "{state}"
    );
    assert_eq!(
        row(&load)["status"]["verdict"]["kind"],
        "timeout",
        "{state}"
    );
}

#[test]
fn go_hostile_gowork_is_ignored_and_external_replace_is_rejected() {
    let source = "package fixture\nfunc Value() int { return 1 }\n";
    let test = "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value()!=1 { t.Fatal(\"bad\") } }\n";
    let f = GoFixture::new(&[("value.go", source), ("value_test.go", test)]);
    let hostile = tempfile::tempdir().unwrap();
    let work = hostile.path().join("go.work");
    std::fs::write(&work, "go 1.20\nuse ./nonexistent\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .arg("--manifest-path")
        .arg(f.root.path())
        .arg("map")
        .current_dir(f.root.path())
        .env("PATH", &f.path)
        .env("GOWORK", &work)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let external = tempfile::tempdir().unwrap();
    std::fs::write(
        external.path().join("go.mod"),
        "module example.com/external\n\ngo 1.20\n",
    )
    .unwrap();
    let module = format!(
        "module example.com/fixture\n\ngo 1.20\n\nreplace example.com/external => {}\n",
        external.path().display()
    );
    std::fs::write(f.root.path().join("go.mod"), module).unwrap();
    f.git(&["add", "go.mod"]);
    f.git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "replace",
    ]);
    let out = f.command(&["map"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("local replace escapes managed root"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn go_orphan_generation_new_head_and_concurrent_clean() {
    use std::os::fd::AsRawFd;
    let source = "package fixture\nfunc Value() int { return 1 }\n";
    let test = "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value()!=1 { t.Fatal(\"bad\") } }\n";
    let f = GoFixture::new(&[("value.go", source), ("value_test.go", test)]);
    f.must(&["map"]);
    let main = f.root.path().join(".git/quicksilver-go/root/main");
    let orphan = main.join(".quicksilver/runs/gen-1");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("manifest.json"), "orphan").unwrap();
    f.replace("value.go", "return 1", "return 2");
    f.must(&["build"]);
    f.git(&["checkout", "--", "value.go"]);
    let state_path = main.join(".quicksilver/state/edited.json");
    let state = std::fs::read(&state_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&state).unwrap();
    assert_eq!(parsed["generation"], 2);
    assert!(
        !orphan.exists(),
        "superseded generation should be reclaimed"
    );
    std::fs::write(f.root.path().join("new.txt"), "new commit").unwrap();
    f.git(&["add", "new.txt"]);
    f.git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "new",
    ]);
    let out = f.command(&["test"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("map"));
    assert_eq!(std::fs::read(&state_path).unwrap(), state);
    let lock_path = f.root.path().join(".git/quicksilver-go/.locks/root.lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let mut waiting = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .arg("--manifest-path")
        .arg(f.root.path())
        .arg("test")
        .current_dir(f.root.path())
        .env("PATH", &f.path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(waiting.try_wait().unwrap().is_none());
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
    let waited = waiting.wait_with_output().unwrap();
    assert!(!waited.status.success());
    assert!(String::from_utf8_lossy(&waited.stderr).contains("map"));
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let spawn = || {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .arg("--manifest-path")
            .arg(f.root.path())
            .arg("clean")
            .current_dir(f.root.path())
            .env("PATH", &f.path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut first = spawn();
    let mut second = spawn();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(first.try_wait().unwrap().is_none());
    assert!(second.try_wait().unwrap().is_none());
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
    let a = first.wait_with_output().unwrap();
    let b = second.wait_with_output().unwrap();
    assert!(a.status.success(), "{}", String::from_utf8_lossy(&a.stderr));
    assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));
    assert!(lock_path.is_file());
    assert!(!main.exists());
}

#[test]
fn go_catalog_signatures_kill_mutants() {
    let source = "package fixture\nfunc Value() bool { return true }\n";
    for test in [
        "package fixture\nimport `testing`\nfunc TestRaw(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n",
        "package fixture\nimport . \"testing\"\nfunc TestDot(t *T) { if !Value() { t.Fatal(\"bad\") } }\n",
        "package fixture\nimport testalias \"testing\"\ntype T = testalias.T\nfunc TestAlias(t *T) { if !Value() { t.Fatal(\"bad\") } }\n",
    ] {
        let f = GoFixture::new(&[("value.go", source), ("value_test.go", test)]);
        f.must(&["map"]);
        f.replace("value.go", "return true", "return false");
        f.must(&["build"]);
        f.git(&["checkout", "--", "value.go"]);
        let report = f.verdicts();
        assert_eq!(report["mutants"][0]["verdict"]["kind"], "caught", "{report}");
        let json = f.root.path().join("run.json");
        let out = f.command(&["--json", json.to_str().unwrap(), "run"]);
        assert!(out.status.code() != Some(2), "{}", String::from_utf8_lossy(&out.stderr));
        let run: serde_json::Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
        assert!(run["counts"]["caught"].as_u64().unwrap() > 0, "{run}");
    }
}

#[test]
fn go_reclaims_sequential_generations() {
    let f = GoFixture::new(&[("value.go", "package fixture\nfunc First() int { return 1 }\nfunc Second() int { return 1 }\n"), ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if First()!=1 || Second()!=1 { t.Fatal(\"bad\") } }\n")]);
    f.must(&["map"]);
    f.replace(
        "value.go",
        "First() int { return 1 }",
        "First() int { return 2 }",
    );
    f.must(&["build"]);
    let runs = f
        .root
        .path()
        .join(".git/quicksilver-go/root/main/.quicksilver/runs");
    assert!(runs.join("gen-1").is_dir());
    f.replace(
        "value.go",
        "Second() int { return 1 }",
        "Second() int { return 2 }",
    );
    f.must(&["build"]);
    assert!(!runs.join("gen-1").exists());
    assert!(runs.join("gen-2").is_dir());
    assert!(std::fs::read_dir(&runs).unwrap().any(|e| e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("map-")));
    f.git(&["checkout", "--", "value.go"]);
    let report = f.verdicts();
    assert!(
        report["mutants"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["verdict"]["kind"] == "caught"),
        "{report}"
    );
}

#[test]
fn go_baseline_repetitions_invalidate_cache_and_catch_flakes() {
    use cargo_quicksilver::{
        lang::{go::baseline::prepare_go_baseline, Language},
        worktree,
    };
    let f = GoFixture::new(&[("value.go", "package fixture\nfunc Value() int { return 1 }\n"), ("value_test.go", "package fixture\nimport (\"testing\"; \"os\")\nfunc TestFlaky(t *testing.T) { p:=os.Getenv(\"FIXTURE_COUNTER\"); if _,e:=os.Stat(p); e==nil { t.Fatal(\"second run\") }; if e:=os.WriteFile(p,[]byte(\"1\"),0600); e!=nil { t.Fatal(e) } }\n")]);
    let counter = tempfile::tempdir().unwrap();
    let path = counter.path().join("counter");
    let repo = worktree::repo_of(f.root.path()).unwrap();
    let mut cfg = support::cfg_for(f.root.path());
    cfg.language = Language::Go;
    cfg.worktree_root = worktree::root_for(&repo, Language::Go, &repo.prefix);
    cfg.test_env.insert(
        "FIXTURE_COUNTER".into(),
        path.to_string_lossy().into_owned(),
    );
    let paths = cfg.paths();
    let lock = worktree::GoWorkspaceLock::acquire(&repo, &repo.prefix).unwrap();
    cfg.baseline_runs = 1;
    assert_eq!(
        prepare_go_baseline(&cfg, &paths, &lock)
            .unwrap()
            .1
            .baseline_runs,
        1
    );
    std::fs::remove_file(&path).unwrap();
    cfg.baseline_runs = 2;
    let err = match prepare_go_baseline(&cfg, &paths, &lock) {
        Ok(_) => panic!("flaky baseline passed"),
        Err(e) => e,
    };
    assert!(format!("{err:#}").contains("red baseline"), "{err:#}");
}

#[test]
fn go_reverse_dependents_inherit_scope_and_kill_mutants() {
    let f = GoFixture::new(&[
        ("pkg_a/value.go", "package pkg_a\nfunc Value() bool { return true }\n"),
        ("pkg_b/value.go", "package pkg_b\nimport \"example.com/fixture/pkg_a\"\nfunc Value() bool { return pkg_a.Value() }\n"),
        ("pkg_b/value_test.go", "package pkg_b\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n"),
    ]);
    let plain = f.command(&["-p", "./pkg_a", "map"]);
    assert!(
        !plain.status.success(),
        "a package without tests should not produce a green baseline"
    );
    f.must(&["-p", "./pkg_a", "--reverse-dependents", "map"]);
    let root = f
        .root
        .path()
        .join(".git/quicksilver-go/root/main/.quicksilver");
    let map = std::fs::read(root.join("index/sitemap.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&map).unwrap();
    assert!(
        parsed["go_provenance"]["test_packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "example.com/fixture/pkg_b"),
        "{parsed}"
    );
    f.replace("pkg_a/value.go", "return true", "return false");
    let drift = f.command(&["-p", "./pkg_a", "build"]);
    assert!(
        !drift.status.success(),
        "omitting explicit reverse dependents must reject a mismatched scope"
    );
    assert_eq!(std::fs::read(root.join("index/sitemap.json")).unwrap(), map);
    let drift = f.command(&["-p", "./pkg_b", "build"]);
    assert!(!drift.status.success());
    assert_eq!(std::fs::read(root.join("index/sitemap.json")).unwrap(), map);
    f.must(&["build"]);
    f.git(&["checkout", "--", "pkg_a/value.go"]);
    let state_path = root.join("state/edited.json");
    let state = std::fs::read(&state_path).unwrap();
    let drift = f.command(&["-p", "./pkg_b", "test"]);
    assert!(!drift.status.success());
    assert_eq!(std::fs::read(&state_path).unwrap(), state);
    let report = f.verdicts();
    assert_eq!(
        report["mutants"][0]["verdict"]["kind"], "caught",
        "{report}"
    );
    let json = f.root.path().join("run-reverse.json");
    let out = f.command(&[
        "-p",
        "./pkg_a",
        "--reverse-dependents",
        "--json",
        json.to_str().unwrap(),
        "run",
    ]);
    assert_ne!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
    assert!(report["counts"]["caught"].as_u64().unwrap() > 0, "{report}");
}

#[test]
fn cli_go_baseline_runs_refuses_cached_flaky_baseline() {
    let shared = tempfile::tempdir().unwrap();
    let counter = shared.path().join("count");
    let trigger = shared.path().join("flaky");
    let config = format!(
        "[test-env]\nFIXTURE_COUNTER = {:?}\nFIXTURE_TRIGGER = {:?}\n",
        counter.to_str().unwrap(),
        trigger.to_str().unwrap()
    );
    let test = "package fixture\nimport (\"testing\"; \"os\")\nfunc TestFlaky(t *testing.T) { if _,e:=os.Stat(os.Getenv(\"FIXTURE_TRIGGER\")); e!=nil { return }; p:=os.Getenv(\"FIXTURE_COUNTER\"); if _,e:=os.Stat(p); e==nil { t.Fatal(\"second run\") }; if e:=os.WriteFile(p,[]byte(\"1\"),0600); e!=nil { t.Fatal(e) } }\n";
    let f = GoFixture::new(&[
        (
            "value.go",
            "package fixture\nfunc Value() int { return 1 }\n",
        ),
        ("value_test.go", test),
        ("quicksilver.toml", &config),
    ]);
    f.must(&["--baseline-runs", "1", "map"]);
    std::fs::write(trigger, "on").unwrap();
    let out = f.command(&["--baseline-runs", "2", "map"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("red baseline"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn go_relative_package_selector_is_rooted_at_workspace() {
    let f = GoFixture::new(&[
        ("cmd/app/value.go", "package app\nfunc Value() bool { return true }\n"),
        ("cmd/app/value_test.go", "package app\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n"),
        ("tools/cmd/app/value.go", "package app\nfunc Value() bool { return true }\n"),
        ("tools/cmd/app/value_test.go", "package app\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n"),
    ]);
    f.must(&["-p", "./cmd/app", "map"]);
    let path = f
        .root
        .path()
        .join(".git/quicksilver-go/root/main/.quicksilver/index/sitemap.json");
    let map: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        map["go_provenance"]["mutation_packages"],
        serde_json::json!(["example.com/fixture/cmd/app"])
    );
    let other = GoFixture::new(&[(
        "tools/cmd/app/value.go",
        "package app\nfunc Value() bool { return true }\n",
    )]);
    let out = other.command(&["-p", "./cmd/app", "list"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no workspace Go package matches ./cmd/app"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn go_cached_extra_failure_obeys_strict_policy() {
    let f = GoFixture::new(&[
        ("a/a.go", "package a\nfunc Value() int { return 1 }\n"),
        ("a/a_test.go", "package a\nimport \"testing\"\nfunc TestA(t *testing.T) { if Value()!=1 { t.Fatal(\"bad\") } }\n"),
        ("b/b.go", "package b\n"),
        ("b/b_test.go", "package b\nimport \"testing\"\nfunc TestBad(t *testing.T) { t.Fatal(\"bad\") }\n"),
    ]);
    let args = ["-p", "./a", "--extra-tests", "./b", "map"];
    f.must(&args);
    std::fs::write(
        f.root.path().join("quicksilver.toml"),
        "[map]\nfail-on-extra-baseline = true\n",
    )
    .unwrap();
    let out = f.command(&args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("red baseline (cached)") && stderr.contains("TestBad"),
        "{stderr}"
    );
}

#[test]
fn go_builtin_run_respects_selected_test_packages() {
    let f = GoFixture::new(&[
        ("a/a.go", "package a\nfunc Value() bool { return true }\n"),
        ("a/a_test.go", "package a\nimport \"testing\"\nfunc TestA(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n"),
        ("b/b.go", "package b\n"),
        ("b/b_test.go", "package b\nimport (\"testing\"; \"fmt\")\nfunc TestBad(t *testing.T) { fmt.Println(\"__qs_rt_fatal: bad harness\") }\n"),
    ]);
    f.must(&["-p", "./a", "run"]);
    let out = f.command(&["-p", "./a", "--extra-tests", "./b", "run"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("harness fault"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn go_multi_edit_physical_check_rejects_unused_import() {
    let f = GoFixture::new(&[
        ("value.go", "package fixture\nimport \"fmt\"\nfunc First() string { return fmt.Sprint(1) }\nfunc Second() string { return fmt.Sprint(2) }\n"),
        ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValues(t *testing.T) { if First()!=\"1\" || Second()!=\"2\" { t.Fatal(\"bad\") } }\n"),
    ]);
    f.must(&["map"]);
    f.replace("value.go", "return fmt.Sprint(1)", "return \"a\"");
    f.replace("value.go", "return fmt.Sprint(2)", "return \"b\"");
    f.must(&["build"]);
    let state = f
        .root
        .path()
        .join(".git/quicksilver-go/root/main/.quicksilver/state/edited.json");
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    let records = json["records"].as_array_mut().unwrap();
    let second = records.pop().unwrap();
    let edit = second["mutant"]["edits"][0].clone();
    records[0]["mutant"]["edits"]
        .as_array_mut()
        .unwrap()
        .push(edit);
    let imported = f.root.path().join("imported.json");
    std::fs::write(&imported, serde_json::to_vec(&json).unwrap()).unwrap();
    f.git(&["checkout", "--", "value.go"]);
    f.must(&["clean"]);
    f.must(&["map"]);
    let out = f.command(&["build", "--from", imported.to_str().unwrap()]);
    assert!(
        !out.status.success(),
        "multi-edit mutant should be unviable: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(state).unwrap()).unwrap();
    assert!(
        json["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["status"]["status"] == "unviable"),
        "{json}"
    );
}

// Use the active architecture's Go tuning variable: go env omits settings for
// other architectures, so changing GOAMD64 on arm64 does not change its digest.
fn go_native_arch_settings() -> (&'static str, &'static str, &'static str) {
    match std::env::consts::ARCH {
        "x86_64" => ("GOAMD64", "v1", "v3"),
        "aarch64" => ("GOARM64", "v8.0", "v8.1"),
        arch => panic!("no Go architecture settings for {arch}"),
    }
}

#[test]
fn go_environment_digest_is_stable_across_real_workspace_worktrees_and_invalidates_baselines() {
    use cargo_quicksilver::{
        lang::{
            go::{
                baseline::{prepare_go_baseline, resolve_go_provenance},
                toolchain::{ResolvedGoEnv, WorkspaceMode},
            },
            Language,
        },
        worktree,
    };
    use std::{collections::BTreeMap, ffi::OsString};
    let f = GoFixture::new(&[("value.go", "package fixture\nfunc Value() bool { return true }\n"), ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n")]);
    let repo = worktree::repo_of(f.root.path()).unwrap();
    let mut cfg = support::cfg_for(f.root.path());
    cfg.language = Language::Go;
    cfg.worktree_root = worktree::root_for(&repo, Language::Go, &repo.prefix);
    let (arch_key, arch_default, arch_changed) = go_native_arch_settings();
    cfg.build_env.insert(arch_key.into(), arch_default.into());
    cfg.build_env.insert("CGO_CFLAGS".into(), "-O2".into());
    let paths = cfg.paths();
    let lock = worktree::GoWorkspaceLock::acquire(&repo, &repo.prefix).unwrap();
    let (ctx, mut report) = prepare_go_baseline(&cfg, &paths, &lock).unwrap();
    let commit = worktree::head(f.root.path()).unwrap();
    let random = format!("verification-{}", cargo_quicksilver::sitemap::random_id());
    for worker in [
        paths.main_tree(),
        worktree::ensure_in(&repo, &cfg.worktree_root, &random, &commit).unwrap(),
        worktree::ensure_in(&repo, &cfg.worktree_root, "w01", &commit).unwrap(),
    ] {
        let mut overrides: BTreeMap<OsString, OsString> = cfg
            .build_env
            .iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        overrides.insert("GOTOOLCHAIN".into(), "local".into());
        overrides.insert("GOENV".into(), "off".into());
        let env =
            ResolvedGoEnv::resolve(&worker, &worker, WorkspaceMode::detect(&worker), &overrides)
                .unwrap();
        let packages = env
            .load_packages(
                &worker,
                &["./...".into()],
                &cfg.go.tags,
                cfg.go.race,
                env.mod_mode(&cfg.go),
            )
            .unwrap();
        let provenance = resolve_go_provenance(&cfg, &worker, &commit, &env, &packages).unwrap();
        assert_eq!(
            provenance.go_env_digest,
            ctx.provenance.go_env_digest,
            "{}",
            worker.display()
        );
    }
    for (key, value) in [(arch_key, arch_changed), ("CGO_CFLAGS", "-O3")] {
        report.suite_secs = 12345.0;
        cargo_quicksilver::baseline::write_baseline_report(&paths, &report).unwrap();
        let mut changed = cfg.clone();
        changed.build_env.insert(key.into(), value.into());
        let (new_ctx, rebuilt) = prepare_go_baseline(&changed, &paths, &lock).unwrap();
        assert_ne!(
            new_ctx.provenance.go_env_digest, ctx.provenance.go_env_digest,
            "{key}"
        );
        assert_ne!(rebuilt.suite_secs, 12345.0, "{key}");
    }
}

#[test]
fn inherited_go_build_setting_drift_refuses_build_and_test_before_state_writes() {
    let f = GoFixture::new(&[("value.go", "package fixture\nfunc Value() bool { return true }\n"), ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n")]);
    let (arch_key, arch_default, arch_changed) = go_native_arch_settings();
    let run = |args: &[&str], arch: &str, flags: &str| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .arg("--manifest-path")
            .arg(f.root.path())
            .args(args)
            .current_dir(f.root.path())
            .env("PATH", &f.path)
            .env(arch_key, arch)
            .env("CGO_CFLAGS", flags)
            .output()
            .unwrap()
    };
    let map = run(&["map"], arch_default, "-O2");
    assert!(
        map.status.success(),
        "{}",
        String::from_utf8_lossy(&map.stderr)
    );
    f.replace("value.go", "return true", "return false");
    let build = run(&["build"], arch_default, "-O2");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let state = f
        .root
        .path()
        .join(".git/quicksilver-go/root/main/.quicksilver/state");
    fn snapshot(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        fn visit(
            root: &std::path::Path,
            dir: &std::path::Path,
            out: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
        ) {
            if !dir.exists() {
                return;
            }
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(root, &path, out);
                } else if path.is_file() {
                    out.insert(
                        path.strip_prefix(root).unwrap().to_owned(),
                        std::fs::read(path).unwrap(),
                    );
                }
            }
        }
        let mut out = Default::default();
        visit(dir, dir, &mut out);
        out
    }
    let before = snapshot(&state);
    for (arch, flags) in [(arch_changed, "-O2"), (arch_default, "-O3")] {
        for cmd in ["build", "test"] {
            let output = run(&[cmd], arch, flags);
            assert!(!output.status.success(), "{cmd} {arch} {flags}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("quicksilver map"),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(snapshot(&state), before, "{cmd} {arch} {flags}");
        }
    }
}

#[test]
fn quoted_goflags_reach_build_and_child_go_run() {
    let source = "package fixture\nvar Version = \"unset\"\nfunc Value() int { return 1 }\n";
    let test = "package fixture\nimport (\"testing\"; \"os/exec\")\nfunc TestChild(t *testing.T) { if Version != \"dev build\" { t.Fatal(Version) }; out,err:=exec.Command(\"go\",\"run\",\"./cmd/app\").CombinedOutput(); if err!=nil || string(out)!=\"dev build\\n\" { t.Fatalf(\"%s %v\",out,err) } }\n";
    let main = "package main\nimport (\"fmt\"; \"example.com/fixture\")\nfunc main(){ fmt.Println(fixture.Version) }\n";
    let f = GoFixture::new(&[
        ("value.go", source),
        ("value_test.go", test),
        ("cmd/app/main.go", main),
    ]);
    let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .arg("--manifest-path")
        .arg(f.root.path())
        .arg("map")
        .current_dir(f.root.path())
        .env("PATH", &f.path)
        .env("GOPROXY", "off")
        .env(
            "GOFLAGS",
            r#"'-ldflags=-X "example.com/fixture.Version=dev build"'"#,
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn go_symlink_drift_refuses_generation_and_recovers() {
    use std::os::unix::fs::symlink;
    let f = GoFixture::new(&[
        ("go.mod", "module example.com/fixture\ngo 1.20\nrequire example.com/dep v0.0.0\nreplace example.com/dep => ./dep\n"),
        ("dep_a/go.mod", "module example.com/dep\ngo 1.20\n"),
        ("dep_a/dep.go", "package dep\nfunc Value() int { return 1 }\n"),
        ("dep_b/go.mod", "module example.com/dep\ngo 1.20\n"),
        ("dep_b/dep.go", "package dep\nfunc Value() int { return 1 }\n"),
        ("value.go", "package fixture\nimport \"example.com/dep\"\nfunc Value() int { return dep.Value() }\n"),
        ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value()!=1 { t.Fatal(\"bad\") } }\n"),
    ]);
    symlink("dep_a", f.root.path().join("dep")).unwrap();
    f.git(&["add", "dep"]);
    f.git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "symlink",
    ]);
    f.must(&["map"]);
    f.replace("value.go", "return dep.Value()", "return dep.Value()+1");
    f.must(&["build"]);
    f.must(&["test"]);
    let link = f.root.path().join(".git/quicksilver-go/root/main/dep");
    std::fs::remove_file(&link).unwrap();
    symlink("dep_b", &link).unwrap();
    for args in [&["test"][..], &["test", "--again"][..]] {
        let out = f.command(args);
        assert!(!out.status.success(), "{args:?}");
    }
    f.git(&["checkout", "--", "value.go"]);
    f.must(&["map"]);
    f.replace("value.go", "return dep.Value()", "return dep.Value()+1");
    f.must(&["build"]);
}

#[cfg(unix)]
#[test]
fn snapshot_restore_refuses_symlink_target() {
    use cargo_quicksilver::lang::go::schema::WorkerSnapshot;
    use std::os::unix::fs::symlink;
    let f = GoFixture::new(&[("value.go", "package fixture\n")]);
    let file = f.root.path().join("value.go");
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), "outside").unwrap();
    let mut snapshot = WorkerSnapshot::new(f.root.path()).unwrap();
    snapshot.capture_tracked(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    symlink(outside.path(), &file).unwrap();
    assert!(snapshot.restore().is_err());
    snapshot.keep_for_tests();
    assert_eq!(std::fs::read_to_string(outside.path()).unwrap(), "outside");
}

#[test]
fn go_nested_module_warning_once_for_each_top_level_command() {
    let f = GoFixture::new(&[
        ("go.mod", "module example.com/fixture\ngo 1.20\nrequire example.com/dep v0.0.0\nreplace example.com/dep => ./sub/deep\n"),
        ("value.go", "package fixture\nimport \"example.com/dep\"\nfunc Value() int { return dep.Value() }\n"),
        ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value()!=1 { t.Fatal(\"bad\") } }\n"),
        ("sub/deep/go.mod", "module example.com/dep\ngo 1.20\n"),
        ("sub/deep/dep.go", "package dep\nfunc Value() int { return 1 }\n"),
        ("tools/go.mod", "module example.com/tools\ngo 1.20\n"),
        ("testdata/ignored/go.mod", "module example.com/ignored\ngo 1.20\n"),
    ]);
    for args in [&["map"][..], &["list"][..], &["run"][..]] {
        let out = f.command(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() || (args == ["run"] && err.contains("decided ")),
            "{args:?}: {err}"
        );
        assert_eq!(
            err.matches("warning: nested Go module(s)").count(),
            1,
            "{err}"
        );
        assert!(
            err.contains("tools/go.mod") && err.contains("sub/deep/go.mod"),
            "{err}"
        );
        assert!(!err.contains("testdata/ignored/go.mod"), "{err}");
    }
}

#[test]
fn go_subprocess_uses_validated_native_target() {
    let go_os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let config = format!("[build-env]\nGOOS = {go_os:?}\n");
    let f = GoFixture::new(&[
        ("quicksilver.toml", &config),
        ("value.go", "package fixture\nfunc Value() int { return 1 }\n"),
        ("value_test.go", "package fixture\nimport (\"testing\"; \"os/exec\")\nfunc TestValue(t *testing.T) { if out,err:=exec.Command(\"go\",\"run\",\"./cmd/app\").CombinedOutput(); err!=nil { t.Fatalf(\"%s: %v\",out,err) }; if Value()!=1 { t.Fatal(\"wrong\") } }\n"),
        ("cmd/app/main.go", "package main\nfunc main() {}\n"),
    ]);
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .arg("--manifest-path")
            .arg(f.root.path())
            .args(args)
            .current_dir(f.root.path())
            .env("PATH", &f.path)
            .env("GOOS", "plan9")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["map"]);
    f.replace("value.go", "return 1", "return 9");
    run(&["build"]);
    f.git(&["checkout", "--", "value.go"]);
    let json = f.root.path().join("out.json");
    run(&["--json", json.to_str().unwrap(), "test"]);
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
    assert_eq!(
        report["mutants"][0]["verdict"]["kind"], "caught",
        "{report}"
    );
}

#[test]
fn go_shared_test_names_select_sites_from_both_packages() {
    let f = GoFixture::new(&[
        ("value.go", "package fixture\nfunc First() int { return 1 }\nfunc Second() int { return 1 }\n"),
        ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestSame(t *testing.T) { if First()!=1 { t.Fatal(\"first\") } }\n"),
        ("external_test.go", "package fixture_test\nimport (\"testing\"; f \"example.com/fixture\")\nfunc TestSame(t *testing.T) { if f.Second()!=1 { t.Fatal(\"second\") } }\n"),
    ]);
    f.must(&["map"]);
    for name in ["First", "Second"] {
        f.replace(
            "value.go",
            &format!("{name}() int {{ return 1 }}"),
            &format!("{name}() int {{ return 2 }}"),
        );
        f.must(&["build"]);
        f.git(&["checkout", "--", "value.go"]);
        let report = f.verdicts();
        std::fs::remove_file(f.root.path().join("out.json")).unwrap();
        assert_eq!(
            report["mutants"][0]["verdict"]["kind"], "caught",
            "{name}: {report}"
        );
    }
}

#[test]
fn go_budget_applies_to_baseline_and_gates_and_timeout_cache_is_retried() {
    use cargo_quicksilver::{
        baseline,
        lang::Language,
        types::{BaselineFailure, BaselineFailureKind},
        worktree,
    };
    let f = GoFixture::new(&[
        ("value.go", "package fixture\nfunc Value() bool { return true }\n"),
        ("value_test.go", "package fixture\nimport (\"testing\"; \"flag\")\nfunc TestBudget(t *testing.T) { if got:=flag.Lookup(\"test.timeout\").Value.String(); got != \"1m40s\" { t.Fatal(got) }; if !Value() { t.Fatal(\"bad\") } }\n"),
    ]);
    std::fs::write(
        f.root.path().join("quicksilver.toml"),
        "[test-budget]\nTestBudget = 95.0\n[map]\nfail-on-extra-baseline = true\n",
    )
    .unwrap();
    f.git(&["add", "quicksilver.toml"]);
    f.git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "config",
    ]);
    f.must(&["map"]);
    let repo = worktree::repo_of(f.root.path()).unwrap();
    let mut cfg = support::cfg_for(f.root.path());
    cfg.language = Language::Go;
    cfg.worktree_root = worktree::root_for(&repo, Language::Go, &repo.prefix);
    let paths = cfg.paths();
    let mut report = baseline::load_baseline_report(&paths).unwrap().unwrap();
    report.failures.push(BaselineFailure {
        id: "example.com/extra::TestTimeout".into(),
        kind: BaselineFailureKind::Timeout,
    });
    baseline::write_baseline_report(&paths, &report).unwrap();
    std::fs::write(
        f.root.path().join("quicksilver.toml"),
        "[test-budget]\nTestBudget = 95.0\n[map]\nfail-on-extra-baseline = true\n",
    )
    .unwrap();
    f.must(&["map"]);
    assert!(baseline::load_baseline_report(&paths)
        .unwrap()
        .unwrap()
        .failures
        .is_empty());
    let higher_floor = f.command(&["--timeout-floor-ms", "120000", "map"]);
    assert!(
        !higher_floor.status.success(),
        "raising timeout floor must invalidate cached Go baseline"
    );
    assert!(
        String::from_utf8_lossy(&higher_floor.stderr).contains("2m5s"),
        "{}",
        String::from_utf8_lossy(&higher_floor.stderr)
    );
    let mut lowered_cfg = cfg.clone();
    lowered_cfg.test_budget.clear();
    let go_lock = worktree::GoWorkspaceLock::acquire(&repo, &repo.prefix).unwrap();
    let err =
        cargo_quicksilver::lang::go::baseline::prepare_go_baseline(&lowered_cfg, &paths, &go_lock)
            .err()
            .expect("removing [test-budget] must invalidate cached Go baseline")
            .to_string();
    assert!(err.contains("1m5s"), "{err}");
    drop(go_lock);
    f.replace("value.go", "return true", "return false");
    f.must(&["build"]);
}

#[test]
fn cgo_allow_drift_is_refused_and_explicit_build_env_masks_ambient() {
    let f = GoFixture::new(&[
        ("value.go", "package fixture\nfunc Value() bool { return true }\n"),
        ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n"),
    ]);
    let run = |args: &[&str], value: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_quicksilver"));
        cmd.arg("--manifest-path")
            .arg(f.root.path())
            .args(args)
            .current_dir(f.root.path())
            .env("PATH", &f.path);
        if let Some(value) = value {
            cmd.env("CGO_CFLAGS_ALLOW", value);
        } else {
            cmd.env_remove("CGO_CFLAGS_ALLOW");
        }
        cmd.output().unwrap()
    };
    let must = |args: &[&str], value| {
        let out = run(args, value);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    must(&["map"], Some(".*"));
    f.replace("value.go", "return true", "return false");
    must(&["build"], Some(".*"));
    must(&["test"], Some(".*"));
    let state = f
        .root
        .path()
        .join(".git/quicksilver-go/root/main/.quicksilver/state");
    fn snapshot(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        fn visit(
            root: &std::path::Path,
            dir: &std::path::Path,
            out: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
        ) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        visit(root, &path, out);
                    } else if path.is_file() {
                        out.insert(
                            path.strip_prefix(root).unwrap().to_owned(),
                            std::fs::read(path).unwrap(),
                        );
                    }
                }
            }
        }
        let mut out = Default::default();
        visit(dir, dir, &mut out);
        out
    }
    let before = snapshot(&state);
    for value in [Some("different"), None] {
        for args in [
            &["build"][..],
            &["test"][..],
            &["test", "--again", "errored"][..],
            &["uncovered"][..],
            &["pending"][..],
            &["survivors"][..],
        ] {
            let out = run(args, value);
            assert!(!out.status.success(), "{args:?}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("quicksilver map"),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(snapshot(&state), before, "{args:?}");
        }
    }
    f.replace("value.go", "return false", "return true");
    std::fs::write(
        f.root.path().join("quicksilver.toml"),
        "[build-env]\nCGO_CFLAGS_ALLOW = '.*'\n",
    )
    .unwrap();
    f.git(&["add", "quicksilver.toml"]);
    f.git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "config",
    ]);
    must(&["map"], Some(".*"));
    f.replace("value.go", "return true", "return false");
    must(&["build"], Some("different"));
    must(&["test"], None);
}

#[test]
fn sandbox_toggle_invalidates_go_baseline() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("marker"), "present").unwrap();
    let fixture = GoFixture::new(&[
        ("value.go", "package fixture\nfunc Value() int { return 1 }\n"),
        ("value_test.go", "package fixture\nimport (\"testing\"; \"os\"; \"path/filepath\")\nfunc TestHome(t *testing.T) { if _, err := os.Stat(filepath.Join(os.Getenv(\"HOME\"), \"marker\")); err != nil { t.Fatal(err) } }\n"),
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .arg("--manifest-path")
            .arg(fixture.root.path())
            .args(args)
            .current_dir(fixture.root.path())
            .env("PATH", &fixture.path)
            .env("HOME", home.path())
            .output()
            .unwrap()
    };
    let first = run(&["--no-sandbox", "map"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let second = run(&["map"]);
    assert!(!second.status.success());
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("red baseline"),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
}

#[test]
fn go_resume_rejects_in_memory_green_suite_drift() {
    use cargo_quicksilver::{
        engine, exec::schema::execute_go, lang::Language, plan::Plan, worktree,
    };
    use std::sync::{atomic::AtomicBool, Arc};
    let fixture = GoFixture::new(&[
        ("value.go", "package fixture\nfunc Value() int { return 1 }\n"),
        ("value_test.go", "package fixture\nimport \"testing\"\nfunc TestOne(t *testing.T) {}\nfunc TestTwo(t *testing.T) {}\n"),
    ]);
    let repo = worktree::repo_of(fixture.root.path()).unwrap();
    let mut cfg = support::cfg_for(fixture.root.path());
    cfg.language = Language::Go;
    cfg.worktree_root = worktree::root_for(&repo, Language::Go, &repo.prefix);
    let lock = worktree::GoWorkspaceLock::acquire(&repo, &repo.prefix).unwrap();
    let mut prepared = engine::prepare_go(cfg, &lock).unwrap();
    let journal = prepared.paths.state.join("outcomes.jsonl");
    execute_go(
        &prepared,
        Plan::default(),
        Arc::new(AtomicBool::new(false)),
        0,
    )
    .unwrap();
    std::fs::write(&journal, b"saved journal").unwrap();
    let sidecar = journal.with_extension("go.json");
    let before = std::fs::read(&sidecar).unwrap();
    prepared.baseline.tests.pop().unwrap();
    prepared.cfg.resume = true;
    assert!(execute_go(
        &prepared,
        Plan::default(),
        Arc::new(AtomicBool::new(false)),
        0
    )
    .is_err());
    assert_eq!(std::fs::read(&journal).unwrap(), b"saved journal");
    assert_eq!(std::fs::read(&sidecar).unwrap(), before);
}

#[test]
fn map_drops_only_selected_package_and_uses_go_hint() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/filter\n\ngo 1.20\n",
    )
    .unwrap();
    for (pkg, name) in [("pkg_a", "Selected"), ("pkg_b", "Unselected")] {
        std::fs::create_dir(root.join(pkg)).unwrap();
        std::fs::write(
            root.join(pkg).join("value.go"),
            format!("package {pkg}\nfunc {name}() int {{ return 1 }}\nfunc init() {{}}\n"),
        )
        .unwrap();
        std::fs::write(root.join(pkg).join("value_test.go"), format!("package {pkg}\nimport \"testing\"\nfunc TestValue(t *testing.T) {{ if {name}() != 1 {{ t.Fatal(\"bad\") }} }}\n")).unwrap();
    }
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap()
            .success());
    }
    let output = Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .args(["-p", "./pkg_a", "map"])
        .current_dir(root)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("`quicksilver build`"), "{stderr}");
    assert!(!stderr.contains("`cargo quicksilver build`"), "{stderr}");
    let map: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join(".git/quicksilver-go/root/main/.quicksilver/index/sitemap.json"))
            .unwrap(),
    )
    .unwrap();
    let dropped = map["dropped"].to_string();
    assert!(
        dropped.contains("example.com/filter/pkg_a::init"),
        "{dropped}"
    );
    assert!(!dropped.contains("example.com/filter/pkg_b::"), "{dropped}");
}
