# Add Go project support to Quicksilver

This ExecPlan is a living document. The sections `Progress`, `Surprises & Discoveries`, `Decision Log`, and `Outcomes & Retrospective` must be kept up to date as work proceeds. This document must be maintained in accordance with `.agents/PLANS.md`.

## Purpose / Big Picture

Quicksilver is an agentic mutation testing tool that today supports only Rust workspaces built with Cargo, `mbx`, and `cargo-nextest`. After implementing this plan, a developer or coding agent can run Quicksilver against committed Go modules and multi-module Go workspaces (`go.work`) using a standalone `quicksilver` executable (shipped alongside the existing `cargo-quicksilver` executable) with no `mbx` or `cargo-nextest` dependency for Go projects. Pure-Go projects (without `-race` or CGo) require only `git` and `go` on `PATH`; enabling Go's race detector (`--go-race`) or compiling CGo packages additionally requires the host C toolchain required by `go` itself.

Both Quicksilver workflows will work end-to-end on Go projects: the agentic edited-body workflow (`quicksilver map`, edit production function bodies in the checkout, `quicksilver build`, `quicksilver test`, plus `uncovered`, `pending`, `survivors`, `apply`, `apply --revert`, `prove`, `build --from`, and `clean`) and the built-in mutation workflow (`quicksilver list`, `quicksilver run`, `quicksilver run --in-diff BASE...HEAD`, and `quicksilver audit-selection`). Known v1 exclusions are surfaced explicitly as dropped sites or clear refusals rather than silently miscompiled or falsely judged: functions calling bare `recover()` directly (including parenthesized `(recover)()`), functions calling stack-frame-sensitive APIs (`runtime.Caller`, `runtime.Callers`, `testing.T.Helper`, including via aliases or dot-imported `runtime`), methods on generic receiver types (`Box[U]` and `*Box[U]`), functions with blank type parameters (`func F[_ any]()`), `func init()`, `func _()`, assembly/extern bodyless declarations, functions governed by sensitive compiler directives (`//go:nosplit`, `//go:norace`, `//go:systemstack`, `//go:uintptrkeepalive`, `//go:uintptrescapes`, `//go:linkname`, `//export`), files containing `//line` or `/*line ...*/` directives, CGo files (`CgoFiles` are built as dependencies but not mutated in v1), generated files (unless explicitly opted in), packages whose `//go:embed` inputs overlap mutated files or change when the runtime file is added, test-only packages or test-only `package main` directories with no production Go files, edited bodies that remove a file's last reference to an import or introduce package-initializer dependency cycles/reordering, edited bodies or parameters colliding with reserved `__qs_rt_`/`__qs_v_`/`__qs_r` names, and cross-compiled targets where `GOOS`/`GOARCH` differ from the host.

You can observe this working on a committed Go module repository by building the `quicksilver` binary via `mbx build --bin quicksilver`, running `quicksilver --manifest-path <repo> map`, editing a Go function body in `<repo>`, running `quicksilver --manifest-path <repo> build`, and running `quicksilver --manifest-path <repo> test` to receive a confirmed `caught`, `missed`, `not_covered`, `unviable`, `timeout`, or `errored` verdict without ever building or mutating inside `<repo>` itself. Every existing Rust command, persisted map format (v7 through v11), and runnable Rust test suite must remain unchanged and green.

## Progress

