# Test Swift package mutations with Quicksilver


Maintain this living plan according to .agents/PLANS.md as work proceeds.

## Purpose / Big Picture


A developer working in a mixed Rust and Swift repository can select one Package.swift and measure which Swift function changes their tests catch. The proof is a run against a committed Swift 6 package where XCTest and Swift Testing enter different functions. Each mutant is a replacement function body enabled for one test process.

## Progress


- [x] (2026-12-15 03:32Z) Mapped the existing execution flow and found the host SwiftSyntax libraries.
- [x] (2026-12-15 03:36Z) Added package discovery, isolated worktrees and syntax-aware switches.
- [x] (2026-12-15 03:38Z) Ran individual tests, recorded coverage and verified built-in and edited mutants on the fixture.
- [x] (2026-12-15 03:44Z) Fixed conditional compilation and disabled tests after Autocull smoke runs.
- [x] (2026-12-15 03:47Z) Verified the CLI fixture, real Apple packages, formatting, Clippy and library tests.
- [x] (2026-12-15 03:50Z) Covered conditional declarations, test crashes and mixed edits raised during review.
- [x] (2026-12-15 03:54Z) Verified termination of a separate XCTest process that ignored interrupts on macOS.
- [x] (2026-12-15 04:05Z) Checked pinned SwiftPM dependencies, staged resources, source locations, custom targets, configured toolchain selection and simulated Linux process handling.
- [x] (2026-12-15 04:16Z) Validated the controlled Swift environment, timeout changes, explicit source columns and partially tracked frameworks.
- [x] (2026-12-15 04:22Z) Verified slow baseline timing, directory boundaries, untracked worker inputs and Linux XCTest diagnostics in library tests.
- [x] (2026-12-15 04:33Z) Verified function, enclosing type and cross-file generic shadows, plus changes to executable permissions on local Swift artifacts.
- [x] (2026-12-15 04:43Z) Validated the shared source-location exclusion and type analysis of staged Swift bindings.
- [x] (2026-12-15 04:48Z) Reused the mapped target's type summary in Swift capture, checked nested extension scopes and verified the runtime error marker with a failed recorder open.
- [x] (2026-12-15 04:56Z) Rechecked Autocull in an isolated clone. The revised Swift implementation listed the same 84 AppleKit mutants and 39 UI mutants as the earlier runs.
- [x] (2026-12-15 13:58Z) Verified the shared Swift toolchain policy and full-stream test classification. Both Swift integrations, 272 active library tests, formatting and Clippy passed.
- [x] (2026-12-15 14:08Z) Checked relative PATH wrappers and child-first timeout cleanup. Both Swift integrations, 276 active library tests, formatting and Clippy passed.
- [x] (2026-12-15 14:17Z) Verified process-group cleanup and staged framework changes in 278 active library tests. Formatting and Clippy passed.
- [x] (2026-12-15 14:31Z) Exercised the shared reader and permission checks with 284 active library tests, both Swift integrations, the verbose XCTest and targeted Autocull runs. The four Go integration suites had 100 passes and three failures on this host.
- [x] (2026-12-15 14:41Z) Verified an ad hoc signed framework after staging and tested manifest library conflicts with sandboxing on and off. All 290 active library tests, formatting and Clippy passed.
- [x] (2026-12-15 14:51Z) Checked builder inference, timeout precedence and Clang cache overrides. All 292 active library tests, formatting and Clippy passed.

## Surprises & Discoveries


The Swift Testing identifier printed by swift test list can give zero matches with an anchored filter ending immediately after the function name. The tool exits successfully even in that case. Check execution evidence before assigning a verdict.

Autocull uses ignored symbolic links for both the xcframework and generated binding. The worktree needs both inputs. Swift Testing replaces function names with custom display names in terminal messages. The runner checks the one-test summary and terminal status together with the exact filter.

The AppleKit suite conditionally disables two tests when public camera fixtures are absent. AutocullUI selects a single-expression body with #if os(macOS). The renderer must process each branch independently.

