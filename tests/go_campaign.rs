use std::{
    path::Path,
    process::{Command, Output},
};

fn run(root: &Path, path: &std::ffi::OsStr, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_quicksilver"))
        .current_dir(root)
        .env("PATH", path)
        .args(args)
        .output()
        .unwrap()
}
#[track_caller]
fn ok(out: Output) -> Output {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}
fn git(root: &Path, args: &[&str]) {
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
}

#[test]
fn management_commands_preserve_live_go_generation_and_apply_prove() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let sent = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let p = sent.path().join(name);
            std::fs::write(&p, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sent.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/campaign\n\ngo 1.20\n",
    )
    .unwrap();
    let source = "// $Format:%H$\npackage campaign\nimport \"fmt\"\nfunc Caught() int { return 1 }\nfunc Survivor(v int) int { if v > 10 { return 10 }; return v }\nfunc Dead() int { return 2 }\nfunc Called() int { /* $Format:%H$ */ return 3 }\nfunc Wrapper() int { return Called() }\nfunc Sole() string { return fmt.Sprint(1) }\n";
    std::fs::write(root.join("value.go"), source).unwrap();
    std::fs::write(root.join("value_test.go"), "package campaign\nimport \"testing\"\nfunc TestValues(t *testing.T) { if Caught()!=1 || Survivor(5)!=5 { t.Fatal(\"wrong\") } }\n").unwrap();
    std::fs::create_dir(root.join("dep")).unwrap();
    std::fs::write(
        root.join("dep/dep.go"),
        "package dep\nimport c \"example.com/campaign\"\nfunc Use() int { return c.Dead() }\n",
    )
    .unwrap();
    std::fs::write(root.join("dep/dep_test.go"), "package dep\nimport \"testing\"\nfunc TestUse(t *testing.T) { if Use()!=2 { t.Fatal(\"wrong\") } }\n").unwrap();
    std::fs::write(
        root.join(".gitattributes"),
        "dep/dep.go export-ignore\nvalue.go export-subst\n",
    )
    .unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let scoped = ["-p", "example.com/campaign"];
    ok(run(root, &path, &[scoped[0], scoped[1], "map"]));
    let mut uncovered = Command::new(env!("CARGO_BIN_EXE_quicksilver"));
    uncovered
        .current_dir(root)
        .env("PATH", &path)
        .arg("uncovered");
    #[cfg(unix)]
    {
        // The temporary snapshot and Go's package paths must agree through aliases.
        let alias = sent.path().join("tmp-link");
        let scratch = sent.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        std::os::unix::fs::symlink(scratch, &alias).unwrap();
        uncovered.env("TMPDIR", alias);
    }
    let uncovered = ok(uncovered.output().unwrap());
    let stdout = String::from_utf8_lossy(&uncovered.stdout);
    assert!(
        stdout.contains("::Dead") && stdout.contains("::Called"),
        "{stdout}"
    );
    assert!(
        !stdout
            .lines()
            .find(|l| l.contains("::Dead"))
            .unwrap()
            .contains("no callers"),
        "{stdout}"
    );
    assert!(
        !stdout
            .lines()
            .find(|l| l.contains("::Called"))
            .unwrap()
            .contains("no callers"),
        "{stdout}"
    );
    assert!(stdout
        .lines()
        .find(|l| l.contains("::Wrapper"))
        .unwrap()
        .contains("no callers"));
    assert!(String::from_utf8_lossy(&uncovered.stderr).contains("example.com/campaign/dep"));
    for selector in [".", "campaign", "./..."] {
        let selected = ok(run(root, &path, &["-p", selector, "uncovered"]));
        assert!(String::from_utf8_lossy(&selected.stdout).contains("::Called"));
        let selected = ok(run(root, &path, &["-p", selector, "pending"]));
        assert!(String::from_utf8_lossy(&selected.stdout).contains("::Survivor"));
    }
    assert!(!run(root, &path, &["-p", "./missing", "uncovered"])
        .status
        .success());
    let pending = ok(run(root, &path, &["pending"]));
    assert!(String::from_utf8_lossy(&pending.stdout).contains("::Survivor"));
    std::fs::write(
        root.join("value.go"),
        source.replace("{ if v > 10 { return 10 }; return v }", "{ return 5 }"),
    )
    .unwrap();
    ok(run(root, &path, &["build"]));
    git(root, &["checkout", "--", "value.go"]);
    std::fs::write(
        root.join("value.go"),
        source.replace(
            "func Caught() int { return 1 }",
            "func Caught() int { return 0 }",
        ),
    )
    .unwrap();
    ok(run(root, &path, &["build"]));
    git(root, &["checkout", "--", "value.go"]);
    let main = root.join(".git/quicksilver-go/root/main");
    let patched = std::fs::read(main.join("value.go")).unwrap();
    let runtime = std::fs::read(main.join("zz_qs_rt_quicksilver.go")).unwrap();
    let builtin = run(root, &path, &["run", "--limit", "1"]);
    assert!(
        matches!(builtin.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&builtin.stderr)
    );
    assert_eq!(patched, std::fs::read(main.join("value.go")).unwrap());
    assert_eq!(
        runtime,
        std::fs::read(main.join("zz_qs_rt_quicksilver.go")).unwrap()
    );
    ok(run(root, &path, &["uncovered"]));
    ok(run(root, &path, &["list"]));
    let pending_after = ok(run(root, &path, &["pending"]));
    assert!(!String::from_utf8_lossy(&pending_after.stdout).contains("::Survivor"));
    ok(run(root, &path, &["survivors"]));
    assert_eq!(patched, std::fs::read(main.join("value.go")).unwrap());
    assert_eq!(
        runtime,
        std::fs::read(main.join("zz_qs_rt_quicksilver.go")).unwrap()
    );
    let report = tmp.path().join("report.json");
    ok(run(
        root,
        &path,
        &["--json", report.to_str().unwrap(), "test"],
    ));
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    let mutants = json["mutants"].as_array().unwrap();
    let mutant = mutants
        .iter()
        .find(|m| {
            m["edits"][0]["fqn"]
                .as_str()
                .unwrap()
                .ends_with("::Survivor")
        })
        .unwrap();
    assert_eq!(mutant["verdict"]["kind"], "missed");
    let id = mutant["id"].as_str().unwrap();
    let caught = mutants
        .iter()
        .find(|m| m["edits"][0]["fqn"].as_str().unwrap().ends_with("::Caught"))
        .unwrap();
    assert_eq!(caught["verdict"]["kind"], "caught");
    let caught_id = caught["id"].as_str().unwrap();
    ok(run(root, &path, &["test", "--again", "timeouts"]));
    let survivors = ok(run(root, &path, &["survivors"]));
    assert!(String::from_utf8_lossy(&survivors.stdout).contains("Survivor"));
    for selector in [".", "campaign", "./..."] {
        let selected = ok(run(root, &path, &["-p", selector, "survivors"]));
        assert!(String::from_utf8_lossy(&selected.stdout).contains("Survivor"));
    }

    ok(run(root, &path, &["apply", id]));
    assert!(std::fs::read_to_string(root.join("value.go"))
        .unwrap()
        .contains("func Survivor(v int) int { return 5 }"));
    ok(run(root, &path, &["apply", "--revert", id]));
    assert_eq!(
        std::fs::read_to_string(root.join("value.go")).unwrap(),
        source
    );
    let proof = run(
        root,
        &path,
        &["prove", caught_id, "--", "go", "test", "./..."],
    );
    assert_eq!(
        proof.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&proof.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("value.go")).unwrap(),
        source
    );
    let proof = run(root, &path, &["prove", id, "--", "go", "test", "./..."]);
    assert_eq!(
        proof.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&proof.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("value.go")).unwrap(),
        source
    );
    let proof = run(root, &path, &["prove", id, "--", "qs-nonexistent-command"]);
    assert_eq!(proof.status.code(), Some(3));
    assert_eq!(
        std::fs::read_to_string(root.join("value.go")).unwrap(),
        source
    );
    std::fs::write(
        root.join("value.go"),
        source.replace("return v", "return 99"),
    )
    .unwrap();
    assert!(!run(root, &path, &["apply", id]).status.success());
    git(root, &["checkout", "--", "value.go"]);
    #[cfg(unix)]
    {
        std::fs::rename(root.join("value.go"), root.join("saved.go")).unwrap();
        std::os::unix::fs::symlink("saved.go", root.join("value.go")).unwrap();
        assert!(!run(root, &path, &["apply", id]).status.success());
        std::fs::remove_file(root.join("value.go")).unwrap();
        std::fs::rename(root.join("saved.go"), root.join("value.go")).unwrap();
    }
    let saved = tempfile::tempdir().unwrap();
    let saved_state = saved.path().join("state.json");
    let saved_report = saved.path().join("report.json");
    std::fs::copy(main.join(".quicksilver/state/edited.json"), &saved_state).unwrap();
    std::fs::copy(&report, &saved_report).unwrap();
    for imported in [&saved_state, &saved_report] {
        ok(run(root, &path, &["clean"]));
        ok(run(root, &path, &["-p", "example.com/campaign", "map"]));
        ok(run(
            root,
            &path,
            &["build", "--from", imported.to_str().unwrap()],
        ));
        let state: serde_json::Value = serde_json::from_slice(
            &std::fs::read(main.join(".quicksilver/state/edited.json")).unwrap(),
        )
        .unwrap();
        assert!(
            state["records"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["status"]["status"] == "built"),
            "{state}"
        );
        ok(run(root, &path, &["test"]));
    }
    let rust = saved.path().join("rust.json");
    std::fs::write(&rust, r#"{"language":"rust","mutants":[]}"#).unwrap();
    let out = run(root, &path, &["build", "--from", rust.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("across languages"));
    let mut imported: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&saved_state).unwrap()).unwrap();
    let edit = &mut imported["records"][0]["mutant"]["edits"][0];
    edit["fqn"] = "example.com/campaign::Sole".into();
    edit["original"] = "{ return fmt.Sprint(1) }".into();
    edit["body"] = "{ return \"x\" }".into();
    let sole = saved.path().join("sole.json");
    std::fs::write(&sole, serde_json::to_vec(&imported).unwrap()).unwrap();
    let out = run(root, &path, &["build", "--from", sole.to_str().unwrap()]);
    assert!(
        !out.status.success(),
        "sole import removal must be unviable"
    );
    let state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(main.join(".quicksilver/state/edited.json")).unwrap(),
    )
    .unwrap();
    assert!(
        state["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["status"]["status"] == "unviable"),
        "{state}"
    );
    std::fs::write(
        root.join("value.go"),
        source.replace("return v", "return v + 1"),
    )
    .unwrap();
    git(root, &["add", "value.go"]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "changed function",
        ],
    );
    let survivors = ok(run(root, &path, &["survivors"]));
    let text = String::from_utf8_lossy(&survivors.stdout);
    assert!(
        text.contains("Survivor") && text.contains("changed"),
        "{text}"
    );
}