- [x] (2026-12-12 23:10Z) Audited Quicksilver's current Rust architecture, design invariants, and exact source seams across `src/` and `tests/` at commit `f4e8a0d`, and verified local Go toolchain availability (`go version go1.26.8 linux/amd64`).
- [x] (2026-12-12 23:15Z) Drafted initial ExecPlan at `.agents/plans/add-go-project-support.md` and completed first Oracle review pass.
- [x] (2026-12-12 23:25Z) Incorporated first Oracle review findings and completed second Oracle verification pass.
- [x] (2026-12-12 23:35Z) Completed final pre-implementation correction pass incorporating all 11 second-pass Oracle findings: fixed `-test.v=test2json` `0x16`-framed stream parsing (not direct JSON), replaced `-test.list .` with source-derived cataloging via `helper.go` + `go/doc.Examples`, added explicit non-confirmable `Skipped`/`HarnessFault` status paths and unrecoverable `__qs_rt_fatal:` exit (`os.Exit(99)`) in the recorder, standardized two-argument `__qs_rt_active(site, slot)` everywhere, added M1 module wiring and positive differential fixtures, removed `-vet=off` from `go build`, moved the Go lock outside cleanable worktrees (`quicksilver-go/.locks/<key>.lock`), replaced impossible multi-batch edited persistence with explicit v1 interaction refusal + built-in batch splitting, fixed atomic attempt-dir manifest publication and `map`/`build` gate order, and hardened `GoProvenance` with secret-free digests.
- [x] (2026-12-13 00:20Z) Milestone 1: Prototyping spike complete — wired `src/lang/go/{toolchain.rs,helper.go,helper.rs,schema.rs,test_run.rs}` into `src/lib.rs`, added `src/**/*.go` to `Cargo.toml`, and passed all 25 differential/edge tests in `tests/go_spike.rs`, `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, and 206 lib tests (1 sandbox Unix-socket EPERM test filtered).
- [x] (2026-12-13 01:00Z) Milestone 2: Added `src/bin/quicksilver.rs`, `src/lang/mod.rs` (`Language`, `GoConfig`, `GoProvenance`, `GoRuntimeTarget`, `detect_language`), CLI/config Go flags & conflict checks, dedicated `quicksilver-go/<workspace-key>/` managed root + external `GoWorkspaceLock`, language-aware `capture.rs` Go brace scanner, `TestExecKind` / `GoTestOutcome` non-confirmable `Skipped`/`HarnessFault` execution & recording paths, Go sandbox env preservation & `[test-env]` conflict refusal, `MAP_VERSION = 12` (retaining Rust v7–v10 + v11 non-default `CargoProfile` compatibility and requiring explicit v12 `language`), Go `State` & `outcomes.go.json` sidecar. Verified with `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, 25 `go_spike` tests, 219 lib tests, and all 26 existing Rust integration tests (`campaign` 11, `edited` 3, `engine` 9, `schema` 3) passing with zero regressions.
- [x] (2026-12-13 01:51Z) Milestone 3: Implemented `src/lang/go/{baseline.rs,build.rs,edited.rs}` and wired single-module Go `map`, `build`, `test`, and `clean` under the external `GoWorkspaceLock` with atomic attempt publication (`renameat2` on Linux), `source_digest` verification (including targeted `--again`), populated-generation null gates, exact `map` gate ordering, and interacting-variant `Pending` refusal. Verified with `go_edited` (12 passed), `go_spike` (25 passed), `lib` (220 passed, 2 ignored, 1 filtered), all 26 existing Rust integration tests (`campaign` 11, `edited` 3, `engine` 9, `schema` 3), `mbx fmt --check`, and `mbx clippy --all-targets -- -D warnings`.
- [x] (2026-12-13 02:48Z) Milestone 4: Implemented Go management commands (`uncovered` with Go caller scanner + reverse import graph from isolated git-archive snapshot, `pending`, `survivors`, `apply`/`apply --revert`, `prove`, `build --from`) and Go built-in `list`, `run`, `--in-diff`, `--resume`, and quarantined `audit-selection` sharing `src/exec/schema.rs` inside `w01`+ workers so `main` is never disturbed. Verified with `go_campaign` (8 passed, including `selection_loses_no_kill_against_full_suite` with a non-importing child `go run ./cmd/app` killer under `GOPROXY=off`, `map -> build -> intervening run -> test` isolation, and fatal-harness abort + resume), `go_edited` (12 passed), `go_spike` (26 passed), `lib` (227 passed, 2 ignored, 1 filtered), all 26 Rust integration tests, `mbx fmt --check`, and `mbx clippy --all-targets -- -D warnings`.
- [x] (2026-12-13 03:16Z) Milestone 5: Implemented multi-module `go.work` workspace support (`go work edit -json`, canonical `use`-under-workspace-root + `replace`-under-git-root validation), automatic and explicit `-mod=vendor` offline support (refusing illegal `-mod=mod` under `go.work`), explicit `--bin ./cmd/...` compilation/staging/SHA-256 integrity with `QUICKSILVER_BIN_EXE_<NAME>` and post-`[test-env]` `PATH` prepending, polyglot (`Cargo.toml` + `go.mod`) isolation tests, `README.md` + `RUNNING.md` documentation, and `cargo package --offline` unpack-and-check verification (`src/lang/go/helper.go` included; 63 files packaged; `cargo check --offline --all-targets` green). Final gate: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 227 passed (2 ignored, 1 filtered), Go suites 56 passed (`go_spike` 26, `go_edited` 12, `go_campaign` 8, `go_ecosystem` 10), Rust integration suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 04:46Z) Round 1 review fixes: addressed all 7 review findings (Go `cmd/go`-exact test cataloging for raw-string/dot/alias `testing` imports, per-package `//go:embed` exclusion during built-in discovery before `Plan`, preserving inherited `GOFLAGS` `-tags`/`-race`/`-mod` for child Go commands, reclaiming superseded `gen-*` directories after publish, workspace-root-anchored relative Go package/binary selectors, honoring repeated `--baseline-runs` with cache count gating, and transitive `--reverse-dependents` support for Go). Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 228 passed (2 ignored, 1 filtered), Go suites 62 passed (`go_spike` 26, `go_edited` 18, `go_campaign` 8, `go_ecosystem` 10), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 04:58Z) Round 2 review fixes: addressed all 5 review findings (bounded output-drain deadlines killing orphaned pipe-holding subprocesses in both Go test runners, keeping built-in Go runs strictly within configured `test_packages` scope, enforcing `fail-on-extra-baseline` and mutation-package failure checks on cached Go baselines, propagating exact effective `-mod` mode into `go list` everywhere, and applying all edits of a flagged multi-edit mutant by exact `site_id` during physical compile checks). Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 229 passed (2 ignored, 1 filtered), Go suites 67 passed (`go_spike` 28, `go_edited` 21, `go_campaign` 8, `go_ecosystem` 10), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 15:07Z) Round 3 design check-in (Option A approved, Oracle-refined): replaced threaded pipe-join draining with a single-owner `O_NONBLOCK` + `poll` bounded Go runner on Unix (plus portable bounded-channel fallback and shared adapter for `test_run::run_test`) preventing detached `setsid` pipe hangs; fixed `classify_go_attempt` to require `status.success()` and `saw_run` before accepting `Skipped` or `Passed`; added worker-independent `go_env_digest` + `GO_SCHEMA_EPOCH = 2` + sandbox arch propagation (`GOAMD64`, etc.); consolidated all three `//go:embed` call sites (`edited.rs`, `discover.rs`, `exec/schema.rs`) onto one typed batched checker with zero-`go list` fast path and batched `go.work` listing; and replaced whitespace compaction in `discover.rs` with token-safe comparison. Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 234 passed (2 ignored, 1 filtered), Go suites 72 passed (`go_spike` 30, `go_edited` 23, `go_campaign` 9, `go_ecosystem` 10), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 15:15Z) Round 4 review fixes: addressed all 4 findings (`worktree::ensure_clean_in` running `git clean -ffdx -e /.quicksilver` on Go worker refreshes while preserving `.quicksilver/` state and leaving Rust `ensure` unchanged; using Git toplevel in `lang/go/management.rs` for `git archive` and `git ls-tree` on nested Go modules; hashing the complete managed Go worker root + `prefix` in `compute_source_digest` so sibling local `replace` modules are covered; and accepting Unicode Go package identifiers such as `package café` in `runtime_source`). Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 235 passed (2 ignored, 1 filtered), Go suites 75 passed, Rust suites 26 passed.
- [x] (2026-12-13 15:38Z) Round 5 review fixes: addressed all 4 P2 findings (resolving Go `--package` selectors in `uncovered`, `pending`, and `survivors` via shared `CommittedWorkspace::select_packages` using `map`'s exact semantics; replacing `git archive` + `tar` in `lang/go/management.rs` with read-only `GIT_INDEX_FILE` + `git read-tree` + `git checkout-index -a -f` so `.gitattributes` `export-ignore`/`export-subst` cannot omit files or shift byte offsets; implementing exact Go `cmd/internal/quoted` `split_goflags`/`join_goflags`/`goflag_name_value` across `toolchain.rs` and `sandbox.rs` to preserve quoted `GOFLAGS` like `'-ldflags=-X "example.com/m/pkg.Version=dev build"'`; and accepting Unicode 16.0 `Nd` decimal digits while rejecting Go keywords and non-`Nd` numerals in `runtime_source`). Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 237 passed (2 ignored, 1 filtered), Go suites 77 passed (`go_campaign` 12, `go_ecosystem` 10, `go_edited` 24, `go_spike` 31), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 16:20Z) Round 6 design check-in (Option B approved by user): cleanly deferred `go.work` multi-module workspace support to a follow-up PR with explicit refusal (including dangling `go.work` symlinks, directing users to `--manifest-path <module>/go.mod`); replaced hand-rolled `go.mod` parsing with Go's offline `go mod edit -json` + Go-exact lexical-then-canonical local `replace` validation + Go 1.26-exact single-module `auto_vendor`; upgraded `compute_source_digest` to hash unambiguous raw relative path bytes, regular files, symlinks, and directories (excluding root `.git`/`.quicksilver` only and rejecting special files) plus safe recovery after symlink drift and symlink-safe rollback in `WorkerSnapshot::restore`; added once-per-command stderr warning for nested `go.mod` modules in single-module mode (`map`, `list`, `run`, `audit-selection`); closed Oracle's latent `helper.go` (`strconv.Unquote` imports, AST-comment directive check) and `inherited_race` (`strconv.ParseBool`) gaps; fixed production compilation cwd (`GOMOD` rebasing) and plain-`test` current-generation verification; updated `README.md` and `RUNNING.md`. Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 237 passed (2 ignored, 1 filtered), Go suites 81 passed (`go_campaign` 12, `go_ecosystem` 8, `go_edited` 27, `go_spike` 34), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 16:33Z) Round 7 review fixes: derived staged Go binary names from `pkg.import_path` using Go's `exeFromImportPath`/`isVersionElement` rules (fixing root `package main` `--bin .` naming across edited `main` and built-in `w01` workers), and rejected workspace symlinks resolving outside the managed tree or into `.git`/`.quicksilver` in `compute_source_digest` while keeping dangling links tagged (`b'L'`) so later target creation is caught. Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 240 passed (2 ignored, 1 filtered), Go suites 83 passed (`go_campaign` 12, `go_ecosystem` 9, `go_edited` 28, `go_spike` 34), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 16:51Z) Round 8 review fixes: allowed Go internal (`package p`) and external (`package p_test`) test files to share a test/fuzz/example name (cataloged once per unique `-test.run` selector, with exact `run_count`/`pass_count`/`skip_count`/`fail_count` verification in `classify_go_attempt`), added resolved in-tree symlink destination paths and file/dir permission bits (`mode & 0o777`) to `compute_source_digest`, and propagated resolved native `GOOS`/`GOARCH` (plus `GOLOONG64`/`AR`/`GOINSECURE`/`GOVCS`/`CGO_*`) to Go test subprocesses in `sandbox.rs`. Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 242 passed (2 ignored, 1 filtered), Go suites 85 passed (`go_campaign` 12, `go_ecosystem` 9, `go_edited` 30, `go_spike` 34), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 17:56Z) Round 9 design check-in (Option A approved by user, Oracle-agreed): extracted pure shared `[test-budget]` helpers (`budget_with_minimum`/`budget_for_config`) in `src/exec/test.rs` and wired them into Go baseline runs (`lang/go/baseline.rs`) and schema gates (`lang/go/edited.rs::gate`) while bypassing baseline cache reuse when a cached report contains any `Timeout`; unified `is_inherited_build_env_key` (`CGO_*`, `CC`, `CXX`, `AR`, `FC`, `PKG_CONFIG`, `GORACE`, arch/experiment knobs) across `resolve_go_provenance`, `verify_config_pins`, and `sandbox.rs` using raw-byte effective ambient+`[build-env]` projection (`GO_SCHEMA_EPOCH = 3`) and refusing conflicting `[test-env]` build overrides. Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 245 passed (2 ignored, 1 filtered), Go suites 87 passed (`go_campaign` 12, `go_ecosystem` 9, `go_edited` 32, `go_spike` 34), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 18:02Z) Round 10 review fix: preserved `BaselineFailureKind::Timeout` across repeated Go baseline runs (`merge_baseline_failure` in `src/lang/go/baseline.rs`) so a test that fails on one run and times out on another keeps `Timeout` and bypasses baseline cache reuse on subsequent budget raises. Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 246 passed (2 ignored, 1 filtered), Go suites 87 passed (`go_campaign` 12, `go_ecosystem` 9, `go_edited` 32, `go_spike` 34), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 18:10Z) Round 11 review fix: added `BaselineReport.go_baseline_budget_digest` (`src/types.rs`, `src/lang/go/baseline.rs`) hashing effective Go baseline floor (`max(timeout_floor, 60s)`) and normalized `[test-budget]` overrides so raising, lowering, or removing Go test deadlines invalidates cached Go baselines without forcing edited binary remaps. Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 247 passed (2 ignored, 1 filtered), Go suites 87 passed (`go_campaign` 12, `go_ecosystem` 9, `go_edited` 32, `go_spike` 34), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).
- [x] (2026-12-13 18:28Z) Round 12 design check-in (Option A approved by user, Oracle-refined): unified `go_exec_policy_digest` (`GoExecPolicyScope::Baseline` vs `Resume`, covering effective sandbox mode/parent + nearest-existing ancestor resolution, unshadowed `HOME`/`TMPDIR`/`XDG_*` when `--no-sandbox`, normalized `[test-budget]`, and baseline/exact floor) across `BaselineReport.go_exec_policy_digest` and Go `run --resume` (`GoRunIdentity`); switched `exec/schema.rs` to use the in-memory `prepared.baseline` sorted green test IDs and `baseline_runs` plus `identity_sample` and `schema_batch_size` (preserving legacy sidecar refusal before writes); added regressions for sandbox toggle, `skip_tests` cache invalidation (confirming Reviewer 2's finding was already handled), `TMPDIR`/symlinked lazy sandbox parent, sub-60s floor split, changed green suite, and legacy sidecar preservation. Re-verified: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, `lib` 247 passed (2 ignored, 1 filtered), Go suites 89 passed (`go_campaign` 12, `go_ecosystem` 9, `go_edited` 34, `go_spike` 34), Rust suites 26 passed (`campaign` 11, `edited` 3, `engine` 9, `schema` 3).

## Surprises & Discoveries

- Observation: `-test.v=test2json` on a compiled Go `.test` binary does NOT emit JSON; it emits verbose text where framework records are preceded by ASCII byte `0x16`, and JSON is produced only by piping to `go tool test2json`.
  Evidence: Verified in `/usr/lib/go-1.26/src/testing/testing.go:529-569,850,2092,2484-2497`, `testing/run_example.go:21-24`, `testing/example.go:80-87`, and `cmd/test2json/main.go:5-27,139-160`. Spawning the binary through `go tool test2json` collapses all nonzero exits and signals to `1`, so Quicksilver must invoke the `.test` binary directly and stream-parse the `0x16`-framed records (`=== RUN`, `--- PASS:`, `--- FAIL:`, `--- SKIP:`) while keeping original exit codes, signals, CPU time, and process-group timeouts intact.
- Observation: `-test.list .` prints unframed plain text and runs package `init()` and `TestMain`, so empty output with exit `0` cannot distinguish a benchmark/helper-only package from a `TestMain` that silently returns without calling `m.Run()`.
  Evidence: Verified in `/usr/lib/go-1.26/src/testing/testing.go:374-390,2351-2354,2509-2535` and `cmd/go/internal/load/test.go:584ff,713-769`. Cataloging runnable tests directly from active `TestGoFiles` and `XTestGoFiles` using `go/parser` + `go/doc.Examples` + Go's `isTest`/`TestMain(*testing.T)` rules avoids running `TestMain` for listing and detects silent `TestMain` skips immediately when an expected test emits no `0x16`-framed `--- PASS:`.
- Observation: `-vet=off` is valid only for `go test`, NOT for `go build`, and `go env -json` does not report `GORACE`.
  Evidence: Verified in `/usr/lib/go-1.26/src/cmd/go/internal/test/testflag.go:33-41`, `cmd/go/internal/work/build.go:248,310ff,475-534`, and `cmd/go/internal/envcmd/env.go:81-121`. Disposable production compilation checks must run `go build -o /dev/null <explicit pkgs...>` (or attempt-local output files) without `-vet=off` so a single `main` package never writes a binary into `cwd`, while `go test -c -vet=off` retains `-vet=off`; `GORACE` must be read from the effective process environment.
- Observation: Placing an edited Go function body inline inside a `switch` `case` block breaks named return parameters with `:=` and bare `return`, while moving bare `recover()` into a sibling helper breaks `defer rescue()`.
  Evidence: Go `case` clauses open inner blocks (`err is shadowed during return`), and `/usr/lib/go-1.26/src/runtime/panic.go:1109-1145` counts non-wrapper frames (including inlined frames) so `recover()` succeeds only directly inside the deferred function. An active helper containing an exact copy of the original body is required to test frame fidelity differentially against a physical replacement, because a fallthrough identity arm never calls a helper.
- Observation: `go test -c -o dir/` names binaries via Go's `DefaultExecName`, `GO111MODULE=off` bypasses toolchain selection, and `-race` sets a build tag that affects `go list -json`.
  Evidence: Verified in `/usr/lib/go-1.26/src/cmd/go/internal/test/test.go:771-800,2287-2300`, `cmd/go/internal/load/pkg.go:1727-1745`, `cmd/go/internal/toolchain/select.go:98-105`, `cmd/go/internal/modload/init.go:589-607`, and `cmd/go/internal/work/init.go:156-201`.
- Observation: Locking `<main>/.quicksilver/<state>/edited.lock` before `worktree::ensure` creates a stray `main` directory that `worktree::ensure` deletes, leaving the caller holding a lock on an unlinked inode.
  Evidence: Verified in `src/exec/edited.rs:152-166`, `src/worktree.rs:125-136`, and `src/types.rs:312-321`. Go commands require an exclusive workspace lock outside every cleanable worktree (at `<git common dir>/quicksilver-go/.locks/<workspace-key>.lock`) acquired once at command entry and never unlinked by `clean`.
- Observation: Milestone 1 live Go 1.26.8 spike surfaced four concrete runtime details: (1) Go 1.26.8 emits framed `=== NAME  ` records around subtests; (2) building `helper.go` in a temp dir nested under a git checkout requires `-buildvcs=false` to avoid exit 128 VCS-stamping failures; (3) Go allows duplicate internal (`package p`) and external (`package p_test`) test names in one compiled binary; and (4) Go `testing` can redirect runtime stderr onto stdout, so `__qs_rt_fatal:` detection must scan both stdout and stderr.
  Evidence: Verified by all 25 passing tests in `tests/go_spike.rs` against local `go version go1.26.8 linux/amd64`. `isolate_go_schema_with_null_gate` catches single-variant silent package-initialization reordering even with `QS_MUTANT` unset.
- Observation: Several existing Rust engine internals require explicit Go-safe handling rather than blind reuse.
  Evidence: `src/schema.rs:689-722,735-740` drops empty-variant sites during isolation (which would wipe unaffected zero-variant identity sites during `map`); `src/schema.rs:642-681` uses `ends_with` suffix path matching; `src/sitemap.rs:149-156` validates `crate_roots` through `src/worktree.rs:204-224` (`repository_path`, which rejects `.`) and `src/exec/edited.rs:450-468` reads crate roots via `git show`; `src/exec/edited.rs:949-962` selects `identity_gate_map` tests from recorded map hits (so gate order must be null → record → in-memory map → identity → save); `src/exec/test.rs:662-689` falls back to all manifest tests when exact ID lookup misses; `src/exec/test.rs:824-827,956-1017` treats `RunStatus::Error` as confirmable into a crash kill (so harness faults and skips must NOT be mapped to `RunStatus::Error`); `src/exec/test.rs:1049-1085` classifies runaway CPU or repeated blocking as `Caught` (`caught_by_timeout`), not `Timeout`; `src/exec/test.rs:1142-1147` treats durations at or below `1.5ms` as missing timings; `src/exec/process.rs:207-223` already captures combined stdout+stderr on confirmation/recording; and `Cargo.toml:12-14` includes only `src/**/*.rs`.

## Decision Log

- Decision: Start with a prototyping spike (Milestone 1) wired minimally through `src/lib.rs` -> `src/lang/mod.rs` -> `src/lang/go/mod.rs` proving `0x16`-framed runner parsing, source-based cataloging, differential schemata fidelity (both positive accepted edited cases AND negative `IdentityClone` `defer rescue()` control), isolation, and recorder concurrency before touching Rust seams or persisted formats.
  Rationale: Exposing only the Milestone 1 spike modules lets `tests/go_spike.rs` compile and falsify every Go assumption immediately without premature refactoring of Rust's core engine.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle reviews 1 and 2).
- Decision: Ship `quicksilver` via `src/bin/quicksilver.rs`, set `default-run = "cargo-quicksilver"` and add `"src/**/*.go"` to `include` in `Cargo.toml`. Fix one CLI and TOML schema: global `--lang <rust|go>`, `--project-root <PATH>` (alias for `--manifest-path`), `-p/--package` for Go package patterns, `--go-tags <TAGS>`, `--go-race`, `--go-short`, `--go-mod <readonly|vendor>`, `--go-include-generated`, `--bin <PKG>`, top-level `language = "go" | "rust"`, and `[go]` in `quicksilver.toml`/`.quicksilver.toml`.
  Rationale: Eliminates duplicate-target warnings, ensures `include_str!("helper.go")` succeeds in `cargo package` builds, and leaves zero ambiguity in flags or config precedence.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle reviews 1 and 2).
- Decision: Isolate Go worktrees under `<git common dir>/quicksilver-go/<workspace-key>/{main,w01,...}` (`<workspace-key>` is `root` or first 12 hex chars of `sha256(prefix)`) with an external exclusive workspace lock at `<git common dir>/quicksilver-go/.locks/<workspace-key>.lock` acquired once at command entry and never unlinked on `clean`. Keep `main` dedicated to baseline and edited-campaign generations; run built-in `run`/`list`/`audit-selection` in separate workers (`w01`, ...) refreshed at requested `HEAD`.
  Rationale: Prevents cross-language clobbering in polyglot repos, avoids `mbx clean --under` touching Go trees, eliminates unlinked-inode lock bugs when `worktree::ensure` recreates `main`, and guarantees intervening `run`/`list` calls never overwrite the patched source in `main` needed by edited `test`.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle reviews 1 and 2).
- Decision: Build `src/lang/go/helper.go` using Go stdlib packages (`encoding/json`, `fmt`, `go/ast`, `go/doc`, `go/parser`, `go/scanner`, `go/token`, `os`, `path/filepath`, `sort`, `strings`) compiled with the target project's resolved `<GOROOT>/bin/go` inside an isolated temp dir with a generated minimal `go.mod` (`module qsgohelper`, `go 1.21`), neutralizing inherited `GO111MODULE=off` and setting `GOTOOLCHAIN=local`, `GOWORK=off`, `GOENV=off`, `GOFLAGS=""`, `GOOS=GOHOSTOS`, `GOARCH=GOHOSTARCH`, `CGO_ENABLED=0`, atomically cached under `<session>/bin/qs-go-helper-<hash16>`.
  Rationale: Matches the target project's auto-selected Go toolchain without third-party dependencies or deprecated GOPATH mode, and guarantees `go/doc.Examples` and `go/parser` track the target Go version exactly.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle reviews 1 and 2).
