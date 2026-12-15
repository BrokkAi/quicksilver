# Recover ordinary Swift methods on conforming types


This living ExecPlan follows `.agents/PLANS.md`.


## Purpose / Big Picture


Issue 46 asks for both Boolean replacements of `Item.isEmpty()` when its body is `{ count == 0 }` and Item conforms to Codable. Adding a protocol or superclass should leave unrelated handwritten methods available for mutation. Swift can also infer a result builder from a protocol requirement. A result builder combines expressions in a body and can change the value of even one expression. Inserting a return can silently turn off that transformation. Use the compiler index to identify ordinary methods safely.


## Progress


- [x] (2026-12-15 21:04Z) Probed Swift 6.4.4 on macOS with an imported builder protocol, separate extension conformance, ordinary helpers and the Codable reproduction.
- [x] (2026-12-15 21:40Z) Assigned the index reader, SwiftPM build support, SwiftSyntax policy, capture and CLI tests to parallel workers.
- [x] (2026-12-15 21:46Z) Connected compiler evidence to discovery, recorded maps, capture and rendering.
- [x] (2026-12-15 21:51Z) Passed native tests, library tests, the first CLI campaign, the existing Swift end-to-end test and the staged-binding test. Reproduced missing witness metadata on an SDK protocol and added a regression.
- [x] (2026-12-15 21:53Z) Verified conservative fallback on an unbuildable package after a successful indexed campaign. Confirmed 297 library tests passed, two ignored, and native capture tests cover conditional branches and constrained extension identities.
- [x] (2026-12-15 21:55Z) Verified the SwiftUI case through the CLI and confirmed that the Cargo package includes helper.swift, index.swift and index.h.
- [x] (2026-12-15 21:57Z) Applied review feedback to list. Share the diff selection predicate between discovery and the build decision, and request the specific production target from SwiftPM.
- [x] (2026-12-15 22:01Z) Passed the changed-line and test-dependency regression cases. Applied second review feedback by deriving the need for a list build from the actual built-in replacements hidden by the guard.
- [x] (2026-12-15 22:03Z) Verified the expanded CLI diff fixture, native Swift tests, formatting, Clippy and library tests. With a broken package, selecting the newly added opaque, empty and custom-return methods alongside an edited free function listed only the free function and produced no build warning.
- [x] (2026-12-15 22:31Z) Reproduced an escaped method name mismatch after review. Used SwiftSyntax's existing name tokens to match the compiler index, including the opening backtick. Removed the indexed rescan from list.
- [x] (2026-12-15 22:34Z) Verified the escaped helpers and escaped imported witness in the CLI campaign. The new native tests also cover collisions at both positions of an escaped name.
- [x] (2026-12-15 22:37Z) Simplified capture and verified the native regression for separate #else branches with proof for either declaration. The Swift CLI and staged-binding tests also passed after the index changes.
- [x] (2026-12-15 22:39Z) Verified edited capture across separate #else branches in the CLI fixture. The library tests passed with two ignored.
- [x] (2026-12-15 22:42Z) Batched the selected targets by index store so each compilation unit is opened once per discovery.
- [x] (2026-12-15 22:45Z) The multi-target regression passed. Review cleared 515dc4f..abea214. Pushed the implementation to origin/master and verified the remote commit with git ls-remote.


## Surprises & Discoveries


An index store contains records for files and units that describe which records belong to a compilation. An incremental build leaves old records on disk. A method can implement a requirement through a conformance declared in another file. The compiler can record that relationship at the extension instead of at the method definition. Joining the records for the current target by the compiler's stable symbol identifier handles that case.

The Swift symbol graph option for skipping protocol implementations still emitted a documented builder witness in a probe. Searching a dumped syntax tree for builder temporaries missed an empty body and caught unrelated nested closures.

