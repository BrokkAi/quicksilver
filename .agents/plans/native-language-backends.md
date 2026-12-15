# Separate native mutation backends from the Rust campaign engine


This living ExecPlan follows `.agents/PLANS.md`. Update Progress, Surprises & Discoveries, Decision Log and Outcomes & Retrospective as work proceeds.


## Purpose / Big Picture


Contributors should be able to change Go mutations with Go tools and Swift eligibility with Swift tools, run the corresponding tests without rebuilding Quicksilver, then use the same standalone or Cargo command as before. A mutation is a replacement for a function body. A site is the function at which a compiled program can activate a replacement or record coverage. Backends decide how to discover and instrument sites, build programs, identify candidate tests and interpret each test runner. The engine assigns identities, schedules work, records coverage and decides whether a failure proves a mutation was caught.


## Progress


- [x] (2026-12-15 15:15Z) Inspected the baseline at 5d4c80a and issue 46 and identified the existing source helpers and behavior contracts.
- [x] (2026-12-15 15:25Z) Made Go and Swift source decisions independently testable, with checked versions on their embedded protocols.
- [x] (2026-12-15 15:26Z) Separated Rust scanning, rendering, build and capture from shared identity and campaign code.
- [x] (2026-12-15 15:27Z) Separated candidate selection, batch compilation and harness interpretation for each language.
- [x] (2026-12-15 15:34Z) Ran the native checks, library suite and ten integration suites. Fixed the Go test fixtures and temporary snapshot path and reran all four Go suites.
- [x] (2026-12-15 15:36Z) Checked the last Rust locator and built-in preparation moves with formatting, Clippy, the library and engine tests. Checked both native Go packages under the race detector.
- [x] (2026-12-15 15:39Z) Reran the Go campaign and Swift end-to-end suites after moving preparation. Confirmed all native sources and new Rust modules ship in the crate. The first code review was clean.
- [x] (2026-12-15 15:42Z) Kept the existing CI workflow unchanged and documented the standalone checks in README.md.
- [x] (2026-12-15 15:48Z) Final review passed for 5d4c80a through 10d8b97. Pushed the refactor and verified 10d8b97 on origin/master.


## Surprises & Discoveries


At baseline Rust tokenized Go itself to reject redundant replacements even though the Go helper imports go/scanner. The Rust schema renderer could panic if handed a Go variant. Candidate selection already differed because a Go test can execute code through a child process without importing the package.

This Mac has Swift 6 and the pinned Rust toolchain. Go, mbx and cargo-nextest were absent from the original PATH. Verification used temporary release binaries, leaving user installations and Cargo target settings alone.

On macOS, Git and Go can report physical paths while a temporary directory is spelled through a symlink. The Go management snapshot now uses the physical directory so that the uncovered report can find package callers. A fixture deliberately supplies a symlink on Unix. Two other fixtures now use the Go host OS and architecture settings. The raw discovery test now calls the public adapter, which checks the protocol itself.


## Decision Log


- Decision: Keep one Rust engine and ship native sources with the existing crate. Use native packages behind Rust adapters, with typed calls in process for Rust and batched JSON subprocess requests for the other toolchains.
  Rationale: This preserves installation, toolchain selection and campaign behavior while enabling native development. A new daemon and three separate CLIs would add deployment and state compatibility work.
  Date/Author: 2026-12-15, Codex.
- Decision: Preserve the Swift inferred builder exclusion and test its policy directly. In particular an ordinary implicit-return method on a Codable type still drops.
  Rationale: Issue 46 requires semantic information about inherited requirements. Blindly inserting a return can silently disable a result builder. A single policy should handle that future change.
  Date/Author: 2026-12-15, Codex.
- Decision: Make site payload types specific to each renderer and let backends choose candidate tests. Keep test execution evidence separate from mutant confirmation.
  Rationale: A Go assignment cannot be sent to the Rust prologue generator. A harness failure must never count as a caught mutation.
  Date/Author: 2026-12-15, Codex.
- Decision: Keep the Swift execution fingerprint tied to the source of the helper. Accept the need to remap after this upgrade.
  Rationale: Reusing coverage from another instrumenter would weaken the existing freshness check. No change is needed to the shared map file format.
  Date/Author: 2026-12-15, Codex.
- Decision: Provide native tests as independent developer commands and leave existing automation unchanged.
  Rationale: The repository connection cannot publish changes to GitHub Actions workflows. Running the checks from a checkout requires only the corresponding toolchain and Python 3 for the Swift script.
  Date/Author: 2026-12-15, Codex.


## Outcomes & Retrospective


The crate still installs both CLI entry points. A session holds the selected workspace lock during list and edited operations. The campaign engine retains ID allocation, site grouping, selection ordering, scheduling, process accounting, confirmation, journals and recovery. The language directories implement source analysis, mutation payloads, build and harness behavior. Rust adapters still invoke Go and Swift tools and validate their responses. The Go source module uses the standard library, and the Swift helper uses the selected compiler's SwiftSyntax. Both can be tested directly from a checkout.

The Swift fixture compiles an inferred builder witness and checks its result of 13 before and after instrumenting another function. Activating that function changes its result from 3 to 7. Discovery, capture and rendering still exclude potential inferred witnesses. A future compiler integration can provide evidence to the Swift eligibility function. Production currently supplies no such evidence.

Existing library callers that construct site payloads, select all Go tests through PackageSelector or expand Go variants directly need to use the typed payload, GoSelector and GoHelper::scan_discovery APIs. Common Rust module paths remain available through reexports.


## Context and Orientation