- Decision: Implement Go schemata using a per-package `zz_qs_rt_quicksilver.go`, a single-line `switch __qs_rt_active(site_id, slot)` prologue (two arguments everywhere; dense per-package slots `0..N-1`; zero local activation variables), and appended package-level helper functions at EOF (for edited bodies: forwarding non-blank receiver/params and explicit type args; for built-ins: zero-argument result-only helpers declaring and forwarding all original type parameters). Explicitly drop or refuse unsafe Go shapes in v1 rather than silently miscompiling or producing false kills.
  Rationale: Eliminates parameter shadowing in the prologue and built-in return types, preserves original line numbers, named returns with `:=`, bare `return`, and labels, avoids adding methods to user types, and ensures every unsupported Go construct gets an honest diagnostic.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle reviews 1 and 2).
- Decision: Design `zz_qs_rt_quicksilver.go` with hygienic import aliases (`__qs_os`, `__qs_sort`, `__qs_strconv`, `__qs_strings`, `__qs_sync`, `__qs_atomic`), a per-package atomic state array (`var __qs_rt_seen [N]__qs_atomic.Uint32` with states `0=unseen`, `1=recording`, `2=recorded`), open-write-close per fresh site hit, strict decimal/0x-hex `QS_MUTANT` parsing, and unrecoverable process termination on recording failure (`__qs_os.Stderr.WriteString("__qs_rt_fatal: ...")` followed by `__qs_os.Exit(99)` rather than a recoverable `panic`).
  Rationale: Wait-free atomics avoid serializing goroutines under `-race`; closing FDs promptly avoids exhausting `RLIMIT_NOFILE`; using `0->1->2` prevents marking a failed write as seen; and `os.Exit(99)` cannot be swallowed by application `recover()`.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle review 2).
- Decision: In v1 edited `build`, detect multi-variant compile interactions (where two halves compile independently but their union fails, such as global `var` init cycles) and refuse the interacting set with an actionable diagnostic naming the interacting mutant IDs while leaving them `Pending` (zero state loss, never `Unviable`), rather than inventing multi-batch edited generation persistence. In built-in `run` (`src/exec/schema.rs`), split interacting halves into sequential schema batches cleanly. Also detect single-variant edits to functions reachable from package `var` initializers that introduce new references to package-level vars/funcs and verify them under the populated-generation null gate (or refuse if init-order divergence occurs).
  Rationale: `State` and `test` manage one active generation directory and one active `main` source tree per edited generation. Refusing rare interacting edited sets honestly while splitting batches in built-in `run` avoids an inconsistent split-batch persistence contract.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle review 2).
- Decision: Derive the Go test catalog from active `TestGoFiles`/`XTestGoFiles` via `helper.go` (`go/doc.Examples` + Go's `isTest`/`TestMain(*testing.T)` rules, rejecting duplicate names inside one binary) rather than relying on unframed `-test.list .`, run compiled test binaries directly with `-test.run=^<Name>$ -test.count=1 -test.paniconexit0 -test.v=test2json` (plus `-test.short` when set and `-test.timeout=<RunSpec.timeout + 5s>`), and stream-parse the `0x16`-framed framework records alongside the raw exit status. Introduce non-confirmable `Skipped` and `HarnessFault` execution outcomes separate from `RunStatus::Error` so neither skips nor `TestMain`-no-run nor `__qs_rt_fatal:` can masquerade as passes, mutant kills, or `UnusableMemo` entries.
  Rationale: Eliminates `-test.list .` silent-`TestMain` ambiguity, avoids `go tool test2json` exit-code collapsing, yields real isolated per-test durations for baseline and recording, and prevents recording corruption from turning into `NotCovered`.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle review 2).
- Decision: For Go `map` and built-in `run`, record all green tests within the configured test scope rather than pruning candidates with Go's static import graph; reserve the import graph for `uncovered` dependent ranking hints.
  Rationale: Non-importing tests invoking child `go run ./cmd/app` have no static import edge to `package main`; static pruning would drop valid kills as `NotCovered`.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle review 1).
- Decision: Persist one canonical, secret-free `GoProvenance` struct (storing digests for arbitrary `build_env`, `test_env`, and raw `GOFLAGS` plus allowlisted readable flags) across v12 `SiteMap`, `State`, `BinariesManifest`, `BaselineReport`, `JsonReport`, edited test JSON, and the built-in Go resume sidecar (plus diff/file/sample/shard candidate hash for built-in `--resume`), while preserving Rust v7–v10 rules and v11 non-default `CargoProfile` compatibility and requiring explicit `"language"` in v12 maps. Publish generations atomically by writing the complete `manifest.json` (using generation-relative paths) inside `<attempt_dir>`, running the populated-generation null gate, renaming `<attempt_dir>` to `<run_dir>`, and then atomically advancing state.
  Rationale: Prevents secret leakage into JSON reports, prevents stale verdict reuse across any build/test/filter change, eliminates stale absolute attempt paths after rename, and ensures failed builds never corrupt the last good generation.
  Date/Author: 2026-12-12 Antigravity (incorporating Oracle review 2).
- Decision: On worker infrastructure failures during built-in `run`, abort loudly with `Err(...)` and restore worker source WITHOUT journaling fake `Unviable` or `Errored` entries into `outcomes.jsonl` for undispatched mutants.
  Rationale: Keeping only genuinely decided outcomes in `outcomes.jsonl` ensures `--resume` skips completed mutants and naturally retries every undispatched mutant once the infrastructure fault is resolved, with zero schema churn and zero poisoned verdicts.
  Date/Author: 2026-12-13 Antigravity (Milestone 4 implementation).
- Decision: Require `go.work` `use` directories to lie beneath the canonical workspace root (while still permitting local `replace` directives to point to committed sibling directories anywhere inside the canonical managed git worktree), rejecting escaping `use` targets with an actionable diagnostic rather than silently filtering them out.
  Rationale: All Go `SiteMap`, `source_digest`, `capture`, `schema`, and `apply` paths are workspace-relative; accepting `use ../sibling` in `validate_workspace` and then filtering it out in `is_workspace_package` caused a silent `"no eligible Go tests found"` failure. Rejecting out-of-workspace `use` targets loudly keeps path contracts clean and guides users to place `go.work` at the common ancestor.
  Date/Author: 2026-12-13 Antigravity (Milestone 5 implementation).

- Decision: Defer `go.work` multi-module workspace support to a follow-up PR and ship v1 Go support scoped cleanly to single-module `go.mod` repositories (explicitly refusing `go.work`, including dangling symlinks, with an actionable diagnostic directing users to `--manifest-path <module>/go.mod`, while warning once per campaign when nested `go.mod` modules exist under a root module).
  Rationale: Selected by the user at the Round 6 pre-push review check-in (`dec_09c513eaa604fddad0b31de2f136609e`, Option B) to reduce the surface area of the initial Go landing while applying all structural single-module fixes (`go mod edit -json`, lexical-then-canonical `replace` validation, symlink-aware `compute_source_digest` + drift recovery, Go-exact `auto_vendor`, and nested-module omission warnings).
  Date/Author: 2026-12-13 User + Antigravity (Round 6 review check-in, superseding the Milestone 5 `go.work` decision above for the initial landing).

## Outcomes & Retrospective

Single-module Go project support is implemented and locally verified against Go 1.26.8 (`linux/amd64`) with zero Rust regressions; multi-module `go.work` workspace support was explicitly deferred to a follow-up PR at the Round 6 review check-in (`dec_09c513eaa604fddad0b31de2f136609e`, Option B). Quicksilver ships a standalone `quicksilver` binary alongside `cargo-quicksilver`, auto-detects Rust (`Cargo.toml`) vs Go (`go.mod` / `go.work`, explicitly refusing `go.work` with `--manifest-path <module>/go.mod` guidance) with `--lang` and `quicksilver.toml` overrides, isolates Go worktrees and external `flock` locks under `<git common dir>/quicksilver-go/<workspace-key>/`, and supports the complete edited-body workflow (`map`, `build`, `test`, `uncovered`, `pending`, `survivors`, `apply`/`apply --revert`, `prove`, `build --from`, `clean`), built-in workflow (`list`, `run`, `--in-diff`, `--resume`, quarantined `audit-selection`), offline `-mod=vendor`, explicit `--bin ./cmd/...` staging with SHA-256 verification, sibling local `replace` within the managed checkout, nested-module omission warnings, and polyglot (`Cargo.toml` + `go.mod`) repositories.

Verification after Round 6 Option B hardening: `mbx fmt --check` and `mbx clippy --all-targets -- -D warnings` pass cleanly; `lib` passes 237 unit tests (2 pre-existing ignored, 1 sandbox Unix-socket EPERM test filtered); Go integration suites pass 81 tests (`go_spike` 34, `go_edited` 27, `go_campaign` 12, `go_ecosystem` 8); Rust integration suites pass all 26 existing tests (`campaign` 11, `edited` 3, `engine` 9, `schema` 3); and `cargo package --offline --allow-dirty --no-verify` packages `src/lang/go/helper.go` and passes unpacked `cargo check --offline --all-targets`. Remaining future enhancements intentionally deferred from v1 include `go.work` multi-module workspaces, optional `t.Run` subtest splitting, `TestMain` batching, CGo source mutation, and generic-receiver constraint rewriting.

## Context and Orientation

Quicksilver is a single-crate Rust project (`Cargo.toml`, library `cargo_quicksilver`, binary `cargo-quicksilver`) that measures whether a test suite detects behavioral faults. Every term of art and repository seam needed to implement Go support from scratch is defined below.

A "mutant" is a deliberate behavioral edit to one or more production functions. A mutant is "caught" (killed) if a test that passes on unmodified code deterministically fails when the mutant is active; "missed" (a survivor) if all selected tests still pass; "not covered" if no green test dynamically enters the mutated function; "unviable" if the compiler rejects the mutant; "timeout" if a test exceeds its deadline without confirming a mutant-caused hang (note that confirmed runaway CPU or repeated blocking under the mutant is classified as `Caught` with a timeout message in `src/exec/test.rs:1049-1085`); and "errored" if an infrastructure error prevents judgment.