SwiftPM can place xctest in a separate process group. Killing the SwiftPM group during a timeout left two busy XCTest descendants in the image-prefetch run. Both were terminated and their exit verified. The selected XCTest reports a precondition failure as signal 5 from the test runner followed by exit 1 from SwiftPM.

## Decision Log


On 2026-12-15 Codex chose a small Swift helper compiled from embedded source using the Swift toolchain's parser. Syntax trees preserve exact UTF-8 body ranges and identify implicit returns. The Rust side retains the existing confirmation, selection and reporting logic. Each manifest gets a separate worktree root so cleaning one package preserves other languages and packages.

On 2026-12-15 Codex chose one SwiftPM scratch directory per generation and sequential filtered launches because SwiftPM locks the directory. Keep the generation worker for later test commands. Hash its staged binaries and tracked changes before reusing results.

On 2026-12-15 Codex decided to record explicit baseline skips without coverage. Any change to the skipped set between baseline and instrumented builds invalidates the comparison.

On 2026-12-15 Codex chose to disambiguate duplicate function names with declaration context, preserving identities across ordinary body edits. Require evidence of test execution and process failure before confirming a crash. Respect the existing skip-outside-bodies contract for Swift captures.

On 2026-12-15 Codex chose to interrupt SwiftPM first so that it can forward the signal and reap the test. On macOS, after a one-second grace period, check which direct children still belong to SwiftPM before terminating them. Keep the timeout verdict when the test exits during the grace period.

On 2026-12-15 Codex chose to store the resolved dependencies with the coverage map. A fresh worktree must build the same dependency graph as the original coverage run. A version range in Package.swift alone cannot establish that. A resumed test also needs the resource bundles used in the instrumented build.

On 2026-12-15 the user selected a controlled Swift environment. Keep both workflows, pass a fixed set of inherited variables plus configured inputs to Swift commands and include timeout settings in the execution digest. Skip files with explicit #column expressions because inserting the switch moved a probe from column 31 to 125. Merge ignored library payloads into the committed framework tree on setup and validate the complete snapshot on resume.

On 2026-12-15 the user extended the same exclusion to #line and #sourceLocation. A multiline edit returned 5 when compiled directly and 2 when activated in the instrumented binary. Remove newline rewriting, skip explicit location syntax in both workflows, and reject edits introducing it. The 24 production files in the two Autocull targets had no occurrences. Generated bindings can shadow standard types, so analyze the entire SwiftPM target before filtering the sites to tracked files.

On 2026-12-15 the user chose one toolchain environment for Swift builds and tests. Reject test overrides that change tool selection and direct the user to [build-env]. An absolute path to the launcher would still let a wrapper select a different tool through PATH. Scan both complete output streams for test results, with a separate 64 KiB diagnostic tail per stream. Version the runner policy in the execution digest so old maps cannot carry over verdicts reached under different rules.

On 2026-12-15 Codex chose the launch directory as the base for relative PATH entries. SwiftPM, SwiftSyntax and the execution digest use the same expanded paths. A matching test override must not reintroduce the original relative spelling after the process changes directories.

On 2026-12-15 a timeout probe reproduced an orphan when a launcher exited on SIGINT before reaping its separately grouped child. This supersedes the interrupt-first strategy on macOS and Linux. Stop verified children before the launcher, allow 250 ms for the launcher to reap them, then check for remaining children before terminating a stuck launcher. Avoid sending signals to a saved PID after the launcher has been reaped.

On 2026-12-15 a further timeout check identified helpers in the test runner's process group. Stop the group when a verified runner leads it. Never use a group ID obtained from a child that joined an unrelated group. Include staged framework links in the generation receipt because the link can select a different version without changing any binary's contents.

On 2026-12-15 the user chose to share nonblocking Unix pipe reads and bounded diagnostic tails with Go. Keep each language's output parser, deadline handling and cleanup separate. A green XCTest produced 3,277,531 bytes of scratch output before the previous scanner ran. Read each stream while the test runs and drain the bytes pending at SwiftPM exit, without waiting for a descendant to close the pipe. Use the Swift package artifact hash for staged runtime files so both checks include execute permissions.

