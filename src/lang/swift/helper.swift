import Foundation
import SwiftParser
import SwiftSyntax

struct IndexCandidate: Codable {
  var name: String
  var line: Int
  var column: Int
  var offset: Int
  var escaped: Bool
  var replacements: [String]
}

struct Function: Codable {
  var name: String
  var startByte: Int
  var bodyStartByte: Int
  var bodyEndByte: Int
  var startLine: Int
  var endLine: Int
  var replacements: [String]
  var dropped: String?
  var needsIndex: Bool
  var candidate: IndexCandidate?
}
struct Arm: Codable {
  var key: Int
  var site: UInt32
  var variants: [[String]]
}
struct ShadowInfo: Codable {
  var names: [String]
  var generics: [String: [String]]
  var aliases: [String]?
}
struct IndexRequest: Codable {
  var library: String
  var store: String
  var module: String
  var files: [String]
  var candidates: [[IndexCandidate]]
}
struct Request: Codable {
  var version: Int
  var cmd: String
  var source: String
  var arms: [Arm]?
  var sources: [String]?
  var shadows: ShadowInfo?
  var indices: [Int]?
  var ordinary: [[Int]]?
  var index: IndexRequest?
}

// Inspect the entire file, including signatures, closures, and inactive #if clauses.
final class LocationFinder: SyntaxVisitor {
  var found: String?
  override func visit(_ node: MacroExpansionExprSyntax) -> SyntaxVisitorContinueKind {
    if found == nil && ["line", "column"].contains(node.macroName.text) {
      found = "#" + node.macroName.text
    }
    return .visitChildren
  }
  override func visit(_ node: PoundSourceLocationSyntax) -> SyntaxVisitorContinueKind {
    if found == nil { found = "#sourceLocation" }
    return .visitChildren
  }
}

func locationUse(_ tree: some SyntaxProtocol) -> String? {
  let finder = LocationFinder(viewMode: .sourceAccurate)
  finder.walk(tree)
  return finder.found
}

#if canImport(Darwin)
  let posixModule = "Darwin"
#elseif canImport(Glibc)
  let posixModule = "Glibc"
#else
  #error("Swift helper requires Darwin or Glibc")
#endif

// File-local declarations may shadow standard library type spellings. Conservatively
// consider declarations in any scope; generic parameters are tracked per enclosing type.
let builtinTypeNames: Set<String> = [
  "Void", "Never", "Optional", "Bool", "Int", "Int8", "Int16", "Int32", "Int64",
  "UInt", "UInt8", "UInt16", "UInt32", "UInt64", "Float", "Double", "String", "Swift",
  posixModule,
]

func identifierName(_ token: TokenSyntax) -> String {
  let name = token.text
  if name.hasPrefix("`") && name.hasSuffix("`") && name.count >= 2 {
    return String(name.dropFirst().dropLast())
  }
  return name
}

final class TypeNameFinder: SyntaxVisitor {
  var names: Set<String> = []
  var generics: [String: Set<String>] = [:]
  var aliases: Set<String> = []

  func record(_ name: String, _ clause: GenericParameterClauseSyntax?) {
    names.insert(name)
    if let clause {
      generics[name, default: []].formUnion(clause.parameters.map { identifierName($0.name) })
    }
  }
  override func visit(_ node: StructDeclSyntax) -> SyntaxVisitorContinueKind {
    record(identifierName(node.name), node.genericParameterClause)
    return .visitChildren
  }
  override func visit(_ node: ClassDeclSyntax) -> SyntaxVisitorContinueKind {
    record(identifierName(node.name), node.genericParameterClause)
    return .visitChildren
  }
  override func visit(_ node: EnumDeclSyntax) -> SyntaxVisitorContinueKind {
    record(identifierName(node.name), node.genericParameterClause)
    return .visitChildren
  }
  override func visit(_ node: ActorDeclSyntax) -> SyntaxVisitorContinueKind {
    record(identifierName(node.name), node.genericParameterClause)
    return .visitChildren
  }
  override func visit(_ node: ProtocolDeclSyntax) -> SyntaxVisitorContinueKind {
    names.insert(identifierName(node.name))
    return .visitChildren
  }
  override func visit(_ node: TypeAliasDeclSyntax) -> SyntaxVisitorContinueKind {
    let name = identifierName(node.name)
    names.insert(name)
    aliases.insert(name)
    return .visitChildren
  }
  override func visit(_ node: AssociatedTypeDeclSyntax) -> SyntaxVisitorContinueKind {
    names.insert(identifierName(node.name))
    return .visitChildren
  }
}

