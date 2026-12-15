import Foundation
import SwiftParser
import SwiftSyntax

func check(_ condition: @autoclosure () -> Bool, _ message: String) {
  guard condition() else { fatalError(message) }
}
func request(
  _ cmd: String, _ source: String = "", sources: [String]? = nil,
  arms: [Arm]? = nil, shadows: ShadowInfo? = nil, version: Int = 1, indices: [Int]? = nil,
  ordinary: [[Int]]? = nil
) -> Request {
  Request(
    version: version, cmd: cmd, source: source, arms: arms, sources: sources, shadows: shadows,
    indices: indices ?? (cmd == "discover" ? sources.map { Array($0.indices) } : nil),
    ordinary: ordinary)
}
func json(_ value: Any) throws -> Data {
  try JSONSerialization.data(withJSONObject: value, options: [.sortedKeys, .fragmentsAllowed])
}
func decoded<T: Decodable>(_ value: Any, as: T.Type) throws -> T {
  let decoder = JSONDecoder()
  decoder.keyDecodingStrategy = .convertFromSnakeCase
  return try decoder.decode(T.self, from: json(value))
}

@main
struct NativeTests {
  static func main() throws {
    let source = """
      import Foundation
      @resultBuilder struct SumBuilder {
        static func buildBlock(_ xs: Int...) -> Int { xs.reduce(10, +) }
      }
      protocol BuilderProtocol { @SumBuilder func built() -> Int }
      struct Builder: BuilderProtocol { func built() -> Int { 1; 2 } }
      struct Model: Codable {
        var n: Int
        func encode(to encoder: Encoder) throws { var c = encoder.singleValueContainer(); try c.encode(n) }
        func ordinary() -> Int { n }
        func explicit() -> Int { return n }
      }
      func free(_ x: Int) -> Int { x + 1 }
      precondition(Builder().built() == 13)
      let expected = ProcessInfo.processInfo.environment["QS_MUTANT"] == "variant" ? 7 : 3
      precondition(free(2) == expected)
      """
    let sibling = "struct Outer<Int> { struct Inner { let value: Int } }"
    let extensionSource = "extension Outer.Inner { func valueCopy() -> Int { value } }"
    let sources = [source, sibling, extensionSource]
    let result = try run(request("discover", sources: sources)) as! [String: Any]
    let shadows = try decoded(result["shadows"]!, as: ShadowInfo.self)
    let batches = result["functions"] as! [[Any]]
    let rescans = try run(request("scanBatch", sources: sources, shadows: shadows))
    let rescanData = try json(rescans)
    let discoveryData = try json(batches)
    check(rescanData == discoveryData, "scanBatch differs from discovery")
    check(batches.count == sources.count, "one result per source")
    for (index, item) in sources.enumerated() {
      let individual = try run(request("scan", item, shadows: shadows))
      let individualData = try json(individual)
      let batchData = try json(batches[index])
      check(individualData == batchData, "batched scan differs from single scan")
    }
    // An unselected generated file still contributes shadows but must not yield
    // function scans. Validate ordering and index bounds at the protocol boundary.
    let selectionSources = [
      "struct Int {}\nfunc ignored() -> Int { Int() }", "func selected() -> Int { Int() }",
    ]
    let selected =
      try run(request("discover", sources: selectionSources, indices: [1])) as! [String: Any]
    let selectedFunctions = selected["functions"] as! [[Any]]
    check(selectedFunctions.count == 1, "discover should scan only requested indices")
    let only = try decoded(selectedFunctions[0], as: [Function].self)
    check(
      only.count == 1 && only[0].name.contains("selected(") && only[0].replacements.isEmpty,
      "excluded file must affect whole-target shadows but not produce scans")
    for invalid in [[-1], [2], [0, 0], [1, 0]] {
      do {
        _ = try run(request("discover", sources: selectionSources, indices: invalid))
        fatalError("accepted invalid discovery indices \(invalid)")
      } catch {}
    }
    let emptySelection =
      try run(request("discover", sources: selectionSources, indices: [])) as! [String: Any]
    check((emptySelection["functions"] as! [[Any]]).isEmpty, "empty selection must not scan files")
    let functions = try decoded(batches[0], as: [Function].self)
    func find(_ name: String) -> Function {
      guard let function = functions.first(where: { $0.name.contains(name) }) else {
        fatalError("missing \(name)")
      }
      return function
    }
    let guardReason = "potential implicit result builder witness"
    check(
      find("Builder.built(").dropped == guardReason && find("Builder.built(").needsIndex,
      "builder witness must need an index")
    check(
      !find("free(").needsIndex && !find("Model.explicit(").needsIndex,
      "ordinary eligible functions must not need an index")
    check(!only[0].needsIndex, "ordinary selected function must not need an index")
    check(
      batches.flatMap { $0 }.allSatisfy { ($0 as! [String: Any])["needs_index"] is Bool },
      "every wire function must encode needs_index as a Boolean")
    let locationSource = "struct S: P { func f() -> Bool { true } }\nlet line = #line"
    let locationFunctions = try decoded(run(request("scan", locationSource)), as: [Function].self)
    check(
      locationFunctions.count == 1 && locationFunctions[0].dropped == "file contains #line"
        && !locationFunctions[0].needsIndex, "file location exclusion must override indexing")
    let otherDrops = try decoded(
      run(request("scan", "struct S: P { @Custom func f() -> Bool { true } }")), as: [Function].self
    )
    check(
      otherDrops.count == 1 && otherDrops[0].dropped == "unsupported function attribute"
        && !otherDrops[0].needsIndex, "other eligibility exclusions must not need an index")
    check(
      find("Model.encode(").dropped == guardReason,
      "issue #46 must retain existing conservative exclusion")
    check(
      find("Model.ordinary(").dropped == guardReason,
      "ordinary conforming method must stay excluded")
    check(find("Model.explicit(").dropped == nil, "explicit return remains eligible")
    let generic = try decoded(batches[2], as: [Function].self)
    check(
      generic.count == 1 && generic[0].replacements.isEmpty,
      "cross-file generic shadow must be retained")
    let eligible = find("free(")
    let rendered =
      try run(
        request(
          "render", source,
          arms: [Arm(key: eligible.bodyStartByte, site: 42, variants: [["variant", "{ 7 }"]])],
          shadows: shadows)) as! String
    check(rendered.contains("__QuicksilverRuntime.site_"), "eligible function must render")
    check(rendered.contains("return 7"), "implicit return must be preserved")
    do {
      _ = try run(
        request(
          "render", source,
          arms: [Arm(key: find("Model.encode(").bodyStartByte, site: 42, variants: [])],
          shadows: shadows))
      fatalError("render accepted a dropped body")
    } catch {}
    let edited = source.replacingOccurrences(
      of: "func explicit() -> Int { return n }", with: "func explicit() -> Int { n }")
    let rescanned = try decoded(run(request("scan", edited, shadows: shadows)), as: [Function].self)
    check(
      rescanned.first(where: { $0.name.contains("Model.explicit(") })?.dropped == guardReason,
      "capture rescan must apply the same policy")
    do {
      _ = try run(request("scan", source, version: 2))
      fatalError("accepted unknown protocol")
    } catch {}

    // The supplied offsets are compiler-index evidence for names in the original source.
    // Non-ASCII text ahead of declarations makes byte-vs-character offsets observable.
    let prefix = String(repeating: " ", count: 300)
    let policySource = """
      // 🧪
      @resultBuilder struct BBuilder {
        static func buildBlock(_ xs: Int...) -> Int { xs.reduce(10, +) }
      }
      protocol B { @BBuilder func built() -> Int; @BBuilder func witness() -> Int }
      struct C: B {
        func pad() -> Int { return 1\(prefix) }
        func flag() -> Bool { true }
        func noop() { print(1) }
        func built() -> Int { 1; 2 }
        func explicit() -> Int { return 3 }
        func witness() -> Int { return 3 }
      }
      precondition(C().built() == 13 && C().witness() == 3 && C().explicit() == 3)
      """
    func nameOffset(_ text: String, _ name: String) -> Int {
      let range = text.range(of: "func " + name + "(", options: .backwards)!
      return text[..<range.lowerBound].utf8.count + "func ".utf8.count
    }
    let candidateSource = """
      struct S: P {
        func opaque() -> some View { value }
        func custom() -> Custom { value }
        func empty() {}
        func active() { print(1) }
        func boolean() -> Bool { true }
        func throwing(_ f: () throws -> Bool) rethrows -> Bool { try f() }
        @Custom func attributed() -> Bool { true }
      }
      """
    let candidateShadows = targetShadows([candidateSource])
    let candidates = try decoded(
      run(request("scan", candidateSource, shadows: candidateShadows)), as: [Function].self)
    func candidate(_ name: String) -> Function {
      candidates.first { $0.name.contains("." + name + "(") }!
    }
    for name in ["opaque", "custom", "empty", "throwing"] {
      let function = candidate(name)
      check(
        function.dropped == guardReason && !function.needsIndex && function.replacements.isEmpty,
        "guarded \(name) has no hidden built-in mutants")
    }
    for name in ["active", "boolean"] {
      let function = candidate(name)
      check(
        function.dropped == guardReason && function.needsIndex && function.replacements.isEmpty,
        "guarded \(name) hides at least one built-in mutant")
    }
    check(
      candidate("attributed").dropped == "unsupported function attribute"
        && !candidate("attributed").needsIndex,
      "earlier exclusion must retain precedence")
    let broken = try decoded(
      run(request("scan", "struct S: P { func f() -> Bool { let = } }")), as: [Function].self)
    check(
      broken.count == 1 && broken[0].dropped == "invalid syntax" && !broken[0].needsIndex,
      "syntax failure must override the builder guard")
    let customProof = [nameOffset(candidateSource, "custom")]
    let provenCustom = try decoded(
      run(request("scan", candidateSource, shadows: candidateShadows, ordinary: [customProof])),
      as: [Function].self)
    let custom = provenCustom.first { $0.name.contains(".custom(") }!
    check(
      custom.dropped == nil && !custom.needsIndex && custom.replacements.isEmpty,
      "proven ordinary custom-return method remains mappable without built-ins")
    let customRendered =
      try run(
        request(
          "render", candidateSource, arms: [Arm(key: custom.bodyStartByte, site: 15, variants: [])],
          shadows: candidateShadows, ordinary: [customProof])) as! String
    check(
      customRendered.contains("__QuicksilverRuntime.site_\(custom.bodyStartByte)"),
      "ordinary zero-mutant method must remain renderable")
    let customCapture = try decoded(
      run(
        request(
          "scanBatch", sources: [candidateSource, candidateSource], shadows: candidateShadows,
          ordinary: [customProof])), as: [[Function]].self)
    check(
      customCapture[1].first { $0.name.contains(".custom(") }?.dropped == nil,
      "ordinary zero-mutant method must remain capturable")
    // Candidate coordinates are SwiftSyntax token positions, in UTF-8 bytes.
    let tokenSource = """
      // 🧪
      struct Names: Proto {
        func /* 🧪 */ `repeat`() -> Bool { true }
        func explicit() -> Bool { return true }
        func custom() -> Custom { value }
        func _body(configuration: Int) -> Bool { true }
        func `_apply`(to: Int) -> Bool { return true }
        func _body(other: Int) -> Bool { true }
        @Custom func excluded() -> Bool { true }
      }
      """
    let tokenFunctions = try decoded(run(request("scan", tokenSource)), as: [Function].self)
    func tokenFunction(_ name: String) -> Function {
      tokenFunctions.first { $0.name.contains(name) }!
    }
    let escapedCandidate = tokenFunction("`repeat`(").candidate!
    let tokenRange = tokenSource.range(of: "`repeat`")!
    let tokenOffset = tokenSource[..<tokenRange.lowerBound].utf8.count
    let tokenPrefix = tokenSource[..<tokenRange.lowerBound]
    let expectedLine = tokenPrefix.utf8.filter { $0 == 10 }.count + 1
    let expectedColumn = tokenPrefix.utf8.reversed().prefix { $0 != 10 }.count + 1
    check(
      escapedCandidate.name == "repeat" && escapedCandidate.escaped
        && escapedCandidate.offset == tokenOffset && escapedCandidate.line == expectedLine
        && escapedCandidate.column == expectedColumn
        && escapedCandidate.replacements == ["{ return false }"],
      "escaped candidate must use the opening backtick and UTF-8 coordinates")
    let startRow = IndexMethodRow(
      name: "repeat()", line: escapedCandidate.line,
      column: escapedCandidate.column, eligible: true)
    let insideRow = IndexMethodRow(
      name: "repeat()", line: escapedCandidate.line,
      column: escapedCandidate.column + 1, eligible: true)
    let witnessRow = IndexMethodRow(
      name: "repeat()", line: escapedCandidate.line,
      column: escapedCandidate.column + 1, eligible: false)
    check(
      matchIndexCandidates([escapedCandidate], rows: [startRow]) == [tokenOffset],
      "index may report an escaped name at the opening backtick")
    check(
      matchIndexCandidates([escapedCandidate], rows: [insideRow]) == [tokenOffset],
      "index may report an escaped name just inside the backtick")
    check(
      matchIndexCandidates([escapedCandidate], rows: [startRow, witnessRow]).isEmpty,
      "colliding witness rows must invalidate otherwise eligible evidence")
    check(
      matchIndexCandidates([escapedCandidate, escapedCandidate], rows: [startRow]).isEmpty,
      "duplicate candidates must fail closed")
    let wrongName = IndexMethodRow(
      name: "other()", line: escapedCandidate.line,
      column: escapedCandidate.column, eligible: true)
    check(
      matchIndexCandidates([escapedCandidate], rows: [wrongName]).isEmpty,
      "a position collision with another method must not match")
    let normalizedCandidate = IndexCandidate(
      name: "é", line: 1, column: 1, offset: 0,
      escaped: false, replacements: [])
    let normalizedRow = IndexMethodRow(name: "e\u{301}()", line: 1, column: 1, eligible: true)
    check(
      matchIndexCandidates([normalizedCandidate], rows: [normalizedRow]).isEmpty,
      "index method names must match byte-for-byte")
    let explicitCandidate = tokenFunction(".explicit(").candidate!
    check(
      !explicitCandidate.escaped && explicitCandidate.replacements == ["{ return false }"],
      "ordinary candidate must include explicit return and equivalent filtering")
    check(
      tokenFunction(".custom(").candidate?.replacements == [],
      "custom return candidates remain available for edited-only mapping")
    check(
      tokenFunction("._body(configuration:").candidate == nil
        && !tokenFunction("._body(configuration:").needsIndex,
      "SwiftUI _body witness hole must not produce a candidate")
    check(
      tokenFunction(".`_apply`(to:").candidate == nil,
      "escaped explicit-return SwiftUI _apply witness hole must not produce a candidate")
    check(
      tokenFunction("._body(other:").candidate != nil,
      "different _body argument labels must remain candidates")
    check(
      tokenFunction(".excluded(").candidate == nil,
      "independently excluded attributes must not produce candidates")
    check(
      locationFunctions[0].candidate == nil && broken[0].candidate == nil,
      "location and invalid syntax exclusions must clear candidates")
    let bareCR = "struct R: P {\rfunc f() -> Bool { true }\r}"
    let bareCRFunctions = try decoded(run(request("scan", bareCR)), as: [Function].self)
    check(
      bareCRFunctions.count == 1 && bareCRFunctions[0].candidate == nil
        && !bareCRFunctions[0].needsIndex, "bare CR source cannot safely match index locations")
    let crlf = "struct R: P {\r\nfunc f() -> Bool { true }\r\n}"
    let crlfFunctions = try decoded(run(request("scan", crlf)), as: [Function].self)
    check(
      crlfFunctions.count == 1 && crlfFunctions[0].candidate?.line == 2
        && crlfFunctions[0].candidate?.column == 6,
      "CRLF source must preserve UTF-8 candidate locations")
    let freeFunction = try decoded(
      run(request("scan", "func free() -> Bool { true }")), as: [Function].self)
    check(
      freeFunction.count == 1 && freeFunction[0].candidate == nil,
      "free functions must not request index evidence")
    let flagOffset = nameOffset(policySource, "flag")
    let voidOffset = nameOffset(policySource, "noop")
    let explicitOffset = nameOffset(policySource, "explicit")
    let proof = [flagOffset, voidOffset, explicitOffset]
    let policyShadows = targetShadows([policySource])
    let withProof = try decoded(
      run(request("scan", policySource, shadows: policyShadows, ordinary: [proof])),
      as: [Function].self)
    func get(_ functions: [Function], _ name: String) -> Function {
      functions.first { $0.name.contains("." + name + "(") }!
    }
    check(
      get(withProof, "flag").dropped == nil && !get(withProof, "flag").needsIndex,
      "proven Bool helper must not need an index")
    check(get(withProof, "noop").dropped == nil, "proven Void helper was dropped")
    check(get(withProof, "built").dropped == guardReason, "builder should remain excluded")
    let withoutProof = try decoded(
      run(request("scan", policySource, shadows: policyShadows)), as: [Function].self)
    check(get(withoutProof, "flag").dropped == guardReason, "missing evidence must be conservative")
    let wrongOffset = try decoded(
      run(request("scan", policySource, shadows: policyShadows, ordinary: [[flagOffset - 1]])),
      as: [Function].self)
    check(get(wrongOffset, "flag").dropped == guardReason, "non-exact evidence must be ignored")
    let policyDiscover =
      try run(request("discover", sources: [policySource, sibling], ordinary: [proof, []]))
      as! [String: Any]
    let discoveredPolicy = try decoded(
      (policyDiscover["functions"] as! [[Any]])[0], as: [Function].self)
    check(
      get(discoveredPolicy, "flag").dropped == nil
        && get(discoveredPolicy, "built").dropped == guardReason
        && get(discoveredPolicy, "built").needsIndex, "discovery proof alignment")
    let flagBody = get(withProof, "flag").bodyStartByte
    let flagRender =
      try run(
        request(
          "render", policySource,
          arms: [Arm(key: flagBody, site: 9, variants: [["flag", "{ false }"]])],
          shadows: policyShadows, ordinary: [proof])) as! String
    check(flagRender.contains("__QuicksilverRuntime.site_\(flagBody)"), "proven helper must render")
    do {
      _ = try run(
        request(
          "render", policySource, arms: [Arm(key: flagBody, site: 9, variants: [])],
          shadows: policyShadows))
      fatalError("render must reject the helper without proof")
    } catch {}
    let shift = nameOffset(policySource, "built") - flagOffset
    check(shift > 0 && shift < prefix.utf8.count, "collision fixture padding")
    let shifted = policySource.replacingOccurrences(
      of: prefix, with: String(repeating: " ", count: prefix.count - shift)
    )
    .replacingOccurrences(
      of: "func explicit() -> Int { return 3 }", with: "func explicit() -> Int { 3 }"
    )
    .replacingOccurrences(
      of: "func witness() -> Int { return 3 }", with: "func witness() -> Int { 3 }")
    check(
      nameOffset(shifted, "built") == flagOffset, "fixture must collide with prior proof offset")
    let capture = try decoded(
      run(
        request(
          "scanBatch", sources: [policySource, shifted], shadows: policyShadows, ordinary: [proof])),
      as: [[Function]].self)
    check(
      get(capture[1], "flag").dropped == nil && get(capture[1], "noop").dropped == nil,
      "shifted proofs must follow unique identities")
    check(
      get(capture[1], "flag").replacements == ["{ return false }"],
      "transferred proof must restore the edited candidate replacements")
    check(
      get(capture[1], "built").dropped == guardReason, "colliding offset must not certify a builder"
    )
    check(
      get(capture[1], "explicit").dropped == nil,
      "proven ordinary method must retain evidence after removing an explicit return")
    check(
      get(capture[1], "witness").dropped == guardReason,
      "unproven witness must be excluded after removing an explicit return")
    let conditional = """
      struct D: Codable {
      #if A
      func same() -> Bool { true }
      #else
      func same() -> Bool { false }
      #endif
      }
      """
    let conditionalShadows = targetShadows([conditional])
    let conditionalProof = nameOffset(conditional, "same")  // Last occurrence: #else.
    let conditionalEdit = conditional.replacingOccurrences(of: "{ true }", with: "{ 1 == 1 }")
    let conditionalScans = try decoded(
      run(
        request(
          "scanBatch", sources: [conditional, conditional, conditionalEdit],
          shadows: conditionalShadows, ordinary: [[conditionalProof]])), as: [[Function]].self)
    for scan in conditionalScans {
      let first = scan.first { $0.name.contains("[#if A]") }!
      let second = scan.first { $0.name.contains("[#else]") }!
      check(first.dropped == guardReason, "unproven conditional branch must remain excluded")
      check(second.dropped == nil, "proven branch must survive unchanged and shifted edits")
    }

    // Ordered, disambiguated names let an unchanged same-context declaration
    // retain proof for its exact occurrence.
    let duplicate = """
      struct D: Codable {
      #if A
      func same() -> Bool { true }
      #endif
      #if A
      func same() -> Bool { false }
      #endif
      }
      """
    let duplicateShadows = targetShadows([duplicate])
    let duplicateProof = nameOffset(duplicate, "same")
    let duplicates = try decoded(
      run(
        request(
          "scanBatch", sources: [duplicate, duplicate],
          shadows: duplicateShadows, ordinary: [[duplicateProof]])), as: [[Function]].self)
    check(
      duplicates[1].count == 2 && duplicates[1][0].dropped == guardReason
        && duplicates[1][1].dropped == nil,
      "unchanged same-context declarations must retain only the proven occurrence")

    let separateElse = """
      struct Platforms: Codable {
      #if os(macOS)
      func macOnly() -> Bool { true }
      #else
      func shared() -> Bool { false }
      #endif
      #if os(Linux)
      func linuxOnly() -> Bool { true }
      #else
      func shared() -> Bool { true }
      #endif
      }
      """
    let platformShadows = targetShadows([separateElse])
    let secondElseProof = nameOffset(separateElse, "shared")
    let firstElseRange = separateElse.range(of: "func shared(")!
    let firstElseProof = separateElse[..<firstElseRange.lowerBound].utf8.count + "func ".utf8.count
    let shiftedElse = separateElse.replacingOccurrences(
      of: "func macOnly() -> Bool { true }", with: "func macOnly() -> Bool { 1 == 1 }")
    let changedBoundary = separateElse.replacingOccurrences(
      of: "#else\nfunc shared() -> Bool { true }",
      with: "#elseif os(iOS)\nfunc shared() -> Bool { true }")
    let platformScans = try decoded(
      run(
        request(
          "scanBatch", sources: [separateElse, separateElse, shiftedElse, changedBoundary],
          shadows: platformShadows, ordinary: [[secondElseProof]])), as: [[Function]].self)
    for scan in platformScans[1...2] {
      let shared = scan.filter { $0.name.contains(".shared(") }
      check(
        shared.count == 2 && shared[0].dropped == guardReason && shared[1].dropped == nil,
        "separate #else contexts must preserve only the ordered proven occurrence")
    }
    let changedShared = platformScans[3].filter { $0.name.contains(".shared(") }
    check(
      changedShared.count == 2 && changedShared.allSatisfy { $0.dropped == guardReason },
      "changed branch names must not transfer proof")
    let firstProofScans = try decoded(
      run(
        request(
          "scanBatch", sources: [separateElse, shiftedElse], shadows: platformShadows,
          ordinary: [[firstElseProof]])), as: [[Function]].self)
    let firstProofShared = firstProofScans[1].filter { $0.name.contains(".shared(") }
    check(
      firstProofShared[0].dropped == nil && firstProofShared[1].dropped == guardReason,
      "proof for the first branch must not leak into the second")
    let malformedEdit = separateElse.replacingOccurrences(
      of: "func shared() -> Bool { true }", with: "func shared() -> Bool { let = }")
    let malformedScans = try decoded(
      run(
        request(
          "scanBatch", sources: [separateElse, malformedEdit], shadows: platformShadows,
          ordinary: [[secondElseProof]])), as: [[Function]].self)
    let malformed = malformedScans[1].last { $0.name.contains(".shared(") }!
    check(
      malformed.dropped == "invalid syntax" && malformed.candidate == nil,
      "proof must never recover invalid syntax")
    let locationEdit = separateElse + "\nlet location = #line"
    let locationScans = try decoded(
      run(
        request(
          "scanBatch", sources: [separateElse, locationEdit], shadows: platformShadows,
          ordinary: [[secondElseProof]])), as: [[Function]].self)
    check(
      locationScans[1].allSatisfy { $0.dropped == "file contains #line" && $0.candidate == nil },
      "proof must never recover location exclusions")

    let unique = "struct D: Codable { func same() -> Bool { true } }"
    let ambiguous =
      "struct D: Codable { func same() -> Bool { true }; func same() -> Bool { false } }"
    let uniqueShadows = targetShadows([unique])
    let becameAmbiguous = try decoded(
      run(
        request(
          "scanBatch", sources: [unique, ambiguous], shadows: uniqueShadows,
          ordinary: [[nameOffset(unique, "same")]])), as: [[Function]].self)
    check(
      becameAmbiguous[1].allSatisfy { $0.dropped == guardReason },
      "proof must not transfer when the edit introduces ambiguity")
    let wasAmbiguous = try decoded(
      run(
        request(
          "scanBatch", sources: [ambiguous, unique], shadows: uniqueShadows,
          ordinary: [[nameOffset(ambiguous, "same")]])), as: [[Function]].self)
    check(
      wasAmbiguous[1].allSatisfy { $0.dropped == guardReason },
      "proof must not transfer when the original was ambiguous")

    let constrained = """
      struct Box<T> {}
      extension Box: Codable where T == Int { func value() -> Bool { true } }
      extension Box: Codable where T == String { func value() -> Bool { false } }
      """
    let constrainedShadows = targetShadows([constrained])
    let constrainedProof = nameOffset(constrained, "value")
    let constrainedEdit = constrained.replacingOccurrences(of: "{ true }", with: "{ 1 == 1 }")
    let constrainedScans = try decoded(
      run(
        request(
          "scanBatch", sources: [constrained, constrainedEdit],
          shadows: constrainedShadows, ordinary: [[constrainedProof]])), as: [[Function]].self)
    check(
      constrainedScans[1][0].dropped == guardReason && constrainedScans[1][1].dropped == nil,
      "distinct extension constraints must preserve only the matching proof")
    do {
      _ = try run(request("discover", sources: [policySource, sibling], ordinary: [proof]))
      fatalError("misaligned proof arrays must be rejected")
    } catch {}

    // Exercise the isolated policy directly with hypothetical compiler evidence.
    let parsed = Parser.parse(source: "struct S: Codable { func f() -> Int { 1 } }")
    let collector = Collector(parsed.description, TypeNameFinder(viewMode: .sourceAccurate))
    collector.walk(parsed)
    let function = parsed.statements.first!.item.as(StructDeclSyntax.self)!.memberBlock.members
      .first!
      .decl.as(FunctionDeclSyntax.self)!
    let body = function.body!
    let conservative = eligibility(
      node: function, body: body, typeNames: collector.typeNames, shadowed: [], genericNames: [],
      throughAlias: false, local: false, nearestHasInheritance: true, hasDefiniteReturn: false)
    let informed = eligibility(
      node: function, body: body, typeNames: collector.typeNames, shadowed: [], genericNames: [],
      throughAlias: false, local: false, nearestHasInheritance: true, hasDefiniteReturn: false,
      builderContext: .provenNotBuilder)
    check(
      conservative.reason == guardReason && informed.reason == nil,
      "semantic context must be injectable into policy")

    // The fixture is real Swift, not merely syntactically plausible. Its builder
    // changes 1+2 into 13 and its Codable witness retains the reported shape.
    let tmp = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
    func compileFixture(_ text: String, name: String) throws -> URL {
      let fixture = tmp.appendingPathComponent("\(name).swift")
      let binary = tmp.appendingPathComponent(name)
      try text.write(to: fixture, atomically: true, encoding: .utf8)
      let compiler = Process()
      compiler.executableURL = URL(fileURLWithPath: "/usr/bin/env")
      compiler.arguments = [
        "swiftc", "-module-cache-path", tmp.appendingPathComponent("fixture-cache").path,
        fixture.path, "-o", binary.path,
      ]
      try compiler.run()
      compiler.waitUntilExit()
      check(compiler.terminationStatus == 0, "\(name) fixture failed to compile")
      return binary
    }
    func runFixture(_ binary: URL, mutant: String?) throws {
      let executable = Process()
      executable.executableURL = binary
      var environment = ProcessInfo.processInfo.environment
      environment.removeValue(forKey: "QS_RECORD_SITES")
      environment["QS_MUTANT"] = mutant
      executable.environment = environment
      try executable.run()
      executable.waitUntilExit()
      check(
        executable.terminationStatus == 0,
        "\(binary.lastPathComponent) fixture failed with mutant \(mutant ?? "off")")
    }
    let policyBinary = try compileFixture(policySource, name: "policy-fixture")
    try runFixture(policyBinary, mutant: nil)
    let originalBinary = try compileFixture(source, name: "fixture")
    try runFixture(originalBinary, mutant: nil)
    let renderedBinary = try compileFixture(rendered, name: "rendered-fixture")
    try runFixture(renderedBinary, mutant: nil)
    try runFixture(renderedBinary, mutant: "variant")
    print("Swift native policy and protocol tests passed")

    // Verify the executable boundary too, including the explicit version envelope.
    func wire(_ payload: [String: Any]) throws -> (Int32, Data) {
      let child = Process()
      child.executableURL = URL(fileURLWithPath: CommandLine.arguments[2])
      let input = Pipe()
      let output = Pipe()
      child.standardInput = input
      child.standardOutput = output
      child.standardError = Pipe()
      try child.run()
      try input.fileHandleForWriting.write(contentsOf: json(payload))
      try input.fileHandleForWriting.close()
      let data = output.fileHandleForReading.readDataToEndOfFile()
      child.waitUntilExit()
      return (child.terminationStatus, data)
    }
    let (wireStatus, wireData) = try wire([
      "version": 1, "cmd": "discover", "source": "", "sources": sources, "indices": [0, 1, 2],
    ])
    check(wireStatus == 0, "helper wire discovery failed")
    let envelope = try JSONSerialization.jsonObject(with: wireData) as! [String: Any]
    check(
      envelope["version"] as? Int == 1 && envelope["ok"] as? Bool == true, "bad protocol envelope")
    let wireResult = envelope["value"] as! [String: Any]
    let wireFunctions = try json(wireResult["functions"]!)
    check(wireFunctions == discoveryData, "wire discovery differs from native API")
    let (proofStatus, proofData) = try wire([
      "version": 1, "cmd": "scan", "source": policySource, "ordinary": [proof],
    ])
    check(proofStatus == 0, "helper wire proof scan failed")
    let proofEnvelope = try JSONSerialization.jsonObject(with: proofData) as! [String: Any]
    let wireProof = try decoded(proofEnvelope["value"]!, as: [Function].self)
    check(
      get(wireProof, "flag").dropped == nil && get(wireProof, "built").dropped == guardReason,
      "wire evidence must certify only the intended method")
    let (badStatus, _) = try wire(["version": 2, "cmd": "scan", "source": source])
    check(badStatus != 0, "wire accepted unsupported version")
    print("Swift helper wire protocol tests passed")

  }
}