On 2026-12-15 Codex extended the shared toolchain policy to SwiftPM's manifest library, binary directory and platform path overrides. The current driver still recognizes older names for its manifest and executable paths. Preserve internal relative symlinks when copying versioned frameworks so staging leaves the original bundle layout intact. A link to the entire ignored artifact still refers to an input snapshot taken from the original repository.

On 2026-12-15 Codex made recorder faults and ambiguous output take precedence over Swift test timeouts. A stalled runner can outlive a recorder failure, so a timeout alone cannot establish that the mutant caused the failure. Apply the private Clang cache default only when the effective Swift command and per-attempt overrides leave the cache unspecified.

On 2026-12-15 Codex chose to drop possible inferred result builder witnesses at the syntax scan shared by mapping and capture. Swift 6.4 inferred the builder for a witness declared directly with a conformance on a type or extension. Moving the conformance into a separate extension, even in the same file, removed the inference. Restrict this check to the nearest declaration and keep methods with an explicit return outside conditional compilation. Imported requirements cannot be resolved by SwiftSyntax, so this also excludes ordinary methods in some conforming types.

## Outcomes & Retrospective


Both mutation workflows passed on the mixed-language fixture. The Apple package runs used an isolated local clone of Autocull 148e3d6907b0ebddf9ac9338cc8405315a4be477 and its ignored 347 MB FFI framework and binding. Quicksilver tested the host macOS packages with Swift 6.4.4. Autocull exposed a display-name mismatch and an explicit-return switch that the renderer treated as an expression. Both now have dedicated regression coverage in tests/swift.rs.

## Context and Orientation


src/lib.rs dispatches CLI commands. src/lang/mod.rs and src/config.rs resolve the language. src/worktree.rs manages detached Git checkouts, copies of committed source used to protect user edits. src/sitemap.rs stores function positions, called sites, and test IDs. src/exec/edited.rs stores captured bodies and verdicts across commands. The Swift Package Manager (SwiftPM) reads Package.swift and builds each module, called a target, with its dependencies. An xcframework is a directory containing prebuilt Apple libraries for several platforms.

## Plan of Work


First add Swift detection and workspace locking. In src/lang/swift/package.rs use SwiftPM metadata to find production source files and relative dependencies in a checkout of HEAD. Copy required ignored local binaries from the source repository. In syntax.rs and helper.swift scan functions with SwiftSyntax and inject switches that record site numbers and select replacement bodies. Verify list returns production functions in the nested fixture.

Next add test_run.rs and integrate with src/exec/test.rs. Build a catalog with swift test list. Launch one filtered test per isolated process, with a dedicated home and temporary directory. Check the original suite and the instrumented suite with all switches off. Record hits in SiteMap. Use the same machinery in src/lang/swift/builtin.rs for run and src/lang/swift/edited.rs for build and test. Pin edited builds to the map, commit and package inputs. Test a caught and a surviving edit and verify that test failures repeat with the mutant active and pass without it.

Finally run real Apple package checks where the package and its local binaries are available and document the supported scope in README.md.

## Concrete Steps


From the Quicksilver repository with Git, Cargo and Swift 6 on PATH, run the following. On this Mac set TMPDIR=/tmp for Xcode tools.

    cargo build --locked --bin quicksilver
    cargo test --locked --lib
    cargo test --locked --test swift
    cargo test --locked --test swift_binding
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings

From a committed Swift project use the absolute path to target/debug/quicksilver in place of quicksilver below.

    quicksilver --lang swift --manifest-path apple/Packages/AutocullAppleKit/Package.swift list
    quicksilver --lang swift --manifest-path apple/Packages/AutocullAppleKit/Package.swift run --limit 1
    quicksilver --lang swift --manifest-path apple/Packages/AutocullAppleKit/Package.swift --file Sources/AutocullAppleKit/ImagePrefetchStore.swift run --limit 2

## Validation and Acceptance


The CLI fixture must prove that only the test entering the changed function is selected, and that built-ins and edited bodies yield real verdicts. The list should print functions from the chosen package. A run that finds missed mutants exits 1. A build or harness problem must surface as an error. Check repository status after the run.