Quicksilver achieves speed through "mutant schemata" and "sites mode" dynamic test selection. Instead of recompiling once per mutant, Quicksilver inserts a small runtime switch ("prologue") at the opening `{` of each eligible production function ("site"), compiles many mutant variants into one set of binaries, and activates one mutant at runtime via `QS_MUTANT=<site_id>:<variant>` (semicolon-separated for multi-site mutants). Before trusting an instrumented build, Quicksilver runs two verification gates: the "null gate" (running green tests with `QS_MUTANT` unset to confirm instrumentation does not break clean execution) and the "identity gate" (activating each site's identity arm on tests that entered that site to verify runtime dispatch works). During site recording, Quicksilver runs each green test once with `QS_RECORD_SITES=<file>`, causing the injected runtime to append each entered `site_id` to that file (including from child processes spawned by the test). Later, each mutant runs only the green tests that recorded entering its site(s), ordered cheapest-first, stopping at the first confirmed kill.

"Build scope" means all Go packages compiled during a build attempt (covering both test-bearing packages and non-test production/CLI packages so unviable mutants in child-spawned packages fail at compile time rather than test runtime). "Test scope" means the packages whose tests are cataloged, recorded, and eligible to judge mutants (`test_packages` plus `extra_tests`). "Artifact lifecycle" means compiling into a fresh disposable attempt directory `<session>/attempts/<id>/`, writing the complete `manifest.json` with generation-relative binary paths inside that directory, running the null gate against it, atomically renaming the whole directory to `<run_dir>` (such as `gen-<N>`), and only then atomically updating `edited.json` or `sitemap.json`, so failed attempts never disturb the previous valid generation.

Key Go toolchain terms: `gc` is the standard Go compiler invoked by `go build` and `go test`; `CGo` is Go's C foreign-function bridge (`import "C"`); `FQN` (fully qualified name) is a canonical unique function identifier (`<ImportPath>::<Name>` or `<ImportPath>::(*<RecvBase>).<Name>` / `<ImportPath>::(<RecvBase>).<Name>`); `DefaultExecName` is Go's internal rule for naming a `.test` binary from an import path (so `example.com/foo` and `example.com/foo/v2` both map to `foo.test`); and `-test.v=test2json` is the flag on a compiled Go `.test` binary that prefixes every `testing` framework line (`=== RUN`, `--- PASS:`, `--- FAIL:`, `--- SKIP:`) with ASCII byte `0x16` (`SYN`) without converting output to JSON.

Quicksilver has two workflows. In the agentic edited-body workflow (`map`, `build`, `test`, `uncovered`, `pending`, `survivors`, `apply`, `apply --revert`, `prove`, `build --from <FILE>`, `clean`), `map` builds identity-only instrumented binaries from committed `HEAD` and writes `.quicksilver/index/sitemap.json`; the user edits function bodies in their checkout; `build` validates edits lie strictly inside mapped function bodies, saves them in `.quicksilver/state/edited.json`, and compiles them incrementally in a managed worktree; `test` runs selected tests and appends verdicts to `.quicksilver/state/verdicts.jsonl`; `apply` writes a mutant into the user checkout and leaves it there until `apply --revert`; `prove` applies the mutant, runs an external proof command, and unconditionally restores via a Drop guard; and `build --from <FILE>` (`src/carry.rs`) imports validated bodies (never old verdicts or binaries) from another state or test JSON file. In the built-in workflow (`list`, `run`, `run --in-diff BASE...HEAD`, `audit-selection`), Quicksilver statically generates return-value replacement mutants, compiles schema batches, and appends verdicts to `.quicksilver/state/outcomes.jsonl` (`--json <PATH>` writes a JSON report to `<PATH>`).

All persistent state is JSON and JSONL; there is no SQLite database. The exact Rust files and seams this plan touches are:

    Cargo.toml                 Single `cargo-quicksilver` binary; `include` lists only `src/**/*.rs`; `tempfile` is dev-only.
    src/cli.rs                 `Cli`, `CommonOpts` (`--json <PATH>`), `Command` (`Build { from, ... }`, no `Carry` variant), `parse_cli`.
    src/config.rs              `FileConfig`, `CargoFile`, `MapFile`, `Config`, `merge_config`; validates Rust `production::Selection` at lines 195-208.
    src/lib.rs                 `run_cli`, Rust helpers (`ProtectedCargo`, `HoldTarget`, `BaselineEnv`), `cmd_map`, `cmd_build`, `cmd_test` (edited JSON at lines 408-417), `cmd_uncovered` (244-246), `cmd_list` (456-459), `cmd_run` (466-502), `cmd_audit_selection` (504-535), `cmd_clean` (422-453).
    src/worktree.rs            Detached git worktrees under `<common_dir>/quicksilver/{main,w01,...}`, `require_mbx`, `mbx clean`, `repository_path` (rejects `.` at lines 204-224), `checked_source_path`.
    src/scratch.rs             Worker creation/removal (`main` is slot 0; extra workers derive prefix from `repo_of(main_tree)` at lines 21-32).
    src/types.rs               `Mutant`, `TestInfo`, `Paths::for_tree`, `BaselineReport`, `Outcome`, `VerdictKind`.
    src/capture.rs             `split_bodies`, `split_nested`, Rust `braces_balanced` (lines 243-357), `capture_checkout`, `capture_patch`, `capture_files`.
    src/locate.rs              `syn`-based `functions_named` (lines 14-26) used by `src/apply.rs` and `functions` used by `src/survivors.rs`.
    src/apply.rs               `apply` (persists until `--revert`), `prove` (auto-reverts), calls `production::require_physical_target` at lines 281-311.
    src/carry.rs               `capture_from` (lines 31-89) and `rebind` (lines 91-150).
    src/pending.rs             Unmutated site inspection (lines 93-101).
    src/survivors.rs           Survivor inspection across revisions (lines 141-155, 304-319).
    src/discover.rs            `FnDecl`, `TestLines` (`BTreeMap<String, Vec<(usize, usize)>>`), built-in operators, private git diff helpers (lines 445-485).
    src/schema.rs              `QS_RT_SRC`, `Site`, `SiteVariant`, `replacement_to_return` (182-194), `attribute_spans` (suffix match at 642-681), `disable_attributed` (drops empty-variant sites at 689-722).
    src/sitemap.rs             `MAP_VERSION = 11`, `SiteMap`, `MapSite`, `SiteMap::load` (128-158), `scan_callers` (219-400), `omitted_test_dependents`, `rank_test_dependents`.
    src/baseline.rs            `checkout_main` (17-28, calls `require_mbx`), Cargo build, `cargo-nextest` baseline.
    src/plan.rs                `PackageSelector` (Cargo reverse deps at 16-55), `plan`, `plan_full_suite`.
    src/engine.rs              `repo_root_from_cli`, `config_from_cli`, `prepare` (102-179), `run_schema_detailed`.
    src/exec/mod.rs            `prepare_outcomes` (48-70) with `outcomes.profile.json` sidecar.
    src/exec/process.rs        `LIBTEST_FAILURE_CODE = 101`, `classify_exit`, `run_capturing` (`--exact <test>`, combined stdout+stderr at 207-223).
    src/exec/test.rs           `BinariesManifest`, `validate_children` (39-60), `nextest_like_env`, `record_site_hits` (427-648), manifest lookup fallback (662-689), `confirm_failure` (937-1034), `confirm_timeout` (1038-1085), timing floor (`<= 1.5ms` at 1142-1147).
    src/exec/edited.rs         `State`, `StateLock` (152-166), `State::reconcile`, `build_map` (identity gate order at 949-962), `build` (`format!("return {}", e.body)` at 1444, populated null gate at 1513-1515), `test` (`--again` at 1830-1846), `isolate_all` (556-627).
    src/exec/schema.rs         Built-in batch pool, `{package}-{bi}` dir naming (371), worker error blanket `Unviable` (126-169), null/identity gates (740-989).
    src/sandbox.rs             `Settings::new` (150-199), `CARGO_HOME`/`RUSTUP_HOME`/`MBX_CACHE_DIR` preservation.
    src/report.rs              `JsonReport` (`cargo_invocations` at line 35), text reports, `audit-selection` output.

## Plan of Work

The implementation proceeds in five milestones: first a self-contained prototyping spike proving every high-risk Go contract on real Go fixtures, then minimal Rust-preserving seams and Go's isolated root, then single-module `map`/`build`/`test`/`clean`, then management commands and built-in `list`/`run`/`audit-selection`, and finally `go.work`, vendoring, `--bin`, polyglot tests, and docs.

### Milestone 1 work: Prototyping spike (Go helper, differential schemata, and `0x16`-framed runner)

Add minimal module wiring so the spike compiles and is testable immediately without touching Rust's engine or persisted schemas: expose `pub mod lang;` in `src/lib.rs`, create `src/lang/mod.rs` exposing only `pub mod go;`, create `src/lang/go/mod.rs` exposing only the four Milestone 1 modules (`pub mod helper; pub mod schema; pub mod test_run; pub mod toolchain;`), and add `"src/**/*.go"` to `[package].include` in `Cargo.toml` line 14. Keep `tempfile` dev-only and use standard library filesystem helpers under `<session>/tmp` in production code.

Create `src/lang/go/toolchain.rs` to resolve the target project's Go toolchain and enumerate packages. Before invoking `go`, neutralize any inherited `GO111MODULE=off`, sanitize conflicting `GOFLAGS` (`-overlay`, `-modfile`, `-toolexec`, `-run`, `-skip`), and explicitly set `GOWORK=off` (in module mode) or `GOWORK=<abs-worker-go-work>` (in workspace mode). Run `go env -json` inside the target directory with `[build-env]` to obtain `GOROOT`, `GOVERSION`, `GOOS`, `GOARCH`, `GOHOSTOS`, `GOHOSTARCH`, `CGO_ENABLED`, `GOCACHE`, `GOMODCACHE`, `GOPATH`, `GOFLAGS`, `GOEXPERIMENT`, `GOPROXY`, `GOPRIVATE`, `GONOPROXY`, `GONOSUMDB`, `GOSUMDB`, `CC`, `CXX`, and `PKG_CONFIG`; read `GORACE` separately from the effective process environment (because `go env -json` does not emit `GORACE`). Resolve the selected compiler binary as `<GOROOT>/bin/go` (plus `.exe` on Windows) and reject cross-target testing immediately when `GOOS != GOHOSTOS || GOARCH != GOHOSTARCH`. Implement `load_packages` using `<GOROOT>/bin/go list -json` passing `-tags` (comma-joined), `-race` whenever race mode is enabled (since `-race` activates the `race` build tag), and the effective `-mod` mode (preserving `-mod=vendor` when vendoring, `-mod=readonly` otherwise). Decode the multi-object JSON stream, fail on nonzero exit or any package/dependency `Error`, and capture canonical `ImportPath`, `Dir`, `Name`, `GoFiles`, `CgoFiles`, `TestGoFiles`, `XTestGoFiles`, `Imports`, `TestImports`, `XTestImports`, `EmbedFiles`, `TestEmbedFiles`, `XTestEmbedFiles`, `EmbedPatterns`, `TestEmbedPatterns`, and `XTestEmbedPatterns`.

Create `src/lang/go/helper.go` (embedded via `include_str!("helper.go")`) and `src/lang/go/helper.rs`. `GoHelper::ensure(session_dir, env)` computes `key = sha256(HELPER_GO_SRC || PROTOCOL_VERSION || GOVERSION || GOHOSTOS || GOHOSTARCH)`, checks `<session_dir>/bin/qs-go-helper-<key16>`, and if missing writes `helper.go` plus a generated minimal `go.mod` (`module qsgohelper\n\ngo 1.21\n`) into a unique temp dir under `<session_dir>/tmp/`, compiles it with `<GOROOT>/bin/go build -o <tmp_bin> .` using `GOTOOLCHAIN=local`, `GOWORK=off`, `GOENV=off`, `GO111MODULE=on`, `GOFLAGS=""`, `GOOS=GOHOSTOS`, `GOARCH=GOHOSTARCH`, `CGO_ENABLED=0`, atomically renames `<tmp_bin>` to `<session_dir>/bin/qs-go-helper-<key16>`, and deletes the temp dir unconditionally. `helper.go` uses exclusively Go standard library packages (`encoding/json`, `fmt`, `go/ast`, `go/doc`, `go/parser`, `go/scanner`, `go/token`, `os`, `path/filepath`, `sort`, `strings`) and handles five JSON stdin/stdout commands: `scan`, `catalog-tests`, `locate`, `callers`, and `render-file-schema`.

In `helper.go`'s `scan` command, parse all active `GoFiles` (keeping `CgoFiles`, `TestGoFiles`, and `XTestGoFiles` read-only for package-wide symbol/predeclared shadowing checks and test line ranges) with `parser.ParseFile(fset, absPath, rawBytes, parser.ParseComments)`, computing every byte offset and line number with `fset.PositionFor(pos, false)` so `//line` or `/*line ...*/` cannot warp physical offsets and CRLF bytes stay intact. Skip files where `ast.IsGenerated(file)` is true unless `include_generated` is set, and drop all functions in any file containing a `//line` or `/*line ...*/` directive. Scan all raw comment groups (not `Doc.Text()`, which strips `//go:` directives) for file-wide `//go:linkname` targets and function-adjacent directives (`//go:nosplit`, `//go:norace`, `//go:systemstack`, `//go:uintptrkeepalive`, `//go:uintptrescapes`, `//export`). Collect all package-level declared identifiers across every file in the package (including internal `_test.go` files) so shadowed predeclared identifiers (`error`, `bool`, `int`, `int8`..`int64`, `uint`, `uint8`..`uint64`, `uintptr`, `float32`, `float64`, `byte`, `rune`, `string`, `nil`, `true`, `false`, `any`, `comparable` — note `struct` is a keyword, not a predeclared identifier) and reserved-prefix collisions (`__qs_rt_`, `__qs_v_`, `__qs_r`) are known. Resolve every file's import aliases and dot imports to detect `runtime` package references (`runtime.Caller`, `runtime.Callers`). For each top-level `*ast.FuncDecl`, build canonical FQN `<ImportPath>::<Name>` or `<ImportPath>::(*<RecvBase>).<Name>` / `<ImportPath>::(<RecvBase>).<Name>` (stripping receiver type-param spellings). Drop with explicit reasons: `Body == nil` (extern/assembly), `Name == "_"` (`"blank function name"`), `Name == "init"` (`"package init function not supported"`), generic receiver method (peeling `*ast.ParenExpr` and `*ast.StarExpr` before checking `*ast.IndexExpr`/`*ast.IndexListExpr` so `*Box[U]` is caught!), blank type parameter (`func F[_ any]()`), sensitive compiler directives or `//go:linkname` targets, direct bare `recover()` calls (peeling `*ast.ParenExpr` around `recover` and ignoring calls nested inside inner `*ast.FuncLit`), calls to `runtime.Caller`/`runtime.Callers`/`t.Helper()` (or dot-imported `runtime` / ambiguous aliases), reserved-prefix collisions in receiver/type-param/param/result/import-alias/package scope, or package shadowing of runtime-required predeclared identifiers (`uint32`, `int32`, `bool`, `string`, `error`, `nil`, `true`, `false`). For each eligible function, emit exact half-open physical UTF-8 byte ranges `[fn_start_byte, fn_end_byte)` and braced `[body_start_byte, body_end_byte)`, 1-based physical `start_line`/`end_line`, whether the function is reachable from any package-level `var` initializer expression (for global-init reordering checks), and return-signature metadata respecting both package-level and function type-parameter shadowing (`func F[error any](v error) error` is NOT classified as `error`). Emit `test_lines` as `[1, line_count]` per `_test.go` file.

In `helper.go`'s `catalog-tests` command, parse active `TestGoFiles` and `XTestGoFiles` for each test-bearing package and derive the exact runnable top-level test list using Go's own rules (`cmd/go/internal/load/test.go:584ff,713-769`): exported `TestXxx(*testing.T)` (including `TestMain(*testing.T)` when its parameter is `*testing.T`, excluding `TestMain(*testing.M)`), `FuzzXxx(*testing.F)`, and runnable examples returned by `go/doc.Examples` (those with non-empty `Output` or `EmptyOutput`). Reject duplicate test names across internal (`package p`) and external (`package p_test`) files in the same compiled binary with an explicit diagnostic, and report empty catalogs (benchmark/helper-only packages) cleanly.

In `helper.go`'s `render-file-schema` command, accept the clean file's workspace-relative path, SHA-256 checksum, package-wide symbol and shadowed-predeclared sets, and sites with dense **per-package** slot indices `0..N-1` (shared across all `.go` files in the package, NOT reset per file!). Verify the clean file's SHA-256 matches before patching. Validate every `Edited` variant (including test-only `IdentityClone` mode used by Milestone 1's negative control spike, where a test-only flag may bypass the bare-`recover()` production drop strictly to prove the false kill against physical replacement!): parse the edited body inside the complete original file with the single function body physically substituted so directives (`//line`, `/*line*/`, `//go:*`), bare `(recover)()`, stack-sensitive calls, reserved-prefix collisions (`__qs_rt_*`, `__qs_v_*`, `__qs_r*`), and file-level syntax are checked on the true physical file structure. Flag edited bodies that drop references to any imported package (accounting for implicit package names, aliases, dot imports, and local variable shadowing like `fmt := localFormatter{}`) for physical single-file compile verification (rejecting as `Unviable` if physically compiling that edited package fails due to an unused import, ensuring `build --from` and multi-site edits cannot bypass this check!). Insert a single-line two-argument prologue immediately after `{` with NO local variable:

    switch __qs_rt_active(0x12345678, 0) { case 0: return __qs_v_12345678_0(a, b); case 1: };

