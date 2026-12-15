# Running quicksilver

This is the complete guide to cargo-quicksilver: every command, setting
and verdict. It is written so that a coding agent can read it once and then
drive quicksilver on its own; people who want the details can read it too.
For a short introduction, see the [README](README.md).


## Contents

- [Requirements](#requirements)
- [Go projects](#go-projects)
- [Swift packages](#swift-packages)
- [How quicksilver works](#how-quicksilver-works)
- [Built-in mutants: `run`](#built-in-mutants-run)
- [Your own mutants: `map`, `build`, `test`](#your-own-mutants-map-build-test)
- [What the results mean](#what-the-results-mean)
- [Finding work and reviewing it](#finding-work-and-reviewing-it)
- [Configuration](#configuration)
- [How tests run](#how-tests-run)
- [Clean up](#clean-up)


## Requirements

Quicksilver runs on Linux and other Unix systems; it does not build on
Windows. For Rust projects you need git, Rust 1.99 or newer,
[cargo-nextest](https://nexte.st), and the
[mbx](https://mr-boxington.jdx.dev/installation) build cache, which
quicksilver runs every build through. Both executables must be on `PATH`;
Cargo does not install them automatically with quicksilver. Install all
three together:

```
cargo install --locked cargo-quicksilver cargo-nextest mbx
```

Existing nextest and mbx installations can be reused. Quicksilver invokes
mbx directly, so no global Cargo wrapper setup is needed. See
[Dependencies](README.md#dependencies) for why these tools are required.

Run it as `cargo quicksilver`. If your `cargo` is mbx's cargo wrapper,
quicksilver leaves the wrapper's build session at start, so that its own
builds get sessions of their own. `cargo quicksilver --help` lists the
commands, and `cargo quicksilver <command> --help` their options.

The package also installs the standalone `quicksilver` binary. For Go
projects, that binary needs git and Go 1.21 or newer on `PATH`; it does not
need mbx or cargo-nextest. A host C toolchain is needed for CGo and
`--go-race`. Building or installing quicksilver from source with Cargo
still requires Rust.


## How quicksilver works

- A **mutant** is a deliberate change to one function's body. A mutant
  that makes a test fail is **caught**; one that every test passes is
  **missed**, and points at behavior no test checks.
- Quicksilver tests a **commit**, never uncommitted edits. It builds in its
  own git worktrees under `.git/quicksilver/` for Rust or
  `.git/quicksilver-go/<workspace-key>/` for Go; your checkout is read to
  capture the edits you ask it to test.
- It puts a small **switch** at the start of every function and compiles
  the workspace once. A mutant is turned on at run time, so one build
  serves many mutants.
- The same switch records which tests enter which functions: the **map**.
  A mutant runs only the tests that entered its function, cheapest first.
- Each test runs in its own process, in a sandbox (see
  [How tests run](#how-tests-run)).

There are two ways to use it. `run` writes simple mutants itself and tests
them in one command. `map`, `build` and `test` let you, or an agent, write
realistic mutants by editing function bodies.


## Swift packages

Use the standalone `quicksilver` executable with Git, `swift` and `swiftc`
on PATH. The Swift 6 toolchain must include the SwiftParser and SwiftSyntax
host libraries. Quicksilver compiles a small parser helper once per
toolchain and source version. SwiftPM builds and tests the package for the
host. On macOS this exercises the macOS target of a multiplatform package.

Start with a clean commit. In a mixed repository, pass the path to the
package on every command, or change to its directory. Select `--lang swift`
when that directory also contains a Cargo or Go manifest.

```sh
cd apple/Packages/AppKit
quicksilver list
quicksilver run --limit 5
quicksilver map
quicksilver pending
# Edit one or more mapped function bodies.
quicksilver build
quicksilver test
quicksilver survivors
quicksilver clean
```

`--package` selects a Swift production target. `--file` globs are relative
to the chosen package. Quicksilver scans tracked Swift library and executable
sources. It maps functions and methods, including actor methods and
`async throws` functions. Built-ins cover common numeric, Boolean, string,
optional and void returns. The map lists unsupported declarations in
`dropped`. Local functions inside a mapped function belong to its body.
Quicksilver checks the target's SwiftPM sources, including staged bindings,
for declarations and generic parameters that shadow standard types. It
omits literal replacements when a type name is ambiguous, including in
extensions of type aliases. A type declaration named `Swift` or sharing
the host's system module name (`Darwin` or `Glibc`) can prevent
instrumentation of the target because the recorder uses those modules
by name. SwiftSyntax cannot resolve types imported from other modules.

Swift can infer a result builder for a method that implements a protocol
requirement. Adding an explicit return can silently disable that builder.
For a type or extension with an inheritance clause, Quicksilver uses
the Swift compiler's index to distinguish ordinary methods from protocol
implementations and overrides. For example, `struct Item: Codable` can
have a handwritten `func isEmpty() -> Bool { count == 0 }` with both
Boolean mutations. The compiler's synthesized Codable methods stay out
of the map.

`list` asks SwiftPM to build a target and its dependencies only when
the index could reveal a built-in replacement for a selected method.
For example, `--in-diff` can skip the build when the only changes are
to free functions or methods returning `some View`. Listing doesn't
run tests. `map` and `run` collect the index during the
unmodified baseline build. This build uses a fresh scratch directory so
an older conformance can't affect the results. Dependencies may rebuild.
Regenerate existing Swift maps with `quicksilver map` after upgrading.

If the index is unavailable or inconclusive, Quicksilver keeps the
conservative rule for these declarations. Protocol implementations,
overrides and unresolved methods need an explicit return at function
scope outside conditional compilation. Removing that return in an edit
can make the edit ineligible. Look for `potential implicit result builder
witness` in the map's `dropped` entries. This can include requirements
that don't use builders. The same caution applies to methods named
`_body(configuration:)` and `_apply(to:)`, since the Swift index can
omit their SwiftUI protocol links.

When rewriting implicit returns, Quicksilver treats direct calls to
`fatalError` and `preconditionFailure` as terminating the function.
Custom overloads that return a value and other calls that return `Never`
can cause an instrumented build to fail.

Instrumentation can move source lines and columns. Both workflows report
and skip files containing explicit `#line`, `#column` or `#sourceLocation`
syntax. Quicksilver also rejects edits that introduce those expressions or
directives. Comments and ordinary strings mentioning them are safe. Calls
whose default arguments use source locations declared elsewhere may still
observe a different line or column.

Keep relative package dependencies in the same repository. Prepare any
ignored local `.xcframework` and generated Swift bindings before running
Quicksilver. It copies these inputs into its worktrees, including ignored
Swift files under `Sources/` in packages that declare local binary targets.
If framework metadata is committed and the binary payload is ignored,
Quicksilver fills in the missing files while keeping the committed metadata.
Relative links inside a versioned framework retain their original targets.
Keep those targets inside the binary artifact.
For versioned dependencies, Quicksilver resolves the package in its worktree
and saves `Package.resolved` with the coverage map. Edited builds reuse
those revisions even if a newer version becomes available. Run `map` again
after changing the toolchain, dependencies, binary inputs or test settings,
including `--timeout-floor-ms` and `[test-budget]`.

Swift commands inherit a limited set of system, locale and toolchain
variables, including `PATH`, `HOME`, `TMPDIR`, `DEVELOPER_DIR`, `SDKROOT` and
`TOOLCHAINS`. Quicksilver records a digest of those values in the map.
Set other inputs in the selected package's `quicksilver.toml`. SwiftPM
launches the tests, so builds and tests share one toolchain. Set `PATH`,
`DEVELOPER_DIR`, `SDKROOT` and other toolchain selectors in `[build-env]`.
This includes the manifest library directory selected by
`SWIFTPM_CUSTOM_LIBS_DIR` or its older alias `SWIFTPM_PD_LIBS`.
Quicksilver rejects conflicting values in `[test-env]`. Relative entries in
`PATH` resolve from the directory where you launch Quicksilver, including
when SwiftPM runs inside a worktree. If a test needs an extra executable,
include its directory in the build's `PATH` too.

Use `[test-env]` for test-specific settings. For example, a package with
optional camera fixtures can enable them with this setting.

```toml
[test-env]
AUTOCULL_CAMERA_FIXTURES = "/absolute/path/to/camera-fixtures"
```

Quicksilver checks the original and instrumented tests and records which
functions each test enters. Each invocation uses `swift test --skip-build
--filter` with a fresh home and temporary directory by default. SwiftPM
serializes access to its build directory. Parameterized cases run together
as one test. Use `[map] skip-tests` for tests that cannot run on the host.
A test explicitly skipped by the framework contributes no coverage. The
same tests must be skipped on the baseline and instrumented builds.
Quicksilver reads both output streams while the test runs and retains
the last 64 KiB of each stream for diagnostics. A failed baseline
or a missing, ambiguous or unrecognized result stops mapping. A single
line that looks like a test record and exceeds 64 KiB counts as ambiguous.

On macOS and Linux, timeout cleanup stops test runners and helpers in
their process groups. Tests that detach a helper into its own group
should arrange their own cleanup.

Swift compiles the captured edits together. A compilation failure stops
the build and keeps the edits pending. Use `test` to resume an interrupted
edited run. Before resuming, Quicksilver checks staged binaries, resource
bundles and framework links, including execute permissions on runtime
files. Swift maps also record the version of the embedded parser and
rewriter. After upgrading to a release that changes the Swift helper, run
`quicksilver map` again before capturing or testing edits. Built-in runs
require a fresh run and support a limit.
Swift omits cross-commit import via `build --from`, built-in `--resume`,
sharding and `audit-selection`. State lives under
`.git/quicksilver-swift/<workspace-key>/`. Run `clean` for that package
to discard the worktrees, SwiftPM builds and verdicts.

## Go projects

Run `quicksilver` from a committed single module. Multi-module `go.work`
workspaces are refused for now; select an individual module using
`--manifest-path <module>/go.mod`. It detects `go.mod` or `go.work` as Go and `Cargo.toml` as Rust.
If both languages are present, choose `--lang go` or `--lang rust`, or set
`language = "go"` or `language = "rust"` in `quicksilver.toml`. The Go and
Rust managed roots and their state are separate, so cleaning one leaves the
other in place.

A Go edited-mutant session follows the same steps as the Rust session:

```sh
quicksilver map
# Edit a Go function body in your checkout.
quicksilver build
quicksilver test
quicksilver uncovered
quicksilver pending
quicksilver survivors
quicksilver apply <ID>
quicksilver apply <ID> --revert
quicksilver prove <ID> -- go test ./...
quicksilver build --from /tmp/previous-results.json
quicksilver clean
```

`prove` runs the supplied command in your checkout; use the appropriate
module directory or workspace package arguments for that command. To try
the built-in mutations, or audit their test selection:

```sh
quicksilver list
quicksilver run
quicksilver run --in-diff origin/main...HEAD
quicksilver audit-selection --sample 20
```

The Go selection and build settings can be supplied on the command line or
in `quicksilver.toml`:

```toml
language = "go"

[go]
tags = ["integration"]
race = false
short = false
mod-mode = "vendor"
include-generated = false
bin-target = "./cmd/app"
```

`--go-tags`, `--go-race`, `--go-short`, `--go-mod readonly|vendor`,
`--go-include-generated`, and `--bin` select the corresponding settings.
`-p` / `--package` selects a Go package by import path, relative directory,
or matching package name. Use the same settings for map, build and test;
if settings change, map again. Go automatically selects a compatible vendor
directory when no mod mode is specified. `--go-mod vendor` explicitly
selects vendor mode, including for child Go commands.

Use `--bin ./cmd/app` (or `[go] bin-target`) when tests execute a production
CLI. The target may also be its import path or a unique directory basename,
and must be a `main` package. Quicksilver builds and stages it for clean
baseline tests and every schema generation. Tests can invoke the absolute
path in `QUICKSILVER_BIN_EXE_APP`, or run `app` through `PATH`. For other
names the variable suffix is uppercase with non-alphanumeric characters
replaced by `_`. The staged `bin` directory is prepended even when
`[test-env]` sets `PATH`. Missing or changed staged executables stop testing
as infrastructure errors. Tests that set a child process's `exec.Cmd.Env`
must preserve the `QS_` variables for that child to record and activate
mutants.

Local `replace` targets in `go.mod` must stay within the managed git
worktree, including through symlinks.

Go supports generic receiver methods. Go v1 deliberately leaves some
functions out of mutation. These include functions with a bare `recover()`,
stack-sensitive `runtime.Caller`, `runtime.Callers` or `t.Helper()` calls,
blank type parameters, generic receiver constraints requiring imports absent
from the method file, `init()` and `func _()`, sensitive compiler directives,
and files with `//line` or `/*line*/` directives. CGo source is not mutated.
Quicksilver refuses conflicting `//go:embed` inputs and edited bodies that
would remove a file's sole use of an import. Interacting edited variant
combinations that cannot be built together remain `Pending` for review.

Go selection and execution use top-level tests, including their subtests,
as the unit of isolation. A panic that exits with status 2 can count as a
kill only after confirmation against the null run, including panics before
a test starts. `--go-race` builds and tests with the race detector; its
diagnostics are retained when a failing mutant is reported. Skipped tests
and malformed test harness output do not count as kills.


## Built-in mutants: `run`

Commit first. Then mutate the functions a change touches:

```
cargo quicksilver run --in-diff origin/main...HEAD
```

or every function in a package:

```
cargo quicksilver run --package my_crate
```

Quicksilver replaces each function's body with a simple value of its return
type, such as `0`, `true`, `None` or `Default::default()`, and prints a
summary, here for clap's `clap_lex` package:

```
outcomes: 67 total — 40 caught, 0 missed, 13 not covered, 14 unviable, 0 errored, 0 timeout (51 mutant builds, 2 cargo invocations)
sandbox: 240 test processes ran with their own HOME and TMPDIR; the largest left 1.7 KiB; all deleted
```

Each missed mutant also gets a line with its id, function and new body, such
as `MISSED <id> my_crate::my_crate.parse.is_valid { true }`: no test notices
when `is_valid` always returns `true`. `run` exits with 1 when a mutant was
missed, so it can gate CI. `--json FILE` saves the outcomes, and `--resume`
skips mutants a previous run already decided. `cargo quicksilver list`
shows the mutants `run` would try.

To keep quicksilver away from a function, mark it with `#[mutants::skip]`.

### Which tests count

With `--package`, only that package's own tests are built and run. To add
more:

- `--extra-tests BINARY` adds one test binary of another package, named as
  nextest names it: `pkg` for its unit tests, `pkg::target` for an
  integration test. Repeatable.
- `--reverse-dependents` adds the tests of every workspace package that
  depends on the named one. For a crate low in the dependency graph, that
  can be most of the workspace's tests.
- In `quicksilver.toml`, `extra-tests = [...]` adds binaries to every
  package run, and a table per package adds them only when that package is
  named:

  ```toml
  [package.my-language]
  extra-tests = ["my-language-analysis"]
  ```

  These come after the command line's and the top-level list, without
  duplicates.


## Your own mutants: `map`, `build`, `test`

Quicksilver's own mutants are blunt. You, or a language model, can write
realistic ones: an off-by-one, a swapped condition, a forgotten case.

1. **Map once per commit.**

   ```
   cargo quicksilver map
   ```

   This builds the workspace with a switch in every function and records
   which functions each test enters. `--package`, `--extra-tests` and
   `--reverse-dependents` choose the tests, as for `run`.

2. **Edit function bodies** in your checkout: as many as you like, in any
   files. Each edited function becomes its own mutant. Only edits inside
   function bodies count: not signatures, new items, test code or new
   files.

3. **Build, then reset the checkout.**

   ```
   cargo quicksilver build
   git checkout -- .
   ```

   `build` captures your edits and compiles all of them in one build, in
   quicksilver's own worktree:

   ```
     7f0ab5a77c57f1b0 voting.can_vote
   captured 1 mutant(s) from /src/voting
     COMPILED 7f0ab5a77c57f1b0 voting.can_vote
   build: 1 new, 1 untested in total, 0 unviable (generation 1, 1 cargo invocation(s), 29.9s)
   ```

   A body that does not compile is reported `UNVIABLE` with the compiler's
   message. Mutants of functions that return `impl Trait` are built one at
   a time, since each may return a different concrete type. An edit outside
   a body rejects the whole round with its file and line;
   `--skip-outside-bodies` drops such edits with a warning and keeps the
   rest. For each source with at least 10 mutants, `build` says how many
   change a single token, and warns when most do: realistic faults usually
   need more than flipping one operator.

   Repeat steps 2 and 3 as often as you like. A second mutant of a function
   you already edited needs its own round.

4. **Test them all.**

   ```
   cargo quicksilver test
   ```

   ```
     MISSED      7f0ab5a77c57f1b0 voting.can_vote (2 tests passed: voting::tests::children_cannot_vote, voting::tests::adults_can_vote)
         voting/src/lib.rs:1
           {
         -     age >= 18
         +     age > 18
           }
   tested 1 mutant(s) in 0.0s: 0 caught, 1 missed, 0 not covered, 0 timeout, 0 errored
   ```

   Tests are named by their id: the test binary as nextest names it,
   followed by the test's name.

### Mapping again

Mapping the same commit again, for example with more `--extra-tests`,
keeps the mutants you captured. With the same test packages and build
settings, their builds and verdicts stay too. With others, kills and
unviable mutants stay, and the next `build` compiles the rest again so that
`test` runs the new tests against them. A map of another commit drops them.

### Several authors at once

Several authors can work at once, for example one agent per worktree at the
mapped commit. Collect each one's edits as a patch (`git diff`) and build
them all together, with no checkout to apply them to:

```
cargo quicksilver build --patch lane1.patch --patch lane2.patch
```

Each patch is captured on its own. Concurrent `build` and `test` commands
wait for each other.

### Rechecking mutants after adding tests

Save the old mutants before mapping a different commit. A `test --json`
report contains the bodies and originals needed to carry them forward;
`build --json` also saves the complete captured state, including untested
mutants. Keep these files outside the edited checkout (or gitignored), so
capture does not treat them as added source files.

```
cargo quicksilver test --json /tmp/qs-before.json
# Commit the new tests, then:
cargo quicksilver map
cargo quicksilver build --from /tmp/qs-before.json --json /tmp/qs-rebuilt.json
cargo quicksilver test --json /tmp/qs-after.json
```

`--from FILE` accepts either export and can be repeated. It finds the full
function name in the new map and requires the same path and exact original
body. Missing, moved, ambiguous or changed functions are reported individually;
there is no fuzzy fallback. Each mutant is accepted or omitted as a whole.
Valid imports are compiled against the new map; old verdicts are not imported.
If any mutant is omitted, `build` exits 2 and its JSON names the omissions
in `import_rejected`. You can still test the mutants that compiled.

Exports include a separate `stable_id`, derived from full function names
and exact replacement bodies. Join the before/after results on this key;
`id` remains the identifier used by commands and can change across maps.
Intent notes and source line numbers do not affect `stable_id`.

### Rebuilding all captured mutants

After a tool fix that changes instrumentation, regenerate the compiled
variants before testing them. Installing a new quicksilver binary does not
change previously compiled generations. Reuse the existing map and catalog:

```
cargo quicksilver build --no-capture --rebuild --json /tmp/qs-rebuilt.json
cargo quicksilver test --json /tmp/qs-retested.json
```

`--rebuild` requeues every captured mutant, including Built, Unviable and
Tested records, and invalidates old verdicts before compiling. It preserves
the map, original/replacement bodies, mutant IDs, notes and capture times.
Keep prior result exports outside the checkout if you need their history.
HEAD must still match the map. No remap or source reset is needed.

Rebuild suppresses implicit checkout capture. You can supply explicit patch
or import inputs in the same build, for example to restore notes that an
older tool lost and add a corrected candidate:

```
cargo quicksilver build --rebuild \
  --patch old-round2.patch=old-round2.intents.json \
  --patch old-round6.patch=old-round6.intents.json \
  --patch repaired.patch=repaired.intents.json \
  --json /tmp/qs-rebuilt.json
```

Inputs are checked before the catalog is requeued. Replaying the same
body fills a missing note on its existing ID; it does not duplicate the
record. A repaired body adds a new ID, while an old malformed body stays
in the catalog and is checked again. A genuine compile error can still
make `build` exit 1; inspect the Unviable records, then test the variants
that compiled. If a rebuild stops or fails, its requeued records remain
pending rather than reusing old verdicts.

### Notes on what a mutant models

A note says what fault a mutant models, such as "off-by-one at the upper
bound". Survivors are shown with their note.

- `--intents notes.json`: a JSON object from a function's full name (as
  quicksilver prints it) or `path:line` to a note, for example
  `{"crate_a/src/lib.rs:2": "subtracts instead of adding"}`. It applies to
  the mutants this build captures. One file can serve several builds:
  `build` warns only about keys that name no function in the map, and
  counts the keys meant for other builds in one line. Add
  `--verbose-intents` to name each valid key with no captured edit.
- `--patch lane.patch=notes.json`: notes for that patch's mutants only, so
  different mutants of one function can each have their own. These win
  over `--intents`. No notes file is picked up without this form.
- Repeated copies of one exact mutant are one intent target. Distinct
  bodies of one function remain ambiguous unless notes are patch-scoped.
- When a duplicate of an already captured mutant brings a note, it fills a
  missing note but never replaces one; `build` says which happened.

### Build artifacts

Quicksilver keeps the ordinary mbx build command alive until it has copied
Cargo's reported test harnesses into QS-owned storage. Final staging uses
those copies, so collection of the original target after the command ends
cannot remove a binary that still needs staging. The temporary copies are released
as soon as final staging finishes. This uses normal mbx scheduling,
target placement and collection settings.

A staging error stops the build and writes details to
`<QS index>/last-staging-failure.json`, including paths and Cargo output for
a protected-copy failure. Captured mutants remain available; retry `build
--no-capture` to compile the existing pending state without reading new edits.

### Long test runs

Each mutant runs only the tests that entered the functions it changed,
cheapest first by the durations the map recorded, so a kill is usually
found early; a survivor runs them all. Every five minutes, `test` prints
how many mutants are decided and about how long the rest will take.

Each verdict is saved as soon as it is decided. To stop, press Ctrl-C or
send SIGTERM: the mutants already started finish, and `--json` is written.
A second signal stops at once. Either way, running `test` again tests only
the mutants without a verdict, and its `--json` file holds every verdict
for the map, not only that run's.

### Property tests

A verdict that only [proptest](https://docs.rs/proptest) properties decided
is flagged: properties run random cases, so the verdict can change between
runs. `--proptest-cases 1024` runs such a survivor once more with
`PROPTEST_CASES=1024` before calling it missed; its line then says
"still missed with PROPTEST_CASES=1024", and `--json` records
`proptest_rerun_cases`.


## What the results mean

- **Caught**: a test fails with the mutant, twice, and passes without it.
- **Caught by crash**: the test crashes with the mutant (a signal or an
  exit code other than libtest's) and passes without it.
- **Caught by timeout**: with the mutant, the test uses at least three
  times its recorded CPU time plus one second, or it runs past four times
  its budget while using under 5% of a CPU (blocked, for example by a
  deadlock). The summary counts these apart from other kills.
- **Missed**: every test that reaches the changed code still passes. Either
  the tests do not check this behavior, or the change makes no observable
  difference. These are the ones to read.
- **Not covered**: no test reaches the changed function.
- **Unviable**: the mutant does not compile.
- **Timeout**: inconclusive. The test ran past four times its budget at a
  normal CPU rate without using three times its usual CPU; the host's load
  is the likely cause. `[test-budget]` gives a test a longer minimum budget.
- **Errored**: the mutant could not be judged, for example because every
  selected test also fails without it. The end of `test` lists each one
  with the reason; signals are named, such as `9 (SIGKILL)`, and a test
  stopped at its deadline says `stopped by quicksilver`.

Some details:

- A selected test that fails even without the mutant (such as a wall-clock
  watchdog the slower instrumented build cannot meet) cannot judge it. If
  every other selected test passed, the mutant is still missed, and its
  verdict names the tests that could not judge it. Within one `test` run,
  such a test is not run again for later mutants, and the run ends with a
  list of these tests, for `[map] skip-tests`.
- A kill by a test that later in the same run fails with no mutant active
  is not trusted: the test may fail at random. Such a kill becomes errored,
  shown as `UNCONFIRMED`.
- `cargo quicksilver test --again timeouts` repeats timeout kills and
  inconclusive timeouts, for example on a quieter host; `--again errored`
  repeats errors. Repeat `--again` for both, and add `--mutant PREFIX` to
  narrow them. If the mutants' binaries are gone, run `build` first.


## Finding work and reviewing it

### Functions no test reaches

After `map`, list every function no test enters, as `path:line name`:

```
cargo quicksilver uncovered
```

These are test gaps that need no mutants to find; mutants there would only
come back not covered, so write tests first. `--package` and `--file`
narrow the list.

- `[no callers]` marks a function named nowhere in the workspace except its
  own definition and its own file's tests: check whether it is dead code
  before writing tests for it.
- Test scaffolding (functions in modules such as `test_support`, named
  `*_for_test`, or under a `cfg` that mentions `test`) is left out;
  `--scaffolding` lists it.
- When the map used only some packages' tests, a hint names workspace
  packages that depend on them and whose tests were not recorded, ranked
  by how many of the listed functions their code names (a name match, not
  proof of a call). Add their tests with `--extra-tests` or
  `[package.<name>] extra-tests` and map again.
- `--not-green` instead lists every test that failed with no mutant active
  when the map was built, with why and the end of its output.

### Functions that still need mutants

```
cargo quicksilver pending --min-lines 5 --package my_crate
cargo quicksilver pending --split 4 --out mutant-lanes
```

Each line is `path:start-end name (N lines)`, for a function that tests
enter and that has no viable mutant yet. `--all` also lists functions that
have mutants, with their counts. `--split N --out DIR` writes
`pending-1.txt` to `pending-N.txt` for N authors, balanced by lines.
`--json FILE` saves the rows.

### Survivors

```
cargo quicksilver survivors
cargo quicksilver survivors --split 4 --out survivor-lanes
cargo quicksilver survivors --at master
```

For each missed mutant, sorted by file and line:

- its id, function, `path:start-end` and note;
- how many tests ran and were selected, with a sample;
- a unified diff of each edit against the mapped original;
- the function's status at a revision (`--at REV`, default `HEAD`):
  `unchanged`, `changed`, `gone`, or `unknown` when the file does not
  parse. Methods are matched with their type.

`--split N --out DIR` writes `survivors-1.txt` to `survivors-N.txt`,
keeping each source file's survivors in one list. `--json FILE` saves the
records. The diffs are for reading; they do not apply with `git apply`.

### Proving a kill in another checkout

Run these in your own checkout or worktree of the same repository, at any
commit; they read the repository's shared quicksilver state:

```
cargo quicksilver apply <ID>
cargo quicksilver apply <ID> --revert
cargo quicksilver prove <ID> -- cargo test the_new_test
```

`ID` is a mutant id or a unique prefix of one.

- `apply` finds each function by name and replaces its body only if it
  still equals the mapped original byte for byte, and only once every edit
  of the mutant matches. Otherwise it changes nothing and shows how the
  function changed. `--revert` does the reverse and needs no record of the
  earlier `apply`. Both refuse to edit quicksilver's own worktrees.
- `prove` applies the mutant, runs the command, reverts, and runs it again.
  It always reverts, also when the command cannot start or you press
  Ctrl-C (then it stops). It prints one line and exits with 0 `caught`
  (fails with the mutant, passes without), 1 `not caught`, 2
  `inconclusive` (fails without the mutant too), or 3 for an error.
- `prove` judges only exit statuses. If the mutant does not compile in this
  checkout (other code changed since the map), a cargo command fails too
  and `prove` says `caught`: read the command's output before counting it.


## Configuration

Settings live in `quicksilver.toml` (or `.quicksilver.toml`) at the
workspace root.

| Setting | What it does |
|---|---|
| `build-jobs`, `test-jobs` | Builds and test processes at once, as `--build-jobs` and `--test-jobs`. |
| `extra-tests = [...]` | Test binaries of other packages to add, as `--extra-tests`. |
| `[package.<name>] extra-tests` | The same, only when `--package <name>` is given. |
| `[mutation]` | One production source target: `bin = "name"` or `lib = true`, with exactly one package. |
| `[cargo]` | Cargo compilation `profile` and feature selection, pinned for the campaign. |
| `[build-env]` | Variables for every build and baseline test run. |
| `[map] nextest-profile` | Project nextest profile for the baseline and test catalog; defaults to `default`. |
| `[map] fail-on-extra-baseline` | When true, baseline failures in extra suites also block mapping. |
| `[map] skip-tests` | Test ids (globs allowed) that quicksilver never runs. |
| `[test-budget]` | Minimum seconds per test id, for tests with long deadlines of their own. |
| `[test-env]` | Variables for every test process; `{sandbox}` is that process's sandbox. |
| `[sandbox]` | `enabled = false` turns the sandbox off; `dir` moves it. |

### Production library and binary passes

Without a source selector, quicksilver instruments each package's library,
or its first binary when it has no library. That pass does not cover the
package's other production targets. Select one explicitly with exactly one
package:

```
cargo quicksilver -p my_package --bin authoring_cli --features release-tooling map
cargo quicksilver -p my_package --bin authoring_cli --features release-tooling build
cargo quicksilver -p my_package --bin authoring_cli --features release-tooling test
```

A binary with only unit tests is supported through its test harness; it does
not need a standalone CLI executable. `--lib` selects the library explicitly.
These flags choose the source root
to instrument; package integration tests and CLI drivers remain available.
For a whole campaign, persist the choice alongside Cargo features:

```toml
[mutation]
bin = "authoring_cli"
# Use lib = true instead for a library pass.
```

An explicit `--lib` or `--bin` replaces `[mutation]`. Map, baseline,
build/state and test JSON record `mutation_target`; the existing `target`
field still means the Rust host triple. Explicit passes qualify function
identities with package, target kind and target name. Build, rebuild, test,
apply, prove and saved-body imports reject a different source selection.
Changing targets needs a new map; previous target records and verdicts are
not reused. Export a catalog before replacing its map and use `--from`
only with the same source-target selection.

Shared files compiled by other workspace contexts retain their original
behavior there: runtime dispatch is inactive in unselected library, binary,
dependency and extra-test contexts.
Mutant bodies must still compile in every Cargo context using that physical
source. No source in your checkout is changed by map/build/test.

CLI tests using `env!("CARGO_BIN_EXE_name")` embed Cargo's original executable
path. Quicksilver holds an ordinary mbx session while recording/testing and
checks saved child executable hashes before testing a generation. If mbx
collected that output, or another build replaced it between commands, test
refuses before recording verdicts: run `build --rebuild` explicitly. It
neither redirects targets nor restores files into Cargo outputs. Older
staged generations without child identity metadata also need a rebuild.
Explicit production passes currently refuse edited mutants of `impl Trait`
functions: their direct builds cannot provide the same target isolation as
schema arms. `apply` and `prove` also refuse a target-isolated mutant whose
physical source is shared with another target in the Cargo workspace, since a physical edit would
change those other contexts too. Use schema build/test for shared source;
physical `prove` is available for source unique to the selected target.

### Shared source in nested workspaces

A selected production crate can include tracked source from elsewhere in the
same Git repository through `#[path = "..."]`. Quicksilver follows those
modules even when their files live under `tests/`; test-only module context
still excludes functions under `#[cfg(test)]`. Files outside the repository
and untracked shared files are omitted with a warning.

Paths in discovery, maps and captured edits stay relative to the Cargo
workspace. A nested workspace can therefore show `../../tests/shared.rs`.
Patch headers and repository-relative line intents use normal Git paths,
such as `tests/shared.rs:12`. Checkout capture, patches, `--rebuild`,
`--from`, `apply` and `prove` support these mapped shared bodies. A source
path cannot escape the repository, including through a symbolic link.

### Cargo features

Select features with Cargo's usual flags, including package-qualified names:

```
cargo quicksilver -p my_crate --features my_crate/release-tooling map
cargo quicksilver -p my_crate --features my_crate/release-tooling build
cargo quicksilver -p my_crate --features my_crate/release-tooling test
```

For a whole campaign, save the selection in `quicksilver.toml`:

```toml
[cargo]
features = ["my_crate/release-tooling", "my_crate/download"]
all-features = false
no-default-features = false
```

With no settings, Cargo's normal defaults apply. `--features` accepts comma
or space separated names and can be repeated. Any explicit feature flag
(`--features`, `--all-features` or `--no-default-features`) replaces the
`[cargo]` feature selection for that command; it preserves the Cargo
profile. `--features ''` explicitly chooses Cargo defaults. Cargo's normal feature unification still applies:
a dependency can re-enable a feature even with `--no-default-features`.

The selection reaches metadata, baseline tests, the nextest catalog and all
schema builds, including `build --rebuild` and the built-in `run` command.
Map, baseline, build and test JSON record it as `cargo_features`. New maps
use format version 11, which older binaries refuse. Versions 7–10 remain
readable with their original default compilation profile and existing
feature/production-target restrictions. Build, rebuild and test reject settings different from the map. To change the
selection, map again; captured mutants at the same commit are retained but
all compiled statuses and verdicts, including kills and compile failures,
require rebuilding. `build --from` carries bodies and notes into the new
map and recompiles them; it imports no coverage, binaries or verdicts.

The map covers only tests compiled with the selected features. Source scans
can list functions behind disabled features, but those have no recorded
hits; that is not evidence that the selected tests exercise them. Features
must be enabled through Cargo, not through a `RUSTFLAGS --cfg feature=...`
substitute, which does not activate optional dependencies. For `prove`, use
the same selection in quicksilver and in the command after `--`; quicksilver
runs that command as written.

### Tests that exist only under a cfg

Some tests exist only under a cfg, such as heavy tests marked
`#[cfg_attr(not(scheduled_tests), ignore)]` that a release gate runs with
`RUSTFLAGS='--cfg scheduled_tests'`. Without that cfg they are ignored and
catch nothing. `[build-env]` sets variables for every build quicksilver
runs, so the same flag maps them:

```toml
[build-env]
RUSTFLAGS = "--cfg scheduled_tests"
```

As with cargo, `RUSTFLAGS` replaces the rustflags from `.cargo/config.toml`
and from your environment, so repeat any you need. The map records these
settings; `build` warns when they changed since `map`.

### Cargo compilation profile

Use a profile defined by the project, for example `measure`:

```
cargo quicksilver --cargo-profile measure map
cargo quicksilver --cargo-profile measure build
cargo quicksilver --cargo-profile measure test
```

Or save it independently of nextest's test policy in `quicksilver.toml`:

```toml
[cargo]
profile = "measure"

[map]
nextest-profile = "scheduled"
```

With no Cargo profile setting, each Cargo command uses its normal defaults.
`--cargo-profile` overrides only `[cargo] profile`; feature flags override
only the feature selection. The option reaches baseline builds and tests,
test listing, schema retries and bisection, direct variants and the built-in
`run` command. Quicksilver uses Cargo's reported output paths and existing
mbx target leases for custom-profile artifacts.

Map, baseline, build state, staged manifests and test/run JSON record the
selection as `cargo_profile` (null for command defaults). Build, rebuild and
test refuse a profile different from the map before changing saved mutant
state. To change profile, map again and build: retained bodies require fresh
compilation and verdicts, including former kills and unviable mutants.
`build --from` imports bodies and notes across profiles, with no verdicts,
coverage or binaries. Built-in `run --resume` also refuses outcomes recorded
under another profile; start a new run without `--resume` in that case.

### Baseline policy and excluded tests

The baseline merges `.config/nextest.toml` from the mapped commit, preserving
its timeouts, per-test overrides and profile inheritance. Quicksilver changes
fail-fast (to collect the whole suite) and the JUnit report path. When
`[test-env]` is configured, it also wraps test subprocesses to apply those
values without passing them to Cargo or rustc. Existing project wrappers
and target runners are preserved. To select a project profile:

```toml
[map]
nextest-profile = "scheduled"
fail-on-extra-baseline = true
```

Schema recording derives per-test budgets from the baseline's measured
durations, with a longer retry for a recording timeout. `[test-budget]`
can extend a recording or mutant test's minimum budget.

A failure in a package being mutated blocks the map. By default, failures
in extra test suites are tolerated: each affected test is excluded from
recording and mutant selection. Map, test and survivors print a coverage-loss
summary naming every excluded test as `FAIL` or `TIMEOUT`; map and test JSON
contain `baseline_failures`. Survivor JSON records and split review files
carry the same exclusions. `fail-on-extra-baseline = true` makes these
extra failures blocking too. A baseline-failing test cannot catch a mutant;
fix the original test and map again to restore its coverage.

### Tests to leave out

A test that cannot pass under quicksilver, such as a timing guard that the
switches slow down, can be left out by its id (globs allowed):

```toml
[map]
skip-tests = ["my_crate::suite::*::indexes_in_linear_time"]
```

The baseline and schema recording both exclude these tests before execution.
Quicksilver matches the globs against full catalog IDs, so a same-named test
in a different binary remains eligible. Skipped tests count as left out,
not as baseline failures or not green. An all-skipped baseline is valid.

### Test budgets

```toml
[test-budget]
"my_crate::tests::waits_for_the_server" = 60.0
```


## How tests run

### The sandbox

A mutant can make a test write the wrong thing to the wrong place. So each
test process quicksilver starts gets its own `HOME`, `XDG_CONFIG_HOME`,
`XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and `TMPDIR`, in a new
directory under the system temporary directory (one private `qs-sandbox-*`
directory per run), deleted when the process exits. At the end, quicksilver
says how many processes ran and the most any one left behind.

To put sandboxes elsewhere, for example when the temporary directory is a
small filesystem, set an absolute path:

```toml
[sandbox]
dir = "/fast/disk/qs-sandboxes"
```

The directory must be outside any git repository, or tests that check
whether their temporary directory is in a repository would see one;
quicksilver refuses a directory inside one. Keep the path short: a Unix
socket's path must fit in about 100 bytes, and tools such as mbx put
sockets in `TMPDIR`.

Tests that run cargo, rustup, git or mbx still work: `CARGO_HOME`,
`RUSTUP_HOME` and `MBX_CACHE_DIR` point at your own, and your git and mbx
config files are copied in. A test that needs other files from your home
directory fails in the sandbox and selects no mutants.

`--no-sandbox`, or `enabled = false` under `[sandbox]`, runs tests in your
own environment. The Rust baseline `cargo nextest run`, which runs no mutants,
keeps your HOME/TMP defaults, with any explicit `[test-env]` overrides.

### The test environment

For schema recording and mutant checks, Quicksilver runs each test itself,
one process per test, outside nextest and mbx. A Rust test gets what nextest
gives it: `CARGO` (the toolchain's
own cargo, not a wrapper), `CARGO_MANIFEST_DIR`, the `CARGO_PKG_*`
variables of its package, `NEXTEST=1`, `NEXTEST_EXECUTION_MODE` and
`NEXTEST_RUN_ID`. Its `PATH` starts with the toolchain's `bin` directory,
so `cargo` and `rustc` on `PATH` are the toolchain's even when a wrapper,
such as mbx's, comes first in yours. It does not get `CARGO_TARGET_DIR`,
and it does not run inside mbx's build session.

`[test-env]` sets more variables for every test process, and wins over the
Rust defaults above. For Go, the staged binary directory is prepended to
the resulting `PATH` when `--bin` is set. These settings also reach baseline
tests and test listing, while builds receive only `[build-env]`. Rust
requires nextest 0.9.98 or later when `[test-env]` is nonempty. `{sandbox}` stands for a private
directory for that test invocation, including during the baseline. During
nextest runs, QS reclaims completed tests' directories in the background
and performs a final cleanup when nextest exits. Live tests keep their
scratch directories:

```toml
[test-env]
APP_CACHE_ROOT = "{sandbox}/cache"
```

Use it when the code under test writes to a place the sandbox keeps
pointing at your own, so a mutant cannot write bad entries there. For
example, when testing mbx itself:

```toml
[test-env]
MBX_CACHE_DIR = "{sandbox}/mbx-cache"
```

Your mbx config is still copied in, so with a fresh cache each test starts
empty: a config that names a downloaded linker makes every test that builds
download it again (and can hit the download site's rate limit).
`MBX_LINKER = "system"` in `[test-env]` avoids that, but it overrides mbx's
choice of linker for every target, so tests of that choice then fail with
no mutant active.

### What can make a test invisible

- The mutant's switch, and the record of which functions a test enters,
  travel in environment variables whose names start with `QS_`. A test
  helper that starts a subprocess with a cleared environment (Rust's
  `Command::env_clear`) must keep them, or the subprocess neither records
  what it enters nor sees the mutant: the tests behind such a helper never
  catch a mutant in code only the subprocess runs.
- A test can pass under `cargo nextest run` and fail here, for example one
  that depends on something only a test runner sets. A test that fails or
  times out with no mutant active selects no mutants. `map` and `run` print
  why, with the last lines of its output; `cargo quicksilver uncovered
  --not-green` lists every such test with the end of its output.


## Clean up

Quicksilver builds in git worktrees under `.git/quicksilver/` for Rust and
`.git/quicksilver-go/<workspace-key>/` for Go, which `git worktree list`
shows. To remove the selected language's worktrees and state:

```
cargo quicksilver clean
```

For Go, run `quicksilver --lang go clean`. In a polyglot repository, select
`--lang rust` or `--lang go` to clean that language's state.