## Idempotence and Recovery


Repeat map on a clean commit and build after editing a function in the user's checkout. Use test to resume a built generation. Use clean with the same manifest to discard that package's state and detached workers before starting over. Keep essential input artifacts in the original checkout.

## Artifacts and Notes


The following summaries are from the first complete smoke runs and checks. For the Go environment test on this host use a temporary Go installation on PATH and TMPDIR=/private/tmp. The camera tests depend on an optional external data set.

    cargo test --locked --lib       266 passed, 2 ignored
    cargo test --locked --test swift       1 passed
    AutocullAppleKit       92 sites, 23 tests, 2 skipped
    AutocullUI             33 sites, 13 tests

With run --limit 1 the UI suite caught a FinishConfirmationGate.permits replacement. The AppleKit EventListener.onEvent replacement timed out twice, yielding a timeout verdict. Each campaign used one baseline build and one instrumented build. A separate Swift package at the repository root verified automatic detection, pending, survivors, apply, revert and prove. A passing test on both sides of prove gave the expected missed result and the original source was restored.

The ImagePrefetchStore.setEpoch replacement triggered a precondition failure in XCTest. SwiftPM returned exit code 1 and reported signal 5 for the selected test. Quicksilver classified the crash as caught and confirmed a pass with the mutation inactive. A separate XCTest that ignored SIGINT and SIGTERM exited after the timeout fallback. The probe verified that the test PID was gone.

The final ImagePrefetchStore run caught setEpoch by crash and setVisible by timeout. The latter used 6.80 seconds of CPU against a baseline of 1.18 seconds. No XCTest process from this worktree remained. All 51 test sandboxes were removed. No test entered cancelWaiter.

After controlling the process environment, AutocullUI also passed with its framework and generated binding behind ignored symlinks in an isolated clone. The test for unavailable Trash caught the selected mutation. Quicksilver removed all 29 test sandboxes.

An isolated SwiftPM package with an external file URL and no committed lockfile resolved version 1.0.0 during map. After tagging 1.0.1 in the dependency, the edited generation retained the 1.0.0 revision. Its test failed twice with the edit active and passed without it. The Linux timeout fallback was checked against a simulated proc filesystem on macOS. A native Linux run remains unverified.

## Interfaces and Dependencies


Expose Language::Swift. In src/lang/swift/mod.rs discover returns a SiteMap and built-in Mutant values. record populates per-test hits. compile accepts a slice of site numbers, activation strings and body replacements. The embedded helper reads source over standard input. QS_RECORD_SITES names a file with one decimal site per line and QS_MUTANT names the active replacement. The host swiftc must supply SwiftSyntax and SwiftParser.

Created 2026-12-15 to connect SwiftPM to both mutation workflows.

Updated 2026-12-15 after the first real-package runs to cover explicit returns and display names.

Updated 2026-12-15 to record how conditional code and tests affect coverage and compilation.

Updated 2026-12-15 with successful real package launches and review cases.

Updated 2026-12-15 after testing the review fixes and inspecting SwiftPM process behavior.

Updated 2026-12-15 with macOS timeout recovery and the confirmed AppleKit crash verdict.

Updated 2026-12-15 to record dependency pinning and the second review checks.

Updated 2026-12-15 after the design check-in. The Swift CLI fixture confirmed that the manifest and tests received configured variables while unrelated inherited variables stayed out. Changing the timeout floor invalidated saved results. An edited test retry rejected a modified Package.resolved. A separate local xcframework fixture failed before the fix because libNative.a was ignored. After the fix its staged library had the same SHA-256 as the source, and the test caught the mutation.

Updated 2026-12-15 after review of saved worker inputs and baseline timing. Include untracked fixtures in the receipt, count directory children in the artifact hash and retain the maximum observed wall time and CPU time independently. Verify Linux XCTest diagnostics with example output on macOS.

Updated 2026-12-15 to treat execute permissions as part of the shared file hash. A generic type parameter can have the same name as a standard Swift type. In that scope, replacing a generic return value with an integer or Boolean literal could break the entire instrumented build.