// Follow only the nominal path, not types appearing as generic arguments.
func typePathComponents(_ type: TypeSyntax) -> [String] {
  if let member = type.as(MemberTypeSyntax.self) {
    return typePathComponents(member.baseType) + [identifierName(member.name)]
  }
  if let identifier = type.as(IdentifierTypeSyntax.self) {
    return [identifierName(identifier.name)]
  }
  return []
}

// Syntax alone cannot resolve imported protocol requirements. The index can
// provide positive evidence that a method is not a protocol witness.
let potentialBuilderReason = "potential implicit result builder witness"

enum BuilderContext {
  case unknown
  case provenNotBuilder
}

struct Eligibility {
  var isVoid: Bool
  var replacements: [String]
  var reason: String?
  var needsIndex: Bool
  var candidateReplacements: [String]?
}

func eligibility(
  node: FunctionDeclSyntax, body: CodeBlockSyntax, typeNames: TypeNameFinder,
  shadowed: Set<String>, genericNames: Set<String>, throughAlias: Bool, local: Bool,
  nearestHasInheritance: Bool?, hasDefiniteReturn: Bool, builderContext: BuilderContext = .unknown
) -> Eligibility {
  let returnType = node.signature.returnClause?.type
  let type = returnType?.trimmedDescription ?? "Void"
  let identifier = returnType?.as(IdentifierTypeSyntax.self)
  let memberType = returnType?.as(MemberTypeSyntax.self)
  let simpleName = identifier.map { identifierName($0.name) }
  let qualifiedName = memberType.flatMap { member -> String? in
    guard let base = member.baseType.as(IdentifierTypeSyntax.self),
      identifierName(base.name) == "Swift", base.genericArgumentClause == nil
    else { return nil }
    return identifierName(member.name)
  }
  let isVoid =
    node.signature.returnClause == nil || type == "()" || qualifiedName == "Void"
    || (simpleName == "Void" && !shadowed.contains("Void"))
  let builtinType = qualifiedName ?? simpleName ?? type
  let isBuiltin = qualifiedName != nil || !shadowed.contains(builtinType)
  let isOptional =
    returnType?.is(OptionalTypeSyntax.self) == true
    || (simpleName == "Optional" && identifier?.genericArgumentClause != nil
      && !shadowed.contains("Optional"))
    || (qualifiedName == "Optional" && memberType?.genericArgumentClause != nil)
  var replacements: [String] = []
  var reason: String? = nil
  var guarded = false
  if typeNames.names.contains("Swift") {
    reason = "Swift module is shadowed by a type declaration"
  } else if typeNames.names.contains(posixModule) {
    reason = "\(posixModule) module is shadowed by a type declaration"
  } else if (genericNames.contains("Swift") || throughAlias) && qualifiedName != nil {
    reason = "Swift-qualified return type may be shadowed"
  } else if local {
    reason = "local function"
  } else if !node.attributes.isEmpty
    && node.attributes.contains(where: {
      guard let attribute = $0.as(AttributeSyntax.self) else { return true }
      return !["MainActor", "available"].contains(attribute.attributeName.trimmedDescription)
    })
  {
    reason = "unsupported function attribute"
  } else {
    guarded =
      nearestHasInheritance == true && !hasDefiniteReturn
      && builderContext != .provenNotBuilder
    if node.modifiers.contains(where: {
      ["distributed"].contains($0.name.text)
    }) {
      reason = "unsupported function modifier"
    } else if node.signature.effectSpecifiers?.trimmedDescription.contains("rethrows") == true {
      reason = "rethrows"
    } else if node.signature.returnClause != nil && simpleName == "Void"
      && shadowed.contains("Void") && (throughAlias || !genericNames.contains("Void"))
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
  let candidateReplacements: [String]? =
    nearestHasInheritance == true && reason == nil ? replacements : nil
  var needsIndex = false
  if guarded && !node.hasError && !body.hasError {
    needsIndex = !replacements.isEmpty
    reason = potentialBuilderReason
    replacements = []
  }
  return Eligibility(
    isVoid: isVoid, replacements: replacements, reason: reason, needsIndex: needsIndex,
    candidateReplacements: candidateReplacements)
}

final class Collector: SyntaxVisitor {
  let lineStarts: [Int]
  let typeNames: TypeNameFinder
  let ordinary: Set<Int>
  let hasBareCR: Bool
  var nameOffsets: [Int] = []
  var functions: [Function] = []
  var contexts: [[String]] = []
  var bodies: [Int: (CodeBlockSyntax, Bool)] = [:]
  init(_ source: String, _ typeNames: TypeNameFinder, ordinary: Set<Int> = []) {
    self.typeNames = typeNames
    self.ordinary = ordinary
    // IndexStore reports lines after a bare CR as line 1, so its positions
    // cannot safely identify declarations in that file.
    let bytes = Array(source.utf8)
    self.hasBareCR = bytes.indices.contains { index in
      bytes[index] == 13 && (index + 1 == bytes.count || bytes[index + 1] != 10)
    }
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
    var nearestHasInheritance: Bool?
    var shadowed = typeNames.names
    var genericNames: Set<String> = []
    var throughAlias = false
    func addGenerics(_ clause: GenericParameterClauseSyntax?) {
      if let clause {
        let names = clause.parameters.map { identifierName($0.name) }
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
        if nearestHasInheritance == nil { nearestHasInheritance = n.inheritanceClause != nil }
        scopes.append(n.name.text)
        addGenerics(n.genericParameterClause)
      }
      if let n = p.as(ClassDeclSyntax.self) {
        if nearestHasInheritance == nil { nearestHasInheritance = n.inheritanceClause != nil }
        scopes.append(n.name.text)
        addGenerics(n.genericParameterClause)
      }
      if let n = p.as(EnumDeclSyntax.self) {
        if nearestHasInheritance == nil { nearestHasInheritance = n.inheritanceClause != nil }
        scopes.append(n.name.text)
        addGenerics(n.genericParameterClause)
      }
      if let n = p.as(ActorDeclSyntax.self) {
        if nearestHasInheritance == nil { nearestHasInheritance = n.inheritanceClause != nil }
        scopes.append(n.name.text)
        addGenerics(n.genericParameterClause)
      }
      if let n = p.as(ExtensionDeclSyntax.self) {
        if nearestHasInheritance == nil { nearestHasInheritance = n.inheritanceClause != nil }
        scopes.append(n.extendedType.trimmedDescription)
        for typeName in typePathComponents(n.extendedType) {
          let names = typeNames.generics[typeName] ?? []
          shadowed.formUnion(names)
          genericNames.formUnion(names)
          if typeNames.aliases.contains(typeName) {
            throughAlias = true
            shadowed.formUnion(builtinTypeNames)
          }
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
    var hasDefiniteReturn = false
    if nearestHasInheritance == true {
      let returnFinder = BranchExitFinder(traverseConfig: false)
      returnFinder.walk(body)
      hasDefiniteReturn = returnFinder.found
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
    let nameOffset = node.name.positionAfterSkippingLeadingTrivia.utf8Offset
    let decision = eligibility(
      node: node, body: body, typeNames: typeNames, shadowed: shadowed,
      genericNames: genericNames, throughAlias: throughAlias, local: local,
      nearestHasInheritance: nearestHasInheritance, hasDefiniteReturn: hasDefiniteReturn,
      builderContext: ordinary.contains(nameOffset) ? .provenNotBuilder : .unknown)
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
    let candidateLine = line(nameOffset)
    let labelsForIndex = node.signature.parameterClause.parameters.map {
      identifierName($0.firstName)
    }
    let indexName = identifierName(node.name)
    let swiftUIHole =
      (indexName == "_body" && labelsForIndex == ["configuration"])
      || (indexName == "_apply" && labelsForIndex == ["to"])
    let candidate: IndexCandidate?
    if let replacements = decision.candidateReplacements, !hasBareCR && !swiftUIHole {
      candidate = IndexCandidate(
        name: indexName, line: candidateLine,
        column: nameOffset - lineStarts[candidateLine - 1] + 1, offset: nameOffset,
        escaped: node.name.text.hasPrefix("`") && node.name.text.hasSuffix("`"),
        replacements: replacements)
    } else {
      candidate = nil
    }
    functions.append(
      Function(
        name: name, startByte: start, bodyStartByte: bs, bodyEndByte: be,
        startLine: line(start), endLine: line(max(bs, be - 1)), replacements: decision.replacements,
        dropped: decision.reason, needsIndex: decision.needsIndex && candidate != nil,
        candidate: candidate))
    nameOffsets.append(nameOffset)
    contexts.append(Array(context.reversed()))
    if decision.reason == nil { bodies[bs] = (body, decision.isVoid) }
    return .skipChildren
  }
}
// Returns nested in closures and declarations belong to another scope.
final class BranchExitFinder: SyntaxAnyVisitor {
  let traverseConfig: Bool
  var found = false

  init(traverseConfig: Bool) {
    self.traverseConfig = traverseConfig
    super.init(viewMode: .sourceAccurate)
  }

  override func visitAny(_ node: Syntax) -> SyntaxVisitorContinueKind {
    if node.is(ClosureExprSyntax.self)
      || (node.is(DeclSyntax.self) && !(traverseConfig && node.is(IfConfigDeclSyntax.self)))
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
  if let call = expr.as(FunctionCallExprSyntax.self) {
    let callee = call.calledExpression
    let name: String?
    if let reference = callee.as(DeclReferenceExprSyntax.self) {
      name = identifierName(reference.baseName)
    } else if let member = callee.as(MemberAccessExprSyntax.self),
      let base = member.base?.as(DeclReferenceExprSyntax.self),
      identifierName(base.baseName) == "Swift"
    {
      name = identifierName(member.declName.baseName)
    } else {
      name = nil
    }
    if name == "fatalError" || name == "preconditionFailure" { return [] }
  }
  if expr.is(IfExprSyntax.self) || expr.is(SwitchExprSyntax.self) {
    let finder = BranchExitFinder(traverseConfig: true)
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

    import func \(posixModule).getenv
    import func \(posixModule).open
    import func \(posixModule).write
    import func \(posixModule).close
    import var \(posixModule).O_WRONLY
    import var \(posixModule).O_APPEND
    private enum __QuicksilverRuntime {
    \(sites)
        nonisolated static func record(_ id: Swift.UInt32) {
            guard let path = \(posixModule).getenv("QS_RECORD_SITES") else { return }
            let fd = \(posixModule).open(path, \(posixModule).O_WRONLY | \(posixModule).O_APPEND)
            guard fd >= 0 else { Swift.fatalError("__qs_rt_fatal: cannot open site record file") }
            let line = Swift.String(id) + "\\n"
            let written = line.withCString { ptr in \(posixModule).write(fd, ptr, line.utf8.count) }
            guard written == line.utf8.count else { Swift.fatalError("__qs_rt_fatal: cannot write site record") }
            guard \(posixModule).close(fd) == 0 else { Swift.fatalError("__qs_rt_fatal: cannot close site record file") }
        }
        nonisolated static func active(_ arm: Swift.String) -> Swift.Bool {
            guard let value = \(posixModule).getenv("QS_MUTANT") else { return false }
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

struct Discovery: Encodable {
  var shadows: ShadowInfo
  var functions: [[Function]]
}

func targetShadows(_ sources: [String]) -> ShadowInfo {
  targetShadows(trees: sources.map { Parser.parse(source: $0) })
}

func targetShadows(trees: [SourceFileSyntax]) -> ShadowInfo {
  let typeNames = TypeNameFinder(viewMode: .sourceAccurate)
  for tree in trees { typeNames.walk(tree) }
  let names = typeNames.names.intersection(builtinTypeNames).sorted()
  var generics: [String: [String]] = [:]
  for (name, params) in typeNames.generics {
    let relevant = params.intersection(builtinTypeNames).sorted()
    if !relevant.isEmpty { generics[name] = relevant }
  }
  let info = ShadowInfo(names: names, generics: generics, aliases: typeNames.aliases.sorted())
  return info
}

func collect(
  _ source: String, shadows: ShadowInfo?, ordinary: Set<Int> = [],
  tree: SourceFileSyntax? = nil
) -> (Collector, String?) {
  let tree = tree ?? Parser.parse(source: source)
  let typeNames = TypeNameFinder(viewMode: .sourceAccurate)
  if let shadows {
    typeNames.names.formUnion(shadows.names)
    typeNames.aliases.formUnion(shadows.aliases ?? [])
    for (name, params) in shadows.generics {
      typeNames.generics[name, default: []].formUnion(params)
    }
  }
  typeNames.walk(tree)
  let visitor = Collector(source, typeNames, ordinary: ordinary)
  visitor.walk(tree)
  return (visitor, locationUse(tree))
}

func scan(
  _ source: String, shadows: ShadowInfo?, ordinary: Set<Int> = [],
  tree: SourceFileSyntax? = nil
) -> [Function] {
  let (visitor, location) = collect(source, shadows: shadows, ordinary: ordinary, tree: tree)
  if let location {
    for index in visitor.functions.indices {
      visitor.functions[index].dropped = "file contains \(location)"
      visitor.functions[index].needsIndex = false
      visitor.functions[index].candidate = nil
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
  return visitor.functions
}

// Proof belongs to the original declaration, not a byte position in an edit.
// Match the raw declaration name and syntax context without concatenating them;
// transfer only unique matches on both sides.
private struct CaptureIdentity: Hashable {
  var name: String
  var context: [String]
}

func editedOrdinary(
  original: Collector, edited: Collector, ordinary: Set<Int>
) -> Set<Int> {
  func identities(_ collector: Collector) -> [CaptureIdentity] {
    collector.functions.indices.map {
      CaptureIdentity(name: collector.functions[$0].name, context: collector.contexts[$0])
    }
  }
  let before = identities(original)
  let after = identities(edited)
  var originalCounts: [CaptureIdentity: Int] = [:]
  var editedCounts: [CaptureIdentity: Int] = [:]
  for identity in before { originalCounts[identity, default: 0] += 1 }
  for identity in after { editedCounts[identity, default: 0] += 1 }
  let proven = Set(
    before.enumerated().compactMap { index, identity in
      ordinary.contains(original.nameOffsets[index]) && originalCounts[identity] == 1
        && editedCounts[identity] == 1 ? identity : nil
    })
  return Set(
    after.enumerated().compactMap { index, identity in
      proven.contains(identity) ? edited.nameOffsets[index] : nil
    })
}

func ordinaryLists(_ request: Request, count: Int) throws -> [[Int]] {
  guard let ordinary = request.ordinary else { return Array(repeating: [], count: count) }
  guard ordinary.count == count else {
    throw NSError(domain: "invalid ordinary evidence count", code: 1)
  }
  return ordinary
}

func encodeValue<T: Encodable>(_ value: T) throws -> Any {
  let encoder = JSONEncoder()
  encoder.keyEncodingStrategy = .convertToSnakeCase
  return try JSONSerialization.jsonObject(with: encoder.encode(value), options: [.fragmentsAllowed])
}

func run(_ request: Request) throws -> Any {
  guard request.version == 1 else { throw NSError(domain: "unsupported protocol version", code: 1) }
  switch request.cmd {
  case "index":
    guard let index = request.index else {
      throw NSError(domain: "missing index request", code: 1)
    }
    return try ordinaryMethods(
      library: index.library, store: index.store, module: index.module, files: index.files,
      candidates: index.candidates)
  case "types":
    return try encodeValue(targetShadows(request.sources ?? []))
  case "scan":
    let ordinary = try ordinaryLists(request, count: 1)
    return try encodeValue(
      scan(request.source, shadows: request.shadows, ordinary: Set(ordinary[0])))
  case "scanBatch":
    guard let sources = request.sources, let shadows = request.shadows else {
      throw NSError(domain: "missing batch sources or shadows", code: 1)
    }
    let ordinary = Set(try ordinaryLists(request, count: 1)[0])
    if ordinary.isEmpty { return try encodeValue(sources.map { scan($0, shadows: shadows) }) }
    guard let source = sources.first else { return try encodeValue([[Function]]()) }
    let trees = sources.map { Parser.parse(source: $0) }
    let (original, _) = collect(source, shadows: shadows, tree: trees[0])
    var functions = [scan(source, shadows: shadows, ordinary: ordinary, tree: trees[0])]
    for index in sources.indices.dropFirst() {
      let edit = sources[index]
      let (edited, _) = collect(edit, shadows: shadows, tree: trees[index])
      let proof = editedOrdinary(original: original, edited: edited, ordinary: ordinary)
      functions.append(scan(edit, shadows: shadows, ordinary: proof, tree: trees[index]))
    }
    return try encodeValue(functions)
  case "discover":
    guard let sources = request.sources, let indices = request.indices else {
      throw NSError(domain: "missing discovery sources or indices", code: 1)
    }
    guard indices.allSatisfy({ sources.indices.contains($0) }),
      zip(indices, indices.dropFirst()).allSatisfy({ $0 < $1 })
    else { throw NSError(domain: "invalid discovery indices", code: 1) }
    let ordinary = try ordinaryLists(request, count: sources.count)
    let trees = sources.map { Parser.parse(source: $0) }
    let shadows = targetShadows(trees: trees)
    return try encodeValue(
      Discovery(
        shadows: shadows,
        functions: indices.map {
          scan(sources[$0], shadows: shadows, ordinary: Set(ordinary[$0]), tree: trees[$0])
        })
    )
  case "render":
    let ordinary = try ordinaryLists(request, count: 1)
    return try render(
      request.source, arms: request.arms ?? [], shadows: request.shadows, ordinary: Set(ordinary[0])
    )
  default:
    throw NSError(domain: "unknown command", code: 1)
  }
}

func render(_ source: String, arms: [Arm], shadows: ShadowInfo?, ordinary: Set<Int> = []) throws
  -> String
{
  let (visitor, location) = collect(source, shadows: shadows, ordinary: ordinary)
  if let location, !arms.isEmpty {
    throw NSError(domain: "cannot instrument file containing \(location)", code: 1)
  }
  var bytes = Array(source.utf8)
  var edits: [(Int, Int, String)] = []
  var seen = Set<Int>()
  for arm in arms {
    guard seen.insert(arm.key).inserted, let (block, isVoid) = visitor.bodies[arm.key] else {
      throw NSError(domain: "unknown or unsupported body offset \(arm.key)", code: 1)
    }
    let end = block.rightBrace.endPositionBeforeTrailingTrivia.utf8Offset
    let original = String(decoding: bytes[arm.key..<end], as: UTF8.self)
    var text = "{ _ = __QuicksilverRuntime.site_\(arm.key); "
    for (index, variant) in arm.variants.enumerated() {
      guard variant.count == 2,
        variant[1].trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("{"),
        variant[1].trimmingCharacters(in: .whitespacesAndNewlines).hasSuffix("}")
      else { throw NSError(domain: "invalid replacement", code: 1) }
      let variantTree = Parser.parse(source: "func __qs() " + variant[1])
      if let location = locationUse(variantTree) {
        throw NSError(domain: "replacement contains \(location)", code: 1)
      }
      let replacement = addReturn(variant[1], isVoid)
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
  if !edits.isEmpty { bytes.append(contentsOf: runtime(arms).utf8) }
  return String(decoding: bytes, as: UTF8.self)
}
#if !QS_SWIFT_TEST
  @main
  struct HelperMain {
    static func main() {
      do {
        let request = try JSONDecoder().decode(
          Request.self, from: FileHandle.standardInput.readDataToEndOfFile())
        let value = try run(request)
        let data = try JSONSerialization.data(
          withJSONObject: ["version": 1, "ok": true, "value": value], options: [.fragmentsAllowed])
        FileHandle.standardOutput.write(data)
      } catch {
        FileHandle.standardError.write(Data("\(error)\n".utf8))
        exit(1)
      }
    }
  }
#endif
