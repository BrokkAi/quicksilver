//! Edited Swift generations and validation of their staged artifacts.
use crate::capture::EditedMutant;
use crate::config::Config;
use crate::exec::edited::{generation_dir, BuildReport, State, Status};
use crate::schema::qs_mutants_env;
use crate::sitemap::SiteMap;
use crate::types::Paths;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// Swift builds in a separate worktree for each generation. The receipt ties
// the staged binaries and their working directory to the map and generation.
#[derive(Serialize, Deserialize)]
struct SwiftGeneration {
    map_id: String,
    commit: String,
    generation: u32,
    worker: PathBuf,
    manifest_sha256: String,
    worker_diff_sha256: String,
    binaries: BTreeMap<String, String>,
}

fn swift_binary_hashes(run_dir: &Path) -> Result<BTreeMap<String, String>> {
    fn runtime_file_hash(path: &Path, root: &Path) -> Result<String> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        super::package::artifact(path, root, &mut hash, 0)?;
        Ok(crate::util::hex(&hash.finalize()))
    }
    fn runtime_tree(name: &str) -> bool {
        [
            ".bundle",
            ".resources",
            ".framework",
            ".xcframework",
            ".xctest",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
    }
    fn runtime_library(name: &str) -> bool {
        name.ends_with(".dylib") || name.ends_with(".so") || name.contains(".so.")
    }
    fn collect(
        root: &Path,
        canonical_root: &Path,
        path: &Path,
        in_resources: bool,
        ancestors: &mut Vec<PathBuf>,
        hashes: &mut BTreeMap<String, String>,
    ) -> Result<()> {
        let canonical = path.canonicalize()?;
        anyhow::ensure!(
            canonical.starts_with(canonical_root),
            "Swift resource escapes generation directory"
        );
        anyhow::ensure!(
            !ancestors.contains(&canonical),
            "Swift resource contains a symlink cycle"
        );
        ancestors.push(canonical);
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let resources = in_resources || runtime_tree(&name);
            let relative = || -> Result<String> {
                Ok(path
                    .strip_prefix(root)?
                    .to_str()
                    .context("non-UTF-8 Swift artifact path")?
                    .to_owned())
            };
            if kind.is_symlink() && (resources || runtime_library(&name)) {
                // Record the link as well as its destination contents. A
                // replaced link can otherwise silently select other resources.
                let target = std::fs::read_link(&path)?;
                hashes.insert(
                    relative()?,
                    format!(
                        "link:{}",
                        crate::util::sha256_bytes(target.as_os_str().as_encoded_bytes())
                    ),
                );
                let resolved = path.canonicalize()?;
                anyhow::ensure!(
                    resolved.starts_with(canonical_root),
                    "Swift resource escapes generation directory"
                );
                if resolved.is_dir() {
                    anyhow::ensure!(
                        resources,
                        "Swift dynamic library link points to a directory"
                    );
                    collect(root, canonical_root, &path, true, ancestors, hashes)?;
                } else {
                    anyhow::ensure!(
                        resolved.is_file(),
                        "Swift resource is not a regular file or directory"
                    );
                    hashes.insert(
                        format!("{}/", relative()?),
                        runtime_file_hash(&path, canonical_root)?,
                    );
                }
            } else if kind.is_dir() {
                if resources {
                    // Include empty bundles and directories in the receipt.
                    hashes.insert(relative()?, "directory".into());
                }
                collect(root, canonical_root, &path, resources, ancestors, hashes)?;
            } else if kind.is_file() {
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    entry.metadata()?.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                if resources || executable || runtime_library(&name) || name.ends_with(".xctest") {
                    hashes.insert(relative()?, runtime_file_hash(&path, canonical_root)?);
                }
            }
        }
        ancestors.pop();
        Ok(())
    }
    let manifest: crate::exec::test::BinariesManifest =
        serde_json::from_slice(&std::fs::read(run_dir.join("manifest.json"))?)?;
    anyhow::ensure!(
        manifest.language == crate::lang::Language::Swift,
        "generation manifest is not Swift"
    );
    let mut binaries = BTreeMap::new();
    if !manifest.tests.is_empty() {
        anyhow::ensure!(
            manifest.tests.iter().all(|test| test.binary == "build"),
            "invalid Swift generation test binary path"
        );
        let binary = run_dir.join("build");
        let metadata = std::fs::symlink_metadata(&binary)
            .with_context(|| format!("missing Swift test artifacts {}", binary.display()))?;
        anyhow::ensure!(
            metadata.file_type().is_dir(),
            "Swift test artifacts must be a real directory"
        );
        let canonical_root = run_dir.canonicalize()?;
        collect(
            run_dir,
            &canonical_root,
            &binary,
            false,
            &mut Vec::new(),
            &mut binaries,
        )?;
    }
    anyhow::ensure!(
        manifest.tests.is_empty() || !binaries.is_empty(),
        "Swift test artifacts are missing"
    );
    Ok(binaries)
}