#[test]
fn list_builtin_and_diff_leave_checkout_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let sent = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let p = sent.path().join(name);
            std::fs::write(&p, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sent.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    std::fs::write(root.join("go.mod"), "module example.com/list\n\ngo 1.20\n").unwrap();
    std::fs::write(
        root.join("value.go"),
        "package list\nfunc Old() int { return 8 }\n",
    )
    .unwrap();
    std::fs::create_dir(root.join("shadow")).unwrap();
    std::fs::write(
        root.join("shadow/shadow.go"),
        "package shadow\ntype bool int\nfunc Shadow() bool { return 7 }\n",
    )
    .unwrap();
    std::fs::write(root.join("go.sum"), "").unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    std::fs::write(root.join("value.go"), "package list\nimport \"time\"\nfunc Old() int { return 8 }\nfunc F[T any](time int, _ T) (time.Time, error) { panic(\"x\") }\nfunc G[error any](v error) error { return v }\n").unwrap();
    git(root, &["add", "value.go"]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "new",
        ],
    );
    let all = ok(run(root, &path, &["list"]));
    let text = String::from_utf8_lossy(&all.stdout);
    assert!(
        text.contains("::F") && text.contains("::G") && text.contains("__qs_rt_err()"),
        "{text}"
    );
    assert!(text
        .lines()
        .filter(|l| l.contains("::G"))
        .all(|l| !l.contains("__qs_rt_err()")));
    assert!(text
        .lines()
        .filter(|l| l.contains("::Shadow"))
        .all(|l| !l.contains("return true") && !l.contains("return false")));
    let diff = ok(run(root, &path, &["--in-diff", "HEAD~1...HEAD", "list"]));
    let text = String::from_utf8_lossy(&diff.stdout);
    assert!(
        text.contains("::F") && text.contains("::G") && !text.contains("::Old"),
        "{text}"
    );
    assert_eq!(std::fs::read(root.join("go.sum")).unwrap(), b"");
    assert!(String::from_utf8_lossy(&all.stdout).contains("::Shadow"));
}

