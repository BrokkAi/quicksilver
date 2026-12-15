import Foundation
import SwiftParser
import SwiftSyntax

struct Function: Codable {
  var name: String
  var startByte: Int
  var bodyStartByte: Int
  var bodyEndByte: Int
  var startLine: Int
  var endLine: Int
  var replacements: [String]
  var dropped: String?
}
struct Arm: Codable {
  var key: Int
  var site: UInt32
  var variants: [[String]]
}
struct ShadowInfo: Codable {
  var names: [String]
  var generics: [String: [String]]
}
struct Request: Codable {
  var cmd: String
  var source: String
  var arms: [Arm]?
  var sources: [String]?
  var shadows: ShadowInfo?
}

// Inspect the entire file, including signatures, closures, and inactive #if clauses.
final class ColumnFinder: SyntaxVisitor {
  var found = false
  override func visit(_ node: MacroExpansionExprSyntax) -> SyntaxVisitorContinueKind {
    if node.macroName.text == "column" { found = true }
    return .visitChildren
  }
}

func containsColumn(_ tree: some SyntaxProtocol) -> Bool {
  let finder = ColumnFinder(viewMode: .sourceAccurate)
  finder.walk(tree)
  return finder.found
}

// File-local declarations may shadow standard library type spellings. Conservatively
// consider declarations in any scope; generic parameters are tracked per enclosing type.
let builtinTypeNames: Set<String> = [
  "Void", "Never", "Optional", "Bool", "Int", "Int8", "Int16", "Int32", "Int64",
  "UInt", "UInt8", "UInt16", "UInt32", "UInt64", "Float", "Double", "String",
]

final class TypeNameFinder: SyntaxVisitor {
  var names: Set<String> = []
  var generics: [String: Set<String>] = [:]

  func record(_ name: String, _ clause: GenericParameterClauseSyntax?) {
    names.insert(name)
    if let clause {
      generics[name, default: []].formUnion(clause.parameters.map { $0.name.text })
    }
  }
  override func visit(_ node: StructDeclSyntax) -> SyntaxVisitorContinueKind {
    record(node.name.text, node.genericParameterClause)
    return .visitChildren
  }
  override func visit(_ node: ClassDeclSyntax) -> SyntaxVisitorContinueKind {
    record(node.name.text, node.genericParameterClause)
    return .visitChildren
  }
  override func visit(_ node: EnumDeclSyntax) -> SyntaxVisitorContinueKind {
    record(node.name.text, node.genericParameterClause)
    return .visitChildren
  }
  override func visit(_ node: ActorDeclSyntax) -> SyntaxVisitorContinueKind {
    record(node.name.text, node.genericParameterClause)
    return .visitChildren
  }
  override func visit(_ node: ProtocolDeclSyntax) -> SyntaxVisitorContinueKind {
    names.insert(node.name.text)
    return .visitChildren
  }
  override func visit(_ node: TypeAliasDeclSyntax) -> SyntaxVisitorContinueKind {
    names.insert(node.name.text)
    return .visitChildren
  }
  override func visit(_ node: AssociatedTypeDeclSyntax) -> SyntaxVisitorContinueKind {
    names.insert(node.name.text)
    return .visitChildren
  }
}