fn swift_worker_diff_hash(worker: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let root = crate::worktree::repo_of(worker)?.toplevel.canonicalize()?;
    let output = std::process::Command::new("git")
        .current_dir(&root)
        .args(["diff", "--binary", "HEAD", "--"])
        .output()
        .context("inspect Swift generation worker")?;
    anyhow::ensure!(
        output.status.success(),
        "cannot inspect Swift generation worker"
    );
    // Do not use --exclude-standard: ignored fixtures are runtime inputs too.
    let untracked = std::process::Command::new("git")
        .current_dir(&root)
        .args([
            "ls-files",
            "--others",
            "-z",
            "--exclude=.build/",
            "--exclude=.quicksilver/",
        ])
        .output()
        .context("list Swift generation worker inputs")?;
    anyhow::ensure!(
        untracked.status.success(),
        "cannot list Swift generation worker inputs"
    );
    let mut names: Vec<_> = untracked
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_unstable();
    let mut hash = Sha256::new();
    hash.update(b"swift-worker-inputs-v2\0");
    hash.update((output.stdout.len() as u64).to_le_bytes());
    hash.update(output.stdout);
    for raw in names {
        let name = std::str::from_utf8(raw).context("non-UTF8 Swift worker input path")?;
        let path = root.join(name.trim_end_matches('/'));
        let metadata = std::fs::symlink_metadata(&path)?;
        // Git reports nested repositories as directory entries. They are a
        // separate source tree, not files to scan here.
        if metadata.file_type().is_dir() {
            continue;
        }
        hash.update((raw.len() as u64).to_le_bytes());
        hash.update(raw);
        if metadata.file_type().is_symlink() {
            hash.update(b"link\0");
            let target = std::fs::read_link(&path)?;
            let target = target.as_os_str().as_encoded_bytes();
            hash.update((target.len() as u64).to_le_bytes());
            hash.update(target);
        } else {
            hash.update(b"file\0");
        }
        super::package::artifact(&path, &root, &mut hash, 0)?;
    }
    Ok(crate::util::hex(&hash.finalize()))
}

pub(crate) fn validate_generation(
    cfg: &Config,
    map: &SiteMap,
    run_dir: &Path,
    generation: u32,
) -> Result<PathBuf> {
    let receipt: SwiftGeneration = serde_json::from_slice(
        &std::fs::read(run_dir.join("swift-generation.json"))
            .context("missing Swift generation receipt; run `quicksilver build --rebuild`")?,
    )?;
    anyhow::ensure!(
        receipt.map_id == map.map_id
            && receipt.commit == map.commit
            && receipt.generation == generation,
        "Swift generation does not match the map; run `quicksilver build --rebuild`"
    );
    anyhow::ensure!(receipt.worker.is_dir() && crate::worktree::head(&receipt.worker)? == map.commit,
        "Swift generation worker is missing or at a different commit; run `quicksilver build --rebuild`");
    super::verify(cfg, map, &receipt.worker, false)?;
    anyhow::ensure!(
        swift_worker_diff_hash(&receipt.worker)? == receipt.worker_diff_sha256,
        "Swift generation worker changed; run `quicksilver build --rebuild`"
    );
    anyhow::ensure!(
        crate::util::sha256_file(&run_dir.join("manifest.json"))? == receipt.manifest_sha256
            && swift_binary_hashes(run_dir)? == receipt.binaries,
        "Swift generation binaries changed; run `quicksilver build --rebuild`"
    );
    Ok(receipt.worker)
}

