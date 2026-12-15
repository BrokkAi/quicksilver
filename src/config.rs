use crate::types::Paths;
use crate::util::{default_build_jobs, nproc, parse_memory_spec};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    pub language: Option<crate::lang::Language>,
    #[serde(default)]
    pub go: GoFile,

    #[serde(default)]
    pub mutation: crate::production::Selection,
    #[serde(default)]
    pub cargo: CargoFile,
    #[serde(rename = "build-jobs")]
    pub build_jobs: Option<usize>,
    #[serde(rename = "test-jobs")]
    pub test_jobs: Option<usize>,
    #[serde(rename = "build-env", default)]
    pub build_env: BTreeMap<String, String>,
    /// Test binaries from other packages to run with `--package`.
    #[serde(rename = "extra-tests", default)]
    pub extra_tests: Vec<String>,
    #[serde(default)]
    pub package: BTreeMap<String, PackageConfig>,
    /// Minimum seconds per test (by test id or name), for tests with their
    /// own deadlines longer than three times their duration.
    #[serde(rename = "test-budget", default)]
    pub test_budget: BTreeMap<String, f64>,
    /// Variables for every test process; `{sandbox}` in a value is the
    /// process's sandbox directory.
    #[serde(rename = "test-env", default)]
    pub test_env: BTreeMap<String, String>,
    #[serde(default)]
    pub sandbox: SandboxFile,
    #[serde(default)]
    pub map: MapFile,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct GoFile {
    pub tags: Vec<String>,
    pub race: bool,
    pub short: bool,
    pub include_generated: bool,
    pub mod_mode: Option<String>,
    pub bin_target: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct CargoFile {
    pub features: Vec<String>,
    pub all_features: bool,
    pub no_default_features: bool,
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct MapFile {
    /// Test ids (`<binary id>::<name>`, globs allowed) that `map` and `run`
    /// never run, such as timing guards that fail under the switch.
    #[serde(rename = "skip-tests", default)]
    pub skip_tests: Vec<String>,
    /// Project nextest profile for the baseline (default: default).
    #[serde(rename = "nextest-profile")]
    pub nextest_profile: Option<String>,
    /// Make failures outside the mutated packages block mapping too.
    #[serde(rename = "fail-on-extra-baseline", default)]
    pub fail_on_extra_baseline: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PackageConfig {
    #[serde(rename = "extra-tests", default)]
    pub extra_tests: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SandboxFile {
    /// `false` runs tests in the caller's own environment.
    pub enabled: Option<bool>,
    /// Where sandboxes go instead of the system temporary directory: an
    /// absolute path outside any git repository.
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub language: crate::lang::Language,
    pub go: crate::lang::GoConfig,
    pub mutation_target: crate::production::Selection,
    pub cargo_features: crate::features::CargoFeatures,
    pub cargo_profile: crate::cargo_profile::CargoProfile,
    pub repo_root: PathBuf,
    /// `<git common dir>/quicksilver`: where QS's worktrees live.
    pub worktree_root: PathBuf,
    /// The workspace's path below the repository top level (`git rev-parse
    /// --show-prefix`), empty or ending in `/`.
    pub prefix: String,
    pub build_jobs: usize,
    pub test_jobs: usize,
    pub max_build_memory_frac: f64,
    pub max_scratch: Option<u64>,
    pub packages: Vec<String>,
    /// Whether tests of packages depending on `packages` cover them too.
    pub reverse_dependents: bool,
    /// Test binaries (nextest ids) of other packages that also count with
    /// `--package`.
    pub extra_tests: Vec<String>,
    /// Minimum budget in seconds per test id or name.
    pub test_budget: BTreeMap<String, f64>,
    /// `[test-env]`: variables for every test process QS starts.
    pub test_env: BTreeMap<String, String>,
    /// Whether each test process gets its own HOME and TMPDIR.
    pub sandbox: bool,
    /// `[map] skip-tests`: test id globs never run or recorded.
    pub skip_tests: Vec<String>,
    pub nextest_profile: String,
    pub fail_on_extra_baseline: bool,
    /// `[sandbox] dir`: where sandboxes go instead of the system temporary
    /// directory.
    pub sandbox_dir: Option<PathBuf>,
    pub files: Vec<String>,
    pub in_diff: Option<String>,
    pub json: Option<PathBuf>,
    pub resume: bool,
    pub shard: Option<(u32, u32)>,
    pub baseline_runs: u32,
    pub timeout_floor: Duration,
    pub strict_source_isolation: bool,
    pub build_env: BTreeMap<String, String>,
    pub quiet: bool,
    pub schema_max_rounds: u32,
    /// 0 means one batch per crate (no split).
    pub schema_batch_size: usize,
    pub diff_against: Option<PathBuf>,
    /// Identity-mutant gate sample per schema batch. 0 means every site.
    pub identity_sample: usize,
}

impl Config {
    pub fn paths(&self) -> Paths {
        Paths::for_tree(&self.worktree_root, &self.prefix, &self.repo_root)
    }

    pub fn load_file(repo_root: &Path) -> Result<FileConfig> {
        for name in ["quicksilver.toml", ".quicksilver.toml"] {
            let p = repo_root.join(name);
            if p.is_file() {
                let text =
                    std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?;
                return toml::from_str(&text).with_context(|| format!("parse {}", p.display()));
            }
        }
        Ok(FileConfig::default())
    }
}

pub fn parse_shard(s: &str) -> Result<(u32, u32)> {
    let (k, n) = s.split_once('/').context("--shard expects K/N")?;
    let k: u32 = k.parse().context("shard K")?;
    let n: u32 = n.parse().context("shard N")?;
    anyhow::ensure!(n > 0 && k >= 1 && k <= n, "--shard K/N needs 1 <= K <= N");
    Ok((k, n))
}

pub fn merge_config(
    repo_root: PathBuf,
    file: FileConfig,
    cli: &crate::cli::CommonOpts,
    extras: ConfigExtras,
) -> Result<Config> {
    let repo = crate::worktree::repo_of(&repo_root)?;
    let cli_language = cli.lang.as_deref().map(|lang| match lang {
        "go" => crate::lang::Language::Go,
        "swift" => crate::lang::Language::Swift,
        _ => crate::lang::Language::Rust,
    });
    let language = crate::lang::detect_language(&repo_root, cli_language, file.language)?;
    if language == crate::lang::Language::Swift {
        anyhow::ensure!(
            repo_root.join("Package.swift").is_file(),
            "Swift requires a Package.swift manifest in {}",
            repo_root.display()
        );
        anyhow::ensure!(cli.bin.is_none() && !cli.reverse_dependents && cli.extra_tests.is_empty() && file.extra_tests.is_empty(),
            "Swift uses the selected package’s tests and does not support --bin, --reverse-dependents or --extra-tests");
    }
    if !language.uses_mbx() {
        anyhow::ensure!(cli.features.is_empty() && !cli.all_features && !cli.no_default_features && cli.cargo_profile.is_none() && !cli.lib,
            "Cargo-only flags --features, --all-features, --no-default-features, --cargo-profile and --lib cannot be used in {language:?} mode");
    }
    if language != crate::lang::Language::Go {
        anyhow::ensure!(
            cli.go_tags.is_empty()
                && !cli.go_race
                && !cli.go_short
                && cli.go_mod.is_none()
                && !cli.go_include_generated,
            "Go-only --go-* flags cannot be used in {language:?} mode"
        );
    }
    let go = crate::lang::GoConfig {
        tags: if cli.go_tags.is_empty() {
            file.go.tags.clone()
        } else {
            cli.go_tags.clone()
        },
        race: cli.go_race || file.go.race,
        short: cli.go_short || file.go.short,
        include_generated: cli.go_include_generated || file.go.include_generated,
        mod_mode: cli.go_mod.clone().or(file.go.mod_mode.clone()),
        bin_target: cli.bin.clone().or(file.go.bin_target.clone()),
    };
    anyhow::ensure!(
        go.mod_mode
            .as_deref()
            .is_none_or(|m| m == "readonly" || m == "vendor"),
        "Go mod-mode must be readonly or vendor"
    );

    let max_build_memory_frac = cli
        .max_build_memory
        .as_deref()
        .map(parse_memory_spec)
        .transpose()?
        .unwrap_or(0.70);

    let build_jobs = cli
        .build_jobs
        .or(file.build_jobs)
        .unwrap_or_else(|| default_build_jobs(max_build_memory_frac));
    let test_jobs = cli.test_jobs.or(file.test_jobs).unwrap_or_else(nproc);
    let build_env = file.build_env;
    let mut cargo_features =
        if !cli.features.is_empty() || cli.all_features || cli.no_default_features {
            crate::features::CargoFeatures {
                features: cli.features.clone(),
                all_features: cli.all_features,
                no_default_features: cli.no_default_features,
            }
        } else {
            crate::features::CargoFeatures {
                features: file.cargo.features.clone(),
                all_features: file.cargo.all_features,
                no_default_features: file.cargo.no_default_features,
            }
        };
    cargo_features.normalize();
    let cargo_profile = crate::cargo_profile::CargoProfile(
        cli.cargo_profile.clone().or(file.cargo.profile.clone()),
    );
    cargo_profile.validate()?;
    let mutation_target = if cli.lib || cli.bin.is_some() {
        crate::production::Selection {
            lib: cli.lib,
            bin: cli.bin.clone(),
        }
    } else {
        file.mutation.clone()
    };
    if language == crate::lang::Language::Rust {
        mutation_target.validate(&extras.packages)?;
    }

    let (mutation_target, cargo_features, cargo_profile) =
        if language == crate::lang::Language::Swift {
            Default::default()
        } else {
            (mutation_target, cargo_features, cargo_profile)
        };
    let mut extra_tests = Vec::new();
    for binary in cli.extra_tests.iter().chain(&file.extra_tests).chain(
        extras
            .packages
            .iter()
            .filter_map(|p| file.package.get(p))
            .flat_map(|p| &p.extra_tests),
    ) {
        if !extra_tests.contains(binary) {
            extra_tests.push(binary.clone());
        }
    }

    Ok(Config {
        language,
        go,
        mutation_target,
        cargo_features,
        cargo_profile,
        repo_root,
        worktree_root: crate::worktree::root_for(&repo, language, &repo.prefix),
        prefix: repo.prefix,
        build_jobs: build_jobs.max(1),
        test_jobs: test_jobs.max(1),
        max_build_memory_frac,
        max_scratch: cli.max_scratch,
        packages: extras.packages,
        reverse_dependents: cli.reverse_dependents,
        test_budget: file.test_budget.clone(),
        test_env: file.test_env.clone(),
        sandbox: !cli.no_sandbox && file.sandbox.enabled.unwrap_or(true),
        skip_tests: {
            crate::index::skip_globs(&file.map.skip_tests)?;
            file.map.skip_tests.clone()
        },
        nextest_profile: file
            .map
            .nextest_profile
            .clone()
            .unwrap_or_else(|| "default".into()),
        fail_on_extra_baseline: file.map.fail_on_extra_baseline,
        sandbox_dir: match &file.sandbox.dir {
            Some(dir) if !dir.is_absolute() => anyhow::bail!(
                "[sandbox] dir must be an absolute path, not {}",
                dir.display()
            ),
            dir => dir.clone(),
        },
        extra_tests,
        files: extras.files,
        in_diff: extras.in_diff,
        json: extras.json,
        resume: extras.resume,
        shard: extras.shard,
        baseline_runs: extras.baseline_runs,
        timeout_floor: Duration::from_millis(extras.timeout_floor_ms),
        strict_source_isolation: extras.strict_source_isolation,
        build_env,
        quiet: extras.quiet,
        schema_max_rounds: if extras.schema_max_rounds == 0 {
            5
        } else {
            extras.schema_max_rounds
        },
        schema_batch_size: extras.schema_batch_size,
        diff_against: extras.diff_against,
        identity_sample: extras.identity_sample,
    })
}

#[derive(Debug, Clone, Default)]
pub struct ConfigExtras {
    pub packages: Vec<String>,
    pub files: Vec<String>,
    pub in_diff: Option<String>,
    pub json: Option<PathBuf>,
    pub resume: bool,
    pub shard: Option<(u32, u32)>,
    pub baseline_runs: u32,
    pub timeout_floor_ms: u64,
    pub strict_source_isolation: bool,
    pub quiet: bool,
    pub schema_max_rounds: u32,
    pub schema_batch_size: usize,
    pub diff_against: Option<PathBuf>,
    pub identity_sample: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn package_extra_tests_follow_cli_and_global_defaults() {
        let file: FileConfig = toml::from_str(
            r#"
extra-tests = ["shared", "global"]
[package.tiny_a]
extra-tests = ["global", "partner"]
[package.tiny_b]
extra-tests = ["unselected"]
"#,
        )
        .unwrap();
        let cli = crate::cli::Cli::parse_from([
            "qs",
            "--extra-tests",
            "shared",
            "--extra-tests",
            "cli",
            "uncovered",
        ]);
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let merged = merge_config(
            root.clone(),
            file.clone(),
            &cli.common,
            ConfigExtras {
                packages: vec!["tiny_a".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(merged.extra_tests, ["shared", "cli", "global", "partner"]);
        let merged = merge_config(root, file, &cli.common, ConfigExtras::default()).unwrap();
        assert_eq!(merged.extra_tests, ["shared", "cli", "global"]);
        assert!(toml::from_str::<FileConfig>("[package.tiny_a]\nunknown = []").is_err());
    }
}

#[cfg(test)]
mod feature_tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn profile_and_feature_overrides_are_independent() {
        let file: FileConfig = toml::from_str("[cargo]\nprofile='measure'\nfeatures=['advanced']\n[map]\nnextest-profile='scheduled'\n").unwrap();
        let merge = |args: &[&str]| {
            let cli = crate::cli::Cli::parse_from(args);
            merge_config(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")),
                file.clone(),
                &cli.common,
                ConfigExtras::default(),
            )
            .unwrap()
        };
        let configured = merge(&["qs", "map"]);
        assert_eq!(configured.cargo_profile.0.as_deref(), Some("measure"));
        assert_eq!(configured.nextest_profile, "scheduled");
        let explicit_features = merge(&["qs", "map", "--features", ""]);
        assert_eq!(explicit_features.cargo_features, Default::default());
        assert_eq!(explicit_features.cargo_profile, configured.cargo_profile);
        let explicit_profile = merge(&["qs", "map", "--cargo-profile", "dev"]);
        assert_eq!(explicit_profile.cargo_profile.0.as_deref(), Some("dev"));
        assert_eq!(explicit_profile.cargo_features, configured.cargo_features);
        assert_eq!(explicit_profile.nextest_profile, "scheduled");
        assert_eq!(
            merge(&["qs", "--cargo-profile", "test", "map"])
                .cargo_profile
                .0
                .as_deref(),
            Some("test")
        );
        assert!(toml::from_str::<FileConfig>("[cargo]\nunknown=true").is_err());
    }

    #[test]
    fn feature_cli_replaces_config_and_canonicalizes_cargo_syntax() {
        let file: FileConfig = toml::from_str(
            "[cargo]\nfeatures=['z,a a']\nall-features=true\nno-default-features=true\n",
        )
        .unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let merge = |args: &[&str]| {
            let cli = crate::cli::Cli::parse_from(args);
            merge_config(
                root.clone(),
                file.clone(),
                &cli.common,
                ConfigExtras::default(),
            )
            .unwrap()
            .cargo_features
        };
        let configured = merge(&["qs", "map"]);
        assert_eq!(configured.features, ["a", "z"]);
        assert!(configured.all_features && configured.no_default_features);
        let explicit = merge(&["qs", "map", "--features", "pkg/b,a", "--features", "a c"]);
        assert_eq!(explicit.features, ["a", "c", "pkg/b"]);
        assert!(!explicit.all_features && !explicit.no_default_features);
        assert_eq!(explicit.args(), ["--features", "a,c,pkg/b"]);
        let none = merge(&["qs", "--no-default-features", "map"]);
        assert!(none.no_default_features && none.features.is_empty() && !none.all_features);
        assert_eq!(merge(&["qs", "--features", "", "map"]), Default::default());
        let all = merge(&["qs", "--all-features", "--no-default-features", "map"]);
        assert_eq!(all.args(), ["--all-features", "--no-default-features"]);
    }
}