Start at `src/lib.rs`, where both binaries dispatch commands. At baseline `src/discover.rs` mixes Rust syntax with stable IDs. `src/schema.rs` mixes the Rust runtime and compiler diagnostics with site allocation. A schema is a compiled batch of alternatives selected at runtime. `src/exec/schema.rs` schedules batches and `src/exec/edited.rs` owns edited campaigns and recovery. `src/exec/process.rs` manages children and also understands language-specific output. `src/lang/go/helper.go` and `src/lang/swift/helper.swift` are compiled by the user's selected toolchain. The recorded map relates each test to the sites it entered. Preserve the exact byte offsets and hashes used to join those records.


## Plan of Work


### Milestone 1. Native source operations


In `src/lang/go`, move built-in replacements and duplicate detection from discover.rs into the Go scanner and return ordered assignments to the Rust adapter. Use Go's own scanner to compare tokens conservatively. In `src/lang/swift`, isolate eligibility from traversal in Swift and batch target scanning while keeping generated type information. Bind requests and responses to matching protocol versions and include all production sources in the cached helper identity. Use standalone native tests to exercise actual scan and render behavior and rejection cases.


### Milestone 2. Shared identities and backend rendering


In `src/lang/rust` move Rust scanning, target configuration, production module discovery, return generation, runtime injection and compiler diagnostics into Rust modules. Preserve entry points for callers. Make `src/schema.rs` group typed variants by the same keys, assign salted site IDs and provide common activation and lookup. Use a String for Rust and a list of assignments for Go. Exercise ID collision, rendering and verdict tests with cargo test --lib. Extract language-specific capture checks from `src/capture.rs`, retaining the existing rejection of edits outside mapped bodies.


### Milestone 3. Backend execution boundaries


Let the language modules own test candidates. Rust uses reverse Cargo dependencies, Go includes every scoped green test, and Swift serializes access to the SwiftPM build directory. Keep planning in `src/plan.rs`. Move batch construction from `src/exec/schema.rs` and Rust edited builds from `src/exec/edited.rs` behind backend functions. Keep shared scheduling, journals and confirmation in the engine. Move Go and Swift test invocations and output interpretation behind adapters while sharing bounded pipe reads and process accounting. Verify the CLI commands on fixture packages with the integration suites.


## Concrete Steps


Work at the repository root. Use the pinned Rust toolchain, installed Swift 6 with SwiftSyntax, Go 1.21 or newer, Git, mbx and cargo-nextest. Run these checks, with the temporary tools directory prepended to PATH if needed.

    (cd src/lang/go && go test ./...)
    (cd src/lang/go && go test -race ./...)
    scripts/test-swift-helper.sh
    cargo fmt --all --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked --lib
    cargo test --locked --test go_spike --test go_edited --test go_campaign --test go_ecosystem
    cargo test --locked --test swift --test swift_binding
    cargo test --locked --test edited --test campaign --test engine --test schema
    cargo package --locked --list


## Validation and Acceptance


Run native tests independently from a checkout and run the integrated commands above. Check that Go retains identical built-in ordering and IDs, instrumented Go and Swift produce the expected outcomes for both built-in and edited workflows, actual Swift result builders remain protected, ambiguous test output cannot count as a kill, and Rust keeps its schema, coverage, capture and resume behavior. Confirm with cargo package --list that production helper inputs ship in the crate. Record any failing tests and compare suspected host failures against baseline.


## Idempotence and Recovery


Repeat tests with fresh temporary fixtures. The source and protocol fingerprints rebuild stale helper binaries. For Swift, run quicksilver map again after upgrading because its execution fingerprint includes the helper source. If a validation fails, retain the specific error, repair the owning module, and rerun affected checks. Preserve unrelated changes and use explicit paths for commits.


## Artifacts and Notes


The starting revision is 5d4c80a. GitHub issue 46 describes a guard that drops potential inferred Swift result builder witnesses with implicit returns. The fixture in `tests/swift_native/main.swift` covers a real witness and ordinary methods on a Codable type. The conservative guard remains in place.

On macOS arm64 with Rust 1.99.1, Go 1.27.5 and Swift 6.4.4, the library suite passed 293 tests with two ignored. The Rust integration suites passed 26 tests, the Go suites passed 103 and the Swift suites passed two. Both standalone native checks passed. The crate file list included the Go module, helper, mutations, recorder and Swift helper, with native tests excluded.

The optional race check requires a Go host with race detector support and a C compiler. It ran the concurrent activation and recording test with 32 goroutines sharing one slot. Representative output from the native checks follows.

    ok  qsgohelper
    ok  qsgohelper/runtime
    Swift native policy and protocol tests passed
    Swift helper wire protocol tests passed


## Interfaces and Dependencies


Use the existing TestSelector contract (covers, tests_for and catalog), Site<P> and SiteVariant<P> for typed payloads, and the existing Mutant, TestInfo, SiteMap, RunStatus and VerdictKind as shared data. The Go adapter in `src/lang/go/helper.rs` calls a standard-library Go executable. The Swift adapter in `src/lang/swift/syntax.rs` calls an executable built with SwiftParser and SwiftSyntax. Both should operate on source or package batches. Use the existing syn, quote and cargo_metadata dependencies for Rust. Do not serialize syntax trees or add a language toolchain dependency for unrelated projects.

Revision 1, 2026-12-15. Recorded the starting contracts, implementation boundaries and validation before integration.

Revision 2, 2026-12-15. Recorded the backend boundaries, compatibility decisions, validation and fixes found in integration testing.

Revision 3, 2026-12-15. Recorded the post-move checks and review, including the optional race check for concurrent native recording.

Revision 4, 2026-12-15. Closed the plan after verifying publication and linked the fixture that preserves the scope of issue 46.
