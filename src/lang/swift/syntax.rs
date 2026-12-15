//! SwiftSyntax-based discovery and source instrumentation.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
};

use super::environment::{self, Environment};
use crate::sitemap::SwiftShadows;

pub(super) const SOURCES: &[(&str, &str)] = &[
    ("helper.swift", include_str!("helper.swift")),
    ("index.swift", include_str!("index.swift")),
    ("index.h", include_str!("index.h")),
];
static TOOLCHAINS: OnceLock<Mutex<BTreeMap<String, Toolchain>>> = OnceLock::new();
#[derive(Clone)]
struct Toolchain {
    host: PathBuf,
    index_library: PathBuf,
    key: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Function {
    pub name: String,
    pub start_byte: usize,
    pub body_start_byte: usize,
    pub body_end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub replacements: Vec<String>,
    pub dropped: Option<String>,
    pub needs_index: bool,
    candidate: Option<IndexCandidate>,
}

/// A SwiftSyntax name token and the built-ins the helper would allow if the
/// compiler confirms the declaration is an ordinary method.
#[derive(Debug, Clone, Deserialize, Serialize)]
struct IndexCandidate {
    name: String,
    line: usize,
    column: usize,
    offset: usize,
    escaped: bool,
    replacements: Vec<String>,
}
fn toolchain(env: &Environment) -> Result<Toolchain> {
    let mut hash = Sha256::new();
    for (name, text) in SOURCES {
        hash.update(name.as_bytes());
        hash.update(text.as_bytes());
    }
    hash.update(env.digest().as_bytes());
    let env_key = format!("{:x}", hash.finalize());
    let cache = TOOLCHAINS.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Some(tc) = cache.lock().unwrap().get(&env_key).cloned() {
        return Ok(tc);
    }
    let output = env
        .command("swiftc")
        .arg("-print-target-info")
        .output()
        .context("run swiftc -print-target-info")?;
    if !output.status.success() {
        bail!(
            "swiftc -print-target-info: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let info: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let resource = info
        .pointer("/paths/runtimeResourcePath")
        .and_then(|v| v.as_str())
        .context("missing Swift runtimeResourcePath")?;
    let resource = Path::new(resource);
    let library = format!("libIndexStore.{}", std::env::consts::DLL_EXTENSION);
    let mut hash = Sha256::new();
    hash.update(env_key.as_bytes());
    hash.update(&output.stdout);
    let tc = Toolchain {
        host: resource.join("host"),
        index_library: resource
            .parent()
            .context("invalid Swift resource directory")?
            .join(library),
        key: format!("{:x}", hash.finalize()),
    };
    cache.lock().unwrap().insert(env_key, tc.clone());
    Ok(tc)
}
fn helper(session: &Path, env: &Environment) -> Result<PathBuf> {
    let tc = toolchain(env)?;
    let bin = session.join("bin");
    std::fs::create_dir_all(&bin)?;
    let target = bin.join(format!("qs-swift-helper-{}", &tc.key[..24]));
    if target.is_file() {
        return Ok(target);
    }
    let tmp_root = session.join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    let scratch = tempfile::Builder::new()
        .prefix("swift-helper-")
        .tempdir_in(tmp_root)?;
    let dir = scratch.path();
    let output_bin = dir.join("helper");
    for (name, contents) in SOURCES {
        std::fs::write(dir.join(name), contents)?;
    }
    let output = env
        .command("swiftc")
        .arg("-parse-as-library")
        .arg("-I")
        .arg(&tc.host)
        .arg("-L")
        .arg(&tc.host)
        .args(["-Xlinker", "-rpath", "-Xlinker"])
        .arg(&tc.host)
        .arg("-module-cache-path")
        .arg(dir.join("module-cache"))
        .arg("-import-objc-header")
        .arg(dir.join("index.h"))
        .arg(dir.join("helper.swift"))
        .arg(dir.join("index.swift"))
        .arg("-o")
        .arg(&output_bin)
        .output()
        .context("compile SwiftSyntax helper")?;
    if !output.status.success() {
        bail!(
            "SwiftSyntax helper compilation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::rename(&output_bin, &target)?;
    Ok(target)
}
const PROTOCOL_VERSION: u64 = 1;

fn call(session: &Path, mut request: serde_json::Value) -> Result<serde_json::Value> {
    request
        .as_object_mut()
        .context("SwiftSyntax request must be an object")?
        .insert("version".into(), PROTOCOL_VERSION.into());
    let env = environment::current()?;
    let mut child = env
        .command(helper(session, &env)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start SwiftSyntax helper")?;
    child
        .stdin
        .take()
        .context("missing helper stdin")?
        .write_all(&serde_json::to_vec(&request)?)?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "SwiftSyntax helper failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let mut response: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("decode SwiftSyntax helper response")?;
    anyhow::ensure!(
        response.get("version").and_then(|v| v.as_u64()) == Some(PROTOCOL_VERSION),
        "unsupported SwiftSyntax helper protocol version"
    );
    anyhow::ensure!(
        response.get("ok").and_then(|v| v.as_bool()) == Some(true),
        "SwiftSyntax helper returned an unsuccessful response"
    );
    response
        .as_object_mut()
        .and_then(|v| v.remove("value"))
        .context("missing SwiftSyntax helper value")
}
pub(crate) fn scan(session: &Path, source: &str) -> Result<Vec<Function>> {
    scan_with_types(session, source, None)
}

#[derive(Deserialize)]
pub(super) struct Discovery {
    pub shadows: SwiftShadows,
    pub functions: Vec<Vec<Function>>,
}

#[derive(Serialize)]
pub(super) struct IndexTarget<'a> {
    module: &'a str,
    files: &'a [PathBuf],
    candidates: Vec<Vec<&'a IndexCandidate>>,
}

type MethodOffsets = Vec<Vec<usize>>;

/// The baseline index includes tests and dependencies. Open its units once
/// for all selected modules and attach each response to its request.
pub(super) fn read_index(
    session: &Path,
    store: &Path,
    targets: &BTreeMap<&str, IndexTarget<'_>>,
) -> Result<BTreeMap<String, MethodOffsets>> {
    let tc = toolchain(&environment::current()?)?;
    let results: Vec<Option<MethodOffsets>> = serde_json::from_value(call(
        session,
        serde_json::json!({"cmd":"index","source":"","index":{
            "library":tc.index_library,"store":store,"targets":targets.values().collect::<Vec<_>>()
        }}),
    )?)?;
    anyhow::ensure!(
        results.len() == targets.len(),
        "Swift index target count mismatch"
    );
    let mut evidence = BTreeMap::new();
    for ((&name, request), result) in targets.iter().zip(results) {
        if let Some(methods) = result.filter(|methods| request.valid_offsets(methods)) {
            evidence.insert(name.to_owned(), methods);
        } else {
            eprintln!(
                "warning: incomplete Swift index for {name}, retaining conservative exclusions"
            );
        }
    }
    Ok(evidence)
}

impl IndexTarget<'_> {
    fn valid_offsets(&self, methods: &MethodOffsets) -> bool {
        methods.len() == self.files.len()
            && methods
                .iter()
                .zip(&self.candidates)
                .all(|(offsets, tokens)| {
                    offsets.windows(2).all(|w| w[0] < w[1])
                        && offsets.iter().all(|offset| {
                            tokens
                                .binary_search_by_key(offset, |token| token.offset)
                                .is_ok()
                        })
                })
    }
}

impl Discovery {
    /// Keep the compiler's view of the whole target, including files outside
    /// the selection that can introduce conformances. Only send name tokens
    /// for methods that discovery can use.
    pub(super) fn index_target<'a>(
        &'a self,
        module: &'a str,
        files: &'a [PathBuf],
        indices: &[usize],
    ) -> Option<IndexTarget<'a>> {
        let mut candidates = vec![Vec::new(); files.len()];
        for (&i, functions) in indices.iter().zip(&self.functions) {
            candidates[i].extend(functions.iter().filter_map(|f| f.candidate.as_ref()));
        }
        candidates
            .iter()
            .any(|c| !c.is_empty())
            .then_some(IndexTarget {
                module,
                files,
                candidates,
            })
    }

    pub(super) fn apply_index(&mut self, indices: &[usize], methods: &MethodOffsets) {
        for (&i, functions) in indices.iter().zip(&mut self.functions) {
            for f in functions {
                if let Some(candidate) = f.candidate.take() {
                    if methods[i].binary_search(&candidate.offset).is_ok() {
                        f.dropped = None;
                        f.replacements = candidate.replacements;
                        f.needs_index = false;
                    }
                }
            }
        }
    }
}

pub(super) fn discover_target(
    session: &Path,
    sources: &[String],
    indices: &[usize],
) -> Result<Discovery> {
    let result: Discovery = serde_json::from_value(call(
        session,
        serde_json::json!({"cmd":"discover", "source":"", "sources":sources, "indices":indices}),
    )?)?;
    anyhow::ensure!(
        result.functions.len() == indices.len(),
        "SwiftSyntax discovery count mismatch"
    );
    Ok(result)
}

#[cfg(test)]
pub(crate) fn target_types(session: &Path, sources: &[String]) -> Result<SwiftShadows> {
    Ok(serde_json::from_value(call(
        session,
        serde_json::json!({"cmd":"types", "source":"", "sources":sources}),
    )?)?)
}

pub(crate) fn scan_batch(
    session: &Path,
    sources: &[&str],
    shadows: &SwiftShadows,
    ordinary: &[usize],
) -> Result<Vec<Vec<Function>>> {
    let functions: Vec<Vec<Function>> = serde_json::from_value(call(
        session,
        serde_json::json!({"cmd":"scanBatch", "source":"", "sources":sources, "shadows":shadows, "ordinary":[ordinary]}),
    )?)?;
    anyhow::ensure!(
        functions.len() == sources.len(),
        "SwiftSyntax scan count mismatch"
    );
    Ok(functions)
}

pub(crate) fn scan_with_types(
    session: &Path,
    source: &str,
    shadows: Option<&SwiftShadows>,
) -> Result<Vec<Function>> {
    Ok(serde_json::from_value(call(
        session,
        serde_json::json!({"cmd":"scan", "source":source, "shadows":shadows}),
    )?)?)
}
pub(crate) type RenderArms = BTreeMap<usize, (u32, Vec<(String, String)>)>;

pub(super) fn render(
    session: &Path,
    source: &str,
    arms: &RenderArms,
    shadows: &SwiftShadows,
    ordinary: &[usize],
) -> Result<String> {
    let arms: Vec<_> = arms.iter().map(|(key, (site, variants))| serde_json::json!({"key":key,"site":site,"variants":variants})).collect();
    Ok(serde_json::from_value(call(
        session,
        serde_json::json!({"cmd":"render", "source":source, "arms":arms, "shadows":shadows, "ordinary":[ordinary]}),
    )?)?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn helper_uses_effective_environment_and_keys_cache_by_it() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("toolchain");
        std::fs::create_dir(&bin).unwrap();
        let compiler = bin.join("swiftc");
        std::fs::write(
            &compiler,
            r##"#!/bin/sh
printf '%s:%s\n' "$QS_SWIFT_TEST_SETTING" "$1" >> "$QS_SWIFT_TEST_TRACE"
if [ "$1" = '-print-target-info' ]; then
  printf '%s\n' '{"paths":{"runtimeResourcePath":"/fixture"}}'
  exit 0
fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = '-o' ]; then shift; printf 'helper' > "$1"; exit 0; fi
  shift
done
exit 1
"##,
        )
        .unwrap();
        std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o755)).unwrap();
        let trace = temp.path().join("trace");
        let mut values = BTreeMap::new();
        values.insert("PATH".into(), bin.into_os_string());
        let first_env = Environment::from_values(
            values.clone(),
            [
                ("QS_SWIFT_TEST_TRACE".into(), trace.clone().into_os_string()),
                ("QS_SWIFT_TEST_SETTING".into(), "first".into()),
            ],
        );
        let first = helper(temp.path(), &first_env).unwrap();
        values.insert("UNRELATED_SESSION_VARIABLE".into(), "different".into());
        let same_env = Environment::from_values(
            values.clone(),
            [
                ("QS_SWIFT_TEST_TRACE".into(), trace.clone().into_os_string()),
                ("QS_SWIFT_TEST_SETTING".into(), "first".into()),
            ],
        );
        assert_eq!(helper(temp.path(), &same_env).unwrap(), first);
        let second_env = Environment::from_values(
            values,
            [
                ("QS_SWIFT_TEST_TRACE".into(), trace.clone().into_os_string()),
                ("QS_SWIFT_TEST_SETTING".into(), "second".into()),
            ],
        );
        let second = helper(temp.path(), &second_env).unwrap();
        assert_ne!(first, second);
        let log = std::fs::read_to_string(trace).unwrap();
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            [
                "first:-print-target-info",
                "first:-parse-as-library",
                "second:-print-target-info",
                "second:-parse-as-library"
            ]
        );
    }

    #[test]
    fn type_shadows_cover_cross_file_aliases_and_escaped_swift_type() {
        if std::process::Command::new("swiftc")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }

        let session = tempfile::tempdir().unwrap();
        let sources = [
            "struct Outer<Int> { struct Inner { let value: Int } }".to_string(),
            "typealias Alias<T> = Outer<T>.Inner".to_string(),
            "extension Alias { func identity() -> Int { value } }".to_string(),
            "struct `Swift` { struct Int {} }".to_string(),
            "func f() -> Swift.Int { Swift.Int() }".to_string(),
        ];
        let alias_shadows = target_types(session.path(), &sources[..3]).unwrap();

        let alias_functions =
            scan_with_types(session.path(), &sources[2], Some(&alias_shadows)).unwrap();
        let [identity] = alias_functions.as_slice() else {
            panic!("expected one alias extension function, got {alias_functions:?}");
        };
        assert!(identity.dropped.is_none());
        assert!(
            identity.replacements.is_empty(),
            "generic Int shadow should prevent integer replacements: {:?}",
            identity.replacements,
        );

        let swift_shadows = target_types(session.path(), &sources[3..]).unwrap();
        let swift_functions =
            scan_with_types(session.path(), &sources[4], Some(&swift_shadows)).unwrap();
        let [function] = swift_functions.as_slice() else {
            panic!("expected one Swift shadow function, got {swift_functions:?}");
        };
        assert!(
            function.dropped.is_some(),
            "Swift.Int resolves to the nested user type, not the Swift module"
        );
    }
    #[test]
    fn implicit_builder_witnesses_are_dropped_and_rescanned() {
        if std::process::Command::new("swiftc")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let session = tempfile::tempdir().unwrap();
        let source = r#"
protocol BuilderProtocol {}
struct Candidate: BuilderProtocol {
    func single() -> Int { 1 }
    func multiple() -> Int { 1; 2 }
    func voidMethod() { print("x") }
    func conditional() -> Int {
        #if DEBUG
        return 1
        #else
        return 2
        #endif
    }
    func closure() -> Int { let f = { return 1 }; f() }
    func innerDecl() -> Int { func f() -> Int { return 1 }; f() }
    func explicit(_ x: Bool) -> Int { if x { return 1 }; return 2 }
    @MainActorCustomBuilder func fakeAttribute() -> Int { return 1 }
    @available(*, deprecated) func allowedAttribute() -> Int { return 1 }
    struct Nested { func ordinary() -> Int { 1 } }
}
struct Plain {
    func ordinary() -> Int { 1 }
    struct NestedWitness: BuilderProtocol { func nested() -> Int { 1 } }
}
extension Plain { func separate() -> Int { 2 } }
extension Plain: BuilderProtocol { func witness() -> Int { 3 } }
func free() -> Int { 4 }
"#;
        let functions = scan(session.path(), source).unwrap();
        let get = |name: &str| {
            functions
                .iter()
                .find(|function| function.name.contains(name))
                .unwrap_or_else(|| panic!("missing {name}: {functions:?}"))
        };
        for name in [
            ".single(",
            ".multiple(",
            ".voidMethod(",
            ".conditional(",
            ".closure(",
            ".innerDecl(",
            ".witness(",
            ".nested(",
        ] {
            let function = get(name);
            assert_eq!(
                function.dropped.as_deref(),
                Some("potential implicit result builder witness"),
                "{}",
                function.name
            );
            assert!(function.replacements.is_empty());
        }
        for name in [
            ".explicit(",
            ".allowedAttribute(",
            "Candidate.Nested.ordinary(",
            "Plain.ordinary(",
            ".separate(",
            "free(",
        ] {
            assert!(get(name).dropped.is_none(), "{}", get(name).name);
        }
        assert_eq!(
            get(".fakeAttribute(").dropped.as_deref(),
            Some("unsupported function attribute")
        );

        // Capturing an edit which removes the only explicit return must rescan as unsafe.
        let edited = source.replace(
            "func explicit(_ x: Bool) -> Int { if x { return 1 }; return 2 }",
            "func explicit(_ x: Bool) -> Int { 2 }",
        );
        let edited_functions = scan(session.path(), &edited).unwrap();
        let edited_function = edited_functions
            .iter()
            .find(|f| f.name.contains(".explicit("))
            .unwrap();
        assert_eq!(
            edited_function.dropped.as_deref(),
            Some("potential implicit result builder witness")
        );
    }
}
