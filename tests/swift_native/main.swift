import Foundation
import SwiftParser
import SwiftSyntax

func check(_ condition: @autoclosure () -> Bool, _ message: String) {
  guard condition() else { fatalError(message) }
}
func request(
  _ cmd: String, _ source: String = "", sources: [String]? = nil,
  arms: [Arm]? = nil, shadows: ShadowInfo? = nil, version: Int = 1, indices: [Int]? = nil
) -> Request {
  Request(
    version: version, cmd: cmd, source: source, arms: arms, sources: sources, shadows: shadows,
    indices: indices ?? (cmd == "discover" ? sources.map { Array($0.indices) } : nil))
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
    check(find("Builder.built(").dropped == guardReason, "actual builder must stay excluded")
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
    let (badStatus, _) = try wire(["version": 2, "cmd": "scan", "source": source])
    check(badStatus != 0, "wire accepted unsupported version")
    print("Swift helper wire protocol tests passed")

  }
}
