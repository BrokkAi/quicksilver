//! Controlled, fingerprinted environment shared by SwiftPM and SwiftSyntax.
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    process::Command,
};

// Inherited compiler and toolchain inputs are also protected from a
// conflicting test-only override.
const INHERITED_TOOLCHAIN: &[&str] = &[
    "PATH",
    "SDKROOT",
    "DEVELOPER_DIR",
    "TOOLCHAINS",
    "SWIFT_EXEC",
    "SWIFT_DRIVER_SWIFT_FRONTEND_EXEC",
    "SWIFT_DRIVER_SWIFT_EXEC",
    "SWIFT_COMPILER_EXEC",
    "CC",
    "CXX",
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "OBJC_INCLUDE_PATH",
    "LIBRARY_PATH",
    "LD_LIBRARY_PATH",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
];

// Other inherited runtime inputs; all remaining variables must be supplied
// explicitly in [build-env] or [test-env].
const INHERITED: &[&str] = &[
    "HOME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_COLLATE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_MONETARY",
    "LC_PAPER",
    "LC_MEASUREMENT",
];

fn is_toolchain_selector(key: &str) -> bool {
    INHERITED_TOOLCHAIN.contains(&key)
        || matches!(key, "SWIFT_EXEC_MANIFEST" | "SWIFTC")
        || (key.starts_with("SWIFT_DRIVER_") && key.ends_with("_EXEC"))
}

pub(crate) struct Environment {
    values: BTreeMap<OsString, OsString>,
}

impl Environment {
    pub(super) fn from_values(
        inherited: impl IntoIterator<Item = (OsString, OsString)>,
        overrides: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Self {
        let mut values: BTreeMap<_, _> = inherited
            .into_iter()
            .filter(|(key, _)| {
                INHERITED
                    .iter()
                    .chain(INHERITED_TOOLCHAIN)
                    .any(|name| key == OsStr::new(name))
            })
            .collect();
        values.extend(overrides);
        Self { values }
    }

    pub(crate) fn command(&self, executable: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(executable);
        command.env_clear().envs(&self.values);
        command
    }

    fn validate_test_env(&self, test_env: &BTreeMap<String, String>) -> anyhow::Result<()> {
        for (key, value) in test_env {
            if is_toolchain_selector(key)
                && (value.contains(crate::sandbox::PLACEHOLDER)
                    || self.values.get(OsStr::new(key)).map(OsString::as_os_str)
                        != Some(OsStr::new(value)))
            {
                anyhow::bail!("[test-env] {key} differs from the Swift build environment; set it in [build-env] instead");
            }
        }
        Ok(())
    }

    /// Length-prefix raw OS strings to preserve boundaries and non-UTF-8 values.
    pub(crate) fn digest(&self) -> String {
        let mut hash = Sha256::new();
        for (key, value) in &self.values {
            for part in [key.as_encoded_bytes(), value.as_encoded_bytes()] {
                hash.update((part.len() as u64).to_le_bytes());
                hash.update(part);
            }
        }
        format!("{:x}", hash.finalize())
    }
}

pub(crate) fn validate_test_env(
    build_env: &BTreeMap<String, String>,
    test_env: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    let overrides = build_env
        .iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    Environment::from_values(std::env::vars_os(), overrides).validate_test_env(test_env)
}

pub(crate) fn current() -> Environment {
    let overrides = crate::sandbox::current()
        .map(|settings| {
            settings
                .swift_environment()
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Environment::from_values(std::env::vars_os(), overrides)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pair(k: &str, v: &str) -> (OsString, OsString) {
        (k.into(), v.into())
    }

    #[test]
    fn filters_and_fingerprints_effective_values() {
        let inherited = [
            pair("PATH", "/bin"),
            pair("HOME", "/home/user"),
            pair("CARGO_HOME", "/cargo"),
            pair("SECRET", "one"),
        ];
        let a = Environment::from_values(
            inherited.clone(),
            [pair("EXPLICIT", "one"), pair("PATH", "/swift")],
        );
        let b = Environment::from_values(
            [
                pair("SECRET", "two"),
                pair("HOME", "/home/user"),
                pair("PATH", "/bin"),
            ],
            [pair("PATH", "/swift"), pair("EXPLICIT", "one")],
        );
        assert_eq!(a.digest(), b.digest());
        let c =
            Environment::from_values(inherited, [pair("EXPLICIT", "two"), pair("PATH", "/swift")]);
        assert_ne!(a.digest(), c.digest());
        let cmd = a.command("swift");
        let vars: BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            vars.get(OsStr::new("PATH")).unwrap().as_deref(),
            Some(OsStr::new("/swift"))
        );
        assert!(!vars.contains_key(OsStr::new("CARGO_HOME")));
        assert!(!vars.contains_key(OsStr::new("SECRET")));
        assert!(vars.contains_key(OsStr::new("EXPLICIT")));
    }

    #[test]
    fn test_toolchain_selectors_must_match_effective_build_values() {
        let env = Environment::from_values(
            [pair("PATH", "/inherited"), pair("SDKROOT", "/sdk")],
            [pair("PATH", "/build"), pair("SWIFT_EXEC", "/swiftc")],
        );
        let test =
            |key: &str, value: &str| [(key.to_owned(), value.to_owned())].into_iter().collect();
        for (key, value) in [
            ("PATH", "/build"),
            ("SDKROOT", "/sdk"),
            ("SWIFT_EXEC", "/swiftc"),
        ] {
            env.validate_test_env(&test(key, value)).unwrap();
        }
        for (key, value) in [
            ("PATH", "/inherited"),
            ("SDKROOT", ""),
            ("SWIFT_EXEC", "/other"),
            ("DEVELOPER_DIR", ""),
            ("SWIFT_DRIVER_CLANG_EXEC", "/clang"),
        ] {
            let error = env
                .validate_test_env(&test(key, value))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(key) && error.contains("[build-env]"),
                "{error}"
            );
        }
        env.validate_test_env(&test("APPLICATION_SETTING", "anything"))
            .unwrap();
        let env = Environment::from_values([], [pair("PATH", "{sandbox}/bin")]);
        assert!(env
            .validate_test_env(&test("PATH", "{sandbox}/bin"))
            .is_err());
        let env = Environment::from_values([], [pair("SWIFT_DRIVER_CUSTOM_EXEC", "/tool")]);
        env.validate_test_env(&test("SWIFT_DRIVER_CUSTOM_EXEC", "/tool"))
            .unwrap();
        env.validate_test_env(&test("SWIFT_DRIVER_CUSTOM_CONFIG", "test-only"))
            .unwrap();
    }

    #[test]
    fn every_toolchain_selector_is_rejected_when_absent_from_build() {
        let env = Environment::from_values([], []);
        for key in INHERITED_TOOLCHAIN.iter().copied().chain([
            "SWIFT_EXEC_MANIFEST",
            "SWIFTC",
            "SWIFT_DRIVER_CUSTOM_EXEC",
        ]) {
            let test = [(key.to_string(), String::new())].into_iter().collect();
            assert!(env.validate_test_env(&test).is_err(), "{key}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_values_are_not_lossily_hashed() {
        use std::os::unix::ffi::OsStringExt;
        let env = |byte| {
            Environment::from_values(
                [(OsString::from("PATH"), OsString::from_vec(vec![byte]))],
                [],
            )
        };
        assert_ne!(env(0xfe).digest(), env(0xff).digest());
        let test = [("PATH".to_owned(), "\u{fffd}".to_owned())]
            .into_iter()
            .collect();
        assert!(env(0xfe).validate_test_env(&test).is_err());
    }
}