final class Collector: SyntaxVisitor {
  let lineStarts: [Int]
  let typeNames: TypeNameFinder
  var functions: [Function] = []
  var contexts: [[String]] = []
  var bodies: [Int: (CodeBlockSyntax, Bool)] = [:]
  init(_ source: String, _ typeNames: TypeNameFinder) {
    self.typeNames = typeNames
    self.lineStarts =
      [0] + source.utf8.enumerated().compactMap { $0.element == 10 ? $0.offset + 1 : nil }
    super.init(viewMode: .sourceAccurate)
  }
  override func visit(_ node: FunctionDeclSyntax) -> SyntaxVisitorContinueKind {
    guard let body = node.body else { return .skipChildren }
    var scopes: [String] = []
    var context: [String] = []
    var parent = node.parent
    var local = false
    var shadowed = typeNames.names
    var genericNames: Set<String> = []
    func addGenerics(_ clause: GenericParameterClauseSyntax?) {
      if let clause {
        let names = clause.parameters.map { $0.name.text }
        shadowed.formUnion(names)
        genericNames.formUnion(names)
      }
    }
    addGenerics(node.genericParameterClause)
    while let p = parent {
      if p.is(FunctionDeclSyntax.self) || p.is(ClosureExprSyntax.self) || p.is(CodeBlockSyntax.self)
      {
        local = true
      }
      if let n = p.as(StructDeclSyntax.self) {
        scopes.append(n.name.text)
        addGenerics(n.genericParameterClause)
      }
      if let n = p.as(ClassDeclSyntax.self) {
        scopes.append(n.name.text)
        addGenerics(n.genericParameterClause)
      }
      if let n = p.as(EnumDeclSyntax.self) {
        scopes.append(n.name.text)
        addGenerics(n.genericParameterClause)
      }
      if let n = p.as(ActorDeclSyntax.self) {
        scopes.append(n.name.text)
        addGenerics(n.genericParameterClause)
      }
      if let n = p.as(ExtensionDeclSyntax.self) {
        scopes.append(n.extendedType.trimmedDescription)
        if let typeName = n.extendedType.trimmedDescription.split(separator: ".").last {
          let names = typeNames.generics[String(typeName)] ?? []
          shadowed.formUnion(names)
          genericNames.formUnion(names)
        }
        if let constraints = n.genericWhereClause {
          context.append(
            "extension " + n.extendedType.trimmedDescription + " " + constraints.trimmedDescription)
        }
      }
      if let clause = p.as(IfConfigClauseSyntax.self) {
        context.append(
          clause.poundKeyword.text + (clause.condition.map { " " + $0.trimmedDescription } ?? ""))
      }
      parent = p.parent
    }
    let labels = node.signature.parameterClause.parameters.map {
      $0.firstName.text + ": " + $0.type.trimmedDescription
    }.joined(separator: ", ")
    let isStatic = node.modifiers.contains { ["static", "class"].contains($0.name.text) }
    let generic = node.genericParameterClause?.trimmedDescription ?? ""
    let effects = node.signature.effectSpecifiers.map { " " + $0.trimmedDescription } ?? ""
    let result = node.signature.returnClause.map { " " + $0.trimmedDescription } ?? ""
    let constraints = node.genericWhereClause.map { " " + $0.trimmedDescription } ?? ""
    let member =
      (isStatic ? "static " : "") + node.name.text + generic + "(" + labels + ")"
      + effects + result + constraints
    let name = (scopes.reversed() + [member]).joined(separator: ".")
    let type = node.signature.returnClause?.type.trimmedDescription ?? "Void"
    let isVoid =
      node.signature.returnClause == nil || type == "()" || type == "Swift.Void"
      || (type == "Void" && !shadowed.contains("Void"))
    let builtinType = type.hasPrefix("Swift.") ? String(type.dropFirst(6)) : type
    let isBuiltin = type.hasPrefix("Swift.") || !shadowed.contains(builtinType)
    let returnType = node.signature.returnClause?.type
    let identifier = returnType?.as(IdentifierTypeSyntax.self)
    let memberType = returnType?.as(MemberTypeSyntax.self)
    let isOptional =
      returnType?.is(OptionalTypeSyntax.self) == true
      || (identifier?.name.text == "Optional" && identifier?.genericArgumentClause != nil
        && !shadowed.contains("Optional"))
      || (memberType?.baseType.trimmedDescription == "Swift" && memberType?.name.text == "Optional"
        && memberType?.genericArgumentClause != nil)
    var replacements: [String] = []
    var reason: String? = nil
    if local {
      reason = "local function"
    } else if !node.attributes.isEmpty
      && node.attributes.contains(where: {
        !$0.trimmedDescription.hasPrefix("@MainActor")
          && !$0.trimmedDescription.hasPrefix("@available")
      })
    {
      reason = "unsupported function attribute"
    } else if node.modifiers.contains(where: {
      ["distributed"].contains($0.name.text)
    }) {
      reason = "unsupported function modifier"
    } else if node.signature.effectSpecifiers?.trimmedDescription.contains("rethrows") == true {
      reason = "rethrows"
    } else if node.signature.returnClause != nil && type == "Void"
      && shadowed.contains("Void") && !genericNames.contains("Void")
    {
      reason = "ambiguous shadowed Void return type"
    } else if isVoid {
      replacements = ["{ return }"]
    } else if isBuiltin && builtinType == "Bool" {
      replacements = ["{ return true }", "{ return false }"]
    } else if [
      "Int", "Int8", "Int16", "Int32", "Int64", "UInt", "UInt8", "UInt16", "UInt32", "UInt64",
      "Float", "Double",
    ].contains(builtinType) && isBuiltin {
      replacements = ["{ return 0 }", "{ return 1 }"]
    } else if isBuiltin && builtinType == "String" {
      replacements = ["{ return \"\" }"]
    } else if isOptional {
      replacements = ["{ return nil }"]
    } else if isBuiltin && builtinType == "Never" {
      reason = "non-returning function"
    } else if type.hasPrefix("some ") {
      reason = "opaque return type: \(type)"
    }
    if node.hasError || body.hasError {
      reason = "invalid syntax"
      replacements = []
    }
    // Skip built-ins identical to an explicit or implicit constant return.
    if !replacements.isEmpty {
      let tokens = body.statements.tokens(viewMode: .sourceAccurate).map(\.text)
      let value = tokens.dropFirst(tokens.first == "return" ? 1 : 0).joined()
      let equivalent = value.isEmpty ? "{ return }" : "{ return " + value + " }"
      replacements.removeAll { $0 == equivalent }
    }
    let start = node.positionAfterSkippingLeadingTrivia.utf8Offset
    let bs = body.leftBrace.positionAfterSkippingLeadingTrivia.utf8Offset
    let be = body.rightBrace.endPositionBeforeTrailingTrivia.utf8Offset
    func line(_ offset: Int) -> Int {
      var lo = 0
      var hi = lineStarts.count
      while lo < hi {
        let mid = (lo + hi) / 2
        if lineStarts[mid] <= offset { lo = mid + 1 } else { hi = mid }
      }
      return lo
    }
    functions.append(
      Function(
        name: name, startByte: start, bodyStartByte: bs, bodyEndByte: be,
        startLine: line(start), endLine: line(max(bs, be - 1)), replacements: replacements,
        dropped: reason))
    contexts.append(Array(context.reversed()))
    if reason == nil { bodies[bs] = (body, isVoid) }
    return .skipChildren
  }
}
// Returns nested in closures and declarations belong to another scope.
final class BranchExitFinder: SyntaxAnyVisitor {
  var found = false