The [IndexStore limitations documented by outskirts](https://outskirts.dev/docs/troubleshooting/#known-swift-bugs) include missing relations on two SwiftUI requirements. A Swift 6.4.4 scratch build on this host confirmed the issue for TextFieldStyle. The compiler recorded an implicit ViewBuilder.buildBlock call but only a childOf relation on the method. ButtonStyle.makeBody and imported custom builder requirements with an opaque return, a default implementation or a leading underscore all had the expected overrideOf relation. The reader withholds evidence for the two affected spellings, including when an explicit return already suppresses builder inference.

SwiftPM can normalize a target name such as Fixture-Model to Fixture_Model. Select the compiler module via the target's c99name from swift package describe. IndexStore line numbers are unreliable in CR-only files. The reader accepts CRLF and withholds evidence for bare carriage returns.

On this host both SwiftBuild and the native SwiftPM backend included the test dependency in their default builds. The reported omission did not reproduce on Swift 6.4.4. With an explicit --target both backends still indexed Fixture-Model and skipped the unrelated App product.

For a backtick-escaped method, Swift 6.4.4 IndexStore reports a name without the backticks and a column pointing at the opening backtick. The original byte-prefix check missed both ordinary methods in a Codable probe. After matching compiler names to SwiftSyntax tokens the same probe recovered byte offsets 51 and 87 and left the imported builder witness at 161 excluded.

Two separate conditional blocks can each have an #else branch that defines the same function. The raw context then contains only #else for both functions. Discovery already assigns each of them a distinct qualified name. A separate name and context table for capture lost the distinction, even when the edited body was elsewhere in the same file.


## Decision Log


- Decision: Keep SwiftSyntax in charge of declarations and replacements. Use a native reader of the selected Swift toolchain's libIndexStore to supply ordinary method name offsets for each target and file.
  Rationale: Synthesized members have no handwritten declaration. The compiler can resolve imported requirements in the actual build, including when an explicit return has suppressed result builder inference.
  Date/Author: 2026-12-15, Codex.
- Decision: Use an isolated SwiftPM index for the unmodified build. For list, build only when the current scanner reports potential implicit builder witnesses.
  Rationale: Stale or incomplete index data cannot safely identify ordinary methods. The existing baseline build can produce the index for map and run. A list failure to obtain evidence leaves the previous conservative behavior in place.
  Date/Author: 2026-12-15, Codex.
- Decision: Keep potentially affected witnesses excluded if no unconditional function-scope return is present. Apply evidence only to the same declaration when its body shifts.
  Rationale: A witness relation does not tell us which requirement carries a result builder. An edited body may remove the return that suppressed inference in the original.
  Date/Author: 2026-12-15, Codex.
- Decision: Compile the unmodified baseline in a fresh SwiftPM scratch directory separate from the instrumented build. Resolve current target units by exact path and require one per source even when only some files were selected.
  Rationale: An index can retain older records. Separate scratch space costs dependency build time but avoids relying on timestamps or the layout of incremental caches.
  Date/Author: 2026-12-15, Codex.
- Decision: During list, run swift build --target for each target with a selected method that needs the index. Share the fresh scratch directory within that command invocation.
  Rationale: Applying --in-diff before deciding to build avoids compiler work for unrelated changes. Naming the target explicitly covers libraries referenced only from tests, independent of which products the default build includes.
  Date/Author: 2026-12-15, Codex.
- Decision: Compute replacements before applying the potential-builder guard. Signal the need for a list build only when the guard hides at least one replacement.
  Rationale: An opaque return, an unsupported declaration or a body whose only replacement is identical cannot add a built-in to the listing. Map still needs the index for editable methods without built-ins.
  Date/Author: 2026-12-15, Codex.
- Decision: Use the syntax trees parsed for target discovery for both type collection and method discovery. Return each candidate token's spelling, location and possible replacements to the adapter. Give the index reader the tokens after discovery and apply confirmed matches to the saved results.
  Rationale: The review check-in raised the cost of parsing twice. The reader only needs the symbol name and the possible compiler positions. This keeps the Swift spelling rules in SwiftSyntax and removes the need to reread source files in the index reader or rescan them after an indexed build. Reject a token when multiple definitions can refer to it, including any known witness.
  Date/Author: 2026-12-15, Codex.
- Decision: Use the ordered, qualified function names already assigned by discovery to pair the two scans in edited capture.
  Rationale: A body edit can move offsets without changing the sequence of declarations. Each original token with proof may enable its matching edited candidate. The Rust adapter still reconstructs the entire file and checks every byte outside the mapped bodies.
  Date/Author: 2026-12-15, Codex.
- Decision: Collect syntax results for the selected targets and ask the Swift helper for one inventory per fresh index store. Separate the records and witness checks by exact compiler module name.
  Rationale: A per-target helper invocation opened every unit of the same store for each target. The batch opens each unit once, keeps unrelated targets isolated when one lacks complete evidence and needs no persistent cache.
  Date/Author: 2026-12-15, Codex.


## Outcomes & Retrospective


The design limits behavior changes to Swift and its saved inputs. The CLI fixture recovered both Boolean mutations of Item.isEmpty and ordinary Void methods. Both built-in and edited variants were caught by the test suite. Implicit builder bodies still produced 13 and removing the explicit return on a witness was rejected. Unknown or ambiguous methods retain the existing drop reason. Ordinary non-builder protocol witnesses without an explicit return remain a conservative exclusion.

Validation on macOS with Swift 6.4.4 passed the native Swift helper tests, strict Swift formatting checks, Cargo formatting, Clippy with warnings denied, 297 library tests (two ignored), and the swift, swift_binding and swift_index CLI tests. The two-target fixture confirmed caught mutations in both modules. A separate probe requested valid modules alongside a missing module and a missing file. Both valid modules retained their matches. The Cargo package listing included helper.swift, index.swift and index.h. Linux was not exercised locally.


## Context and Orientation


At 515dc4f the SwiftSyntax visitor in `src/lang/swift/helper.swift` always supplies the default unknown builder context. `src/lang/swift/mod.rs` discovers declarations, creates a map from sites to tests and compiles instrumented originals. `src/lang/swift/test_run.rs` invokes SwiftPM. `src/lang/swift/syntax.rs` compiles and invokes the embedded Swift helper. `src/sitemap.rs` stores SwiftInputs. `src/capture.rs` and `src/lang/swift/capture.rs` rescan the original and edited bodies and require all bytes elsewhere to agree.


## Plan of Work


### Milestone 1. Native evidence


In `src/lang/swift/index.swift` read current Swift compilation units, definitions and protocol implementation or override relationships. Use a small imported C header for the index string type. Test against SwiftPM scratch builds and match source files by absolute path. A missing definition or a witness must never gain permission to bypass the guard.


### Milestone 2. Consistent policy


Pass original UTF-8 name positions through the helper's discover, render and paired scan requests. Persist the positions by target and file alongside type shadows. Check the helper source fingerprint and all map inputs before reuse. Run the native script and capture tests to check changed body lengths and edits that remove an explicit return.


### Milestone 3. CLI coverage


Use SwiftPM's index during the baseline build. Keep listing usable when no index can be read. Exercise local and imported builders, ordinary methods and generated members with tracked Swift fixtures. Ensure a real builder produces 13 for the original and for the instrumented baseline. Document the cost of listing ambiguous methods and remaining exclusions.


## Concrete Steps


From the repository root with the pinned Rust toolchain and Swift 6 host libraries, run

    scripts/test-swift-helper.sh
    cargo fmt --all --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked --lib
    cargo test --locked --test swift --test swift_binding --test swift_index
    cargo package --allow-dirty --locked --list

Check that the Swift reader and header are in the package. Use the default Cargo setup and leave the Rust build cache configuration unchanged.


## Validation and Acceptance


From a committed Swift package containing the reproduction, `quicksilver --lang swift list` should print two Boolean choices for isEmpty. Map and run must agree with list. A Void helper should be instrumented. For a real builder, skip implicit bodies and reject edits that remove the explicit return which made the mapped method safe. Missing or ambiguous evidence must preserve the original reason. Keep explicit attributes and generated members subject to the existing exclusions.


## Idempotence and Recovery


Use new temporary fixtures and isolated scratch builds. Never infer an ordinary method from a missing record alone. On an unavailable index return to the syntax policy. Rebuild a stale Swift map with quicksilver map after the embedded helper changes.


## Artifacts and Notes


In the initial probe, both Item.isEmpty and a Void helper had only the parent relation on their definitions. An imported requirement had an override relation before and after removing its explicit return. These probes used the macOS Swift 6.4.4 toolchain.


## Interfaces and Dependencies


The Swift function `ordinaryMethods(library:store:targets:)` returns results in target order. Each target has one array of byte offsets per input file or a null result for missing or ambiguous evidence. The Rust adapter checks the offsets against the candidate tokens before using any matches. SwiftInputs stores `ordinary_methods[target][path]` with an empty default. The Swift helper applies `BuilderContext.provenNotBuilder` to the matched declaration only.

Revision 1, 2026-12-15. Recorded the design, prototype evidence and validation before integration.

Revision 2, 2026-12-15. Recorded the integrated design, standalone SwiftPM probes and the SDK regression discovered during verification.

Revision 3, 2026-12-15. Recorded the scope of indexed list builds after review and the expanded CLI fixture for changed-line selection and test-only dependencies.

Revision 4, 2026-12-15. Narrowed list builds to changes that can affect the output. Kept the map's broader set of editable sites.

Revision 5, 2026-12-15. Moved name matching onto the tokens from discovery to support escaped identifiers without another parse.

Revision 6, 2026-12-15. Reused the qualified names from discovery during edited capture to distinguish methods in separate fallback branches.

Revision 7, 2026-12-15. Shared the unit inventory across targets within a single discovery and added a second indexed production module to the CLI fixture.

Revision 8, 2026-12-15. Recorded final validation and verified publication of the reviewed implementation.
