//! Go test processes can reach any scoped package through `go run`.
use crate::plan::TestSelector;
use crate::types::{Mutant, TestInfo};
use std::collections::HashSet;

pub struct GoSelector {
    packages: HashSet<String>,
    tests: Vec<TestInfo>,
}

impl GoSelector {
    pub fn all_go_tests(packages: &[String], tests: &[TestInfo]) -> Self {
        Self {
            packages: packages.iter().cloned().collect(),
            tests: tests.to_vec(),
        }
    }
}

impl TestSelector for GoSelector {
    fn covers(&self, _: &Mutant) -> bool {
        true
    }
    fn tests_for(&self, m: &Mutant) -> Vec<TestInfo> {
        if self.packages.contains(&m.package) {
            self.tests.clone()
        } else {
            Vec::new()
        }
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
    fn planner_keeps_unrelated_scoped_tests_for_go_run() {
        let selector = GoSelector::all_go_tests(
            &["command".into(), "other".into()],
            &[test("unrelated", 2.0), test("local", 1.0)],
        );
        assert_eq!(planned(&selector, "command"), ["local", "unrelated"]);
        assert_eq!(planned(&selector, "other"), ["local", "unrelated"]);
        assert!(planned(&selector, "unknown").is_empty());
    }
}