  override func visitAny(_ node: Syntax) -> SyntaxVisitorContinueKind {
    if node.is(ClosureExprSyntax.self)
      || (node.is(DeclSyntax.self) && !node.is(IfConfigDeclSyntax.self))
    {
      return .skipChildren
    }
    if node.is(ReturnStmtSyntax.self) {
      found = true
      return .skipChildren
    }
    return .visitChildren
  }
}
// Swift permits an implicit return in each conditional compilation clause.
func returnOffsets(_ items: CodeBlockItemListSyntax) -> [Int] {
  guard items.count == 1, let item = items.first else { return [] }
  if let conditional = item.item.as(IfConfigDeclSyntax.self) {
    return conditional.clauses.flatMap { clause -> [Int] in
      guard let statements = clause.elements?.as(CodeBlockItemListSyntax.self) else { return [] }
      return returnOffsets(statements)
    }
  }
  let expr: ExprSyntax?
  switch item.item {
  case .expr(let value): expr = value
  case .stmt(let statement): expr = statement.as(ExpressionStmtSyntax.self)?.expression
  default: expr = nil
  }
  guard let expr else { return [] }
  if expr.is(IfExprSyntax.self) || expr.is(SwitchExprSyntax.self) {
    let finder = BranchExitFinder(viewMode: .sourceAccurate)
    finder.walk(expr)
    if finder.found { return [] }
  }
  return [item.item._syntaxNode.positionAfterSkippingLeadingTrivia.utf8Offset]
}
func addReturn(_ body: String, _ isVoid: Bool) -> String {
  guard !isVoid else { return body }
  let prefix = "func __qs() -> Int "
  let tree = Parser.parse(source: prefix + body)
  guard let fn = tree.statements.first?.item.as(FunctionDeclSyntax.self), let block = fn.body else {
    return body
  }
  var bytes = Array(body.utf8)
  for position in returnOffsets(block.statements).sorted(by: >) {
    let offset = position - prefix.utf8.count
    if offset >= 0 && offset <= bytes.count { bytes.insert(contentsOf: "return ".utf8, at: offset) }
  }
  return String(decoding: bytes, as: UTF8.self)
}
func runtime(_ arms: [Arm]) -> String {
  let sites = arms.map {
    "    nonisolated static let site_\($0.key): Swift.Void = record(\($0.site))"
  }
  .joined(separator: "\n")
  return """

    #if canImport(Darwin)
    import func Darwin.getenv
    import func Darwin.open
    import func Darwin.write
    import func Darwin.close
    import var Darwin.O_WRONLY
    import var Darwin.O_APPEND
    #elseif canImport(Glibc)
    import func Glibc.getenv
    import func Glibc.open
    import func Glibc.write
    import func Glibc.close
    import var Glibc.O_WRONLY
    import var Glibc.O_APPEND
    #endif
    private enum __QuicksilverRuntime {
    \(sites)
        nonisolated static func record(_ id: Swift.UInt32) {
            guard let path = getenv("QS_RECORD_SITES") else { return }
            let fd = open(path, O_WRONLY | O_APPEND)
            guard fd >= 0 else { fatalError("quicksilver: cannot open site record file") }
            let line = Swift.String(id) + "\\n"
            let written = line.withCString { ptr in write(fd, ptr, line.utf8.count) }
            guard written == line.utf8.count else { fatalError("quicksilver: cannot write site record") }
            guard close(fd) == 0 else { fatalError("quicksilver: cannot close site record file") }
        }
        nonisolated static func active(_ arm: Swift.String) -> Swift.Bool {
            guard let value = getenv("QS_MUTANT") else { return false }
            return Swift.String(cString: value) == arm
        }
    }
    """
}
func swiftLiteral(_ value: String) -> String {
  var result = "\""
  for scalar in value.unicodeScalars {
    switch scalar.value {
    case 34: result += "\\\""
    case 92: result += "\\\\"
    case 0...31, 127: result += "\\u{" + String(scalar.value, radix: 16) + "}"
    default: result.unicodeScalars.append(scalar)
    }
  }
  return result + "\""
}

