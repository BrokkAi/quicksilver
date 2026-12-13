use cargo_quicksilver::lang::go::test_run::{classify_go_attempt, GoFrameParser, GoTestOutcome};
use std::{fs, process::Command};

#[test]
fn raw_go_test_framing_and_split_stream() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/spike\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("spike_test.go"),
        r#"package spike
import ("fmt"; "testing")
func TestFrame(t *testing.T) { fmt.Print("partial"); t.Run("sub", func(t *testing.T) {}) }
"#,
    )
    .unwrap();
    let bin = dir.path().join("testbin");
    let output = Command::new("go")
        .args(["test", "-c", "-vet=off", "-o"])
        .arg(&bin)
        .current_dir(dir.path())
        .env("GOWORK", "off")
        .env("GO111MODULE", "on")
        .env("GOFLAGS", "")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = Command::new(bin)
        .args([
            "-test.run=^TestFrame$",
            "-test.count=1",
            "-test.paniconexit0",
            "-test.v=test2json",
        ])
        .output()
        .unwrap();
    assert!(
        output
            .stdout
            .windows(b"\x16=== RUN   TestFrame".len())
            .any(|w| w == b"\x16=== RUN   TestFrame"),
        "{:?}",
        output.stdout
    );
    let mut parser = GoFrameParser::new("TestFrame");
    for chunk in output.stdout.chunks(3) {
        parser.push(chunk);
    }
    let evidence = parser.finish();
    assert_eq!(
        classify_go_attempt(output.status, &evidence),
        GoTestOutcome::Passed,
        "{evidence:?}: {:?}",
        output.stdout
    );
}

#[test]
fn toolchain_runner_and_runtime_recording() {
    use cargo_quicksilver::lang::go::{
        schema::{runtime_source, WorkerSnapshot},
        test_run::{compile_production, compile_test_binary, read_recorded_sites, run_test},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use std::{
        collections::{BTreeMap, BTreeSet},
        time::Duration,
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/recorder\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(dir.path().join("sample.go"), "package recorder\nfunc Value() int { if __qs_rt_active(12, 0) == 0 { return 2 }; return 1 }\n").unwrap();
    fs::write(dir.path().join("sample_test.go"), "package recorder\nimport \"testing\"\nfunc TestValue(t *testing.T) { if Value() != 1 { t.Fatal(\"bad\") } }\n").unwrap();
    let runtime = dir.path().join("zz_qs_rt_quicksilver.go");
    let mut snapshot = WorkerSnapshot::new(dir.path()).unwrap();
    snapshot.reserve_generated(&runtime).unwrap();
    fs::write(&runtime, runtime_source("recorder", 1).unwrap()).unwrap();
    let recording = dir.path().join("recording");
    fs::write(&recording, "").unwrap();
    let mut overrides = BTreeMap::new();
    overrides.insert("GO111MODULE".into(), "off".into());
    overrides.insert("GOFLAGS".into(), "-run=BAD".into());
    overrides.insert("QS_RECORD_SITES".into(), recording.as_os_str().into());
    let env =
        ResolvedGoEnv::resolve(dir.path(), dir.path(), WorkspaceMode::Module, &overrides).unwrap();
    let pkgs = env
        .load_packages(dir.path(), &[".".into()], &[], false, "readonly")
        .unwrap();
    assert!(pkgs
        .iter()
        .any(|p| p.import_path == "example.com/recorder" && p.test_go_files == ["sample_test.go"]));
    compile_production(&env, dir.path(), &[".".into()], dir.path()).unwrap();
    let binary = compile_test_binary(&env, dir.path(), ".", dir.path()).unwrap();
    let result = run_test(
        &binary,
        "TestValue",
        false,
        Duration::from_secs(10),
        &env,
        dir.path(),
    )
    .unwrap();
    assert_eq!(
        result.outcome,
        GoTestOutcome::Passed,
        "{:?}",
        result.diagnostic_tail
    );
    assert_eq!(
        read_recorded_sites(
            &fs::read_to_string(recording).unwrap(),
            &BTreeSet::from([12])
        )
        .unwrap(),
        BTreeSet::from([12])
    );
    assert!(read_recorded_sites("12\ninvalid\n", &BTreeSet::from([12])).is_err());
    assert!(read_recorded_sites("13\n", &BTreeSet::from([12])).is_err());
    drop(snapshot);
    assert!(!runtime.exists());
}

#[test]
fn framed_subtest_attributes_and_fake_output() {
    let mut parser = GoFrameParser::new("TestX");
    parser.push(b"--- PASS: TestX (0.0s)\n\x16=== RUN   TestX\n\x16=== ATTR  TestX key value\n\x16    --- PASS: TestX/sub (0.0s)\n\x16--- PASS: TestX (0.0s)\n\x16PASS\n");
    let e = parser.finish();
    assert!(e.saw_run && e.saw_pass && !e.malformed);
}

#[test]
fn helper_catalog_uses_selected_go_toolchain() {
    use cargo_quicksilver::lang::go::{
        helper::GoHelper,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/catalog\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("sample_test.go"),
        r#"package catalog
import t "testing"
func TestThing(x *t.T) {}
func TestMain(m *t.M) {}
func BenchmarkOnly(b *t.B) {}
type T = t.T
func TestAlias(x *T) {}
func Test1(x *t.T) {}
func Testǅ(x *t.T) {}
func Testlower(x *t.T) {}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("dot_test.go"),
        "package catalog\nimport . \"testing\"\nfunc TestDot(t *T) {}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("raw_test.go"),
        "package catalog\nimport `testing`\nfunc TestRaw(t *testing.T) {}\n",
    )
    .unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let source = "package catalog\r\nfunc (x *Box[T]) Method() int { return 3 }\r\n";
    let locations = helper
        .locate(source, "example.com/catalog::(*Box).Method")
        .unwrap();
    assert_eq!(locations.len(), 1);
    assert_eq!(&source[locations[0].body.clone()], "{ return 3 }");
    let response = serde_json::to_value(helper.catalog_tests(&serde_json::from_value(serde_json::json!({"cmd":"catalog-tests", "packages":[{"import_path":"example.com/catalog", "dir":dir.path(), "test_go_files":["sample_test.go", "dot_test.go", "raw_test.go"]}]})).unwrap()).unwrap()).unwrap();
    assert_eq!(
        response["tests"]["example.com/catalog"],
        serde_json::json!([
            "Test1",
            "TestAlias",
            "TestDot",
            "TestRaw",
            "TestThing",
            "Testǅ"
        ])
    );
}

#[test]
fn compiler_locations_and_local_replace_are_bounded() {
    use cargo_quicksilver::lang::go::{
        schema::parse_go_compiler_errors, toolchain::validate_replacements,
    };
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("go.mod"),
        "module example.com/x\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(root.path().join("x.go"), "package x\nvar café = 1\n").unwrap();
    let errors = parse_go_compiler_errors(
        root.path(),
        "./x.go:2:5: broken\nx.go:2: no column\n../outside.go:1:1: ignored\n",
    )
    .unwrap();
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].path, std::path::Path::new("x.go"));
    assert!(errors.iter().all(|e| e.end > e.start));
    fs::write(
        root.path().join("go.mod"),
        format!(
            "module example.com/x\nreplace example.com/y => {}\n",
            external.path().display()
        ),
    )
    .unwrap();
    assert!(validate_replacements(root.path(), root.path()).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(external.path(), root.path().join("linked")).unwrap();
        fs::write(
            root.path().join("go.mod"),
            "module example.com/x\nreplace example.com/y => ./linked\n",
        )
        .unwrap();
        assert!(validate_replacements(root.path(), root.path()).is_err());
    }
}