Updated 2026-12-15 after the second design check-in. The Swift CLI fixture skipped all three explicit location constructs and rejected an edit introducing #line. The separate macOS arm64 binding fixture retained the tracked Boolean mutation and suppressed both invalid integer replacements without making the ignored binding a mutation target.

Updated 2026-12-15 to keep extension lookup consistent across mapping, capture and rendering. The nested extension fixture uses an outer generic parameter named Int. The capture fixture uses a generic parameter named Void declared in a sibling file. Recorder I/O failures must stop coverage collection even when a test runner reports the process trap as a crash.

Swift compiler probes also identified two ambiguous cases. An extension through a type alias can inherit a generic parameter with a different spelling from the one on the alias. A declaration named Swift can shadow the module used by the recorder. Store alias names in the target summary and avoid assuming the underlying type in alias extensions. Treat escaped identifiers the same as their plain spelling during lookup.

Updated 2026-12-15 after review of the recorder. A package can provide a wrapper with the same signature as a system function. Calling that wrapper from a static site initializer could try to initialize the same site twice. Qualify the recorder's POSIX operations and constants by platform module and include a package-defined close function in the CLI fixture.

The new wrapper also reproduced a Swift 6.4.4 compile failure during map. Its body called fatalError, and adding an explicit return required converting Never to Int32. Preserve direct calls to fatalError and preconditionFailure in single-expression bodies, including their Swift-qualified spellings.

Updated 2026-12-15 after the third design check-in. A passing XCTest writing 102,400 bytes caused a harness fault even with a complete pass record in the retained output. The CLI regression now covers that volume and verifies that a conflicting test PATH fails early with guidance to set the build PATH. Unit tests exercise split markers, separate streams, duplicate terminals and crashes with long logs. A single candidate record longer than 64 KiB still stops classification because its contents are ambiguous.

Updated 2026-12-15 after testing both Swift drivers through relative wrappers. The Swift compiler, package inspection, test listing and filtered tests all used the intended wrappers from different working directories. The macOS timeout test confirmed that a launcher configured to exit on interrupt reaped its resistant child in a separate process group.

Updated 2026-12-15 to cover subprocesses sharing the runner's process group. Both the separate-group and inherited-group probes stopped the test and its helper. The framework regression switches Versions/Current and the top-level binary link between two versions with identical payloads. The generation receipt detects both changes and rejects links outside the generation.

Updated 2026-12-15 after the fourth design check-in. The same 3,276,800-byte XCTest mapped successfully with no output files observed in 265 samples. Swift reads both pipes during execution, then drains only pending data when the launcher exits. Go keeps its existing policy for writers that outlive the test process. Changing only the execute bits of a test binary or linked helper invalidates the receipt. The Autocull samples caught the UI gate mutation, the AppleKit precondition trap and the AppleKit timeout with no processes left in the temporary checkout.

On Apple Silicon, all three Go integration failures reproduced at the same lines in a pristine archive of upstream d43e71e. The mixed-language fixture needs mbx for its Rust step. Two Go fixtures expect GOAMD64 to change on ARM64 or use macos in place of Go's darwin platform name. All 46 go_spike tests and all 13 go_campaign tests passed.

Updated 2026-12-15 with a versioned macOS framework inside an ignored xcframework. The earlier staging code replaced five links with copies, and strict signature verification reported an ambiguous bundle format. The revised staging code preserved all five links. The original and staged bundles passed codesign --verify --strict. The CLI completed list, map, build and test and XCTest caught an edited return value. Both SwiftPM manifest-library overrides failed early when set only for tests.

Updated 2026-12-15 after measuring the builder exclusion on the same Autocull revision. The AppleKit list fell from 84 to 81 and the UI list from 39 to 23. The exclusion costs ordinary methods such as GroupDrag.matches and GroupFilter.includes. The keyboard event handler, reviewKey, FinishConfirmationGate.permits and ImagePrefetchStore.setEpoch and setVisible remain eligible. A regression fixture uses a builder that adds ten to the sum of the expressions. Both the single-expression and two-expression witnesses must return 13.