func run(_ request: Request) throws -> Any {
  let typeNames = TypeNameFinder(viewMode: .sourceAccurate)
  if request.cmd == "types" {
    for source in request.sources ?? [] { typeNames.walk(Parser.parse(source: source)) }
    let names = typeNames.names.intersection(builtinTypeNames).sorted()
    var generics: [String: [String]] = [:]
    for (name, params) in typeNames.generics {
      let relevant = params.intersection(builtinTypeNames).sorted()
      if !relevant.isEmpty { generics[name] = relevant }
    }
    let info = ShadowInfo(names: names, generics: generics)
    return try JSONSerialization.jsonObject(with: JSONEncoder().encode(info))
  }
  let tree = Parser.parse(source: request.source)
  if let shadows = request.shadows {
    typeNames.names.formUnion(shadows.names)
    for (name, params) in shadows.generics {
      typeNames.generics[name, default: []].formUnion(params)
    }
  }
  typeNames.walk(tree)
  let visitor = Collector(request.source, typeNames)
  visitor.walk(tree)
  let hasColumn = containsColumn(tree)
  if request.cmd == "scan" {
    if hasColumn {
      for index in visitor.functions.indices {
        visitor.functions[index].dropped = "file contains #column"
        visitor.functions[index].replacements = []
      }
    }
    // Qualify duplicate declarations without changing unique names.
    var totals: [String: Int] = [:]
    for function in visitor.functions { totals[function.name, default: 0] += 1 }
    var used = Set(visitor.functions.map(\.name))
    for index in visitor.functions.indices {
      let base = visitor.functions[index].name
      guard totals[base, default: 0] > 1 else { continue }
      let context = visitor.contexts[index].joined(separator: " / ")
      let key = context.isEmpty ? base : base + " [" + context + "]"
      var candidate = key
      var occurrence = 2
      while used.contains(candidate) {
        candidate = key + " #" + String(occurrence)
        occurrence += 1
      }
      used.insert(candidate)
      visitor.functions[index].name = candidate
    }
    let encoder = JSONEncoder()
    encoder.keyEncodingStrategy = .convertToSnakeCase
    return try JSONSerialization.jsonObject(with: encoder.encode(visitor.functions))
  }
  guard request.cmd == "render" else { throw NSError(domain: "unknown command", code: 1) }
  guard !hasColumn || (request.arms ?? []).isEmpty else {
    throw NSError(domain: "cannot instrument file containing #column", code: 1)
  }
  var bytes = Array(request.source.utf8)
  var edits: [(Int, Int, String)] = []
  var seen = Set<Int>()
  for arm in request.arms ?? [] {
    guard seen.insert(arm.key).inserted, let (block, isVoid) = visitor.bodies[arm.key] else {
      throw NSError(domain: "unknown or unsupported body offset \(arm.key)", code: 1)
    }
    let end = block.rightBrace.endPositionBeforeTrailingTrivia.utf8Offset
    let original = String(decoding: bytes[arm.key..<end], as: UTF8.self)
    // Swift treats a bare carriage return as a lexical newline, but counts only
    // line feeds in #line. Generated lines must not shift the original source.
    var text = "{ _ = __QuicksilverRuntime.site_\(arm.key); "
    for (index, variant) in arm.variants.enumerated() {
      guard variant.count == 2,
        variant[1].trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("{"),
        variant[1].trimmingCharacters(in: .whitespacesAndNewlines).hasSuffix("}")
      else { throw NSError(domain: "invalid replacement", code: 1) }
      let variantTree = Parser.parse(source: "func __qs() " + variant[1])
      guard !containsColumn(variantTree) else {
        throw NSError(domain: "replacement contains #column", code: 1)
      }
      let replacement = addReturn(variant[1], isVoid)
        .replacingOccurrences(of: "\r\n", with: "\r")
        .replacingOccurrences(of: "\n", with: "\r")
      text +=
        "\(index == 0 ? "if" : "else if") __QuicksilverRuntime.active(\(swiftLiteral(variant[0]))) \(replacement) "
    }
    let restored = addReturn(original, isVoid)
    if arm.variants.isEmpty {
      text += String(restored.dropFirst().dropLast()) + " }"
    } else {
      text += "else " + restored + " }"
    }
    edits.append((arm.key, end, text))
  }
  edits.sort { $0.0 > $1.0 }
  var next = bytes.count
  for (start, end, replacement) in edits {
    guard end <= next else { throw NSError(domain: "overlapping bodies", code: 1) }
    bytes.replaceSubrange(start..<end, with: replacement.utf8)
    next = start
  }
  if !edits.isEmpty { bytes.append(contentsOf: runtime(request.arms ?? []).utf8) }
  return String(decoding: bytes, as: UTF8.self)
}
do {
  let request = try JSONDecoder().decode(
    Request.self, from: FileHandle.standardInput.readDataToEndOfFile())
  let value = try run(request)
  let data = try JSONSerialization.data(
    withJSONObject: ["ok": true, "value": value], options: [.fragmentsAllowed])
  FileHandle.standardOutput.write(data)
} catch {
  FileHandle.standardError.write(Data("\(error)\n".utf8))
  exit(1)
}