#[test]
fn builtin_run_and_resume_use_go_worker() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sent = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let file = sent.path().join(name);
            std::fs::write(&file, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sent.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    std::fs::write(root.join("go.mod"), "module example.com/run\n\ngo 1.21\n").unwrap();
    std::fs::write(
        root.join("value.go"),
        "package run\nimport \"time\"\nfunc Value() bool { return true }\nfunc Miss() bool { if true { return true }; return false }\nfunc Dead() bool { panic(\"unused\") }\nfunc F[T any](time int, _ T) (time.Time, error) { panic(\"unused\") }\nfunc G[error any](v error) error { return v }\n",
    )
    .unwrap();
    std::fs::write(root.join("value_test.go"), "package run\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() || !Miss() { t.Fatal(\"bad\") } }\n").unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let report = root.join("out.json");
    let result = run(root, &path, &["--json", report.to_str().unwrap(), "run"]);
    assert_eq!(
        result.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(value["language"], "go");
    assert!(value["go_provenance"].is_object());
    let builds = value["build_invocations"].as_u64().unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    eprintln!("clean Go campaign build invocations: {builds}");
    assert!(builds > 0 && builds <= 6, "{stderr}");
    assert!(
        stderr.contains(&format!("{builds} go invocations")),
        "{stderr}"
    );
    assert!(!stderr.contains("cargo invocations"), "{stderr}");
    assert_eq!(value["counts"]["cargo_invocations"], 0);
    assert!(value["counts"]["caught"].as_u64().unwrap() >= 1);
    assert!(value["counts"]["missed"].as_u64().unwrap() >= 1);
    assert!(value["counts"]["not_covered"].as_u64().unwrap() >= 1);
    let rows = value["outcomes"].as_array().unwrap();
    assert!(rows
        .iter()
        .any(|o| o["mutant"]["fqn"].as_str().unwrap().ends_with("::F")));
    assert!(rows
        .iter()
        .filter(|o| o["mutant"]["fqn"].as_str().unwrap().ends_with("::G"))
        .all(|o| !o["mutant"]["replacement"]
            .as_str()
            .unwrap()
            .contains("__qs_rt_err")));
    for name in ["::F", "::G"] {
        let variants: Vec<_> = rows
            .iter()
            .filter(|o| o["mutant"]["fqn"].as_str().unwrap().ends_with(name))
            .collect();
        assert!(!variants.is_empty());
        assert!(
            variants.iter().all(|o| o["kind"] == "not_covered"),
            "{variants:?}"
        );
    }
    assert_eq!(
        run(root, &path, &["--resume", "run"]).status.code(),
        Some(1)
    );
    let journal = root.join(".git/quicksilver-go/root/main/.quicksilver/state/outcomes.jsonl");
    let before = std::fs::read(&journal).unwrap();
    let sidecar = journal.with_extension("go.json");
    let sidecar_before = std::fs::read(&sidecar).unwrap();
    for args in [
        &["--resume", "--timeout-floor-ms", "15000", "run"][..],
        &["--resume", "--no-sandbox", "run"][..],
        &["--resume", "run", "--identity-sample", "1"][..],
        &["--resume", "run", "--schema-batch-size", "1"][..],
    ] {
        assert_eq!(run(root, &path, args).status.code(), Some(2), "{args:?}");
        assert_eq!(std::fs::read(&journal).unwrap(), before);
        assert_eq!(std::fs::read(&sidecar).unwrap(), sidecar_before);
    }
    assert_eq!(
        run(root, &path, &["--resume", "--go-short", "run"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    assert_eq!(std::fs::read(&sidecar).unwrap(), sidecar_before);
    assert_eq!(
        run(root, &path, &["--resume", "--go-tags", "special", "run"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    std::fs::write(
        root.join("added.go"),
        "package run\nfunc Later() bool { return true }\n",
    )
    .unwrap();
    git(root, &["add", "added.go"]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "later",
        ],
    );
    assert_eq!(
        run(root, &path, &["--resume", "run"]).status.code(),
        Some(2)
    );
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    assert_eq!(std::fs::read(&sidecar).unwrap(), sidecar_before);
}

#[test]
fn builtin_diff_and_resume_filter_drift() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sent = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let file = sent.path().join(name);
            std::fs::write(&file, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sent.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    std::fs::write(root.join("go.mod"), "module example.com/diff\n\ngo 1.21\n").unwrap();
    std::fs::write(
        root.join("p.go"),
        "package diff\nfunc Old() bool { return true }\n",
    )
    .unwrap();
    std::fs::write(root.join("p_test.go"), "package diff\nimport \"testing\"\nfunc TestBoth(t *testing.T) { if !Old() { t.Fatal(\"bad\") } }\n").unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "first",
        ],
    );
    std::fs::write(
        root.join("p.go"),
        "package diff\nfunc Old() bool { return true }\nfunc New() bool { return true }\n",
    )
    .unwrap();
    std::fs::write(root.join("p_test.go"), "package diff\nimport \"testing\"\nfunc TestBoth(t *testing.T) { if !Old() || !New() { t.Fatal(\"bad\") } }\n").unwrap();
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "second",
        ],
    );
    let report = root.join("diff.json");
    ok(run(
        root,
        &path,
        &[
            "--in-diff",
            "HEAD~1...HEAD",
            "--json",
            report.to_str().unwrap(),
            "run",
        ],
    ));
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    let outcomes = value["outcomes"].as_array().unwrap();
    assert!(!outcomes.is_empty());
    assert!(outcomes
        .iter()
        .all(|o| o["mutant"]["fqn"].as_str().unwrap().ends_with("::New")));
    let journal = root.join(".git/quicksilver-go/root/main/.quicksilver/state/outcomes.jsonl");
    let before = std::fs::read(&journal).unwrap();
    ok(run(
        root,
        &path,
        &["--resume", "--in-diff", "HEAD~1...HEAD", "run"],
    ));
    assert_eq!(
        run(root, &path, &["--resume", "run"]).status.code(),
        Some(2)
    );
    assert_eq!(std::fs::read(journal).unwrap(), before);
}

#[test]
fn selection_loses_no_kill_against_full_suite_for_go_child() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sent = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let file = sent.path().join(name);
            std::fs::write(&file, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sent.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    std::fs::write(root.join("go.mod"), "module example.com/child\n\ngo 1.21\n").unwrap();
    std::fs::write(root.join("root.go"), "package child\n").unwrap();
    std::fs::write(root.join("root_test.go"), "package child\nimport (\"testing\"; \"os/exec\")\nfunc TestChild(t *testing.T) { b,e:=exec.Command(\"go\",\"run\",\"./cmd/app\").CombinedOutput(); if e!=nil || string(b)!=\"yes\\n\" { t.Fatalf(\"%s %v\",b,e) } }\n").unwrap();
    std::fs::create_dir_all(root.join("cmd/app")).unwrap();
    std::fs::write(root.join("cmd/app/main.go"), "package main\nimport \"fmt\"\nfunc answer() bool { return true }\nfunc main() { if answer() { fmt.Println(\"yes\") } }\n").unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(root)
            .env("PATH", &path)
            .env("GOPROXY", "off")
            .args(args)
            .output()
            .unwrap()
    };
    let report = root.join("run.json");
    ok(invoke(&[
        "-p",
        "example.com/child/cmd/app",
        "--extra-tests",
        "example.com/child",
        "--file",
        "cmd/app/main.go",
        "--json",
        report.to_str().unwrap(),
        "run",
    ]));
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert!(
        result["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |o| o["mutant"]["fqn"].as_str().unwrap().ends_with("::answer")
                    && o["kind"] == "caught"
            ),
        "{result}"
    );
    let journal = root.join(".git/quicksilver-go/root/main/.quicksilver/state/outcomes.jsonl");
    let sidecar = journal.with_extension("go.json");
    let before = std::fs::read(&journal).unwrap();
    let pin = std::fs::read(&sidecar).unwrap();
    let audit = root.join("audit.json");
    ok(invoke(&[
        "-p",
        "example.com/child/cmd/app",
        "--extra-tests",
        "example.com/child",
        "--file",
        "cmd/app/main.go",
        "--json",
        audit.to_str().unwrap(),
        "audit-selection",
        "--sample",
        "20",
    ]));
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(audit).unwrap()).unwrap();
    assert_eq!(value["lost_kills"], 0, "{value}");
    assert_eq!(value["language"], "go");
    assert!(value["go_provenance"].is_object());
    assert!(value["build_invocations"].as_u64().unwrap() > 0);
    assert_eq!(std::fs::read(journal).unwrap(), before);
    assert_eq!(std::fs::read(sidecar).unwrap(), pin);
}