For void functions emit `case 0: __qs_v_12345678_0(a, b); return;`; for identity-only `map` sites emit `switch __qs_rt_active(0x12345678, 0) { case 0: };`. Append each helper function at EOF:
- For `Edited`: `func __qs_v_<sitehex>_<idx>[<typeParams>](<forwardedNonBlankReceiverAndParams>) <exactResults> <editedBody>`, omitting unnamed and `_` receivers/params (and unnamed variadics), expanding named variadics `xs ...T` as `xs...`, and passing explicit `[T, U]` type arguments for generic free functions.
- For `BuiltinResult`: zero-argument result-only helper `func __qs_v_<sitehex>_<idx>[<allOriginalTypeParams>]() (__qs_r0 <T0>, __qs_r1 <T1>, ...) { <optional assignments>; return }`, always declaring and forwarding ALL original type parameters explicitly (even for `func F[T any](x T) bool` where `T` does not appear in the result, since zero value arguments cannot infer `T`!), and verifying fresh `__qs_r0`, `__qs_r1` names do not collide with any type parameter name.

Return patched bytes plus exact half-open byte ranges for each prologue, each prologue call-arm (`call_start..call_end`), and each appended helper (`helper_start..helper_end`).

Create `src/lang/go/schema.rs` implementing:
1. Per-package runtime generation (`zz_qs_rt_quicksilver.go`, parametrized by package name and total package site count `N >= 1`) with hygienic import aliases (`__qs_os`, `__qs_sort`, `__qs_strconv`, `__qs_strings`, `__qs_sync`, `__qs_atomic`), strict decimal/0x-hex `QS_MUTANT` parsing (`variant <= 0x7fffffff`, deduplicating duplicate site entries deterministically), a per-package `var __qs_rt_seen [N]__qs_atomic.Uint32` state machine (`0=unseen`, `1=writing`, `2=recorded`) so concurrent goroutines never serialize on a global mutex and a failed write is never marked seen, open-write-close per fresh site hit checking open/write/close errors, and on any recording error writing `"__qs_rt_fatal: ..."` to `__qs_os.Stderr` and calling `__qs_os.Exit(99)` (unrecoverable even if application code runs `recover()`). State explicitly in documentation that if a user test spawns a child process and explicitly swallows that child's stderr and exit status, Quicksilver cannot detect a recording error inside that swallowed child.
2. Reversible `//go:embed` verification: check ALL packages' existing `EmbedFiles`/`TestEmbedFiles`/`XTestEmbedFiles` (including parent directories!) against all mutated `.go` files, AND probe `go list -json` **after** reversibly writing `zz_qs_rt_quicksilver.go` to detect any package whose embed file set changes or errors on single-file `[]byte`/`string` embeds; drop affected packages with reason `"conflicts with //go:embed"` and restore cleanly.
3. Exception-safe `WorkerSnapshot` holding `BTreeMap<PathBuf, SnapshotEntry>` (`Tracked(Vec<u8>)` vs `GeneratedAbsent`), refusing tracked/existing non-Quicksilver files or symlinks before writing `zz_qs_rt_quicksilver.go`, restoring tracked files and deleting owned generated files on Drop unless `keep_for_tests()` transfers ownership after successful edited publication.
4. Go compiler diagnostic parser (`parse_go_compiler_errors`) converting `gc` `file.go:line:col: msg` and `file.go:line: msg` against canonical worker-relative paths (never `ends_with` suffix matching, never reading outside the worker tree) into nonempty byte ranges, plus an isolation loop that: (a) retains unaffected zero-variant identity sites during `map` (never dropping empty-variant sites like `src/schema.rs:689-722`!), (b) preserves or re-densifies per-package slots across all files in the package after disabling sites, (c) isolates individual variants (or joint multi-site mutant IDs) using both call-arm and helper spans, (d) verifies every suspected failing variant as a singleton before declaring it `Unviable`, and (e) detects two-half compile interactions (both halves compile, union fails, e.g., global `var` init cycle) cleanly, returning `Interaction(Vec<String>)` rather than falsely marking valid singletons `Unviable`!

Create `src/lang/go/test_run.rs` implementing compilation and direct `0x16`-framed execution:
- Build non-test production packages via `<GOROOT>/bin/go build -o /dev/null <explicit production pkgs...>` (NO `-vet=off`! And on non-Unix, compile to an attempt-local discard file so a single `main` package never drops an executable into `cwd`).
- Compile test binaries into a fresh `<attempt_dir>/` via `<GOROOT>/bin/go test -c -vet=off -o <attempt_dir>/<pkg_hash16>.test <import_path>` (or collision-free buckets keyed by exact Go `DefaultExecName` + `GOEXE`, falling back to per-package `-o` on collisions like `foo` vs `foo/v2`).
- Execute one test directly as `<bin> -test.run=^<Name>$ -test.count=1 -test.paniconexit0 -test.v=test2json` (plus `-test.short` when enabled and `-test.timeout=<RunSpec.timeout + 5s>` derived dynamically from each `RunSpec` budget, including retries).
- Stream-parse stdout for `0x16`-framed framework records (`0x16` followed by `=== RUN   <Name>`, `--- PASS: <Name> (`, `--- FAIL: <Name> (`, `--- SKIP: <Name> (`), recognizing `0x16` even after partial user output without a newline, handling chunked reads and subtest frames (`--- PASS: <Name>/sub`), ignoring unprefixed user output, and retaining a bounded combined stdout+stderr diagnostic tail independently. Classify `(ExitStatus, GoFrameEvidence)` into `GoTestOutcome::{Passed, Failed, Crash { code, signal }, Skipped, HarnessFault { reason }, Timeout}` where ONLY exit `0` + matching top-level framed `PASS` (no `FAIL`/`SKIP`/`__qs_rt_fatal:`) is `Passed`, exit `1` without `Skipped`/`HarnessFault` is `Failed`, nonzero non-1 / signal without `__qs_rt_fatal:` (including an `init()` panic before `=== RUN`) is `Crash`, framed top-level `SKIP` is `Skipped`, and exit `0` without framed `PASS` (e.g., `TestMain` returned without calling `m.Run()`), malformed frames, or `__qs_rt_fatal:` is `HarnessFault` (non-confirmable!).

Write `tests/go_spike.rs` first inspecting raw `0x16`-framed stdout bytes of a passing binary, then proving BOTH positive differential fixtures (edited variadic, grouped/blank/unnamed params, named returns with `:=` and bare `return`, labels, generic free functions, pointer & value methods, and two `.go` files in one package sharing per-package slots — all behaving identically to physical edits) AND all seven negative/edge-case decisive checks (2-file cross-import `Box[T c.Ordered]` + `*Box[U]` + `Box[_]` cleanly dropped; `IdentityClone` negative control proving `defer rescue()` fails under a cloned helper plus production drop of `rescue()` and `AllocsPerRun` check on clean and populated schemas; sole-import removal rejected including shadowed `fmt := localFormatter{}`; benchmark/helper-only + `TestMain`-returns-early + `TestMain`-fails + fake-`--- PASS:`-output + skipped-test + duplicate-name packages handled cleanly; `example.com/foo` + `example.com/foo/v2` collision-free compilation; good+broken identity sites, valid+invalid variants at one site, cyclic global-init pair `f -> B` / `g -> A` interaction detection, and single-variant global-init reordering test; `-race`, lowered `RLIMIT_NOFILE`, child `QS_RECORD_SITES`, and `zz_qs_rt_quicksilver.go` cleanup on error).

### Milestone 2 work: Standalone `quicksilver` binary, Go managed root, workspace lock, and minimal Rust-preserving seams

With Milestone 1 passing, add `src/bin/quicksilver.rs` (3-line wrapper calling `cargo_quicksilver::cli_main()`, shared with `src/main.rs`) and set `default-run = "cargo-quicksilver"` plus `[[bin]] name = "quicksilver"` in `Cargo.toml`.

Expand `src/lang/mod.rs` with `Language`, `GoWorkspaceMode`, `GoConfig`, `GoProvenance`, `GoRuntimeTarget`, and `detect_language(project_root, cli_lang, file_lang)` (auto-detecting `Cargo.toml` vs `go.mod`/`go.work`, erroring clearly when both exist without `--lang` or config `language`). Wire the fixed Go CLI flags (`--lang`, `--project-root`, `--go-tags`, `--go-race`, `--go-short`, `--go-mod`, `--go-include-generated`, `--bin`) and TOML fields (`language` and `[go]`) in `src/cli.rs` and `src/config.rs`, refusing cross-language flags with clear errors and gating Rust's `production::Selection` check (`src/config.rs:195-208`, `src/production.rs:19-30`) on `Language::Rust`. Define exact flag precedence: CLI overrides `[go]` in `quicksilver.toml`; for `build` and `test`, omitting `-p`/`--extra-tests` inherits the scope recorded in `sitemap.json` (passing a different scope errors with a remap instruction). Update `src/engine.rs::repo_root_from_cli` to accept directories, `Cargo.toml`, `go.mod`, or `go.work`.

Add Go's separate managed root and external workspace lock in `src/worktree.rs`, `src/types.rs`, and `src/scratch.rs`:
- Rust keeps `<common_dir>/quicksilver` and all `mbx` calls unchanged.
- Go uses `<common_dir>/quicksilver-go/<workspace-key>/{main,w01,...}` (`<workspace-key>` = `root` or first 12 hex chars of `sha256(prefix)`), never calls `require_mbx` or `mbx clean`, scopes `list_ours`/worker-removal/`clean` strictly to `<common_dir>/quicksilver-go/<workspace-key>/`, and preserves `cfg.prefix` explicitly when creating `w01`, `w02`, ... in `src/scratch.rs` (never re-deriving prefix from `main_tree`).
- Place an exclusive workspace lock file at `<common_dir>/quicksilver-go/.locks/<workspace-key>.lock` (outside every cleanable tree, independent of `QS_STATE_SUBDIR`). Acquire `GoWorkspaceLock` ONCE at command entry (`cmd_map`, `cmd_build`, `cmd_test`, `cmd_run`, `cmd_list`, `cmd_audit_selection`, `cmd_clean`) before any checkout, state check, or cleanup, pass the guard inward (never reacquire), and never unlink the lock file during `clean`. For a first-ever built-in `run`/`list`, initialize pristine `main` (and its `.quicksilver/` session directory) once under the workspace lock while checking out `w01` at the requested `HEAD` so built-in commands never touch `main`'s edited generation source!
- Enforce `GOWORK` and local-`replace` path safety in `src/lang/go/toolchain.rs` before any `go` command: canonicalize every `replace` (and in Milestone 5 `use`) target in `go.mod`/`go.work` and refuse any path escaping the canonical managed git worktree (including via symlinks). Explicitly refuse `go.work` workspaces in Milestone 2–4 with a clear diagnostic until Milestone 5 implements them.