#[test]
fn helper_scan_and_render_against_go() {
    use cargo_quicksilver::lang::go::{
        helper::GoHelper,
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/render\n\ngo 1.21\n",
    )
    .unwrap();
    let source = "package sample\r\nfunc Add(x int) int { return x + 1 }\r\nfunc rescue() { _ = (recover)() }\r\ntype Box[T any] struct{}\r\nfunc (b *Box[T]) Method() {}\r\n";
    fs::write(dir.path().join("sample.go"), source).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let scan = serde_json::to_value(helper.scan(&serde_json::from_value(serde_json::json!({"cmd":"scan","workspace_root":dir.path(),"packages":[{"import_path":"example.com/render","dir":dir.path(),"go_files":["sample.go"]}]})).unwrap()).unwrap()).unwrap();
    let functions = scan["functions"].as_array().unwrap();
    assert_eq!(functions.len(), 2, "{scan}");
    let f = &functions[0];
    assert_eq!(scan["dropped"].as_array().unwrap().len(), 1);
    let site = serde_json::json!({"site_id": 11, "slot":0,"fqn": f["fqn"],"body_start_byte":f["body_start_byte"],"body_end_byte":f["body_end_byte"],"identity_variant":1,"variants":[{"index":0,"mutant_id":"mut","kind":"edited","body":"{ return x + 2 }"}]});
    let rendered = serde_json::to_value(helper.render_file_schema(&serde_json::from_value(serde_json::json!({"cmd":"render-file-schema", "workspace_root":dir.path(), "rel_path":"sample.go","clean_sha256":format!("{:x}", Sha256::digest(source.as_bytes())),"sites":[site]})).unwrap()).unwrap()).unwrap();
    let patched = rendered["patched_source"].as_str().unwrap();
    fs::write(dir.path().join("sample.go"), patched).unwrap();
    fs::write(
        dir.path().join("zz_qs_rt_quicksilver.go"),
        runtime_source("sample", 1).unwrap(),
    )
    .unwrap();
    fs::write(dir.path().join("sample_test.go"), "package sample\nimport \"testing\"\nfunc TestAdd(t *testing.T) { if Add(1)!=3 { t.Fatal(Add(1)) } }\n").unwrap();
    let out = Command::new("go")
        .args(["test", "-vet=off", "."])
        .env("QS_MUTANT", "11:0")
        .env("GOWORK", "off")
        .env("GOFLAGS", "")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn isolation_keeps_identity_sites_and_reports_interaction() {
    use cargo_quicksilver::lang::go::schema::{isolate_go_schema, IsolationSite, IsolationVariant};
    let mk = |site_id, name: &str, id: Option<&str>| IsolationSite {
        site_id,
        package: "p".into(),
        path: name.into(),
        slot: 42,
        variants: id
            .map(|id| {
                vec![IsolationVariant {
                    mutant_id: id.into(),
                    call: 0..1,
                    helper: 2..3,
                }]
            })
            .unwrap_or_default(),
    };
    let sites = vec![
        mk(1, "good.go", None),
        mk(2, "bad.go", None),
        mk(3, "a.go", Some("A")),
        mk(4, "b.go", Some("B")),
        mk(5, "c.go", Some("bad")),
    ];
    let outcome = isolate_go_schema(&sites, |sites| {
        let identity_ok = !sites.iter().any(|s| s.site_id == 2);
        let names: Vec<_> = sites
            .iter()
            .flat_map(|s| s.variants.iter().map(|v| v.mutant_id.as_str()))
            .collect();
        Ok(identity_ok
            && !names.contains(&"bad")
            && !(names.contains(&"A") && names.contains(&"B")))
    })
    .unwrap();
    assert_eq!(outcome.dropped_sites, vec![2]);
    assert_eq!(outcome.unviable, vec!["bad"]);
    assert_eq!(outcome.interactions, vec![vec!["A", "B"]]);
    assert_eq!(outcome.sites[0].site_id, 1);
    assert!(outcome.sites[0].variants.is_empty());
    assert_eq!(
        outcome.sites.iter().map(|s| s.slot).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
}

#[test]
fn embed_probe_restores_generated_runtime_on_conflict() {
    use cargo_quicksilver::lang::go::{
        schema::{verify_embed_compatibility, EmbedProbe},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/embeds\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("sample.go"),
        "package embeds\nimport \"embed\"\n//go:embed *.go\nvar Files embed.FS\n",
    )
    .unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let path = dir.path().join("zz_qs_rt_quicksilver.go");
    let generated = [(&*path, "embeds", 1)];
    let patterns = vec![".".to_owned()];
    let probe = EmbedProbe {
        dir: dir.path(),
        patterns: &patterns,
        tags: &[],
        race: false,
        mod_mode: "readonly",
        generated: &generated,
        mutated: &[],
    };
    assert!(verify_embed_compatibility(&env, &probe).is_err());
    assert!(!path.exists());
}

#[test]
fn generic_builtin_result_helper_compiles() {
    use cargo_quicksilver::lang::go::{
        helper::GoHelper,
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/generic\n\ngo 1.21\n",
    )
    .unwrap();
    let source = "package generic\nimport \"time\"\nfunc zero() time.Time { return time.Time{} }\nfunc F[T any](time int, _ T) (time.Time, error) { return zero(), nil }\n";
    fs::write(dir.path().join("sample.go"), source).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let scan = serde_json::to_value(helper.scan(&serde_json::from_value(serde_json::json!({"cmd":"scan","workspace_root":dir.path(),"packages":[{"import_path":"example.com/generic","dir":dir.path(),"go_files":["sample.go"]}]})).unwrap()).unwrap()).unwrap();
    let f = scan["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["fqn"] == "example.com/generic::F")
        .unwrap();
    let site = serde_json::json!({"site_id":12,"slot":0,"fqn":f["fqn"],"body_start_byte":f["body_start_byte"],"body_end_byte":f["body_end_byte"],"identity_variant":1,"variants":[{"index":0,"mutant_id":"builtin","kind":"builtin_result"}]});
    let render = serde_json::to_value(helper.render_file_schema(&serde_json::from_value(serde_json::json!({"cmd":"render-file-schema","workspace_root":dir.path(),"rel_path":"sample.go","clean_sha256":format!("{:x}",Sha256::digest(source)),"sites":[site]})).unwrap()).unwrap()).unwrap();
    fs::write(
        dir.path().join("sample.go"),
        render["patched_source"].as_str().unwrap(),
    )
    .unwrap();
    fs::write(
        dir.path().join("zz_qs_rt_quicksilver.go"),
        runtime_source("generic", 1).unwrap(),
    )
    .unwrap();
    fs::write(dir.path().join("sample_test.go"), "package generic\nimport \"testing\"\nfunc TestF(t *testing.T) { v,e:=F[int](0, 1); if !v.IsZero() || e!=nil { t.Fatal(v,e) } }\n").unwrap();
    let out = Command::new("go")
        .args(["test", "-vet=off", "."])
        .env("QS_MUTANT", "12:0")
        .env("GOWORK", "off")
        .env("GOFLAGS", "")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    fs::remove_file(dir.path().join("zz_qs_rt_quicksilver.go")).unwrap();
    let start = f["body_start_byte"].as_u64().unwrap() as usize;
    let end = f["body_end_byte"].as_u64().unwrap() as usize;
    fs::write(
        dir.path().join("sample.go"),
        format!(
            "{}{{ return zero(), nil }}{}",
            &source[..start],
            &source[end..]
        ),
    )
    .unwrap();
    let physical = Command::new("go")
        .args(["test", "-vet=off", "."])
        .env_remove("QS_MUTANT")
        .env("GOWORK", "off")
        .env("GOFLAGS", "")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.success(),
        physical.status.success(),
        "{}",
        String::from_utf8_lossy(&physical.stderr)
    );
}

#[test]
fn physical_compile_rejects_lost_import_and_restores() {
    use cargo_quicksilver::lang::go::{
        schema::verify_physical_variant,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/importcheck\n\ngo 1.21\n",
    )
    .unwrap();
    let source = "package sample\nimport \"fmt\"\nfunc F() string { return fmt.Sprint(1) }\n";
    fs::write(dir.path().join("sample.go"), source).unwrap();
    assert!(Command::new("git")
        .args(["add", "sample.go"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let edited = b"package sample\nimport \"fmt\"\nfunc F() string { return \"x\" }\n".to_vec();
    let ok = verify_physical_variant(
        &env,
        dir.path(),
        ".",
        &[("sample.go".into(), edited)],
        dir.path(),
    )
    .unwrap();
    assert!(!ok);
    let shadowed = b"package sample\nimport \"fmt\"\ntype localFormatter struct{}\nfunc (localFormatter) Sprint(_ int) string { return \"\" }\nfunc F() string { fmt := localFormatter{}; return fmt.Sprint(1) }\n".to_vec();
    assert!(!verify_physical_variant(
        &env,
        dir.path(),
        ".",
        &[("sample.go".into(), shadowed)],
        dir.path()
    )
    .unwrap());
    assert_eq!(
        fs::read_to_string(dir.path().join("sample.go")).unwrap(),
        source
    );
}

#[test]
fn helper_callers_ignore_comments_strings_and_own_body() {
    use cargo_quicksilver::lang::go::{
        helper::GoHelper,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/callers\n\ngo 1.21\n",
    )
    .unwrap();
    let own = "package callers\nfunc Needle() { Needle() }\n";
    fs::write(dir.path().join("one.go"), own).unwrap();
    fs::write(
        dir.path().join("other.go"),
        "package callers\n// Needle\nvar s = \"Needle\"\n",
    )
    .unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let candidates = serde_json::json!([{"name":"Needle","fqn":"pkg::Needle","rel_path":"one.go","fn_start_byte":16,"fn_end_byte":own.len()}]);
    let req = serde_json::json!({"workspace_root":dir.path(),"files":["one.go","other.go"],"candidates":candidates});
    let mut rpc = req.clone();
    rpc["cmd"] = "callers".into();
    let response = serde_json::to_value(
        helper
            .callers(&serde_json::from_value(rpc.clone()).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(response["callers"].get("pkg::Needle").is_none());
    fs::write(
        dir.path().join("other.go"),
        "package callers\nfunc Use() { Needle() }\n",
    )
    .unwrap();
    let mut rpc = req.clone();
    rpc["cmd"] = "callers".into();
    let response = serde_json::to_value(
        helper
            .callers(&serde_json::from_value(rpc.clone()).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        response["callers"]["pkg::Needle"],
        serde_json::json!(["other.go"])
    );
}

#[cfg(unix)]
#[test]
fn timeout_kills_go_test_child_process_group() {
    use cargo_quicksilver::lang::go::{
        test_run::{compile_test_binary, run_test, GoTestOutcome},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/timeout\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("sample_test.go"),
        r#"package timeout
import ("os/exec"; "testing"; "time")
func TestHang(t *testing.T) {
 c := exec.Command("sh", "-c", "sleep 1; echo leaked > leaked")
 if err := c.Start(); err != nil { t.Fatal(err) }
 time.Sleep(10*time.Second)
}
"#,
    )
    .unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let bin = compile_test_binary(&env, dir.path(), ".", dir.path()).unwrap();
    let outcome = run_test(
        &bin,
        "TestHang",
        false,
        Duration::from_millis(250),
        &env,
        dir.path(),
    )
    .unwrap();
    assert_eq!(outcome.outcome, GoTestOutcome::Timeout);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(
        !dir.path().join("leaked").exists(),
        "child survived timeout"
    );
}

#[test]
fn typed_helper_flags_only_edits_that_risk_import_usage() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/flags\n\ngo 1.21\n",
    )
    .unwrap();
    let source = "package flags\nimport \"fmt\"\ntype localFormatter struct{}\nfunc (localFormatter) Sprint(_ int) string { return \"\" }\nfunc F() string { return fmt.Sprint(1) }\nfunc G() int { return 1 }\n";
    fs::write(dir.path().join("flags.go"), source).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let pkg = GoHelperPackage {
        import_path: "example.com/flags".into(),
        dir: dir.path().into(),
        go_files: vec!["flags.go".into()],
        ..Default::default()
    };
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![pkg],
            ..Default::default()
        })
        .unwrap();
    let find = |suffix: &str| {
        scan.functions
            .iter()
            .find(|f| f.fqn.ends_with(suffix))
            .unwrap()
    };
    let site = |f: &cargo_quicksilver::lang::go::helper::ScannedGoFn, body: &str| GoSiteRequest {
        site_id: 1,
        slot: 0,
        fqn: f.fqn.clone(),
        body_start_byte: f.body_start_byte,
        body_end_byte: f.body_end_byte,
        identity_variant: Some(2),
        variants: vec![GoVariantRequest {
            index: 0,
            mutant_id: "x".into(),
            kind: "edited".into(),
            body: body.into(),
            ..Default::default()
        }],
    };
    let render = |s| {
        helper
            .render_file_schema(&RenderSchemaRequest {
                workspace_root: dir.path().into(),
                rel_path: "flags.go".into(),
                clean_sha256: format!("{:x}", Sha256::digest(source)),
                sites: vec![s],
                ..Default::default()
            })
            .unwrap()
    };
    assert_eq!(
        render(site(find("::F"), "{ return fmt.Sprint(2) }"))
            .needs_physical_compile_check
            .len(),
        0
    );
    assert_eq!(
        render(site(find("::G"), "{ return 2 }"))
            .needs_physical_compile_check
            .len(),
        0
    );
    assert_eq!(
        render(site(find("::F"), "{ return \"removed\" }"))
            .needs_physical_compile_check
            .len(),
        1
    );
    assert_eq!(
        render(site(
            find("::F"),
            "{ fmt := localFormatter{}; return fmt.Sprint(2) }"
        ))
        .needs_physical_compile_check
        .len(),
        1
    );
}

#[test]
fn differential_multiple_files_generics_receivers_and_named_returns() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/diff\n\ngo 1.21\n",
    )
    .unwrap();
    let a = r#"package diff
type Calc struct{}
type Box[T any] struct { v T }
type Pair[A, B any] struct { a A; b B }
func (Calc) check(xs []int) (int,error) { return len(xs), nil }
func (c *Calc) Sum(xs ...int) (total int, err error) {
 n, err := c.check(xs)
 if err != nil { return }
loop:
 for i := 0; i < n; i++ { if xs[i] < 0 { break loop }; total += xs[i] }
 return
}
func Map[T any, U any](x T, f func(T) U) U { return f(x) }
"#;
    let b = r#"package diff
func Doub(a, b int, _ string) int { return a+b }
func Unnamed(int) int { return 1 }
func (Calc) Value(x int) int { return x+1 }
func (b *Box[U]) Ptr() int { return 1 }
func (b Pair[X, Y]) Val() int { return 2 }
"#;
    let test = r#"package diff
import "testing"
func TestValues(t *testing.T) {
 c:=Calc{}
 if n,_:=c.Sum(1,2); n!=3 { t.Fatal("sum",n) }
 if got:=Map(4,func(v int) int { return v*2 }); got!=8 { t.Fatal("map",got) }
 if got:=Doub(1,2,""); got!=3 { t.Fatal("doub",got) }
 if got:=Unnamed(7); got!=1 { t.Fatal("unnamed",got) }
 if got:=c.Value(3); got!=4 { t.Fatal("value",got) }
 if got:=(&Box[int]{}).Ptr(); got!=1 { t.Fatal("ptr",got) }
 if got:=(Pair[int,string]{}).Val(); got!=2 { t.Fatal("val",got) }
}
"#;
    fs::write(dir.path().join("a.go"), a).unwrap();
    fs::write(dir.path().join("b.go"), b).unwrap();
    fs::write(dir.path().join("diff_test.go"), test).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/diff".into(),
                dir: dir.path().into(),
                go_files: vec!["a.go".into(), "b.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    let cases=[("::(*Calc).Sum", "{ n, err := c.check(xs); if err != nil { return }; loop: for i:=0;i<n;i++ { if xs[i]<0 { break loop }; total += 2*xs[i] }; return }"),("::Map","{ var result U; return result }"),("::Doub","{ return a-b }"),("::Unnamed","{ return 2 }"),("::(Calc).Value","{ return x+2 }"), ("::(*Box).Ptr", "{ return 0 }"), ("::(Pair).Val", "{ return 0 }")];
    let mut files = std::collections::BTreeMap::new();
    files.insert("a.go", a);
    files.insert("b.go", b);
    let mut sites: Vec<(String, GoSiteRequest, String)> = Vec::new();
    for (slot, (name, body)) in cases.iter().enumerate() {
        let f = scan
            .functions
            .iter()
            .find(|f| f.fqn.ends_with(name))
            .unwrap_or_else(|| panic!("missing {name}: {:?}", scan.functions));
        sites.push((
            f.rel_path.to_string_lossy().into_owned(),
            GoSiteRequest {
                site_id: (slot + 1) as u32,
                slot,
                fqn: f.fqn.clone(),
                body_start_byte: f.body_start_byte,
                body_end_byte: f.body_end_byte,
                identity_variant: Some(1),
                variants: vec![GoVariantRequest {
                    index: 0,
                    mutant_id: format!("m{slot}"),
                    kind: "edited".into(),
                    body: (*body).into(),
                    ..Default::default()
                }],
            },
            (*body).into(),
        ));
    }
    let ptr = sites
        .iter_mut()
        .find(|(_, site, _)| site.fqn.ends_with("::(*Box).Ptr"))
        .unwrap();
    ptr.1.identity_variant = Some(2);
    ptr.1.variants.push(GoVariantRequest {
        index: 1,
        mutant_id: "builtin".into(),
        kind: "builtin_result".into(),
        ..Default::default()
    });
    let mut patched = std::collections::BTreeMap::new();
    for (path, source) in &files {
        let req = RenderSchemaRequest {
            workspace_root: dir.path().into(),
            rel_path: (*path).into(),
            clean_sha256: format!("{:x}", Sha256::digest(source.as_bytes())),
            package_files: vec![dir.path().join("a.go"), dir.path().join("b.go")],
            sites: sites
                .iter()
                .filter(|(p, _, _)| p == path)
                .map(|(_, s, _)| s.clone())
                .collect(),
            ..Default::default()
        };
        let result = helper.render_file_schema(&req).unwrap();
        assert!(
            result.rejected_variants.is_empty(),
            "{:?}",
            result.rejected_variants
        );
        patched.insert(*path, result.patched_source);
    }
    let runtime = dir.path().join("zz_qs_rt_quicksilver.go");
    let run = |mutation: Option<String>| {
        let mut cmd = Command::new("go");
        cmd.args(["test", "-vet=off", "-count=1", "."])
            .current_dir(dir.path())
            .env("GOWORK", "off")
            .env("GOFLAGS", "");
        if let Some(mutation) = mutation {
            cmd.env("QS_MUTANT", mutation);
        } else {
            cmd.env_remove("QS_MUTANT");
        }
        cmd.output().unwrap()
    };
    for (name, source) in &patched {
        fs::write(dir.path().join(name), source).unwrap();
    }
    fs::write(&runtime, runtime_source("diff", 7).unwrap()).unwrap();
    let recording = dir.path().join("recorded");
    fs::write(&recording, "").unwrap();
    let record_run = Command::new("go")
        .args(["test", "-vet=off", "-count=1", "."])
        .current_dir(dir.path())
        .env("GOWORK", "off")
        .env("GOFLAGS", "")
        .env_remove("QS_MUTANT")
        .env("QS_RECORD_SITES", &recording)
        .output()
        .unwrap();
    assert!(
        record_run.status.success(),
        "{} {}",
        String::from_utf8_lossy(&record_run.stdout),
        String::from_utf8_lossy(&record_run.stderr)
    );
    let recorded: std::collections::BTreeSet<_> = fs::read_to_string(&recording)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        recorded,
        ["1", "2", "3", "4", "5", "6", "7"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    let builtin = run(Some("6:1".into()));
    assert!(
        !builtin.status.success(),
        "builtin mutation should change Ptr"
    );
    assert!(String::from_utf8_lossy(&builtin.stdout).contains("--- FAIL: TestValues"));
    fs::remove_file(&runtime).unwrap();
    for (path, site, body) in &sites {
        for (name, source) in &patched {
            fs::write(dir.path().join(name), source).unwrap();
        }
        fs::write(&runtime, runtime_source("diff", 7).unwrap()).unwrap();
        let schema = run(Some(format!("{}:0", site.site_id)));
        fs::remove_file(&runtime).unwrap();
        for (name, source) in &files {
            fs::write(dir.path().join(name), source).unwrap();
        }
        let original = files[path.as_str()];
        let physical = format!(
            "{}{}{}",
            &original[..site.body_start_byte],
            body,
            &original[site.body_end_byte..]
        );
        fs::write(dir.path().join(path), physical).unwrap();
        let physical = run(None);
        assert_eq!(
            schema.status.success(),
            physical.status.success(),
            "{}: schema={} {}, physical={} {}",
            site.fqn,
            String::from_utf8_lossy(&schema.stdout),
            String::from_utf8_lossy(&schema.stderr),
            String::from_utf8_lossy(&physical.stdout),
            String::from_utf8_lossy(&physical.stderr)
        );
        assert!(
            !physical.status.success(),
            "fixture must observe the mutation: {}",
            site.fqn
        );
        assert!(
            String::from_utf8_lossy(&schema.stdout).contains("--- FAIL: TestValues"),
            "schema must run its test: {} {}",
            String::from_utf8_lossy(&schema.stdout),
            String::from_utf8_lossy(&schema.stderr)
        );
        assert!(
            String::from_utf8_lossy(&physical.stdout).contains("--- FAIL: TestValues"),
            "physical replacement must run its test: {} {}",
            String::from_utf8_lossy(&physical.stdout),
            String::from_utf8_lossy(&physical.stderr)
        );
    }
}

#[test]
fn cross_file_generic_receivers_with_unavailable_constraints_are_dropped() {
    use cargo_quicksilver::lang::go::{
        helper::{GoHelper, GoHelperPackage, ScanRequest},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/box\n\ngo 1.21\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("constraints")).unwrap();
    fs::write(
        dir.path().join("constraints/c.go"),
        "package constraints\ntype Ordered interface { ~int | ~string }\n",
    )
    .unwrap();
    fs::write(dir.path().join("box.go"),"package box\nimport c \"example.com/box/constraints\"\ntype Box[T c.Ordered] struct { V T }\n").unwrap();
    fs::write(dir.path().join("methods.go"),"package box\nfunc (b *Box[U]) Ptr() U { return b.V }\nfunc (b Box[_]) Value() int { return 1 }\n").unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let response = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/box".into(),
                dir: dir.path().into(),
                go_files: vec!["box.go".into(), "methods.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(response
        .dropped
        .iter()
        .any(|d| d.reason == "generic receiver constraint requires unimported package"));
    assert!(response
        .dropped
        .iter()
        .any(|d| d.reason == "blank type parameter"));
    let output = Command::new("go")
        .args(["test", "-vet=off", "."])
        .current_dir(dir.path())
        .env("GOWORK", "off")
        .env("GOFLAGS", "")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn identity_clone_exposes_recover_frame_and_allocation_cost() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/recover\n\ngo 1.21\n",
    )
    .unwrap();
    let source="package recovercase\nvar Recovered bool\nfunc rescue() { if (recover)() != nil { Recovered = true } }\nfunc bare() { _ = recover() }\nfunc Run() { defer rescue(); panic(\"x\") }\nfunc Add(x int) int { return x+1 }\n";
    fs::write(dir.path().join("r.go"), source).unwrap();
    fs::write(dir.path().join("r_test.go"),"package recovercase\nimport \"testing\"\nfunc TestRecovered(t *testing.T) { Recovered=false; Run(); if !Recovered { t.Fatal(\"not recovered\") } }\nfunc TestAlloc(t *testing.T) { if n:=testing.AllocsPerRun(100,func(){ _ = Add(4) }); n != 0 { t.Fatalf(\"allocs %v\",n) } }\n").unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let production_helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let helper = GoHelper::ensure_for_tests(dir.path(), &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/recover".into(),
                dir: dir.path().into(),
                go_files: vec!["r.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(scan
        .dropped
        .iter()
        .any(|f| f.fqn.ends_with("::rescue") && f.reason.contains("recover")));
    assert!(scan
        .dropped
        .iter()
        .any(|f| f.fqn.ends_with("::bare") && f.reason.contains("recover")));
    let locations = helper.locate_all(source).unwrap();
    let rescue = locations.iter().find(|f| f.name == "rescue").unwrap();
    let add = locations.iter().find(|f| f.name == "Add").unwrap();
    let req = RenderSchemaRequest {
        workspace_root: dir.path().into(),
        rel_path: "r.go".into(),
        clean_sha256: format!("{:x}", Sha256::digest(source)),
        allow_recover_for_test: true,
        sites: vec![
            GoSiteRequest {
                site_id: 1,
                slot: 0,
                fqn: "example.com/recover::rescue".into(),
                body_start_byte: rescue.body.start,
                body_end_byte: rescue.body.end,
                identity_variant: Some(1),
                variants: vec![GoVariantRequest {
                    index: 0,
                    mutant_id: "identity".into(),
                    kind: "identity_clone".into(),
                    ..Default::default()
                }],
            },
            GoSiteRequest {
                site_id: 2,
                slot: 1,
                fqn: "example.com/recover::Add".into(),
                body_start_byte: add.body.start,
                body_end_byte: add.body.end,
                identity_variant: Some(0),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    assert!(production_helper.render_file_schema(&req).is_err());
    let rendered = helper.render_file_schema(&req).unwrap();
    let run = |test: &str, mutant: Option<&str>| {
        let mut cmd = Command::new("go");
        cmd.args(["test", "-vet=off", "-count=1", "-run", test, "."])
            .current_dir(dir.path())
            .env("GOFLAGS", "")
            .env("GOWORK", "off");
        if let Some(value) = mutant {
            cmd.env("QS_MUTANT", value);
        } else {
            cmd.env_remove("QS_MUTANT");
        }
        cmd.output().unwrap()
    };
    let physical = run("^TestRecovered$", None);
    assert!(
        physical.status.success(),
        "{}",
        String::from_utf8_lossy(&physical.stderr)
    );
    assert!(run("^TestAlloc$", None).status.success());
    fs::write(dir.path().join("r.go"), rendered.patched_source).unwrap();
    fs::write(
        dir.path().join("zz_qs_rt_quicksilver.go"),
        runtime_source("recovercase", 2).unwrap(),
    )
    .unwrap();
    assert!(run("^TestRecovered$", None).status.success());
    let negative = run("^TestRecovered$", Some("1:0"));
    assert!(!negative.status.success());
    assert!(
        String::from_utf8_lossy(&negative.stdout).contains("panic: x"),
        "{}",
        String::from_utf8_lossy(&negative.stdout)
    );
    assert!(run("^TestAlloc$", None).status.success());
}

#[test]
fn runner_distinguishes_skip_silent_main_fake_pass_and_failing_main() {
    use cargo_quicksilver::lang::go::{
        test_run::{compile_test_binary, run_test, GoTestOutcome},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/runner\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(dir.path().join("r_test.go"),r#"package runner
import ("fmt"; "os"; "testing")
func TestMain(m *testing.M) { if os.Getenv("SILENT")=="1" {return}; if os.Getenv("FAILMAIN")=="1" {os.Exit(1)}; os.Exit(m.Run()) }
func TestGood(t *testing.T) {t.Attr("key", "value")}
func TestSkip(t *testing.T) {t.Skip("skip")}
func TestFake(t *testing.T) {fmt.Println("--- PASS: TestFake (0.00s)"); os.Exit(0)}
"#).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let binary = compile_test_binary(&env, dir.path(), ".", dir.path()).unwrap();
    let run = |env: &ResolvedGoEnv, name| {
        run_test(
            &binary,
            name,
            false,
            Duration::from_secs(3),
            env,
            dir.path(),
        )
        .unwrap()
        .outcome
    };
    assert_eq!(run(&env, "TestGood"), GoTestOutcome::Passed);
    assert_eq!(run(&env, "TestSkip"), GoTestOutcome::Skipped);
    assert!(matches!(run(&env, "TestFake"), GoTestOutcome::Crash { .. }));
    let mut silent = env.clone();
    silent.env.insert("SILENT".into(), "1".into());
    assert!(matches!(
        run(&silent, "TestGood"),
        GoTestOutcome::HarnessFault { .. }
    ));
    let mut failing = env.clone();
    failing.env.insert("FAILMAIN".into(), "1".into());
    assert_eq!(run(&failing, "TestGood"), GoTestOutcome::Failed);
}

#[test]
fn race_recorder_child_process_and_fatal_error() {
    use cargo_quicksilver::lang::go::{
        schema::runtime_source,
        test_run::{run_test, GoTestOutcome},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/race\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("zz_qs_rt_quicksilver.go"),
        runtime_source("racecase", 1).unwrap(),
    )
    .unwrap();
    fs::write(dir.path().join("r_test.go"),r#"package racecase
import ("os";"os/exec";"sync";"testing")
func TestHit(t *testing.T) {
 defer func(){ _=recover() }()
 var wg sync.WaitGroup
 for i:=0; i<64; i++ { wg.Add(1); go func(){ defer wg.Done(); __qs_rt_active(7,0) }() }
 wg.Wait()
 if os.Getenv("GO_CHILD") == "" { c:=exec.Command(os.Args[0],"-test.run=^TestHit$"); c.Env=append(os.Environ(),"GO_CHILD=1"); out,e:=c.CombinedOutput(); if e!=nil {t.Fatalf("child: %v %s",e,out)} }
}
"#).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let binary = dir.path().join("race.test");
    let out = env
        .command(dir.path())
        .args(["test", "-race", "-c", "-vet=off", "-o"])
        .arg(&binary)
        .arg(".")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let record = dir.path().join("record");
    fs::write(&record, "").unwrap();
    let mut run_env = env.clone();
    run_env
        .env
        .insert("QS_RECORD_SITES".into(), record.as_os_str().into());
    let result = run_test(
        &binary,
        "TestHit",
        false,
        Duration::from_secs(10),
        &run_env,
        dir.path(),
    )
    .unwrap();
    assert_eq!(
        result.outcome,
        GoTestOutcome::Passed,
        "{}",
        String::from_utf8_lossy(&result.diagnostic_tail)
    );
    let records = fs::read_to_string(record).unwrap();
    assert_eq!(records.lines().collect::<Vec<_>>(), vec!["7", "7"]);
    let mut broken = env;
    broken
        .env
        .insert("QS_RECORD_SITES".into(), dir.path().as_os_str().to_owned());
    let result = run_test(
        &binary,
        "TestHit",
        false,
        Duration::from_secs(10),
        &broken,
        dir.path(),
    )
    .unwrap();
    assert!(
        matches!(result.outcome, GoTestOutcome::HarnessFault { .. }),
        "{:?}",
        result
    );
    assert!(String::from_utf8_lossy(&result.diagnostic_tail).contains("__qs_rt_fatal:"));
    let status = Command::new(&binary)
        .args(["-test.run=^TestHit$", "-test.v=test2json"])
        .current_dir(dir.path())
        .env_clear()
        .envs(&broken.env)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(99));
}

#[test]
fn colliding_go_default_test_binary_names_are_distinct() {
    use cargo_quicksilver::lang::go::{
        test_run::compile_test_binary,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/foo\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(dir.path().join("x.go"), "package foo\nfunc X() {}\n").unwrap();
    fs::write(
        dir.path().join("x_test.go"),
        "package foo\nimport \"testing\"\nfunc TestRoot(t *testing.T) {}\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("v2")).unwrap();
    fs::write(dir.path().join("v2/x.go"), "package foo\nfunc X() {}\n").unwrap();
    fs::write(
        dir.path().join("v2/x_test.go"),
        "package foo\nimport \"testing\"\nfunc TestV2(t *testing.T) {}\n",
    )
    .unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let root = compile_test_binary(&env, dir.path(), "example.com/foo", dir.path()).unwrap();
    let second = compile_test_binary(&env, dir.path(), "example.com/foo/v2", dir.path()).unwrap();
    assert_ne!(root, second);
    assert!(root.is_file() && second.is_file());
    assert!(Command::new(root)
        .arg("-test.run=^TestRoot$")
        .status()
        .unwrap()
        .success());
    assert!(Command::new(second)
        .arg("-test.run=^TestV2$")
        .status()
        .unwrap()
        .success());
}

#[cfg(unix)]
#[test]
fn recorder_closes_fds_across_instrumented_packages() {
    use cargo_quicksilver::lang::go::{
        schema::runtime_source,
        test_run::compile_test_binary,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/fds\n\ngo 1.21\n",
    )
    .unwrap();
    let mut imports = String::new();
    let mut calls = String::new();
    for i in 0..40 {
        let name = format!("p{i:02}");
        let sub = dir.path().join(&name);
        fs::create_dir(&sub).unwrap();
        fs::write(
            sub.join("zz_qs_rt_quicksilver.go"),
            runtime_source(&name, 1).unwrap(),
        )
        .unwrap();
        fs::write(
            sub.join("p.go"),
            format!(
                "package {name}\nfunc Hit() {{ __qs_rt_active({},0) }}\n",
                i + 1
            ),
        )
        .unwrap();
        imports.push_str(&format!("{name} \"example.com/fds/{name}\"\n"));
        calls.push_str(&format!("{name}.Hit()\n"));
    }
    fs::write(dir.path().join("f_test.go"),format!("package fds\nimport (\n\"testing\"\n{imports})\nfunc TestAll(t *testing.T) {{\n{calls}}}\n")).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let binary = compile_test_binary(&env, dir.path(), ".", dir.path()).unwrap();
    let record = dir.path().join("record");
    fs::write(&record, "").unwrap();
    let result = Command::new("sh")
        .args(["-c", "ulimit -n 24; exec \"$1\" -test.run=^TestAll$", "sh"])
        .arg(binary)
        .env("QS_RECORD_SITES", &record)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(record).unwrap().lines().count(), 40);
}

#[test]
fn isolation_finds_real_go_global_initializer_cycle() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        schema::{isolate_go_schema, runtime_source, IsolationSite, IsolationVariant},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/initcycle\n\ngo 1.21\n",
    )
    .unwrap();
    let source="package initcycle\nvar A = f()\nvar B = g()\nfunc f() int { return 1 }\nfunc g() int { return 2 }\nfunc good() int { return 3 }\nfunc broken() int { return 4 }\n";
    let path = dir.path().join("i.go");
    fs::write(&path, source).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/initcycle".into(),
                dir: dir.path().into(),
                go_files: vec!["i.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(
        scan.functions
            .iter()
            .find(|f| f.fqn.ends_with("::f"))
            .unwrap()
            .var_init_reachable
    );
    let variants = |names: &[&str]| {
        names
            .iter()
            .map(|n| IsolationVariant {
                mutant_id: (*n).into(),
                call: 0..0,
                helper: 0..0,
            })
            .collect()
    };
    let sites = vec![
        IsolationSite {
            site_id: 1,
            package: "p".into(),
            path: "i.go".into(),
            slot: 0,
            variants: variants(&["A", "bad"]),
        },
        IsolationSite {
            site_id: 2,
            package: "p".into(),
            path: "i.go".into(),
            slot: 1,
            variants: variants(&["B"]),
        },
        IsolationSite {
            site_id: 3,
            package: "p".into(),
            path: "i.go".into(),
            slot: 2,
            variants: vec![],
        },
        IsolationSite {
            site_id: 4,
            package: "p".into(),
            path: "i.go".into(),
            slot: 3,
            variants: vec![],
        },
    ];
    let runtime = dir.path().join("zz_qs_rt_quicksilver.go");
    fs::write(&runtime, runtime_source("initcycle", 4).unwrap()).unwrap();
    let result = isolate_go_schema(&sites, |selected| {
        fs::write(&path, source)?;
        let mut requests = Vec::new();
        for site in selected {
            let name = match site.site_id {
                1 => "::f",
                2 => "::g",
                3 => "::good",
                _ => "::broken",
            };
            let f = scan
                .functions
                .iter()
                .find(|f| f.fqn.ends_with(name))
                .unwrap();
            let variants = site
                .variants
                .iter()
                .enumerate()
                .map(|(index, v)| GoVariantRequest {
                    index: index as i32,
                    mutant_id: v.mutant_id.clone(),
                    kind: "edited".into(),
                    body: match v.mutant_id.as_str() {
                        "A" => "{ return B }",
                        "B" => "{ return A }",
                        _ => "{ return \"bad\" }",
                    }
                    .into(),
                    ..Default::default()
                })
                .collect();
            requests.push(GoSiteRequest {
                site_id: site.site_id,
                slot: site.slot,
                fqn: f.fqn.clone(),
                body_start_byte: f.body_start_byte,
                body_end_byte: f.body_end_byte,
                identity_variant: Some(10),
                variants,
            });
        }
        let render = helper.render_file_schema(&RenderSchemaRequest {
            workspace_root: dir.path().into(),
            rel_path: "i.go".into(),
            clean_sha256: format!("{:x}", Sha256::digest(source)),
            sites: requests,
            ..Default::default()
        })?;
        let source = render
            .patched_source
            .replace("__qs_rt_active(0x00000004,", "__qs_missing(0x00000004,");
        fs::write(&path, source)?;
        Ok(env
            .command(dir.path())
            .args(["build", "-o", "/dev/null", "."])
            .output()?
            .status
            .success())
    })
    .unwrap();
    assert_eq!(result.dropped_sites, vec![4]);
    assert_eq!(result.unviable, vec!["bad"]);
    assert_eq!(result.interactions, vec![vec!["A", "B"]]);
    assert!(result
        .sites
        .iter()
        .any(|s| s.site_id == 3 && s.variants.is_empty()));
}

#[test]
fn catalog_accepts_names_shared_between_packages_and_ignores_benchmarks() {
    use cargo_quicksilver::lang::go::{
        helper::{CatalogTestsRequest, GoHelper, GoHelperPackage},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/catalog2\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("p_test.go"),
        "package p\nimport \"testing\"\nfunc BenchmarkOnly(b *testing.B) {}\n",
    )
    .unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let mut pkg = GoHelperPackage {
        import_path: "example.com/catalog2".into(),
        dir: dir.path().into(),
        test_go_files: vec!["p_test.go".into()],
        ..Default::default()
    };
    assert!(helper
        .catalog_tests(&CatalogTestsRequest {
            packages: vec![pkg.clone()]
        })
        .unwrap()
        .tests["example.com/catalog2"]
        .is_empty());
    assert!(env
        .command(dir.path())
        .args(["test", "-c", "-vet=off", "-o"])
        .arg(dir.path().join("bench.test"))
        .arg(".")
        .output()
        .unwrap()
        .status
        .success());
    fs::write(
        dir.path().join("p_test.go"),
        "package p\nimport (\"testing\"; \"os\"; \"fmt\")\nfunc TestDuplicate(t *testing.T) { Internal(); fmt.Println(\"internal-hit\"); switch os.Getenv(\"INTERNAL\") { case \"skip\": t.Skip(); case \"fail\": t.Fatal() } }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("external_test.go"),
        "package p_test\nimport (\"testing\"; \"os\"; \"fmt\"; p \"example.com/catalog2\")\nfunc TestDuplicate(t *testing.T) { p.External(); fmt.Println(\"external-hit\"); switch os.Getenv(\"EXTERNAL\") { case \"skip\": t.Skip(); case \"fail\": t.Fatal() } }\n",
    )
    .unwrap();
    fs::write(dir.path().join("p.go"), "package p\nfunc Internal() { __qs_rt_active(12, 0) }\nfunc External() { __qs_rt_active(13, 1) }\n").unwrap();
    fs::write(
        dir.path().join("zz_qs_rt.go"),
        cargo_quicksilver::lang::go::schema::runtime_source("p", 2).unwrap(),
    )
    .unwrap();
    pkg.x_test_go_files.push("external_test.go".into());
    let result = helper
        .catalog_tests(&CatalogTestsRequest {
            packages: vec![pkg.clone()],
        })
        .unwrap();
    assert_eq!(result.tests["example.com/catalog2"], vec!["TestDuplicate"]);
    fs::write(
        dir.path().join("other_test.go"),
        "package p\nimport \"testing\"\nfunc TestDuplicate(t *testing.T) {}\n",
    )
    .unwrap();
    pkg.test_go_files.push("other_test.go".into());
    assert!(helper
        .catalog_tests(&CatalogTestsRequest {
            packages: vec![pkg.clone()]
        })
        .unwrap_err()
        .to_string()
        .contains("duplicate"));
    fs::remove_file(dir.path().join("other_test.go")).unwrap();
    pkg.test_go_files.pop();
    fs::write(
        dir.path().join("other_test.go"),
        "package p_test\nimport \"testing\"\nfunc TestDuplicate(t *testing.T) {}\n",
    )
    .unwrap();
    pkg.x_test_go_files.push("other_test.go".into());
    assert!(helper
        .catalog_tests(&CatalogTestsRequest {
            packages: vec![pkg]
        })
        .unwrap_err()
        .to_string()
        .contains("duplicate"));
    fs::remove_file(dir.path().join("other_test.go")).unwrap();
    assert!(env
        .command(dir.path())
        .args(["test", "-c", "-vet=off", "-o"])
        .arg(dir.path().join("duplicate.test"))
        .arg(".")
        .output()
        .unwrap()
        .status
        .success());
    use cargo_quicksilver::lang::go::test_run::{run_test, GoTestOutcome};
    for (internal, external, expected) in [
        ("pass", "pass", GoTestOutcome::Passed),
        ("pass", "skip", GoTestOutcome::Passed),
        ("skip", "skip", GoTestOutcome::Skipped),
        ("pass", "fail", GoTestOutcome::Failed),
        ("fail", "pass", GoTestOutcome::Failed),
    ] {
        let mut env = env.clone();
        let record = dir.path().join("record");
        fs::write(&record, "").unwrap();
        env.env
            .insert("QS_RECORD_SITES".into(), record.as_os_str().into());
        env.env.insert("INTERNAL".into(), internal.into());
        env.env.insert("EXTERNAL".into(), external.into());
        let attempt = run_test(
            &dir.path().join("duplicate.test"),
            "TestDuplicate",
            false,
            std::time::Duration::from_secs(20),
            &env,
            dir.path(),
        )
        .unwrap();
        assert_eq!(attempt.outcome, expected);
        assert_eq!(attempt.evidence.run_count, 2);
        let sites = cargo_quicksilver::lang::go::test_run::read_recorded_sites(
            &fs::read_to_string(record).unwrap(),
            &std::collections::BTreeSet::from([12, 13]),
        )
        .unwrap();
        assert_eq!(sites, std::collections::BTreeSet::from([12, 13]));
        let output = String::from_utf8_lossy(&attempt.diagnostic_tail);
        assert!(
            output.contains("internal-hit") && output.contains("external-hit"),
            "{output}"
        );
    }
}

#[test]
fn populated_null_schema_can_reorder_single_initializer() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/reorder\n\ngo 1.21\n",
    )
    .unwrap();
    let source="package reorder\nvar order string\nvar A = f()\nvar B = g()\nfunc f() int { order += \"f\"; return 1 }\nfunc g() int { order += \"g\"; return 2 }\n";
    let path = dir.path().join("r.go");
    fs::write(&path, source).unwrap();
    fs::write(dir.path().join("r_test.go"),"package reorder\nimport \"testing\"\nfunc TestOrder(t *testing.T) { if order != \"fg\" { t.Fatal(order) } }\n").unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/reorder".into(),
                dir: dir.path().into(),
                go_files: vec!["r.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    let f = scan
        .functions
        .iter()
        .find(|f| f.fqn.ends_with("::f"))
        .unwrap();
    assert!(f.var_init_reachable);
    let clean = env
        .command(dir.path())
        .args(["test", "-vet=off", "-count=1", "."])
        .env_remove("QS_MUTANT")
        .output()
        .unwrap();
    assert!(clean.status.success());
    let render = helper
        .render_file_schema(&RenderSchemaRequest {
            workspace_root: dir.path().into(),
            rel_path: "r.go".into(),
            clean_sha256: format!("{:x}", Sha256::digest(source)),
            sites: vec![GoSiteRequest {
                site_id: 1,
                slot: 0,
                fqn: f.fqn.clone(),
                body_start_byte: f.body_start_byte,
                body_end_byte: f.body_end_byte,
                identity_variant: Some(1),
                variants: vec![GoVariantRequest {
                    index: 0,
                    mutant_id: "order".into(),
                    kind: "edited".into(),
                    body: "{ return B }".into(),
                    ..Default::default()
                }],
            }],
            ..Default::default()
        })
        .unwrap();
    fs::write(&path, render.patched_source).unwrap();
    fs::write(
        dir.path().join("zz_qs_rt_quicksilver.go"),
        runtime_source("reorder", 1).unwrap(),
    )
    .unwrap();
    let populated = env
        .command(dir.path())
        .args(["test", "-vet=off", "-count=1", "."])
        .env_remove("QS_MUTANT")
        .output()
        .unwrap();
    assert!(
        cargo_quicksilver::lang::go::schema::verify_populated_null_gate(|| Ok(populated
            .status
            .success()))
        .is_err(),
        "the populated null gate must catch init reordering"
    );
    assert!(
        String::from_utf8_lossy(&populated.stdout).contains("gf"),
        "{}",
        String::from_utf8_lossy(&populated.stdout)
    );
}

#[test]
fn shadowed_error_type_parameter_builtin_matches_physical_edit() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/shadow\n\ngo 1.21\n",
    )
    .unwrap();
    let source = "package shadow\nfunc F[error any](v error) error { return v }\n";
    let path = dir.path().join("f.go");
    fs::write(&path, source).unwrap();
    fs::write(dir.path().join("f_test.go"),"package shadow\nimport \"testing\"\nfunc TestF(t *testing.T) { if F(7) != 7 { t.Fatal(\"changed\") } }\n").unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/shadow".into(),
                dir: dir.path().into(),
                go_files: vec!["f.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    let f = &scan.functions[0];
    assert_ne!(f.returns[0].kind, "error");
    let site = GoSiteRequest {
        site_id: 1,
        slot: 0,
        fqn: f.fqn.clone(),
        body_start_byte: f.body_start_byte,
        body_end_byte: f.body_end_byte,
        identity_variant: Some(1),
        variants: vec![GoVariantRequest {
            index: 0,
            mutant_id: "zero".into(),
            kind: "builtin_result".into(),
            ..Default::default()
        }],
    };
    let schema = helper
        .render_file_schema(&RenderSchemaRequest {
            workspace_root: dir.path().into(),
            rel_path: "f.go".into(),
            clean_sha256: format!("{:x}", Sha256::digest(source)),
            sites: vec![site.clone()],
            ..Default::default()
        })
        .unwrap();
    fs::write(&path, schema.patched_source).unwrap();
    let runtime = dir.path().join("zz_qs_rt_quicksilver.go");
    fs::write(&runtime, runtime_source("shadow", 1).unwrap()).unwrap();
    let schema = env
        .command(dir.path())
        .args(["test", "-vet=off", "-count=1", "."])
        .env("QS_MUTANT", "1:0")
        .output()
        .unwrap();
    fs::remove_file(runtime).unwrap();
    fs::write(
        &path,
        format!(
            "{}{{ var zero error; return zero }}{}",
            &source[..site.body_start_byte],
            &source[site.body_end_byte..]
        ),
    )
    .unwrap();
    let physical = env
        .command(dir.path())
        .args(["test", "-vet=off", "-count=1", "."])
        .env_remove("QS_MUTANT")
        .output()
        .unwrap();
    assert!(!schema.status.success() && !physical.status.success());
    assert!(
        String::from_utf8_lossy(&schema.stdout).contains("--- FAIL: TestF"),
        "{}",
        String::from_utf8_lossy(&schema.stderr)
    );
    assert!(
        String::from_utf8_lossy(&physical.stdout).contains("--- FAIL: TestF"),
        "{}",
        String::from_utf8_lossy(&physical.stderr)
    );
}

#[test]
fn workspace_env_and_local_path_validation() {
    use cargo_quicksilver::lang::go::toolchain::{ResolvedGoEnv, WorkspaceMode};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/test\ngo 1.21\n",
    )
    .unwrap();
    let work = dir.path().join("go.work");
    fs::write(&work, "go 1.21\nuse .\n").unwrap();
    let check = || {
        let err = ResolvedGoEnv::resolve(
            dir.path(),
            dir.path(),
            WorkspaceMode::Module,
            &Default::default(),
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("go.work multi-module workspaces are not yet supported"));
    };
    check();
    #[cfg(unix)]
    {
        fs::remove_file(&work).unwrap();
        std::os::unix::fs::symlink("missing", &work).unwrap();
        check();
    }
}

#[test]
fn built_in_schema_renderer_preserves_source_and_activates_variants() {
    use cargo_quicksilver::{
        lang::go::{
            discover,
            helper::{GoHelper, GoHelperPackage, ScanRequest},
            schema::render_builtin_schema,
            toolchain::{ResolvedGoEnv, WorkspaceMode},
        },
        schema::build_go_sites,
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = "package p\nfunc Value[T any](_ T) bool { panic(\"original\") }\n";
    fs::write(
        root.join("go.mod"),
        "module example.com/render\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(root.join("p.go"), source).unwrap();
    fs::write(root.join("p_test.go"), "package p\nimport \"testing\"\nfunc TestValue(t *testing.T) { if !Value(1) { t.Fatal(\"false\") } }\n").unwrap();
    assert!(Command::new("git")
        .current_dir(root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(root)
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    let env =
        ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &Default::default()).unwrap();
    let packages = env
        .load_packages(root, &[".".into()], &[], false, "readonly")
        .unwrap();
    let helper = GoHelper::ensure(root, &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: root.into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/render".into(),
                dir: root.into(),
                go_files: vec!["p.go".into()],
                test_go_files: vec!["p_test.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    let mutants = discover::expand(&scan.functions[0], &[], source);
    let sites = build_go_sites(&mutants).unwrap();
    let site = &sites[0];
    let true_variant = site.variants.iter().find(|v| matches!(&v.payload, cargo_quicksilver::schema::SiteVariantPayload::GoBuiltinResult(a) if a == &["__qs_r0 = true"])).unwrap();
    let rendered = render_builtin_schema(root, root, &helper, &packages, &scan, &sites).unwrap();
    let run = env
        .command(root)
        .args(["test", "-vet=off", "-count=1", "."])
        .env(
            "QS_MUTANT",
            format!("{}:{}", site.site_id, true_variant.index),
        )
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    drop(rendered);
    assert_eq!(fs::read_to_string(root.join("p.go")).unwrap(), source);
    assert!(!root.join("zz_qs_rt_quicksilver.go").exists());
}

#[test]
fn go_list_uses_effective_mod_mode() {
    use cargo_quicksilver::lang::go::toolchain::{ResolvedGoEnv, WorkspaceMode};
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("dep")).unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/main\n\ngo 1.21\n\nreplace example.com/dep => ./dep\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("dep/go.mod"),
        "module example.com/dep\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("dep/dep.go"),
        "package dep\nconst Value = 1\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.go"),
        "package main\nimport _ \"example.com/dep\"\nfunc main() {}\n",
    )
    .unwrap();
    let mut overrides = BTreeMap::new();
    overrides.insert("GOFLAGS".into(), "-mod=mod -buildvcs=false".into());
    let env =
        ResolvedGoEnv::resolve(dir.path(), dir.path(), WorkspaceMode::Module, &overrides).unwrap();
    assert!(env
        .load_packages(dir.path(), &[".".into()], &[], false, "readonly")
        .is_err());
    env.load_packages(dir.path(), &[".".into()], &[], false, "mod")
        .unwrap();
}

#[cfg(unix)]
#[test]
fn toolchain_runner_kills_children_holding_output_open() {
    use cargo_quicksilver::lang::go::{
        test_run::run_test,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use std::{
        collections::BTreeMap,
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/runner\n\ngo 1.21\n",
    )
    .unwrap();
    let script = dir.path().join("testbin");
    fs::write(
        &script,
        "#!/bin/sh\nsleep 60 &\nprintf '\\026=== RUN   TestA\\n\\026--- PASS: TestA (0.00s)\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &BTreeMap::new(),
    )
    .unwrap();
    let start = Instant::now();
    let result = run_test(
        &script,
        "TestA",
        false,
        Duration::from_millis(300),
        &env,
        dir.path(),
    )
    .unwrap();
    assert_eq!(result.outcome, GoTestOutcome::Timeout);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[cfg(target_os = "linux")]
#[test]
fn direct_runner_does_not_wait_for_detached_pipe_holders() {
    use cargo_quicksilver::lang::go::{
        test_run::run_test,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use std::{
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/detached\n\ngo 1.21\n",
    )
    .unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    for running in [false, true] {
        for flood in [false, true] {
            let path = dir.path().join("test-bin");
            let writer = if flood {
                "while :; do printf 1234567890; done"
            } else {
                "sleep 20"
            };
            let leader = if running { "sleep 20" } else { ":" };
            fs::write(&path, format!("#!/bin/sh\nsetsid sh -c 'echo $$ > detached.pid.tmp && mv detached.pid.tmp detached.pid; {writer}' &\nwhile [ ! -f detached.pid ]; do sleep .01; done\n{leader}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            let start = Instant::now();
            let outcome = run_test(
                &path,
                "TestA",
                false,
                Duration::from_millis(600),
                &env,
                dir.path(),
            );
            let pid: i32 = fs::read_to_string(dir.path().join("detached.pid"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            fs::remove_file(dir.path().join("detached.pid")).unwrap();
            assert_eq!(outcome.unwrap().outcome, GoTestOutcome::Timeout);
            assert!(start.elapsed() < Duration::from_secs(5));
        }
    }
}

#[cfg(unix)]
#[test]
fn embed_checker_batches_probes_and_attributes_parent_overlaps() {
    use cargo_quicksilver::lang::go::{
        schema::find_embed_conflicting_packages,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use std::{collections::BTreeMap, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/check\n\ngo 1.21\n",
    )
    .unwrap();
    for package in ["a", "b"] {
        fs::create_dir(dir.path().join(package)).unwrap();
        fs::write(
            dir.path().join(package).join("file.go"),
            format!("package {package}\nfunc Value() bool {{ return true }}\n"),
        )
        .unwrap();
    }
    fs::write(dir.path().join("root.go"), "package root\n").unwrap();
    let mut env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let mut packages = env
        .load_packages(dir.path(), &["./...".into()], &[], false, "readonly")
        .unwrap();
    let count = dir.path().join("calls");
    let wrapper = dir.path().join("gowrapper");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"$1\" = list ]; then echo x >> '{}'; fi\nexec '{}' \"$@\"\n",
            count.display(),
            env.go.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    env.go = wrapper;
    let candidates: BTreeMap<_, _> = ["a", "b"]
        .into_iter()
        .map(|p| {
            (
                format!("example.com/check/{p}"),
                vec![dir.path().join(p).join("file.go")],
            )
        })
        .collect();
    assert!(find_embed_conflicting_packages(
        &env,
        dir.path(),
        &packages,
        &candidates,
        &[],
        false,
        "readonly"
    )
    .unwrap()
    .is_empty());
    assert!(!count.exists());
    fs::write(
        dir.path().join("root.go"),
        "package root\nimport \"embed\"\n//go:embed a/*.go b/*.go\nvar files embed.FS\n",
    )
    .unwrap();
    packages = env
        .load_packages(dir.path(), &["./...".into()], &[], false, "readonly")
        .unwrap();
    fs::remove_file(&count).unwrap();
    let conflicts = find_embed_conflicting_packages(
        &env,
        dir.path(),
        &packages,
        &candidates,
        &[],
        false,
        "readonly",
    )
    .unwrap();
    assert_eq!(conflicts.len(), 2);
    assert!(!count.exists());
    let candidates = candidates.into_keys().map(|k| (k, Vec::new())).collect();
    let conflicts = find_embed_conflicting_packages(
        &env,
        dir.path(),
        &packages,
        &candidates,
        &[],
        false,
        "readonly",
    )
    .unwrap();
    assert_eq!(conflicts.len(), 2);
    assert_eq!(fs::read_to_string(count).unwrap().lines().count(), 1);
}

#[test]
fn unicode_package_runtime_records_and_activates() {
    use cargo_quicksilver::lang::go::schema::runtime_source;
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/unicode\n\ngo 1.20\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("runtime.go"),
        runtime_source("codec٢", 1).unwrap(),
    )
    .unwrap();
    fs::write(dir.path().join("value_test.go"), "package codec٢\nimport \"testing\"\nfunc TestRuntime(t *testing.T) { if __qs_rt_active(12, 0) != 0 { t.Fatal(\"inactive\") } }\n").unwrap();
    let record = dir.path().join("record");
    fs::write(&record, "").unwrap();
    let out = Command::new("go")
        .current_dir(dir.path())
        .args(["test", "-count=1"])
        .env("GOTOOLCHAIN", "local")
        .env("QS_RECORD_SITES", &record)
        .env("QS_MUTANT", "12:0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read_to_string(record).unwrap().trim(), "12");
}

#[test]
fn go_mod_metadata_uses_go_lexing_and_vendor_rules() {
    use cargo_quicksilver::lang::go::toolchain::{
        inherited_race, validate_replacements, ResolvedGoEnv, WorkspaceMode,
    };
    for flag in ["-race=1", "-race=T", "--race=true"] {
        assert!(inherited_race(flag));
    }
    for flag in ["-race=0", "-race=F", "-race=FALSE"] {
        assert!(!inherited_race(flag));
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("deps/dep")).unwrap();
    fs::write(
        root.join("go.mod"),
        "module example.com/test\ngo 1.13\nreplace example.com/dep => \"./deps//dep\"\n",
    )
    .unwrap();
    fs::create_dir(root.join("vendor")).unwrap();
    validate_replacements(root, root).unwrap();
    let resolve =
        || ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &Default::default()).unwrap();
    assert!(!resolve().auto_vendor);
    fs::write(
        root.join("go.mod"),
        "module example.com/test\ngo 1.21\nreplace example.com/dep => \"./deps/\\x64ep\"\n",
    )
    .unwrap();
    validate_replacements(root, root).unwrap();
    fs::write(root.join("vendor/modules.txt"), "## workspace\n").unwrap();
    assert!(!resolve().auto_vendor);
    fs::remove_file(root.join("vendor/modules.txt")).unwrap();
    assert!(resolve().auto_vendor);
    fs::write(root.join("vendor/modules.txt"), "## explicit; go 1.21\n").unwrap();
    assert!(resolve().auto_vendor);
    fs::write(root.join("go.mod"), "not a go.mod").unwrap();
    assert!(validate_replacements(root, root).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(root.join("go.mod")).unwrap();
        std::os::unix::fs::symlink("missing", root.join("go.mod")).unwrap();
        assert!(validate_replacements(root, root).is_err());
    }
}

#[cfg(unix)]
#[test]
fn go_mod_replacement_rejects_go_lexical_symlink_escape() {
    use cargo_quicksilver::lang::go::toolchain::validate_replacements;
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("root");
    fs::create_dir_all(root.join("internal/deep")).unwrap();
    fs::create_dir(root.join("outside")).unwrap();
    std::os::unix::fs::symlink("internal/deep", root.join("alias")).unwrap();
    fs::write(
        root.join("go.mod"),
        "module example.com/test\ngo 1.21\nreplace example.com/dep => ./alias/../../outside\n",
    )
    .unwrap();
    assert!(validate_replacements(&root, &root).is_err());
}

#[test]
fn go_helper_unquotes_imports_and_checks_real_directives() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/fixture\ngo 1.21\n",
    )
    .unwrap();
    let source = "package fixture\nimport rt \"runt\\x69me\"\nfunc Caller() { rt.Caller(0) }\nfunc Value() string { return \"ok\" }\n";
    fs::write(dir.path().join("value.go"), source).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/fixture".into(),
                dir: dir.path().into(),
                go_files: vec!["value.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(
        scan.dropped
            .iter()
            .any(|f| f.fqn.ends_with("::Caller") && f.reason.contains("stack")),
        "{:?}",
        scan.dropped
    );
    let f = scan
        .functions
        .iter()
        .find(|f| f.fqn.ends_with("::Value"))
        .unwrap();
    let render = |body: &str| {
        helper
            .render_file_schema(&RenderSchemaRequest {
                workspace_root: dir.path().into(),
                rel_path: "value.go".into(),
                clean_sha256: format!("{:x}", Sha256::digest(source)),
                sites: vec![GoSiteRequest {
                    site_id: 1,
                    slot: 0,
                    fqn: f.fqn.clone(),
                    body_start_byte: f.body_start_byte,
                    body_end_byte: f.body_end_byte,
                    identity_variant: Some(1),
                    variants: vec![GoVariantRequest {
                        index: 0,
                        mutant_id: "edit".into(),
                        kind: "edited".into(),
                        body: body.into(),
                        ..Default::default()
                    }],
                }],
                ..Default::default()
            })
            .unwrap()
    };
    assert!(render("{ return \"//go:embed literal\" }")
        .rejected_variants
        .is_empty());
    assert!(render("{\n//go:noinline\nreturn \"ok\"\n}")
        .rejected_variants
        .iter()
        .any(|r| r.reason.contains("directive")));
}

#[test]
fn generic_receiver_constraint_aliases_and_shadowing() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/genericcase\n\ngo 1.21\n",
    )
    .unwrap();
    let a = "package genericcase\nimport t \"time\"\ntype Box[T interface { ~int; M(t.Time) }] struct{}\ntype Plain[T any] struct{}\ntype State interface { ~int }\ntype Named[T State] struct{}\n";
    let b = "package genericcase\nimport clock \"time\"\nvar _ clock.Time\nfunc (b Box[U]) Value() int { return 1 }\nfunc (b Plain[bool]) Shadow(x bool) bool { return x }\nfunc (b Named[State]) Bad() int { return 1 }\n";
    fs::write(dir.path().join("a.go"), a).unwrap();
    fs::write(dir.path().join("b.go"), b).unwrap();
    let env = ResolvedGoEnv::resolve(
        dir.path(),
        dir.path(),
        WorkspaceMode::Module,
        &Default::default(),
    )
    .unwrap();
    let helper = GoHelper::ensure(dir.path(), &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: dir.path().into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/genericcase".into(),
                dir: dir.path().into(),
                go_files: vec!["a.go".into(), "b.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    let value = scan
        .functions
        .iter()
        .find(|f| f.fqn.ends_with("::(Box).Value"))
        .unwrap();
    let shadow = scan
        .functions
        .iter()
        .find(|f| f.fqn.ends_with("::(Plain).Shadow"))
        .unwrap();
    assert_eq!(shadow.returns[0].kind, "other");
    assert!(
        scan.dropped.iter().any(|f| f.fqn.ends_with("::(Named).Bad")
            && f.reason == "generic receiver constraint shadowed by type parameter"),
        "{:?}",
        scan.dropped
    );
    let result = helper
        .render_file_schema(&RenderSchemaRequest {
            workspace_root: dir.path().into(),
            rel_path: "b.go".into(),
            package_files: vec![dir.path().join("a.go"), dir.path().join("b.go")],
            clean_sha256: format!("{:x}", Sha256::digest(b)),
            sites: vec![GoSiteRequest {
                site_id: 1,
                slot: 0,
                fqn: value.fqn.clone(),
                body_start_byte: value.body_start_byte,
                body_end_byte: value.body_end_byte,
                identity_variant: Some(1),
                variants: vec![GoVariantRequest {
                    index: 0,
                    mutant_id: "x".into(),
                    kind: "edited".into(),
                    body: "{return 2}".into(),
                    ..Default::default()
                }],
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(
        result.patched_source.contains("M(clock.Time)"),
        "{}",
        result.patched_source
    );
    fs::write(dir.path().join("b.go"), result.patched_source).unwrap();
    fs::write(
        dir.path().join("zz_qs_rt_quicksilver.go"),
        runtime_source("genericcase", 1).unwrap(),
    )
    .unwrap();
    let output = Command::new("go")
        .args(["test", "-vet=off", "."])
        .current_dir(dir.path())
        .env("GOWORK", "off")
        .env("GOFLAGS", "")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn isolation_fast_path_bisection_and_interactions() {
    use cargo_quicksilver::lang::go::schema::{isolate_go_schema, IsolationSite, IsolationVariant};
    let sites = vec![IsolationSite {
        site_id: 1,
        package: "p".into(),
        path: "p.go".into(),
        slot: 0,
        variants: (0..8)
            .map(|i| IsolationVariant {
                mutant_id: i.to_string(),
                call: 0..0,
                helper: 0..0,
            })
            .collect(),
    }];
    let mut calls = 0;
    let result = isolate_go_schema(&sites, |_| {
        calls += 1;
        Ok(true)
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(result.sites[0].variants.len(), 8);
    calls = 0;
    let result = isolate_go_schema(&sites, |s| {
        calls += 1;
        Ok(!s[0].variants.iter().any(|v| v.mutant_id == "3"))
    })
    .unwrap();
    assert!(calls <= 10, "{calls}");
    assert_eq!(result.unviable, ["3"]);
    assert_eq!(result.sites[0].variants.len(), 7);
    let mut six = sites.clone();
    six[0].variants.truncate(6);
    let result = isolate_go_schema(&six, |s| {
        let ids: Vec<_> = s[0].variants.iter().map(|v| v.mutant_id.as_str()).collect();
        Ok(!(ids.contains(&"0") && ids.contains(&"1")))
    })
    .unwrap();
    assert_eq!(result.interactions, vec![vec!["0", "1"]]);
    assert!(result.unviable.is_empty());
}

#[test]
fn isolation_drops_artifact_before_next_build() {
    use cargo_quicksilver::lang::go::schema::{
        isolate_go_schema_with_artifact, IsolationSite, IsolationVariant,
    };
    use std::{cell::Cell, rc::Rc};
    struct Guard(Rc<Cell<bool>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let sites = vec![IsolationSite {
        site_id: 1,
        package: "p".into(),
        path: "p.go".into(),
        slot: 0,
        variants: (0..4)
            .map(|i| IsolationVariant {
                mutant_id: i.to_string(),
                call: 0..0,
                helper: 0..0,
            })
            .collect(),
    }];
    let live = Rc::new(Cell::new(false));
    let mut calls = 0;
    let (result, artifact) = isolate_go_schema_with_artifact(&sites, |s| {
        assert!(!live.get());
        calls += 1;
        if s[0].variants.iter().any(|v| v.mutant_id == "0") {
            return Ok(None);
        }
        live.set(true);
        Ok(Some(Guard(live.clone())))
    })
    .unwrap();
    assert_eq!(result.unviable, ["0"]);
    assert!(artifact.is_some());
    assert!(live.get());
    assert!(calls <= 8);
    drop(artifact);
    assert!(!live.get());
}

#[cfg(unix)]
#[test]
fn toolchain_auto_selection_precedes_pinning() {
    use cargo_quicksilver::lang::go::toolchain::{ResolvedGoEnv, WorkspaceMode};
    use std::{collections::BTreeMap, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let launcher = root.join("launcher");
    let goroot = root.join("goroot");
    fs::create_dir_all(&launcher).unwrap();
    fs::create_dir_all(goroot.join("bin")).unwrap();
    fs::write(root.join("go.mod"), "module example.com/fake\n\ngo 1.21\n").unwrap();
    let go = launcher.join("go");
    let env_json = serde_json::json!({"GOROOT": goroot, "GOOS":"linux", "GOHOSTOS":"linux", "GOARCH":"amd64", "GOHOSTARCH":"amd64"}).to_string();
    fs::write(&go, format!("#!/bin/sh\n[ \"$GOTOOLCHAIN\" != local ] && [ \"$GOPROXY\" = https://proxy.example ] && [ \"$1 $2\" = 'env -json' ] || exit 1\nprintf '%s' '{env_json}'\n")).unwrap();
    fs::set_permissions(&go, fs::Permissions::from_mode(0o755)).unwrap();
    let pinned = goroot.join("bin/go");
    fs::write(&pinned, format!("#!/bin/sh\n[ \"$GOTOOLCHAIN\" = local ] && [ \"$GOROOT\" = '{}' ] || exit 1\ncase \"$1 $2\" in\n 'mod edit') [ \"$GOPROXY\" = off ] || exit 1; printf '%s' '{{\"Module\":{{\"Path\":\"example.com/fake\"}},\"Go\":\"1.21\"}}';;\n 'version ') exit 0;;\n *) exit 2;;\nesac\n", goroot.display())).unwrap();
    fs::set_permissions(&pinned, fs::Permissions::from_mode(0o755)).unwrap();
    let overrides = BTreeMap::from([
        (std::ffi::OsString::from("PATH"), launcher.into_os_string()),
        ("GOTOOLCHAIN".into(), "auto".into()),
        ("GOPROXY".into(), "https://proxy.example".into()),
    ]);
    let env = ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &overrides).unwrap();
    assert_eq!(env.go, pinned);
    assert!(env.command(root).arg("version").status().unwrap().success());
}

#[test]
fn generic_receiver_constraints_reject_unsafe_shadowing_and_unknown_import_names() {
    use cargo_quicksilver::lang::go::{
        helper::{GoHelper, GoHelperPackage, ScanRequest},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("go.mod"),
        "module example.com/generic\n\ngo 1.21\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("pkg/v2")).unwrap();
    fs::write(
        root.join("pkg/v2/types.go"),
        "package pkg\ntype Constraint interface { ~int }\n",
    )
    .unwrap();
    fs::write(root.join("types.go"), "package generic\nimport \"example.com/generic/pkg/v2\"\ntype Box[T any, U ~int] struct{}\ntype State interface { ~int }\ntype Named[T State] struct{}\ntype External[T pkg.Constraint] struct{}\n").unwrap();
    fs::write(root.join("methods.go"), "package generic\nimport State \"fmt\"\nvar _ State.Stringer\nfunc (b *Box[int, U]) Shadow() int { return 1 }\nfunc (b Named[T]) ImportShadow() int { return 1 }\nfunc (b External[T]) MissingAlias() int { return 1 }\n").unwrap();
    let env =
        ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &Default::default()).unwrap();
    let helper = GoHelper::ensure(root, &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: root.into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/generic".into(),
                dir: root.into(),
                go_files: vec!["types.go".into(), "methods.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    for (name, reason) in [
        (
            "::(*Box).Shadow",
            "generic receiver constraint shadowed by type parameter",
        ),
        (
            "::(Named).ImportShadow",
            "generic receiver constraint shadowed by import",
        ),
        (
            "::(External).MissingAlias",
            "generic receiver constraint requires unimported package",
        ),
    ] {
        assert!(
            scan.dropped
                .iter()
                .any(|d| d.fqn.ends_with(name) && d.reason == reason),
            "{name}: {:?}",
            scan.dropped
        );
        assert!(!scan.functions.iter().any(|f| f.fqn.ends_with(name)));
    }
}

#[test]
fn generic_receiver_constraints_reject_import_shadowing_predeclared_name() {
    use cargo_quicksilver::lang::go::{
        helper::{GoHelper, GoHelperPackage, ScanRequest},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("go.mod"),
        "module example.com/shadowpre\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        root.join("types.go"),
        "package shadowpre\ntype Box[T ~int] struct{}\n",
    )
    .unwrap();
    fs::write(
        root.join("methods.go"),
        "package shadowpre\nimport int \"fmt\"\nfunc (b *Box[U]) F() bool { _ = int.Sprint(b); return true }\n",
    )
    .unwrap();
    let env =
        ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &Default::default()).unwrap();
    assert!(env
        .command(root)
        .args(["build", "-buildvcs=false", "."])
        .status()
        .unwrap()
        .success());
    let helper = GoHelper::ensure(root, &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: root.into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/shadowpre".into(),
                dir: root.into(),
                go_files: vec!["types.go".into(), "methods.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(scan.dropped.iter().any(|d| {
        d.fqn.ends_with("::(*Box).F")
            && d.reason == "generic receiver constraint shadowed by import"
    }));
    assert!(!scan.functions.iter().any(|f| f.fqn.ends_with("::(*Box).F")));
}

#[test]
fn generic_receiver_rejects_type_parameter_shadowing_receiver_base() {
    use cargo_quicksilver::lang::go::{
        helper::{GoHelper, GoHelperPackage, ScanRequest},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("go.mod"),
        "module example.com/shadowbase\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        root.join("box.go"),
        "package shadowbase\ntype Box[T any] struct{}\nfunc (b Box[Box]) Val() int { return 1 }\nfunc (b *Box[Box]) Ptr() int { return 2 }\n",
    )
    .unwrap();
    let env =
        ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &Default::default()).unwrap();
    assert!(env
        .command(root)
        .args(["build", "-buildvcs=false", "."])
        .status()
        .unwrap()
        .success());
    let helper = GoHelper::ensure(root, &env).unwrap();
    let req = ScanRequest {
        workspace_root: root.into(),
        packages: vec![GoHelperPackage {
            import_path: "example.com/shadowbase".into(),
            dir: root.into(),
            go_files: vec!["box.go".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    let scan = helper.scan(&req).unwrap();
    for suffix in ["::(Box).Val", "::(*Box).Ptr"] {
        assert!(
            scan.dropped.iter().any(|d| {
                d.fqn.ends_with(suffix) && d.reason == "receiver type shadowed by type parameter"
            }),
            "{suffix}: {:?}",
            scan.dropped
        );
        assert!(!scan.functions.iter().any(|f| f.fqn.ends_with(suffix)));
    }
}

#[test]
fn identity_isolation_does_not_repeat_failed_full_candidate() {
    use cargo_quicksilver::lang::go::schema::{isolate_go_schema, IsolationSite};
    let sites: Vec<_> = (0..4)
        .map(|site_id| IsolationSite {
            site_id,
            package: "p".into(),
            path: "p.go".into(),
            slot: 0,
            variants: vec![],
        })
        .collect();
    let mut full_calls = 0;
    let result = isolate_go_schema(&sites, |candidate| {
        if candidate.len() == 4 {
            full_calls += 1;
        }
        Ok(!candidate.iter().any(|s| s.site_id == 0))
    })
    .unwrap();
    assert_eq!(full_calls, 1);
    assert_eq!(result.dropped_sites, [0]);
}

#[test]
fn implicit_import_names_and_cached_generic_types_render_without_reparsing() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("dep")).unwrap();
    fs::write(root.join("go.mod"), "module example.com/main\n\ngo 1.21\n\nrequire example.com/dep/v2 v2.0.0\nreplace example.com/dep/v2 => ./dep\n").unwrap();
    fs::write(
        root.join("dep/go.mod"),
        "module example.com/dep/v2\n\ngo 1.21\n",
    )
    .unwrap();
    fs::write(
        root.join("dep/dep.go"),
        "package dep\ntype Constraint interface { ~int }\n",
    )
    .unwrap();
    let files = [
        ("types.go", "package main\nimport \"example.com/dep/v2\"\ntype Box[T dep.Constraint] struct{}\n"),
        ("implicit.go", "package main\nimport \"example.com/dep/v2\"\nvar _ dep.ConstraintAlias\nfunc (b *Box[S]) Implicit() int { return 1 }\n"),
        ("aliased.go", "package main\nimport d2 \"example.com/dep/v2\"\nvar _ d2.ConstraintAlias\nfunc (b *Box[S]) Aliased() int { return 2 }\n"),
        ("missing.go", "package main\nfunc (b *Box[S]) Missing() int { return 3 }\n"),
        ("plain.go", "package main\nfunc Plain() int { return 4 }\n"),
    ];
    fs::write(
        root.join("dep/dep.go"),
        "package dep\ntype Constraint interface { ~int }\ntype ConstraintAlias int\n",
    )
    .unwrap();
    for (name, source) in files {
        fs::write(root.join(name), source).unwrap();
    }
    let env = ResolvedGoEnv::resolve(
        root,
        root,
        WorkspaceMode::Module,
        &[("GOFLAGS".into(), "-buildvcs=false".into())]
            .into_iter()
            .collect(),
    )
    .unwrap();
    let all = env
        .load_packages(root, &[".".into()], &[], false, "readonly")
        .unwrap();
    let main: Vec<_> = all
        .into_iter()
        .filter(|p| p.import_path == "example.com/main")
        .collect();
    let names = env
        .resolve_import_names(root, &main, &main, &[], false, "readonly")
        .unwrap();
    assert_eq!(
        names.get("example.com/dep/v2").map(String::as_str),
        Some("dep")
    );
    let helper = GoHelper::ensure(root, &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: root.into(),
            import_names: names.clone(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/main".into(),
                dir: root.into(),
                go_files: files.iter().map(|(name, _)| (*name).into()).collect(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(
        scan.dropped
            .iter()
            .any(|d| d.fqn.ends_with("::(*Box).Missing")
                && d.reason == "generic receiver constraint requires unimported package"),
        "{:?}",
        scan.dropped
    );
    for (name, suffix, expected) in [
        ("plain.go", "::Plain", ""),
        ("implicit.go", "::(*Box).Implicit", "dep.Constraint"),
        ("aliased.go", "::(*Box).Aliased", "d2.Constraint"),
    ] {
        let original = fs::read_to_string(root.join(name)).unwrap();
        let func = scan
            .functions
            .iter()
            .find(|f| f.fqn.ends_with(suffix))
            .unwrap();
        for package_files in [vec![], vec![root.join("does-not-exist.go")]] {
            let result = helper
                .render_file_schema(&RenderSchemaRequest {
                    workspace_root: root.into(),
                    rel_path: name.into(),
                    package_files,
                    import_names: names.clone(),
                    package_generic_types: scan.package_generic_types["example.com/main"].clone(),
                    clean_sha256: format!("{:x}", Sha256::digest(original.as_bytes())),
                    sites: vec![GoSiteRequest {
                        site_id: 1,
                        slot: 0,
                        fqn: func.fqn.clone(),
                        body_start_byte: func.body_start_byte,
                        body_end_byte: func.body_end_byte,
                        identity_variant: Some(1),
                        variants: vec![GoVariantRequest {
                            index: 0,
                            mutant_id: "x".into(),
                            kind: "edited".into(),
                            body: "{return 5}".into(),
                            ..Default::default()
                        }],
                    }],
                    ..Default::default()
                })
                .unwrap();
            assert!(result.patched_source.contains(expected));
            fs::write(root.join(name), &result.patched_source).unwrap();
            fs::write(
                root.join("zz_qs_rt_quicksilver.go"),
                runtime_source("main", 1).unwrap(),
            )
            .unwrap();
            let out = env
                .command(root)
                .args(["test", "-vet=off", "."])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            fs::write(root.join(name), &original).unwrap();
            fs::remove_file(root.join("zz_qs_rt_quicksilver.go")).unwrap();
        }
    }
}

#[test]
fn declared_reserved_import_name_is_rejected_by_both_scans() {
    use cargo_quicksilver::lang::go::{
        helper::{GoHelper, GoHelperPackage, ScanRequest, ScanResponse},
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use std::{io::Write, process::Stdio};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("safe")).unwrap();
    fs::write(root.join("go.mod"), "module example.com/res\n\ngo 1.21\n").unwrap();
    fs::write(
        root.join("safe/dep.go"),
        "package __qs_rt_dep\nconst Value = 1\n",
    )
    .unwrap();
    fs::write(root.join("implicit.go"), "package res\nimport \"example.com/res/safe\"\nvar _ = __qs_rt_dep.Value\nfunc F() int { return 1 }\n").unwrap();
    fs::write(root.join("aliased.go"), "package res\nimport ok \"example.com/res/safe\"\nvar _ = ok.Value\nfunc G() int { return 2 }\n").unwrap();
    let overrides = [("GOFLAGS".into(), "-buildvcs=false".into())]
        .into_iter()
        .collect();
    let env = ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &overrides).unwrap();
    let output = env
        .command(root)
        .args(["build", "-buildvcs=false", "."])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let all = env
        .load_packages(root, &["./...".into()], &[], false, "readonly")
        .unwrap();
    let names = env
        .resolve_import_names(root, &all, &all, &[], false, "readonly")
        .unwrap();
    let request = ScanRequest {
        workspace_root: root.into(),
        import_names: names,
        packages: vec![GoHelperPackage {
            import_path: "example.com/res".into(),
            dir: root.into(),
            go_files: vec!["implicit.go".into(), "aliased.go".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    let helper = GoHelper::ensure(root, &env).unwrap();
    let scan = helper.scan(&request).unwrap();
    let binary = fs::read_dir(root.join("bin"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut child = Command::new(binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut json = serde_json::to_value(&request).unwrap();
    json["cmd"] = "scan-discovery".into();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&json).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let discovery: ScanResponse = serde_json::from_slice(&output.stdout).unwrap();
    for result in [scan, discovery] {
        assert!(
            result
                .dropped
                .iter()
                .any(|d| d.fqn.ends_with("::F")
                    && d.reason == "reserved or shadowed package identifier"),
            "{:?}",
            result.dropped
        );
        assert!(!result.functions.iter().any(|f| f.fqn.ends_with("::F")));
        assert!(
            result.functions.iter().any(|f| f.fqn.ends_with("::G")),
            "{:?}",
            result.dropped
        );
    }
}

#[test]
fn physical_import_tracking_uses_declared_names_and_conservative_fallback() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("dep/v2")).unwrap();
    fs::write(root.join("go.mod"), "module example.com/phys\n\ngo 1.21\n").unwrap();
    fs::write(
        root.join("dep/v2/dep.go"),
        "package dep\nfunc Val() int { return 7 }\n",
    )
    .unwrap();
    fs::write(root.join("collide.go"), "package phys\nimport (\"example.com/phys/dep/v2\"; v2 \"fmt\")\nvar _ = v2.Sprint\nfunc F() int { return dep.Val() }\n").unwrap();
    fs::write(
        root.join("plain.go"),
        "package phys\nimport \"example.com/phys/dep/v2\"\nfunc G() int { return dep.Val() }\n",
    )
    .unwrap();
    let overrides = [("GOFLAGS".into(), "-buildvcs=false".into())]
        .into_iter()
        .collect();
    let env = ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &overrides).unwrap();
    let output = env
        .command(root)
        .args(["build", "-buildvcs=false", "."])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let all = env
        .load_packages(root, &["./...".into()], &[], false, "readonly")
        .unwrap();
    let names = env
        .resolve_import_names(root, &all, &all, &[], false, "readonly")
        .unwrap();
    let helper = GoHelper::ensure(root, &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: root.into(),
            import_names: names.clone(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/phys".into(),
                dir: root.into(),
                go_files: vec!["collide.go".into(), "plain.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    for (path, fqn, body, use_names, check) in [
        ("collide.go", "::F", "{ return dep.Val() + 1 }", true, false),
        ("collide.go", "::F", "{ return 1 }", true, true),
        ("plain.go", "::G", "{ return dep.Val() + 1 }", false, true),
    ] {
        let src = fs::read(root.join(path)).unwrap();
        let function = scan
            .functions
            .iter()
            .find(|f| f.fqn.ends_with(fqn))
            .unwrap();
        let result = helper
            .render_file_schema(&RenderSchemaRequest {
                workspace_root: root.into(),
                rel_path: path.into(),
                clean_sha256: format!("{:x}", Sha256::digest(&src)),
                import_names: if use_names {
                    names.clone()
                } else {
                    Default::default()
                },
                sites: vec![GoSiteRequest {
                    site_id: 1,
                    slot: 0,
                    fqn: function.fqn.clone(),
                    body_start_byte: function.body_start_byte,
                    body_end_byte: function.body_end_byte,
                    identity_variant: Some(1),
                    variants: vec![GoVariantRequest {
                        index: 0,
                        mutant_id: "edit".into(),
                        kind: "edited".into(),
                        body: body.into(),
                        ..Default::default()
                    }],
                }],
                ..Default::default()
            })
            .unwrap();
        assert!(
            result.rejected_variants.is_empty(),
            "{:?}",
            result.rejected_variants
        );
        assert_eq!(
            !result.needs_physical_compile_check.is_empty(),
            check,
            "{path} {body}"
        );
    }
}

#[cfg(unix)]
#[test]
fn resolve_rejects_escaping_symlink_go_mod_before_invoking_go() {
    use cargo_quicksilver::lang::go::toolchain::{ResolvedGoEnv, WorkspaceMode};
    use std::{
        collections::BTreeMap,
        os::unix::fs::{symlink, PermissionsExt},
    };
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    let root = dir.path().join("root");
    let launcher = dir.path().join("launcher");
    let marker = dir.path().join("go-was-invoked");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&launcher).unwrap();
    fs::write(
        outside.join("go.mod"),
        "module example.com/outside\n\ngo 1.99\n",
    )
    .unwrap();
    symlink(outside.join("go.mod"), root.join("go.mod")).unwrap();
    let go = launcher.join("go");
    fs::write(
        &go,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&go, fs::Permissions::from_mode(0o755)).unwrap();
    let overrides = BTreeMap::from([(std::ffi::OsString::from("PATH"), launcher.into_os_string())]);
    let err = ResolvedGoEnv::resolve(&root, &root, WorkspaceMode::Module, &overrides)
        .expect_err("escaping symlink go.mod must fail");
    assert!(err.to_string().contains("go.mod"), "{err:#}");
    assert!(
        !marker.exists(),
        "go must not be invoked before go.mod containment is checked"
    );
}

#[test]
fn generic_receiver_constraint_preserves_struct_literal_keys_and_drops_func_lits() {
    use cargo_quicksilver::lang::go::{
        helper::{
            GoHelper, GoHelperPackage, GoSiteRequest, GoVariantRequest, RenderSchemaRequest,
            ScanRequest,
        },
        schema::runtime_source,
        toolchain::{ResolvedGoEnv, WorkspaceMode},
    };
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("go.mod"), "module example.com/ctkey\n\ngo 1.21\n").unwrap();
    let src = "package ctkey\nimport \"unsafe\"\ntype Box[T ~[unsafe.Sizeof(struct{ T int }{T: 0})]byte] struct{}\nfunc (b Box[U]) F() int { return 1 }\ntype BoxLit[T ~[unsafe.Sizeof(func(T int) { _ = T })]byte] struct{}\nfunc (b BoxLit[U]) G() int { return 2 }\n";
    fs::write(root.join("ct.go"), src).unwrap();
    let overrides = [("GOFLAGS".into(), "-buildvcs=false".into())]
        .into_iter()
        .collect();
    let env = ResolvedGoEnv::resolve(root, root, WorkspaceMode::Module, &overrides).unwrap();
    assert!(env
        .command(root)
        .args(["build", "-buildvcs=false", "."])
        .status()
        .unwrap()
        .success());
    let helper = GoHelper::ensure(root, &env).unwrap();
    let scan = helper
        .scan(&ScanRequest {
            workspace_root: root.into(),
            packages: vec![GoHelperPackage {
                import_path: "example.com/ctkey".into(),
                dir: root.into(),
                go_files: vec!["ct.go".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(scan.dropped.iter().any(|d| {
        d.fqn.ends_with("::(BoxLit).G") && d.reason == "unsupported generic receiver"
    }));
    let func = scan
        .functions
        .iter()
        .find(|f| f.fqn.ends_with("::(Box).F"))
        .expect("Box.F should be scanned");
    let rendered = helper
        .render_file_schema(&RenderSchemaRequest {
            workspace_root: root.into(),
            rel_path: "ct.go".into(),
            package_generic_types: scan.package_generic_types["example.com/ctkey"].clone(),
            clean_sha256: format!("{:x}", Sha256::digest(src.as_bytes())),
            sites: vec![GoSiteRequest {
                site_id: 1,
                slot: 0,
                fqn: func.fqn.clone(),
                body_start_byte: func.body_start_byte,
                body_end_byte: func.body_end_byte,
                identity_variant: Some(1),
                variants: vec![GoVariantRequest {
                    index: 0,
                    mutant_id: "m1".into(),
                    kind: "edited".into(),
                    body: "{ return 9 }".into(),
                    ..Default::default()
                }],
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(rendered.patched_source.contains("{T: 0}"));
    fs::write(root.join("ct.go"), &rendered.patched_source).unwrap();
    fs::write(
        root.join("zz_qs_rt_quicksilver.go"),
        runtime_source("ctkey", 1).unwrap(),
    )
    .unwrap();
    let out = env
        .command(root)
        .args(["build", "-buildvcs=false", "."])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