#[test]
fn builtin_infrastructure_failure_leaves_resume_undecided() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let support = tempfile::tempdir().unwrap();
    let marker = support.path().join("fatal");
    std::fs::write(&marker, "1").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let file = support.path().join(name);
            std::fs::write(&file, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(support.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    std::fs::write(root.join("go.mod"), "module example.com/infra\n\ngo 1.21\n").unwrap();
    std::fs::write(
        root.join("p.go"),
        "package infra\nfunc Value() bool { return true }\n",
    )
    .unwrap();
    let test = format!("package infra\nimport (\"testing\"; \"os\"; \"fmt\")\nfunc TestValue(t *testing.T) {{ if !Value() {{ if _, e := os.Stat({:?}); e == nil {{ fmt.Fprint(os.Stderr, \"__qs_rt_fatal: simulated\"); os.Exit(99) }}; t.Fatal(\"bad\") }} }}\n", marker.to_str().unwrap());
    std::fs::write(root.join("p_test.go"), test).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let first = run(root, &path, &["run"]);
    assert_eq!(
        first.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let journal = root.join(".git/quicksilver-go/root/main/.quicksilver/state/outcomes.jsonl");
    assert!(!journal.exists() || std::fs::read(&journal).unwrap().is_empty());
    std::fs::remove_file(marker).unwrap();
    ok(run(root, &path, &["--resume", "run"]));
    let content = std::fs::read_to_string(journal).unwrap();
    assert_eq!(content.lines().count(), 1);
    assert!(content.contains("\"kind\":\"caught\""));
}

#[test]
fn builtin_diff_handles_nested_module_paths() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let root = repo.join("nested");
    std::fs::create_dir(&root).unwrap();
    let sent = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let file = sent.path().join(name);
            std::fs::write(&file, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sent.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/nested\n\ngo 1.21\n",
    )
    .unwrap();
    std::fs::write(
        root.join("p.go"),
        "package nested\nfunc Old() bool { return true }\n",
    )
    .unwrap();
    std::fs::write(root.join("p_test.go"), "package nested\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Old() { t.Fatal(\"bad\") } }\n").unwrap();
    git(repo, &["init", "-q"]);
    git(repo, &["add", "."]);
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "first",
        ],
    );
    std::fs::write(
        root.join("p.go"),
        "package nested\nfunc Old() bool { return true }\nfunc New() bool { return true }\n",
    )
    .unwrap();
    std::fs::write(root.join("p_test.go"), "package nested\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Old() || !New() { t.Fatal(\"bad\") } }\n").unwrap();
    git(repo, &["add", "."]);
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "second",
        ],
    );
    let report = root.join("out.json");
    ok(run(
        &root,
        &path,
        &[
            "--in-diff",
            "HEAD~1...HEAD",
            "--json",
            report.to_str().unwrap(),
            "run",
        ],
    ));
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    let outcomes = json["outcomes"].as_array().unwrap();
    assert!(!outcomes.is_empty());
    assert!(outcomes
        .iter()
        .all(|o| o["mutant"]["fqn"].as_str().unwrap().ends_with("::New")));
}