pub(crate) fn build(
    cfg: &Config,
    paths: &Paths,
    map: &SiteMap,
    state: &mut State,
    set: &[EditedMutant],
    report: &mut BuildReport,
) -> Result<()> {
    anyhow::ensure!(
        crate::worktree::head(&cfg.repo_root)? == map.commit,
        "Swift map is not for HEAD; run `quicksilver map` again"
    );
    let generation = state
        .generation
        .checked_add(1)
        .context("Swift generation overflow")?;
    let run_dir = generation_dir(paths, generation);
    let mut next_index = BTreeMap::<u32, u32>::new();
    let mut activation = BTreeMap::<String, Vec<(u32, u32)>>::new();
    for mutant in set {
        let mut seen = BTreeSet::new();
        for edit in &mutant.edits {
            anyhow::ensure!(
                map.site(edit.site_id).is_some() && seen.insert(edit.site_id),
                "mutant {} has an unknown or repeated Swift site",
                mutant.id
            );
            let index = next_index.entry(edit.site_id).or_default();
            activation
                .entry(mutant.id.clone())
                .or_default()
                .push((edit.site_id, *index));
            *index = index.checked_add(1).context("too many Swift variants")?;
        }
    }
    let mut arms = Vec::new();
    for mutant in set {
        let active = qs_mutants_env(
            activation
                .get(&mutant.id)
                .context("Swift mutant has no edits")?,
        )
        .1;
        for edit in &mutant.edits {
            arms.push((edit.site_id, active.clone(), edit.body.clone()));
        }
    }
    // A failed or interrupted attempt must never leave an old Built status
    // pointing to a worker that a retry may replace.
    for record in &mut state.records {
        if activation.contains_key(&record.mutant.id) {
            record.status = Status::Pending;
        }
    }
    state.save(paths)?;
    if run_dir.exists() {
        std::fs::remove_dir_all(&run_dir)?;
    }
    // Independent scratch sessions may share a repository's worktree root.
    // Include the state directory in the worker name so their generations
    // cannot reset each other's source trees.
    let scratch = crate::util::sha256_bytes(paths.state.as_os_str().as_encoded_bytes());
    let worker_name = |number| format!("edited-{}-{number}", &scratch[..16]);
    let worker = super::worker(cfg, &worker_name(generation), &map.commit)?;
    super::verify(cfg, map, &worker, true)?;
    super::compile(cfg, map, &worker, &run_dir, &arms)?;
    let receipt = SwiftGeneration {
        map_id: map.map_id.clone(),
        commit: map.commit.clone(),
        generation,
        worker_diff_sha256: swift_worker_diff_hash(&worker)?,
        worker,
        manifest_sha256: crate::util::sha256_file(&run_dir.join("manifest.json"))?,
        binaries: swift_binary_hashes(&run_dir)?,
    };
    crate::util::write_atomic(
        &run_dir.join("swift-generation.json"),
        serde_json::to_vec_pretty(&receipt)?,
    )?;
    for record in &mut state.records {
        if let Some(active) = activation.remove(&record.mutant.id) {
            record.status = Status::Built {
                generation,
                activation: active,
                direct: false,
            };
            report
                .results
                .push((record.mutant.clone(), record.status.clone()));
        }
    }
    state.generation = generation;
    state.save(paths)?;
    // Only the current generation can be re-tested. Reclaim its predecessor
    // after publishing the new receipt and state.
    if generation > 1 {
        let previous = generation - 1;
        let _ = std::fs::remove_dir_all(generation_dir(paths, previous));
        if let Ok(repo) = crate::worktree::repo_of(&cfg.repo_root) {
            let old_worker = paths.workers.join(worker_name(previous));
            crate::worktree::remove_for(&repo, &old_worker, false);
        }
    }
    report.generation = generation;
    report.builds = 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::test::{BinariesManifest, ManifestTest};

    #[test]
    fn swift_worker_hash_tracks_untracked_and_ignored_fixtures() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let git = |args: &[&str]| -> Result<()> {
            let output = std::process::Command::new("git")
                .current_dir(root)
                .args(args)
                .output()?;
            anyhow::ensure!(
                output.status.success(),
                "git failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        std::fs::write(root.join(".gitignore"), "*.json\n")?;
        std::fs::write(root.join("tracked"), "base")?;
        git(&["add", ".gitignore", "tracked"])?;
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "initial",
        ])?;
        let package = root.join("packages/app");
        let sibling = root.join("packages/dependency");
        std::fs::create_dir_all(&package)?;
        std::fs::create_dir_all(&sibling)?;
        let before = swift_worker_diff_hash(&package)?;
        std::fs::write(package.join("Foo.json"), "fixture")?;
        let added = swift_worker_diff_hash(&package)?;
        assert_ne!(before, added);
        std::fs::write(package.join("Foo.json"), "changed")?;
        assert_ne!(added, swift_worker_diff_hash(&package)?);
        std::fs::remove_file(package.join("Foo.json"))?;
        assert_eq!(before, swift_worker_diff_hash(&package)?);
        std::fs::write(sibling.join("fixture.txt"), "sibling")?;
        assert_ne!(before, swift_worker_diff_hash(&package)?);
        let with_sibling = swift_worker_diff_hash(&package)?;
        std::fs::create_dir_all(package.join(".build"))?;
        std::fs::write(package.join(".build/cache"), "generated")?;
        std::fs::create_dir_all(root.join(".quicksilver"))?;
        std::fs::write(root.join(".quicksilver/state"), "generated")?;
        assert_eq!(with_sibling, swift_worker_diff_hash(&package)?);
        Ok(())
    }

    #[test]
    fn swift_resource_bundles_detect_changes_and_removal() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let run_dir = tmp.path();
        let scratch = run_dir.join("build/debug");
        let mac = scratch.join("Package.bundle/Contents/Resources");
        let linux = scratch.join("Package.resources/nested");
        std::fs::create_dir_all(&mac)?;
        std::fs::create_dir_all(&linux)?;
        std::fs::write(scratch.join("Tests.xctest"), b"test binary")?;
        std::fs::write(mac.join("fixture.txt"), b"mac resource")?;
        std::fs::write(linux.join("fixture.json"), b"linux resource")?;
        let manifest = BinariesManifest {
            language: crate::lang::Language::Swift,
            tests: vec![ManifestTest {
                binary: "build".into(),
                name: "test".into(),
                cwd_rel: String::new(),
                id: "test".into(),
                package: String::new(),
            }],
            ..Default::default()
        };
        std::fs::write(
            run_dir.join("manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let original = swift_binary_hashes(run_dir)?;
        assert!(original.contains_key("build/debug/Package.bundle/Contents/Resources/fixture.txt"));
        assert!(original.contains_key("build/debug/Package.resources/nested/fixture.json"));
        std::fs::write(mac.join("fixture.txt"), b"changed")?;
        assert_ne!(original, swift_binary_hashes(run_dir)?);
        std::fs::write(mac.join("fixture.txt"), b"mac resource")?;
        assert_eq!(original, swift_binary_hashes(run_dir)?);
        std::fs::remove_file(linux.join("fixture.json"))?;
        assert_ne!(original, swift_binary_hashes(run_dir)?);
        std::fs::write(linux.join("fixture.json"), b"linux resource")?;
        assert_eq!(original, swift_binary_hashes(run_dir)?);
        std::fs::remove_dir_all(scratch.join("Package.bundle"))?;
        assert_ne!(original, swift_binary_hashes(run_dir)?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn swift_resource_links_track_target_contents() -> Result<()> {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir()?;
        let run_dir = tmp.path();
        let resources = run_dir.join("build/Package.bundle");
        std::fs::create_dir_all(&resources)?;
        std::fs::write(resources.join("actual"), b"one")?;
        symlink("actual", resources.join("link"))?;
        let manifest = BinariesManifest {
            language: crate::lang::Language::Swift,
            tests: vec![ManifestTest {
                binary: "build".into(),
                name: "test".into(),
                cwd_rel: String::new(),
                id: "test".into(),
                package: String::new(),
            }],
            ..Default::default()
        };
        std::fs::write(
            run_dir.join("manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let original = swift_binary_hashes(run_dir)?;
        std::fs::write(resources.join("actual"), b"two")?;
        assert_ne!(original, swift_binary_hashes(run_dir)?);
        std::fs::remove_file(resources.join("link"))?;
        symlink("missing", resources.join("link"))?;
        assert!(swift_binary_hashes(run_dir).is_err());
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn swift_framework_and_runtime_links_track_identity_and_reject_escapes() -> Result<()> {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let root = tmp.path();
        let build = root.join("build");
        let framework = build.join("Kit.framework");
        for version in ["A", "B"] {
            let dir = framework.join("Versions").join(version);
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("Kit"), b"identical binary")?;
        }
        symlink("A", framework.join("Versions/Current"))?;
        symlink("Versions/Current/Kit", framework.join("Kit"))?;
        std::fs::write(build.join("libreal.so.1"), b"library")?;
        std::fs::write(build.join("libother.so.1"), b"library")?;
        symlink("libreal.so.1", build.join("libalias.so"))?;
        symlink("unrelated-first", build.join("scratch-link"))?;
        let xc = build.join("Another.xcframework/macos");
        std::fs::create_dir_all(&xc)?;
        std::fs::write(xc.join("resource.txt"), b"one")?;
        let test_bundle = build.join("Tests.xctest/Contents/Resources");
        std::fs::create_dir_all(&test_bundle)?;
        std::fs::write(test_bundle.join("data.txt"), b"test data")?;
        let manifest = BinariesManifest {
            language: crate::lang::Language::Swift,
            tests: vec![ManifestTest {
                binary: "build".into(),
                name: "test".into(),
                cwd_rel: String::new(),
                id: "test".into(),
                package: String::new(),
            }],
            ..Default::default()
        };
        std::fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
        let original = swift_binary_hashes(root)?;
        assert!(original.contains_key("build/Kit.framework/Versions/Current"));
        assert!(original.contains_key("build/Kit.framework/Kit"));
        assert!(original.contains_key("build/libalias.so"));
        assert!(original.contains_key("build/Another.xcframework/macos/resource.txt"));
        assert!(original.contains_key("build/Tests.xctest/Contents/Resources/data.txt"));
        assert!(!original.contains_key("build/scratch-link"));
        std::fs::remove_file(framework.join("Versions/Current"))?;
        symlink("B", framework.join("Versions/Current"))?;
        assert_ne!(original, swift_binary_hashes(root)?);
        std::fs::remove_file(framework.join("Versions/Current"))?;
        symlink("A", framework.join("Versions/Current"))?;
        std::fs::remove_file(framework.join("Kit"))?;
        symlink("Versions/B/Kit", framework.join("Kit"))?;
        assert_ne!(original, swift_binary_hashes(root)?);
        std::fs::remove_file(framework.join("Kit"))?;
        symlink("Versions/Current/Kit", framework.join("Kit"))?;
        assert_eq!(original, swift_binary_hashes(root)?);
        std::fs::remove_file(build.join("libalias.so"))?;
        symlink("libother.so.1", build.join("libalias.so"))?;
        assert_ne!(original, swift_binary_hashes(root)?);
        std::fs::remove_file(build.join("libalias.so"))?;
        symlink(outside.path(), build.join("libalias.so"))?;
        assert!(swift_binary_hashes(root).is_err());
        std::fs::remove_file(build.join("libalias.so"))?;
        symlink("libreal.so.1", build.join("libalias.so"))?;
        std::fs::remove_file(framework.join("Versions/Current"))?;
        symlink("..", framework.join("Versions/Current"))?;
        assert!(swift_binary_hashes(root).is_err());
        std::fs::remove_file(framework.join("Versions/Current"))?;
        symlink("A", framework.join("Versions/Current"))?;
        std::fs::rename(&build, root.join("actual-build"))?;
        symlink("actual-build", &build)?;
        assert!(swift_binary_hashes(root).is_err());
        std::fs::remove_file(&build)?;
        std::fs::rename(root.join("actual-build"), &build)?;
        let mut invalid_manifest = manifest;
        invalid_manifest.tests[0].binary = "elsewhere".into();
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_vec(&invalid_manifest)?,
        )?;
        assert!(swift_binary_hashes(root).is_err());
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn swift_runtime_hash_tracks_executable_bits_for_files_and_links() -> Result<()> {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let bundle = root.join("build/Tests.xctest/Contents/MacOS");
        let helpers = root.join("build/Package.bundle");
        std::fs::create_dir_all(&bundle)?;
        std::fs::create_dir_all(&helpers)?;
        let binary = bundle.join("Tests");
        let helper = helpers.join("helper");
        std::fs::write(&binary, b"test executable")?;
        std::fs::write(&helper, b"helper executable")?;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))?;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755))?;
        symlink("helper", helpers.join("linked-helper"))?;
        let manifest = BinariesManifest {
            language: crate::lang::Language::Swift,
            tests: vec![ManifestTest {
                binary: "build".into(),
                name: "test".into(),
                cwd_rel: String::new(),
                id: "test".into(),
                package: String::new(),
            }],
            ..Default::default()
        };
        std::fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
        let original = swift_binary_hashes(root)?;
        let binary_key = "build/Tests.xctest/Contents/MacOS/Tests";
        let link_key = "build/Package.bundle/linked-helper/";
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o744))?;
        let changed = swift_binary_hashes(root)?;
        assert_ne!(original.get(binary_key), changed.get(binary_key));
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))?;
        assert_eq!(original, swift_binary_hashes(root)?);
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o744))?;
        let changed = swift_binary_hashes(root)?;
        assert_ne!(original.get(link_key), changed.get(link_key));
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755))?;
        assert_eq!(original, swift_binary_hashes(root)?);
        Ok(())
    }
}