Update shared execution, capture, sandbox, and persistence seams:
- `src/capture.rs`: parameterize `braces_balanced(body, language)` (adding Go's lexical scanner for backticks, runes, escaped strings, `//`, and non-nested `/* ... */`) and propagate `language` through `split_bodies`, `split_nested`, `capture_files`, `capture_checkout`, and `capture_patch`.
- `src/exec/process.rs` & `src/exec/test.rs`: add `TestExecKind`, `GoFrameEvidence`, and non-confirmable `Skipped` / `HarnessFault` handling so `Skipped`, `PrematureZero`, no-match, and `__qs_rt_fatal:` can NEVER trigger `confirm_failure` kills, NEVER count as passing, NEVER pollute `UnusableMemo` on a mutant-only skip (only failing/skipping null runs enter `UnusableMemo`), and ALWAYS abort recording loudly rather than becoming `not_green` → `NotCovered`. Preserve bounded diagnostic output on confirmed ordinary `Failed` kills when `--go-race` is enabled (`src/exec/test.rs:985-995` currently discards retry output on `RunStatus::Failed`). Fix `src/exec/test.rs:662-689` for Go to require exact `(id, package)` manifest matches and error on missing IDs instead of falling back to all manifest tests. Derive `-test.timeout` dynamically from each `RunSpec.timeout + 5s`.
- `src/sandbox.rs`: in `Settings::new`, capture resolved Go env (`GOCACHE`, `GOMODCACHE`, `GOPATH`, `GOROOT`, `GOTOOLCHAIN=local`, `GOENV=off`, `GO111MODULE=on`, `GOWORK`, sanitized `GOFLAGS` propagating configured `-tags`/`-race`/`-mod` to child `go run`/`go build`, `GOEXPERIMENT`, `GORACE`, `GOPROXY`, `GOPRIVATE`, `GONOPROXY`, `GONOSUMDB`, `GOSUMDB`, `CGO_ENABLED`, `CC`, `CXX`, `PKG_CONFIG`, `CGO_*FLAGS`, and `<GOROOT>/bin` prepended to `PATH`) before redirecting `HOME`/`TMPDIR`/`XDG_*`, rejecting conflicting `[test-env]` overrides of `QS_*`, `GOWORK`, or incompatible `GOFLAGS`.
- `src/sitemap.rs`, `src/exec/edited.rs`, `src/types.rs`, `src/report.rs`, `src/exec/mod.rs`: bump `MAP_VERSION` from `11` to `12`, adding `language`, `go_provenance: Option<GoProvenance>`, and `go_runtime_targets: Vec<GoRuntimeTarget>` (stored as `{ import_path, generated_rel_path }`, never passing `.` to `worktree::repository_path`). Preserve ALL Rust v7–v10 rules AND v11 non-default `CargoProfile` compatibility in `SiteMap::load`; require explicit `"language"` in v12 maps (do not silently default missing `"language"` in v12). Fix `State::default()` so a missing `edited.json` initializes cleanly for the active `language`; guard `State::save` to verify provenance BEFORE deleting `verdicts.jsonl`. Resolve `GoProvenance` strictly from committed repo config + pinned flags without running discovery on edited checkout files. Add `source_digest` (covering a sorted manifest of workspace `.go`, `go.mod`, `go.sum`, `go.work`, embed inputs, and owned `zz_qs_rt_quicksilver.go` files plus `commit`, `map_id`, `generation`, and `GoProvenance`) to `BinariesManifest`, and expose truthful `build_invocations` / `language` / `go_provenance` in `JsonReport` and edited test JSON (`src/lib.rs:408-417`) while preserving `cargo_invocations` for Rust JSON compatibility.

### Milestone 3 work: Single-module Go `map`, `build`, `test`, and `clean`

Implement `src/lang/go/baseline.rs` and `src/lang/go/build.rs` and wire `map`, `build`, `test`, and `clean` for single-module Go projects (`go.mod` without `go.work`).

In `src/lang/go/build.rs`:
- Compile all production packages in build scope via `<GOROOT>/bin/go build -o /dev/null <explicit production pkgs...>` (without `-vet=off`; rejecting test-only packages from `go build` cleanly).
- Compile all test-bearing packages in test scope into a fresh disposable attempt directory `<session>/attempts/<uuid>/` via `<GOROOT>/bin/go test -c -vet=off -o <attempt_dir>/<pkg_hash16>.test <import_path>` (or `DefaultExecName`-collision-free buckets with per-package fallback).
- Write and close the complete `manifest.json` inside `<attempt_dir>` using generation-relative binary/child paths (never absolute `<attempt_dir>` paths!).
- Return the attempt directory and `manifest.json` to the caller so gates run BEFORE publication; only after all gates pass, atomically rename `<attempt_dir>` to `<run_dir>` (e.g. `gen-<N>`), then atomically update `edited.json` or `sitemap.json`. On any failure, delete `<attempt_dir>` and restore `main` via `WorkerSnapshot`, preserving the prior valid generation and map intact!

In `src/lang/go/baseline.rs`:
- Under the already-held `GoWorkspaceLock`, check out clean committed `HEAD` in `main`, sweep any stale Quicksilver-owned `zz_qs_rt_quicksilver.go` files, compile clean production packages + clean test binaries via `go/build.rs`, and derive exact candidate tests via `GoHelper::catalog_tests` (failing cleanly on duplicate test names or zero eligible tests across the workspace).
- Run every cataloged top-level test (excluding `[map] skip-tests`) through the sandboxed `0x16`-framed single-test runner in parallel up to `test_jobs`, recording true isolated wall and CPU durations (including `TestMain` and startup, avoiding `<= 1.5ms` fallback traps!), skipped tests, baseline failures, and failing cleanly if zero green tests remain after exclusions. Cache `BaselineReport` keyed by `commit` + `GoProvenance`.

In `src/exec/edited.rs` for Go:
- `build_map`: run under `GoWorkspaceLock`; run baseline; scan all workspace packages with `GoHelper::scan` (rejecting `//go:embed` conflicts reversibly); inject `zz_qs_rt_quicksilver.go` and identity-only prologues with `WorkerSnapshot`; compile and isolate (retaining unaffected zero-variant identity sites!); execute gates in exact required order: **null gate → record site hits for ALL green tests in test scope (aborting loudly on any recorder error/corruption or unknown site ID!) → construct in-memory `SiteMap` → identity gate (selecting from recorded map hits per `src/exec/edited.rs:949-962`!) → atomically rename attempt dir to map `run_dir` → save v12 `sitemap.json`**; immediately reconcile any existing `State` so stale verdicts never linger!
- `build`: run under `GoWorkspaceLock`; verify `language` and `GoProvenance` match the map before writing any state; capture edited bodies using `capture_checkout`/`capture_patch` with Go brace balancing, physical sole-import-removal validation, and package-initializer-reordering checks; compile pending/rebuilt variants into `<attempt_dir>` using variant-level + singleton-verified isolation (if two independently valid halves fail only when combined, refuse the interacting mutant IDs with an actionable diagnostic and keep them `Pending` — never `Unviable` — with zero state loss!); run the **populated-generation null gate** against `<attempt_dir>`; atomically rename `<attempt_dir>` to `gen-<N>`, transfer `WorkerSnapshot` ownership via `keep_for_tests()` so `main` retains the exact published generation source, record `source_digest` in `manifest.json` before rename, and atomically update `edited.json`.
- `test`: run under `GoWorkspaceLock`; verify `language` and `GoProvenance` match the map and verify `main`'s on-disk `source_digest` matches the generation's `manifest.json` (for both normal `test` and `--again` — if `main` drifted or an earlier generation's source is no longer live in `main`, refuse cleanly with an instruction to run `quicksilver build --rebuild` instead of running binaries against wrong source!); execute selected tests cheapest-first via `confirm_failure` and `confirm_timeout` (preserving race diagnostics on ordinary exit-1 kills when `--go-race` is active; classifying runaway CPU/blocking as `Caught` (`caught_by_timeout`), and keeping `Skipped`/`HarnessFault` non-confirmable).
- `clean`: run under `GoWorkspaceLock`; remove all registered worktrees and files under `<common_dir>/quicksilver-go/<workspace-key>/` without calling `mbx` and without unlinking `.locks/<workspace-key>.lock`.

### Milestone 4 work: Management commands and built-in `list` / `run` / `--in-diff` / `audit-selection`

Wire Go support for all management commands (read-only commands must NEVER sweep live `zz_qs_rt_quicksilver.go` files in `main`):
- `src/locate.rs` & `src/apply.rs`: dispatch `functions_named` and `functions` (all functions, needed by `src/survivors.rs:141-155`) to `GoHelper::locate` / `GoHelper::locate_all`; bypass Rust's `production::require_physical_target` (`src/apply.rs:281-311`) for Go; preserve `apply` (leaves edit in checkout until `apply --revert`), `prove` (auto-reverts via Drop guard), and `checked_source_path`.
- `src/sitemap.rs` & `src/lib.rs` (`uncovered`): dispatch `scan_callers` to `GoHelper::callers` (`go/scanner` token scan across tracked `.go` files excluding `_test.go`, comments, and string/rune literals) and dispatch `omitted_test_dependents`/`rank_test_dependents` to Go's reverse import graph from `go list -json`.
- `src/pending.rs`, `src/survivors.rs`, and `src/carry.rs` (`build --from <FILE>`): wire Go provenance checks (refusing cross-language imports, stripping statuses on `GoProvenance` drift, and running Go's physical-viability checks on imported bodies before build).

Implement Go built-in mutation testing in `src/lang/go/discover.rs` and reuse `src/exec/schema.rs` (sharing the queue, `chunk_sites`, gates, recording, and batch-lifetime hold rather than writing a parallel executor):
- Generate built-in `GoBuiltinResult` variants using zero-argument result-only helpers (`func __qs_v_...[AllOriginalTypeParams]() (__qs_r0 <T0>, ...)`) for void (`{}`), unshadowed `bool`, numeric (`0`/`1`/`-1` signed, `0`/`1` unsigned), `string` (`""`/`"xyzzy"`), unshadowed `error` (`nil` and `__qs_rt_err()`), `(T, error)`, `(T, bool)`, nilable types, and other single/tuple types (using bare zero `return` so parameter names never shadow result types and type-parameter shadowing like `func F[error any](v error) error` is respected!). Skip syntactically identical replacements and unsupported tuples cleanly. Explicitly document that built-in `run` mutants are abstract substitutions retaining original file imports.
- Make `src/discover.rs`'s git diff hunk helpers `pub(crate)` and normalize git `--no-relative` paths against nested module `prefix` once for `--in-diff BASE...HEAD`.
- Run `list` in the managed Go worker (`w01`, never mutating the user checkout and preserving the effective `-mod` mode, `-mod=vendor` vs `-mod=readonly`, so `go.sum` is never touched in the user checkout!).
- In `src/exec/schema.rs`: separate batch preparation/compilation from shared scheduling; replace `{package}-{bi}` (`src/exec/schema.rs:371`) with `<pkg_hash16>-<bi>` so Go import paths containing `/` never create nested paths or collide; fix worker errors (`src/exec/schema.rs:126-169`) so infrastructure failures never emit blanket `Unviable` for planned/dispatched mutants and every planned mutant produces exactly one outcome; carry typed `SiteVariantPayload` (`RustReturn` vs `GoEdited` vs `GoBuiltinResult`) instead of prepending Rust `return `; support splitting interacting variant halves into sequential schema batches in built-in `run`; and run built-in batches inside worker `w01` (never touching `main`'s edited generation!).
- In `src/plan.rs`: for Go `run`, select ALL green tests within the configured test scope as recording candidates so non-importing child `go run ./cmd/app` tests are recorded and never dropped as `NotCovered`.
- In `src/exec/mod.rs::prepare_outcomes`: keep Rust's legacy `outcomes.profile.json` unchanged and add a Go resume sidecar pinning `commit`, `GoProvenance`, and sorted candidate mutant-ID digest (covering diff/file/sample/shard/skip filters) so `--resume` refuses any drifted run. Quarantine `audit-selection` outputs under `<session>/audit/` so `audit-selection` never overwrites or renames normal `outcomes.jsonl`.

### Milestone 5 work: `go.work`, `-mod=vendor`, `--bin`, polyglot repos, packaging, and docs

Extend `src/lang/go/toolchain.rs` and `src/lang/go/build.rs` for multi-module `go.work` workspaces: detect `go.work` at project root, set `GOWORK=<abs-worker-go-work>` on every `go` command and sandboxed child, enumerate main modules via `<GOROOT>/bin/go work edit -json` / `go list -m -json`, validate every `use` and `replace` target stays inside the canonical managed git worktree, run `go list -json` per module directory (never blindly running `./...` from a `go.work` root with no root `go.mod`), deduplicate packages by canonical `ImportPath`, detect nested modules omitted in single-module mode, and preserve automatic vendor mode (refusing illegal `-mod=mod` under `go.work` and verifying `vendor/modules.txt` consistency).

Implement explicit `--bin ./cmd/<app>` production binary targeting for Go: compile the named `main` package via `<GOROOT>/bin/go build -o <attempt_dir>/bin/<name> <pkg>` (no `-vet=off`) inside BOTH the isolation build AND the clean null build for confirmation, record generation-relative path + SHA-256 in `BinariesManifest.children`, expose it consistently across baseline, map, build, and test via `QUICKSILVER_BIN_EXE_<UPPER_NAME>` plus prepending `<staged_dir>/bin` to `PATH`, and validate Go child executables against the staged generation directory (fixing `src/exec/test.rs:39-60` which otherwise validates against Cargo's `target/` view).

Add polyglot repository integration tests (one repo containing both `Cargo.toml` and `go.mod`) proving `--lang rust` and `--lang go` coexist cleanly in separate managed roots (`quicksilver/` vs `quicksilver-go/`) including independent `clean` runs. Verify `cargo package --list` contains `src/lang/go/helper.go` AND unpack and compile the packaged crate in a temp directory (`cargo package` + `cargo check --manifest-path ...`). Update `README.md` and `RUNNING.md` with Go prerequisites (noting pure-Go vs `-race`/CGo requirements), `[go]` config, workflow examples, and explicit v1 exclusions.

## Milestones

Milestone 1 is a prototyping spike that proves the embedded Go stdlib helper, `0x16`-framed direct test execution, source-derived test cataloging, positive and negative differential schemata fidelity, isolation, and recorder safety before refactoring Rust's engine or persisted formats. At the end of Milestone 1, `src/lib.rs` exposes `lang`, `src/lang/mod.rs` exposes `go`, `src/lang/go/{mod.rs,toolchain.rs,helper.go,helper.rs,schema.rs,test_run.rs}` exist, `Cargo.toml` includes `"src/**/*.go"`, and `tests/go_spike.rs` passes: raw `0x16`-framed stdout inspection; positive differential fixtures (variadics, grouped/blank/unnamed params, named returns with `:=` and bare `return`, labels, generic free functions, pointer and value methods, two files sharing package slots); and all negative/edge checks (2-file cross-import `Box[T c.Ordered]` + `*Box[U]` + `Box[_]` dropped; `IdentityClone` negative control proving `defer rescue()` fails under a helper plus production refusal and `AllocsPerRun` measurement; sole-import removal including shadowed `fmt := localFormatter{}`; benchmark/helper-only + silent-`TestMain` + failing-`TestMain` + fake-output + skipped + duplicate-name packages; `foo`/`foo/v2` collision-free compilation; good+broken identity sites, valid+invalid variants at one site, cyclic global-init interaction `f -> B`/`g -> A`, and single-variant global-init reordering; `-race`, lowered `RLIMIT_NOFILE`, child `QS_RECORD_SITES`, and `zz_qs_rt_quicksilver.go` cleanup on error).

Milestone 2 establishes `src/bin/quicksilver.rs`, `src/lang/mod.rs` (`Language`, `GoConfig`, `GoProvenance`, `GoRuntimeTarget`), Go's dedicated managed root (`quicksilver-go/<workspace-key>/`) + external workspace lock (`.locks/<workspace-key>.lock`), `GOWORK`/local-`replace` path validation, `MAP_VERSION = 12` (preserving Rust v7–v10 and v11 non-default profiles while requiring explicit v12 `language`), Go brace balancing, `GoTestOutcome` non-confirmable `Skipped`/`HarnessFault` paths, and Go sandbox env preservation with zero Rust regression. Proof: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, and all runnable existing Rust tests pass unchanged, plus new unit tests for language detection, flag conflicts, Go brace scanning, v7–v11 compatibility, fresh `State::default()`, concurrent lock acquisition + parallel `clean`, and hostile parent `GOWORK`/external `replace` refusal.

Milestone 3 delivers end-to-end single-module Go `map`, `build`, `test`, and `clean` using isolated clean-binary baseline, atomic generation publication (manifest + null gate before rename, then state advance), exact `map` gate ordering (`null -> record -> map -> identity -> save`), populated-generation null gate during `build`, and `source_digest` verification. Proof: `tests/go_edited.rs` passes with failing `mbx`/`cargo-nextest` sentinels on `PATH` for pure-Go tests (and C compiler preserved for `-race`), proving caught, missed, not-covered, unviable (attribution + rebuild), interacting-edited-set refusal (kept `Pending`, no state loss), runaway-CPU catch (`caught_by_timeout`), controlled `Timeout`, panic catch (exit 2 confirmed against null), `-race` confirmed kill with retained race output, `testdata/` + `runtime.Caller(0)`, offline child `go run` with build-tag-only production file (`GOPROXY=off`), config-drift refusal before state writes, remap status invalidation, `--again` source-digest check, crash-after-rename-before-state-update recovery, and run-after-new-commit behavior.

Milestone 4 delivers Go management commands (`uncovered`, `pending`, `survivors`, `apply`, `apply --revert`, `prove`, `build --from`) and Go built-in `list`, `run`, `--in-diff`, and `audit-selection` reusing `src/exec/schema.rs` with result-only zero-arg helpers, conservative test-scope recording, hash-safe batch directories, split batches for interacting built-in halves, quarantined `audit-selection`, and candidate+provenance-pinned Go `--resume`. Proof: `tests/go_campaign.rs` passes all management and built-in scenarios including `func F(time int) (time.Time, error)`, `func F[error any](v error) error`, `selection_loses_no_kill_against_full_suite`, `map -> build -> intervening run -> test` isolation, and a non-importing package whose child `go run ./cmd/x` is the sole killer of a `./cmd/x` mutant.

Milestone 5 delivers `go.work` multi-module workspaces, `-mod=vendor` (`GOPROXY=off`), explicit `--bin ./cmd/...` binary tracking inside isolation and null confirmation, polyglot (`Cargo.toml` + `go.mod`) isolation tests, packaged crate verification (`cargo package --list` + unpack-and-build), and documentation updates (`README.md`, `RUNNING.md`). Proof: all Rust and Go suites pass under `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, and `mbx test --all-targets`, and the packaged crate builds cleanly.

## Concrete Steps

All commands run from `/home/jonathan/Projects/quicksilver/.mj/clones/88dfa35d25916de32d1433bdb4f71beb` (or the active checkout). Run Cargo commands via `mbx` at `nice -n 10`.

Verify prerequisites before starting Milestone 1:

    go version
    git --version
    mbx --version

Expected output confirms Go 1.21+ (`go version go1.26.8 linux/amd64` locally; verify oldest supported Go toolchain in CI matrix), `git`, and `mbx`.

After Milestone 1:

    nice -n 10 mbx test --test go_spike

After Milestone 2:

    mbx fmt --check
    nice -n 10 mbx clippy --all-targets -- -D warnings
    nice -n 10 mbx test --all-targets

After Milestone 3:

    nice -n 10 mbx test --test go_edited

After Milestone 4:

    nice -n 10 mbx test --test go_campaign

After Milestone 5 (final verification including packaged build):

    cargo package --list | grep src/lang/go/helper.go
    cargo package --allow-dirty
    PKG_TMP=$(mktemp -d)
    tar -xzf target/package/cargo-quicksilver-*.crate -C "$PKG_TMP"
    cargo check --manifest-path "$PKG_TMP"/cargo-quicksilver-*/Cargo.toml --all-targets
    rm -rf "$PKG_TMP"
    mbx fmt --check
    nice -n 10 mbx clippy --all-targets -- -D warnings
    nice -n 10 mbx test --all-targets

Minimum end-to-end manual smoke test using a fresh temporary directory and a genuine non-equivalent survivor:

    SMOKE=$(mktemp -d)
    cd "$SMOKE"
    git init
    cat <<'EOF' > go.mod
    module example.com/smoke

    go 1.21
    EOF
    cat <<'EOF' > calc.go
    package smoke

    func Clamp(x, max int) int {
    	if x > max {
    		return max
    	}
    	return x
    }
    EOF
    cat <<'EOF' > calc_test.go
    package smoke

    import "testing"

    func TestClamp(t *testing.T) {
    	if got := Clamp(10, 5); got != 5 {
    		t.Fatalf("got %d, want 5", got)
    	}
    	if got := Clamp(3, 5); got != 3 {
    		t.Fatalf("got %d, want 3", got)
    	}
    }
    EOF
    git add go.mod calc.go calc_test.go
    git commit -m "initial smoke fixture"

From the Quicksilver repository root, build `quicksilver` with `mbx` and run the full cycle:

    nice -n 10 mbx build --bin quicksilver
    QS=/home/jonathan/Projects/quicksilver/.mj/clones/88dfa35d25916de32d1433bdb4f71beb/target/debug/quicksilver
    "$QS" --manifest-path "$SMOKE" map

Expected output from `map`: reports 1 mapped site (`example.com/smoke::Clamp`), 1 green test (`example.com/smoke::TestClamp`), and writes `$SMOKE/.git/quicksilver-go/root/main/.quicksilver/index/sitemap.json` with `"language": "go"`.

Now introduce a genuine non-equivalent survivor in `$SMOKE/calc.go` by replacing `return max` with `return 5` (which passes `Clamp(10, 5) == 5` and `Clamp(3, 5) == 3`, and would be caught by `Clamp(10, 7) == 7`):

    sed -i 's/return max/return 5/' "$SMOKE/calc.go"
    "$QS" --manifest-path "$SMOKE" build
    git -C "$SMOKE" checkout -- calc.go
    "$QS" --manifest-path "$SMOKE" test
    "$QS" --manifest-path "$SMOKE" survivors

Expected output: `build` captures 1 edited mutant and compiles it incrementally; `test` runs `example.com/smoke::TestClamp` and reports 1 `missed` survivor; `survivors` lists its mutant ID `<ID>`. Running `"$QS" --manifest-path "$SMOKE" apply <ID>` writes `return 5` into `$SMOKE/calc.go` and leaves it in place until `"$QS" --manifest-path "$SMOKE" apply --revert <ID>`. Running `"$QS" --manifest-path "$SMOKE" prove <ID> -- go test ./...` applies `return 5`, runs `go test ./...`, and unconditionally reverts `$SMOKE/calc.go`. Finally, `"$QS" --manifest-path "$SMOKE" clean` removes `$SMOKE/.git/quicksilver-go/root` without calling `mbx`, and `rm -rf "$SMOKE"` removes the disposable fixture.

## Validation and Acceptance

Acceptance requires all of the following observable behaviors:

1. **Zero Rust regression**: `mbx fmt --check`, `mbx clippy --all-targets -- -D warnings`, and `mbx test --all-targets` pass all runnable existing Rust unit and integration tests (two pre-existing ignored unit tests remain ignored as at `f4e8a0d`). Legacy Rust v7–v10 default maps and v11 maps (including non-default `CargoProfile` maps) continue loading cleanly; v12 maps missing `"language"` are rejected.
2. **Milestone 1 spike (`tests/go_spike.rs`)**: Passes raw `0x16`-framed stdout inspection, all positive differential fixtures (variadics, grouped/blank/unnamed params, named returns with `:=` and bare `return`, labels, generic free functions, pointer & value methods, two files sharing package slots), and all negative/edge controls (2-file cross-import `Box[T c.Ordered]` + `*Box[U]` + `Box[_]` cleanly dropped; `IdentityClone` negative control proving `defer rescue()` fails under a helper plus production drop of `rescue()` and `AllocsPerRun` comparison; sole-import removal including shadowed `fmt := localFormatter{}`; benchmark/helper-only + mixed-green-with-silent-`TestMain` + failing-`TestMain` + fake-output + skipped + duplicate-name packages; `foo`/`foo/v2` collision-free builds; good+broken identity sites, valid+invalid variants at one site, cyclic global-init interaction `f -> B`/`g -> A`, and single-variant global-init reordering; `-race`, lowered `RLIMIT_NOFILE`, child `QS_RECORD_SITES`, and `zz_qs_rt_quicksilver.go` cleanup on error).
3. **Pure-Go toolchain independence & `-race` checks**: Pure-Go integration tests pass with failing `mbx` and `cargo-nextest` sentinel scripts earlier on `PATH`. `--go-race` tests retain the host C toolchain on `PATH` and verify confirmed race kills with retained race diagnostic evidence (without assuming fixed exit code `66`).
4. **End-to-end Go edited workflow & recovery (`tests/go_edited.rs`)**: Verifies caught, missed, not-covered, unviable (attribution + rebuild), interacting-edited-set refusal (kept `Pending`, zero state loss), runaway-CPU catch (`caught_by_timeout`), controlled `Timeout`, panic catch (exit 2 confirmed against null, including `init()` panic before `=== RUN`), `testdata/` + `runtime.Caller(0)` line/path preservation, offline child `go run` with a build-tag-only production file (`GOPROXY=off`), hostile parent `GOWORK` isolation, external `replace` refusal, config-drift refusal before state writes, remap status invalidation, `--again` source-digest check, concurrent command locking + parallel `clean`, crash-after-rename-before-state-update recovery, and run-after-new-commit behavior.
5. **Management commands, built-in Go `run`, and selection soundness (`tests/go_campaign.rs`)**: Verifies `uncovered`, `pending`, `survivors`, `apply`/`apply --revert`, `prove`, `build --from`, `list` (never modifying `go.sum` in checkout), `run --json <PATH>`, `run --in-diff BASE...HEAD`, `run --resume` (refusing filter/provenance drift), `audit-selection` (quarantined from `outcomes.jsonl`), `func F(time int) (time.Time, error)`, `func F[error any](v error) error`, `map -> build -> intervening run -> test` isolation, and `selection_loses_no_kill_against_full_suite` on a fixture whose `./cmd/x` mutant is killed ONLY by a non-importing test spawning `go run ./cmd/x`.
6. **Workspaces, vendoring, `--bin`, polyglot repos, and packaging**: Multi-module `go.work`, `-mod=vendor` (`GOPROXY=off`), `--bin ./cmd/app` (verified in isolation and null confirmation), simultaneous Rust + Go campaigns in one polyglot repository (separate managed roots + independent `clean`), and `cargo package --list` + unpack-and-build all pass.

## Idempotence and Recovery

Every Go build, baseline, recording, and mutation run executes strictly inside managed worktrees under `<git common dir>/quicksilver-go/<workspace-key>/` serialized by the external workspace lock `<git common dir>/quicksilver-go/.locks/<workspace-key>.lock`. Neither `map`, `build`, `test`, `list`, `run`, nor `audit-selection` ever writes to the user's checkout. Only explicit `apply` (persisting until `apply --revert`) and `prove` (reverting unconditionally via a Drop guard) touch the user's checkout after `checked_source_path` symlink checks and exact original-byte verification. Inside managed worktrees, `WorkerSnapshot` restores tracked files and deletes owned `zz_qs_rt_quicksilver.go` files on failure/unwind, transferring ownership via `keep_for_tests()` only after successful edited publication; read-only commands (`uncovered`, `pending`, `survivors`) never sweep live generation runtime files. Build attempts write into `<session>/attempts/<uuid>/` and publish atomically via directory rename only after writing the complete `manifest.json` and passing gates; an interrupted build or crash after rename before state update leaves the previous generation or triggers a clean `source_digest`-guarded rebuild instruction. `quicksilver clean` removes `<git common dir>/quicksilver-go/<workspace-key>/` without unlinking `.locks/<workspace-key>.lock`, without invoking `mbx`, and without touching Rust's `<git common dir>/quicksilver/` or the host `GOCACHE`.

## Artifacts and Notes

Valid Go schema transformation example (original lines 1–16 keep exact line numbers; two-argument `__qs_rt_active(site, slot)` with no local activation variable; `n, err := c.check(xs)` at outermost block so bare `return` is legal standalone and in the helper):

Original `pkg/calc/calc.go`:

    package calc

    func (c *Calc) Sum(xs []int) (total int, err error) {
        n, err := c.check(xs)
        if err != nil {
            return
        }
    loop:
        for i := 0; i < n; i++ {
            if xs[i] < 0 {
                err = errNeg
                break loop
            }
            total += xs[i]
        }
        return
    }

Patched `pkg/calc/calc.go`:

    package calc

    func (c *Calc) Sum(xs []int) (total int, err error) { switch __qs_rt_active(0x1a2b3c4d, 0) { case 0: return __qs_v_1a2b3c4d_0(c, xs); case 1: };
        n, err := c.check(xs)
        if err != nil {
            return
        }
    loop:
        for i := 0; i < n; i++ {
            if xs[i] < 0 {
                err = errNeg
                break loop
            }
            total += xs[i]
        }
        return
    }

    func __qs_v_1a2b3c4d_0(c *Calc, xs []int) (total int, err error) {
        n, err := c.check(xs)
        if err != nil {
            return
        }
    loop:
        for i := 0; i < n; i++ {
            if xs[i] <= 0 {
                err = errNeg
                break loop
            }
            total += xs[i]
        }
        return
    }

Built-in zero-argument result-only helper avoiding parameter-name shadowing of the imported `time` package (and showing explicit forwarding of all original generic type parameters):

    func F[T any](time int, _ T) (time.Time, error) { switch __qs_rt_active(0x2b3c4d5e, 1) { case 0: return __qs_v_2b3c4d5e_0[T](); case 1: return __qs_v_2b3c4d5e_1[T](); case 2: };
        return parseEpoch(time), nil
    }

    func __qs_v_2b3c4d5e_0[T any]() (__qs_r0 time.Time, __qs_r1 error) {
        return
    }

    func __qs_v_2b3c4d5e_1[T any]() (__qs_r0 time.Time, __qs_r1 error) {
        __qs_r1 = __qs_rt_err()
        return
    }

Per-package generated runtime `zz_qs_rt_quicksilver.go` (hygienic aliases, wait-free `0->1->2` atomic per-site state array, open-write-close per fresh hit, strict decimal/0x-hex parsing, unrecoverable `__qs_os.Exit(99)` with `__qs_rt_fatal:` stderr marker on write failure):

    // Code generated by quicksilver; DO NOT EDIT.
    package calc

    import (
        __qs_os "os"
        __qs_sort "sort"
        __qs_strconv "strconv"
        __qs_strings "strings"
        __qs_sync "sync"
        __qs_atomic "sync/atomic"
    )

    type __qs_rt_entry struct {
        site    uint32
        variant int32
    }

    type __qs_rt_sentinel string

    func (e __qs_rt_sentinel) Error() string { return string(e) }

    func __qs_rt_err() error { return __qs_rt_sentinel("quicksilver injected error") }

    var (
        __qs_rt_once     __qs_sync.Once
        __qs_rt_entries  []__qs_rt_entry
        __qs_rt_has_act  bool
        __qs_rt_rec_path string
        __qs_rt_seen     [2]__qs_atomic.Uint32 // length equals package site count N
    )

    func __qs_rt_parse_u32(s string) (uint32, bool) {
        base := 10
        if __qs_strings.HasPrefix(s, "0x") || __qs_strings.HasPrefix(s, "0X") {
            base = 16
            s = s[2:]
        }
        v, err := __qs_strconv.ParseUint(s, base, 32)
        if err != nil {
            return 0, false
        }
        return uint32(v), true
    }

    func __qs_rt_init() {
        if raw := __qs_os.Getenv("QS_MUTANT"); raw != "" {
            for _, part := range __qs_strings.Split(raw, ";") {
                k, v, ok := __qs_strings.Cut(part, ":")
                if !ok {
                    continue
                }
                site, ok1 := __qs_rt_parse_u32(k)
                variant, ok2 := __qs_rt_parse_u32(v)
                if ok1 && ok2 && variant <= 0x7fffffff {
                    __qs_rt_entries = append(__qs_rt_entries, __qs_rt_entry{
                        site: site, variant: int32(variant),
                    })
                }
            }
            __qs_sort.SliceStable(__qs_rt_entries, func(i, j int) bool {
                return __qs_rt_entries[i].site < __qs_rt_entries[j].site
            })
            __qs_rt_has_act = len(__qs_rt_entries) > 0
        }
        __qs_rt_rec_path = __qs_os.Getenv("QS_RECORD_SITES")
    }

    func __qs_rt_active(site uint32, slot uint32) int32 {
        __qs_rt_once.Do(__qs_rt_init)
        if __qs_rt_rec_path != "" && __qs_rt_seen[slot].Load() != 2 {
            if __qs_rt_seen[slot].CompareAndSwap(0, 1) {
                __qs_rt_record(site)
                __qs_rt_seen[slot].Store(2)
            }
        }
        if !__qs_rt_has_act {
            return -1
        }
        if len(__qs_rt_entries) == 1 {
            if __qs_rt_entries[0].site == site {
                return __qs_rt_entries[0].variant
            }
            return -1
        }
        i := __qs_sort.Search(len(__qs_rt_entries), func(i int) bool {
            return __qs_rt_entries[i].site >= site
        })
        if i < len(__qs_rt_entries) && __qs_rt_entries[i].site == site {
            return __qs_rt_entries[i].variant
        }
        return -1
    }

    func __qs_rt_fatal(msg string) {
        _, _ = __qs_os.Stderr.WriteString("__qs_rt_fatal: " + msg + "\n")
        __qs_os.Exit(99)
    }

    func __qs_rt_record(site uint32) {
        f, err := __qs_os.OpenFile(__qs_rt_rec_path, __qs_os.O_WRONLY|__qs_os.O_APPEND, 0)
        if err != nil {
            __qs_rt_fatal("open " + __qs_rt_rec_path + ": " + err.Error())
        }
        line := __qs_strconv.FormatUint(uint64(site), 10) + "\n"
        _, werr := f.WriteString(line)
        cerr := f.Close()
        if werr != nil {
            __qs_rt_fatal("write " + __qs_rt_rec_path + ": " + werr.Error())
        }
        if cerr != nil {
            __qs_rt_fatal("close " + __qs_rt_rec_path + ": " + cerr.Error())
        }
    }

Concrete `qs-go-helper` JSON RPC examples (`rel_path` is workspace-relative from the managed project root; all byte offsets are UTF-8 half-open `[start, end)` intervals on physical raw bytes where `src[body_start_byte] == '{'` and `src[body_end_byte - 1] == '}'`; for the exact tab-indented `calc.go` in Concrete Steps, `fn_start_byte` is `15`, `body_start_byte` is `42`, and `fn_end_byte`/`body_end_byte` are `85`):

    // scan Request (stdin)
    {
      "cmd": "scan",
      "workspace_root": "/abs/worker/root",
      "include_generated": false,
      "packages": [
        {
          "import_path": "example.com/smoke",
          "dir": "/abs/worker/root",
          "go_files": ["calc.go", "rescue.go"],
          "cgo_files": [],
          "test_files": ["calc_test.go"]
        }
      ]
    }

    // scan Response (stdout)
    {
      "ok": true,
      "functions": [
        {
          "package": "example.com/smoke",
          "rel_path": "calc.go",
          "fqn": "example.com/smoke::Clamp",
          "fn_start_byte": 15,
          "fn_end_byte": 85,
          "body_start_byte": 42,
          "body_end_byte": 85,
          "start_line": 3,
          "end_line": 8,
          "void": false,
          "var_init_reachable": false,
          "returns": [{"type_src": "int", "kind": "signed_int", "named": false}]
        }
      ],
      "dropped": [
        {"path": "rescue.go", "fqn": "example.com/smoke::rescue", "reason": "direct recover() depends on call frame depth"}
      ],
      "test_lines": {"calc_test.go": [[1, 14]]},
      "package_symbols": {"example.com/smoke": ["Clamp", "rescue", "TestClamp"]},
      "shadowed_predeclared": {}
    }

    // render-file-schema Request (stdin)
    {
      "cmd": "render-file-schema",
      "workspace_root": "/abs/worker/root",
      "rel_path": "calc.go",
      "clean_sha256": "<sha256-of-calc.go>",
      "package_shadowed_predeclared": [],
      "package_symbols": ["Clamp", "rescue", "TestClamp"],
      "sites": [
        {
          "site_id": 439041101,
          "slot": 0,
          "fqn": "example.com/smoke::Clamp",
          "body_start_byte": 42,
          "body_end_byte": 85,
          "identity_variant": 1,
          "variants": [
            {"index": 0, "mutant_id": "a1b2c3d4e5f60718", "kind": "edited", "body": "{\n\tif x > max {\n\t\treturn 5\n\t}\n\treturn x\n}"}
          ]
        }
      ]
    }

    // render-file-schema Valid Response (stdout)
    {
      "ok": true,
      "patched_source": "...",
      "rejected_variants": [],
      "needs_physical_compile_check": [],
      "applied_sites": [
        {
          "site_id": 439041101,
          "prologue_start": 43,
          "prologue_end": 128,
          "variants": [
            {"index": 0, "mutant_id": "a1b2c3d4e5f60718", "call_start": 88, "call_end": 121, "helper_start": 172, "helper_end": 265}
          ]
        }
      ]
    }

    // Separate rejection example (when an edited body introduces bare recover() or reserved collision)
    {
      "ok": true,
      "patched_source": "...",
      "rejected_variants": [
        {"site_id": 439041101, "variant": 0, "mutant_id": "b2c3d4e5f6071829", "reason": "edited body calls bare recover() directly"}
      ],
      "needs_physical_compile_check": [],
      "applied_sites": []
    }

## Interfaces and Dependencies

No new Rust crate dependencies are added to `Cargo.toml`. Modify `Cargo.toml` only to: (1) set `default-run = "cargo-quicksilver"` in `[package]`, (2) add `"src/**/*.go"` to `[package].include` (Milestone 1), and (3) add a second `[[bin]]` table `name = "quicksilver"`, `path = "src/bin/quicksilver.rs"` (Milestone 2). No third-party Go modules are added; `src/lang/go/helper.go` uses exclusively Go standard library packages and requires Go 1.21+ at runtime when targeting Go projects.

In `src/lang/mod.rs` (Milestone 1 exposes only `pub mod go;`; Milestone 2 adds the shared types):

    pub const GO_SCHEMA_EPOCH: u32 = 1;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Language {
        #[default]
        Rust,
        Go,
    }

    impl Language {
        pub fn uses_mbx(self) -> bool {
            matches!(self, Language::Rust)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum GoWorkspaceMode {
        #[default]
        Module,
        Work,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GoConfig {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub tags: Vec<String>,
        #[serde(default)]
        pub race: bool,
        #[serde(default)]
        pub short: bool,
        #[serde(default)]
        pub include_generated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mod_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bin_target: Option<String>,
    }

    /// Canonical secret-free Go build/test provenance pinned across map,
    /// state, baseline, staged binaries, reports, and built-in resume.
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GoProvenance {
        pub schema_epoch: u32,
        pub workspace_mode: GoWorkspaceMode,
        pub workspace_key: String,
        pub prefix: String,
        pub commit: String,
        pub go_version: String,
        pub goos: String,
        pub goarch: String,
        pub cgo_enabled: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub tags: Vec<String>,
        #[serde(default)]
        pub race: bool,
        #[serde(default)]
        pub short: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mod_mode: Option<String>,
        #[serde(default)]
        pub include_generated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bin_target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub goexperiment: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub gorace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub goflags_digest: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub build_env_digest: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub test_env_digest: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub mutation_packages: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub test_packages: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub extra_tests: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub skip_tests: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GoRuntimeTarget {
        pub import_path: String,
        pub generated_rel_path: String,
    }

    pub fn detect_language(
        project_root: &Path,
        cli_lang: Option<Language>,
        file_lang: Option<Language>,
    ) -> Result<Language>;

In `src/exec/process.rs` (Milestone 2):

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum TestExecKind {
        #[default]
        RustLibtest,
        GoTest {
            short: bool,
            race: bool,
        },
    }

    #[derive(Debug, Clone, Default)]
    pub struct GoFrameEvidence {
        pub saw_run: bool,
        pub saw_pass: bool,
        pub saw_fail: bool,
        pub saw_skip: bool,
        pub saw_qs_fatal: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum GoTestOutcome {
        Passed,
        Failed,
        Crash { code: Option<i32>, signal: Option<i32> },
        Skipped,
        HarnessFault { reason: String },
        Timeout,
    }

    pub fn classify_go_attempt(
        status: ExitStatus,
        evidence: &GoFrameEvidence,
    ) -> GoTestOutcome;

In `src/lang/go/schema.rs` (Milestone 1):

    pub enum SnapshotEntry {
        Tracked(Vec<u8>),
        GeneratedAbsent,
    }

    pub struct WorkerSnapshot {
        worker: PathBuf,
        entries: BTreeMap<PathBuf, SnapshotEntry>,
        kept_for_tests: bool,
    }

    impl WorkerSnapshot {
        pub fn restore(&mut self) -> Result<()>;
        pub fn keep_for_tests(&mut self);
    }

In `src/lang/go/helper.rs` (Milestone 1):

    pub struct GoHelper {
        binary: PathBuf,
    }

    impl GoHelper {
        pub fn ensure(session_dir: &Path, env: &ResolvedGoEnv) -> Result<Self>;
        pub fn scan(&self, req: &ScanRequest) -> Result<ScanResponse>;
        pub fn catalog_tests(&self, req: &CatalogTestsRequest) -> Result<CatalogTestsResponse>;
        pub fn locate(&self, source: &str, fqn: &str) -> Result<Vec<crate::locate::Located>>;
        pub fn locate_all(&self, source: &str) -> Result<Vec<crate::locate::Located>>;
        pub fn callers(&self, req: &CallersRequest) -> Result<CallersResponse>;
        pub fn render_file_schema(
            &self,
            req: &RenderSchemaRequest,
        ) -> Result<RenderSchemaResponse>;
    }

In `src/lang/go/mod.rs`, expose `helper`, `schema`, `test_run`, and `toolchain` in Milestone 1, adding `baseline` and `build` in Milestone 3 and `discover` in Milestone 4.

Plan created 2026-12-12 based on full codebase inspection at commit `f4e8a0d` and local Go 1.26.8 toolchain verification.

Revision 1 (2026-12-12) after first Oracle architectural review: reordered Milestone 1 into a differential Go helper/schemata/test-runner prototyping spike before touching Rust seams or persisted formats; moved Go worktrees into a separate managed root (`<git common dir>/quicksilver-go/<workspace-key>/`); fixed Go schemata hazards (removed `__qs_v`, excluded bare `recover()`/stack-sensitive/generic-receiver/blank-type-param/`init()`/`func _()`/`//go:linkname`/CGo/`//line`/`//go:embed`-conflicting targets, switched built-ins to result-only zero-arg helpers, upgraded `zz_qs_rt_quicksilver.go` to hygienic aliases + wait-free atomic seen array + close-per-write); switched helper compilation to resolved `<GOROOT>/bin/go` + temp `go.mod` and added `src/**/*.go` to `Cargo.toml`; adopted conservative test-scope recording; and tightened `.agents/PLANS.md` compliance.

Revision 2 (2026-12-12) after second Oracle verification pass: corrected `-test.v=test2json` protocol to stream-parse `0x16`-framed framework records directly (not JSON); replaced `-test.list .` with source-derived test cataloging via `helper.go` + `go/doc.Examples`; added explicit non-confirmable `Skipped` and `HarnessFault` execution outcomes alongside unrecoverable `__qs_os.Exit(99)` recorder errors and `0->1->2` seen states; fixed all two-argument `__qs_rt_active(site, slot)` prologues, zero-arg generic type-param forwarding, Milestone 1 module exports, and positive differential fixtures; fixed AST edge cases (`*Box[U]` pointer/paren peeling, `(recover)()`, `/*line*/`, parameter/type-param reserved-name & predeclared-shadowing hygiene, physical-file sole-import check, reversible post-write `//go:embed` probe); removed `-vet=off` from `go build`, read `GORACE` from process env, neutralized `GO111MODULE=off`, and propagated normalized `GOFLAGS` to children; moved the Go workspace lock outside cleanable worktrees (`quicksilver-go/.locks/<key>.lock`); replaced impossible multi-batch edited persistence with explicit v1 interaction refusal + built-in batch splitting; fixed atomic attempt-dir manifest publication, `map` gate order, and populated-generation null gate; hardened `GoProvenance` with secret-free digests and full scope fields; and corrected RPC examples, `locate_all`, and the `mktemp` non-equivalent `Clamp` smoke fixture.