#[test]
fn builtin_skips_embedded_mutated_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sent = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["mbx", "cargo-nextest"] {
            let file = sent.path().join(name);
            std::fs::write(&file, "#!/bin/sh\nexit 88\n").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(
        std::iter::once(sent.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    std::fs::write(root.join("go.mod"), "module example.com/embed\n\ngo 1.21\n").unwrap();
    std::fs::write(root.join("p.go"), "package embed\nimport _ \"embed\"\n//go:embed p.go\nvar source string\nfunc Value() bool { return true }\n").unwrap();
    std::fs::write(root.join("p_test.go"), "package embed\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() || source == \"\" { t.Fatal(\"bad\") } }\n").unwrap();
    std::fs::create_dir(root.join("ok")).unwrap();
    std::fs::write(
        root.join("ok/p.go"),
        "package ok\nfunc Value() bool { return true }\n",
    )
    .unwrap();
    std::fs::write(root.join("ok/p_test.go"), "package ok\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value() { t.Fatal(\"bad\") } }\n").unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "first",
        ],
    );
    let report = root.join("report.json");
    let result = run(root, &path, &["--json", report.to_str().unwrap(), "run"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    let rows = value["outcomes"].as_array().unwrap();
    assert!(rows
        .iter()
        .all(|row| row["mutant"]["package"] == "example.com/embed/ok"));
    assert!(rows.iter().any(|row| row["kind"] == "caught"));
    let audit = root.join("audit.json");
    let result = run(
        root,
        &path,
        &[
            "--json",
            audit.to_str().unwrap(),
            "audit-selection",
            "--sample",
            "20",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(audit).unwrap()).unwrap();
    assert_eq!(value["lost_kills"], 0);
}

#[cfg(unix)]
#[test]
fn builtin_list_and_run_batch_embed_checks_and_respect_file_filter() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = tempfile::tempdir().unwrap();
    let fake_root = bin.path().join("goroot");
    std::fs::create_dir_all(fake_root.join("bin")).unwrap();
    let go = Command::new("sh")
        .args(["-c", "command -v go"])
        .output()
        .unwrap();
    let real_go = String::from_utf8(go.stdout).unwrap().trim().to_owned();
    let real_root = Command::new(&real_go)
        .args(["env", "GOROOT"])
        .output()
        .unwrap();
    let real_root = String::from_utf8(real_root.stdout)
        .unwrap()
        .trim()
        .to_owned();
    let log = bin.path().join("go-list.log");
    let wrapper = format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}/all.log'\nif [ \"$1\" = env ] && [ \"$2\" = -json ]; then\n  env GOROOT='{real_root}' '{real_go}' \"$@\" | sed 's|\"GOROOT\": \"[^\"]*\"|\"GOROOT\": \"{}\"|'\nelse\n  if [ \"$1\" = list ]; then printf 'list\\n' >> '{}'; fi\n  exec env GOROOT='{real_root}' '{real_go}' \"$@\"\nfi\n", bin.path().display(), fake_root.display(), log.display());
    for file in [bin.path().join("go"), fake_root.join("bin/go")] {
        std::fs::write(&file, &wrapper).unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(bin.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let check = Command::new("go")
        .env("PATH", &path)
        .args(["env", "-json"])
        .output()
        .unwrap();
    assert!(check.status.success());
    assert!(String::from_utf8_lossy(&check.stdout).contains(fake_root.to_str().unwrap()));
    std::fs::write(root.join("go.mod"), "module example.com/calls\n\ngo 1.20\n").unwrap();
    for package in ["a", "b", "c"] {
        std::fs::create_dir(root.join(package)).unwrap();
        std::fs::write(
            root.join(package).join("pure.go"),
            format!("package {package}\nfunc Value() bool {{ return true }}\n"),
        )
        .unwrap();
        std::fs::write(root.join(package).join("pure_test.go"), format!("package {package}\nimport \"testing\"\nfunc TestValue(t *testing.T) {{ if !Value() {{ t.Fatal(\"bad\") }} }}\n")).unwrap();
    }
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quicksilver"))
            .current_dir(root)
            .env("PATH", &path)
            .env_remove("MBX_SESSION_RESTORE")
            .env_remove("MBX_SOCKET")
            .args(args)
            .output()
            .unwrap()
    };
    let result = ok(call(&["list"]));
    assert!(!result.stdout.is_empty());
    let calls = std::fs::read_to_string(&log)
        .unwrap_or_else(|_| {
            panic!(
                "no list count; stdout: {}; stderr: {}; wrapper: {}; calls: {:?}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr),
                wrapper,
                std::fs::read_to_string(bin.path().join("all.log"))
            )
        })
        .lines()
        .count();
    assert_eq!(calls, 1, "unexpected go list calls for list");
    std::fs::remove_file(&log).unwrap();
    ok(call(&["run"]));
    let calls = std::fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!(calls, 2, "unexpected go list calls for run");

    std::fs::write(root.join("a/embed.go"), "package a\nimport _ \"embed\"\n//go:embed embed.go\nvar source string\nfunc Embedded() bool { return source != \"\" }\n").unwrap();
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "embed",
        ],
    );
    let result = ok(call(&["--file", "a/pure.go", "list"]));
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(output.contains("Value"), "{output}");
    assert!(!output.contains("Embedded"), "{output}");
}

