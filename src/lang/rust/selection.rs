//! Rust candidate tests follow the workspace reverse-dependency graph.
use crate::plan::TestSelector;
use crate::types::{Mutant, TestInfo};
use std::collections::HashMap;

pub struct PackageSelector {
    tests: Vec<TestInfo>,
    candidates: HashMap<String, Vec<usize>>,
}

impl PackageSelector {
    pub fn new(meta: &cargo_metadata::Metadata, tests: &[TestInfo]) -> Self {
        let mut candidates = HashMap::new();
        for pkg in meta.workspace_packages() {
            let name = pkg.name.to_string();
            let allowed = crate::cargo_cmd::reverse_dependents(meta, std::slice::from_ref(&name));
            let picked = tests
                .iter()
                .enumerate()
                .filter(|(_, t)| allowed.contains(&t.package))
                .map(|(i, _)| i)
                .collect();
            candidates.insert(name, picked);
        }
        Self {
            tests: tests.to_vec(),
            candidates,
        }
    }
}

impl TestSelector for PackageSelector {
    fn covers(&self, _: &Mutant) -> bool {
        true
    }
    fn tests_for(&self, m: &Mutant) -> Vec<TestInfo> {
        self.candidates
            .get(&m.package)
            .map(|indices| indices.iter().map(|&i| self.tests[i].clone()).collect())
            .unwrap_or_default()
    }
    fn catalog(&self) -> &[TestInfo] {
        &self.tests
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::selection_tests::{planned, test};

    #[test]
    fn planner_uses_real_reverse_dependencies() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny");
        let meta = crate::cargo_cmd::load_metadata(&root).unwrap();
        let selector = PackageSelector::new(
            &meta,
            &[
                test("tiny_c", 3.0),
                test("tiny_a", 1.0),
                test("tiny_b", 2.0),
                test("other", 0.5),
            ],
        );
        assert_eq!(planned(&selector, "tiny_a"), ["tiny_a", "tiny_b", "tiny_c"]);
        assert_eq!(planned(&selector, "tiny_b"), ["tiny_b"]);
        assert!(planned(&selector, "unknown").is_empty());
    }
}
