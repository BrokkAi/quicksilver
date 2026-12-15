//! SwiftPM holds an exclusive scratch lock, so recording is serial.
use crate::types::{PlannedMutant, TestInfo};

pub(crate) struct RecordingPlan {
    pub(crate) tests: PlannedMutant,
    pub(crate) jobs: usize,
}

pub(crate) fn recording_plan(tests: &[TestInfo]) -> RecordingPlan {
    RecordingPlan {
        tests: crate::exec::edited::all_tests_planned(tests),
        jobs: 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::selection_tests::test;

    #[test]
    fn records_all_scoped_tests_serially() {
        let tests = [test("first", 1.0), test("second", 2.0)];
        let plan = recording_plan(&tests);
        assert_eq!(plan.tests.tests, tests);
        assert_eq!(plan.jobs, 1);
    }
}