#[test]
fn nested_module_uncovered_and_sibling_dependency_digest() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let module = root.join("sub/mod");
    std::fs::create_dir_all(&module).unwrap();
    std::fs::create_dir_all(root.join("dep")).unwrap();
    std::fs::write(
        root.join("dep/go.mod"),
        "module example.com/dep\n\ngo 1.20\n",
    )
    .unwrap();
    std::fs::write(
        root.join("dep/dep.go"),
        "package dep\nfunc Value() int { return 1 }\n",
    )
    .unwrap();
    std::fs::write(module.join("go.mod"), "module example.com/mod\n\ngo 1.20\nrequire example.com/dep v0.0.0\nreplace example.com/dep => ../../dep\n").unwrap();
    let source = "package mod\nimport \"example.com/dep\"\nfunc Covered() int { return dep.Value() }\nfunc Called() int { return 2 }\nfunc Wrapper() int { return Called() }\nfunc Dead() int { return 3 }\n";
    std::fs::write(module.join("value.go"), source).unwrap();
    std::fs::write(module.join("value_test.go"), "package mod\nimport \"testing\"\nfunc TestCovered(t *testing.T) { if Covered()!=1 { t.Fatal(\"bad\") } }\n").unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let path = std::env::var_os("PATH").unwrap();
    let manifest = module.to_str().unwrap();
    ok(run(root, &path, &["--manifest-path", manifest, "map"]));
    let output = ok(run(
        root,
        &path,
        &["--manifest-path", manifest, "uncovered"],
    ));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        !text
            .lines()
            .find(|l| l.contains("::Called"))
            .unwrap()
            .contains("no callers"),
        "{text}"
    );
    assert!(
        text.lines()
            .find(|l| l.contains("::Dead"))
            .unwrap()
            .contains("no callers"),
        "{text}"
    );
    std::fs::write(
        module.join("value.go"),
        source.replace("return dep.Value()", "return dep.Value()+1"),
    )
    .unwrap();
    ok(run(root, &path, &["--manifest-path", manifest, "build"]));
    let worker = root.join(".git/quicksilver-go");
    let find = |dir: &Path| -> std::path::PathBuf {
        fn walk(p: &Path) -> Option<std::path::PathBuf> {
            for e in std::fs::read_dir(p).ok()? {
                let p = e.ok()?.path();
                if p.ends_with("main/dep/dep.go") {
                    return Some(p);
                }
                if p.is_dir() {
                    if let Some(x) = walk(&p) {
                        return Some(x);
                    }
                }
            }
            None
        }
        walk(dir).unwrap()
    };
    std::fs::write(
        find(&worker),
        "package dep\nfunc Value() int { return 99 }\n",
    )
    .unwrap();
    for args in [vec!["test"], vec!["test", "--again", "timeouts"]] {
        let mut all = vec!["--manifest-path", manifest];
        all.extend(args);
        let out = run(root, &path, &all);
        assert!(!out.status.success(), "{all:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("source"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn go_worker_refresh_removes_residue_and_preserves_state() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/residue\n\ngo 1.20\n",
    )
    .unwrap();
    std::fs::write(
        root.join("value.go"),
        "package residue\nfunc Value() int { return 1 }\n",
    )
    .unwrap();
    std::fs::write(root.join("value_test.go"), "package residue\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value()!=1 { t.Fatal(\"bad\") } }\n").unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let path = std::env::var_os("PATH").unwrap();
    ok(run(root, &path, &["map"]));
    let repo = cargo_quicksilver::worktree::repo_of(root).unwrap();
    let workers = cargo_quicksilver::worktree::root_for(
        &repo,
        cargo_quicksilver::lang::Language::Go,
        &repo.prefix,
    );
    for name in ["main", "w01"] {
        cargo_quicksilver::worktree::ensure_clean_in(&repo, &workers, name, "HEAD").unwrap();
        let worker = workers.join(name);
        std::fs::create_dir_all(worker.join(".quicksilver/state")).unwrap();
        std::fs::write(worker.join(".quicksilver/state/sentinel"), "preserved").unwrap();
        std::fs::write(worker.join("stray_gen.go"), "this is invalid Go").unwrap();
    }
    for name in ["main", "w01"] {
        cargo_quicksilver::worktree::ensure_clean_in(&repo, &workers, name, "HEAD").unwrap();
    }
    for name in ["main", "w01"] {
        let worker = workers.join(name);
        assert!(!worker.join("stray_gen.go").exists());
        assert_eq!(
            std::fs::read_to_string(worker.join(".quicksilver/state/sentinel")).unwrap(),
            "preserved"
        );
    }
    ok(run(root, &path, &["map"]));
    ok(run(root, &path, &["list"]));
    let output = run(root, &path, &["run", "--limit", "1"]);
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn management_resolves_go_selectors_for_each_report() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let path = std::env::var_os("PATH").unwrap();
    std::fs::write(
        root.join("go.mod"),
        "module example.com/selectors\n\ngo 1.20\n",
    )
    .unwrap();
    for (dir, name) in [("internal/parser", "parser"), ("other", "other")] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("value.go"), format!("package {name}\nfunc Dead() int {{ return 2 }}\nfunc Pending() int {{ return 1 }}\nfunc Survivor(v int) int {{ if v > 10 {{ return 10 }}; return v }}\n")).unwrap();
        std::fs::write(root.join(dir).join("value_test.go"), format!("package {name}\nimport \"testing\"\nfunc TestValues(t *testing.T) {{ if Pending()!=1 || Survivor(5)!=5 {{ t.Fatal(\"wrong\") }} }}\n")).unwrap();
    }
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    ok(run(root, &path, &["map"]));
    for selector in ["./internal/parser", "parser", "./internal/..."] {
        for (command, name) in [("uncovered", "Dead"), ("pending", "Pending")] {
            let result = ok(run(root, &path, &["-p", selector, command]));
            let text = String::from_utf8_lossy(&result.stdout);
            assert!(
                text.contains(name) && text.contains("parser") && !text.contains("other"),
                "{text}"
            );
        }
    }
    for command in ["uncovered", "pending", "survivors"] {
        assert!(!run(root, &path, &["-p", "./missing", command])
            .status
            .success());
    }
    let file = root.join("internal/parser/value.go");
    let source = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        source.replace("if v > 10 { return 10 }; return v", "return 5"),
    )
    .unwrap();
    ok(run(root, &path, &["build"]));
    git(root, &["checkout", "--", "internal/parser/value.go"]);
    let report = root.join("report.json");
    ok(run(
        root,
        &path,
        &["--json", report.to_str().unwrap(), "test"],
    ));
    for selector in ["./internal/parser", "parser", "./internal/..."] {
        let result = ok(run(root, &path, &["-p", selector, "survivors"]));
        let text = String::from_utf8_lossy(&result.stdout);
        assert!(
            text.contains("Survivor") && text.contains("parser") && !text.contains("other"),
            "{text}"
        );
    }
}

#[test]
fn builtin_populated_schema_requires_all_sampled_baseline_tests_to_pass() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("go.mod"), "module example.com/gate\n\ngo 1.21\n").unwrap();
    std::fs::write(
        root.join("value.go"),
        "package gate\nfunc Value() bool { return true }\n",
    )
    .unwrap();
    std::fs::write(root.join("value_test.go"), "package gate\nimport (\"os\"; \"testing\")\nfunc TestValue(t *testing.T) { if !Value() { t.Fatal(\"wrong value\") } }\nfunc TestNoSchemaFile(t *testing.T) { if _, err := os.Stat(\"zz_qs_rt_quicksilver.go\"); err == nil { t.Fatal(\"schema changed package state\") } }\n").unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let path = std::env::var_os("PATH").unwrap();
    let result = run(root, &path, &["run"]);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success(), "{stderr}");
    assert!(
        stderr.contains("Go schema gate failed") && stderr.contains("TestNoSchemaFile"),
        "{stderr}"
    );
}
