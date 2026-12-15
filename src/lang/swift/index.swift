import Foundation

#if canImport(Darwin)
  import Darwin
#else
  import Glibc
#endif

private enum IndexFailure: Error { case unavailable, invalid }
private typealias IndexPtr = UnsafeMutableRawPointer
private typealias IndexCallback = @convention(c) (IndexPtr?, IndexPtr?) -> Bool
private typealias UnitCallback = @convention(c) (IndexPtr?, QSIndexString) -> Bool

// Values are from the public IndexStore C ABI (clang/include/indexstore/indexstore.h).
private enum IndexRole {
  static let definition: UInt64 = 1 << 1
  static let implicit: UInt64 = 1 << 8
  static let childOf: UInt64 = 1 << 9
  static let overrideOf: UInt64 = 1 << 11
  static let extendedBy: UInt64 = 1 << 14
}
private enum IndexKind {
  static let recordDependency: UInt32 = 2
  static let enumeration: UInt32 = 5
  static let structure: UInt32 = 6
  static let classType: UInt32 = 7
  static let extensionType: UInt32 = 9
  static let instanceMethod: UInt32 = 16
  static let classMethod: UInt32 = 17
  static let staticMethod: UInt32 = 18
  static let nominalTypes: Set<UInt32> = [enumeration, structure, classType]
  static let methodTypes: Set<UInt32> = [instanceMethod, classMethod, staticMethod]
}

// Swift String equality normalizes Unicode, but index paths must match byte-for-byte.
private struct IndexPath: Hashable {
  let bytes: [UInt8]
  init(_ path: String) { bytes = Array(path.utf8) }
}

// The C API returns borrowed strings. Copy them before the next API call.
private func indexString(_ value: QSIndexString) -> String? {
  guard value.length >= 0 else { return nil }
  if value.length == 0 { return "" }
  guard let data = value.data else { return nil }
  return String(
    bytes: UnsafeBufferPointer(
      start: UnsafeRawPointer(data).assumingMemoryBound(to: UInt8.self), count: Int(value.length)),
    encoding: .utf8)
}

private final class IndexAPI {
  let handle: UnsafeMutableRawPointer
  typealias Create =
    @convention(c) (UnsafePointer<CChar>?, UnsafeMutablePointer<IndexPtr?>?) -> IndexPtr?
  typealias ReaderCreate =
    @convention(c) (IndexPtr?, UnsafePointer<CChar>?, UnsafeMutablePointer<IndexPtr?>?) -> IndexPtr?
  typealias Dispose = @convention(c) (IndexPtr?) -> Void
  typealias GetString = @convention(c) (IndexPtr?) -> QSIndexString
  typealias GetInt = @convention(c) (IndexPtr?) -> UInt32
  typealias GetRoles = @convention(c) (IndexPtr?) -> UInt64
  typealias GetPointer = @convention(c) (IndexPtr?) -> IndexPtr?
  typealias Apply = @convention(c) (IndexPtr?, IndexPtr?, IndexCallback?) -> Bool
  typealias Units = @convention(c) (IndexPtr?, UInt32, IndexPtr?, UnitCallback?) -> Bool
  typealias LineCol =
    @convention(c) (IndexPtr?, UnsafeMutablePointer<UInt32>?, UnsafeMutablePointer<UInt32>?) -> Void
  let create: Create, unitCreate: ReaderCreate, recordCreate: ReaderCreate
  let storeDispose: Dispose, unitDispose: Dispose, recordDispose: Dispose, errorDispose: Dispose
  let units: Units, dependencies: Apply, occurrences: Apply, relations: Apply
  let unitModule: GetString, unitMain: GetString, depName: GetString, depPath: GetString
  let symbolName: GetString, symbolUSR: GetString
  let depKind: GetInt, symbolKind: GetInt
  let occurrenceSymbol: GetPointer, relationSymbol: GetPointer
  let occurrenceRoles: GetRoles, relationRoles: GetRoles
  let lineCol: LineCol
  init(_ library: String) throws {
    guard library.hasPrefix("/"), let h = dlopen(library, RTLD_LAZY | RTLD_LOCAL) else {
      throw IndexFailure.unavailable
    }
    handle = h
    func load<T>(_ name: String, _: T.Type) throws -> T {
      guard let p = dlsym(h, "indexstore_" + name) else { throw IndexFailure.unavailable }
      return unsafeBitCast(p, to: T.self)
    }
    do {
      create = try load("store_create", Create.self)
      unitCreate = try load("unit_reader_create", ReaderCreate.self)
      recordCreate = try load("record_reader_create", ReaderCreate.self)
      storeDispose = try load("store_dispose", Dispose.self)
      unitDispose = try load("unit_reader_dispose", Dispose.self)
      recordDispose = try load("record_reader_dispose", Dispose.self)
      errorDispose = try load("error_dispose", Dispose.self)
      units = try load("store_units_apply_f", Units.self)
      dependencies = try load("unit_reader_dependencies_apply_f", Apply.self)
      occurrences = try load("record_reader_occurrences_apply_f", Apply.self)
      relations = try load("occurrence_relations_apply_f", Apply.self)
      unitModule = try load("unit_reader_get_module_name", GetString.self)
      unitMain = try load("unit_reader_get_main_file", GetString.self)
      depName = try load("unit_dependency_get_name", GetString.self)
      depPath = try load("unit_dependency_get_filepath", GetString.self)
      depKind = try load("unit_dependency_get_kind", GetInt.self)
      symbolName = try load("symbol_get_name", GetString.self)
      symbolUSR = try load("symbol_get_usr", GetString.self)
      symbolKind = try load("symbol_get_kind", GetInt.self)
      occurrenceSymbol = try load("occurrence_get_symbol", GetPointer.self)
      relationSymbol = try load("symbol_relation_get_symbol", GetPointer.self)
      occurrenceRoles = try load("occurrence_get_roles", GetRoles.self)
      relationRoles = try load("symbol_relation_get_roles", GetRoles.self)
      lineCol = try load("occurrence_get_line_col", LineCol.self)
    } catch {
      dlclose(h)
      throw error
    }
  }
  deinit { dlclose(handle) }
  func open(_ call: ReaderCreate, _ store: IndexPtr, _ name: String) throws -> IndexPtr {
    var error: IndexPtr?
    let result = name.withCString { call(store, $0, &error) }
    if let error {
      errorDispose(error)
      throw IndexFailure.invalid
    }
    guard let result else { throw IndexFailure.invalid }
    return result
  }
}

private final class UnitNames {
  var names: [String] = []
  var invalid = false
}
private let collectUnit: UnitCallback = { context, name in
  guard let context else { return false }
  let box = Unmanaged<UnitNames>.fromOpaque(context).takeUnretainedValue()
  guard let s = indexString(name), !s.isEmpty else {
    box.invalid = true
    return false
  }
  box.names.append(s)
  return true
}
private final class Dependencies {
  let api: IndexAPI
  var entries: [(String, String)] = []
  var invalid = false
  init(_ api: IndexAPI) { self.api = api }
}
private let collectDependency: IndexCallback = { context, dep in
  guard let context, let dep else { return false }
  let box = Unmanaged<Dependencies>.fromOpaque(context).takeUnretainedValue()
  guard box.api.depKind(dep) == IndexKind.recordDependency else { return true }
  guard let name = indexString(box.api.depName(dep)), let path = indexString(box.api.depPath(dep)),
    !name.isEmpty, !path.isEmpty
  else {
    box.invalid = true
    return false
  }
  box.entries.append((name, path))
  return true
}
private struct Definition: Hashable {
  let usr: String, name: String
  let path: IndexPath
  let line: Int, column: Int
  let extensionUSR: String?
  let eligibleParent: Bool
}

// These rows include ineligible definitions so collisions cannot be hidden by
// witness, USR, or extension filtering.
struct IndexMethodRow {
  let name: String
  let line: Int, column: Int
  let eligible: Bool
}

private struct IndexPosition: Hashable {
  let line: Int, column: Int
}

func matchIndexCandidates(_ candidates: [IndexCandidate], rows: [IndexMethodRow]) -> [Int] {
  var rowsAt: [IndexPosition: [Int]] = [:]
  for (index, row) in rows.enumerated() {
    rowsAt[IndexPosition(line: row.line, column: row.column), default: []].append(index)
  }
  func positions(_ candidate: IndexCandidate) -> [IndexPosition] {
    guard candidate.line > 0, candidate.column > 0 else { return [] }
    let start = IndexPosition(line: candidate.line, column: candidate.column)
    if candidate.escaped && candidate.column < Int.max {
      return [start, IndexPosition(line: candidate.line, column: candidate.column + 1)]
    }
    return candidate.escaped ? [] : [start]
  }
  var candidatesAt: [IndexPosition: Set<Int>] = [:]
  var offsets: [Int: Int] = [:]
  for (index, candidate) in candidates.enumerated() {
    for position in positions(candidate) { candidatesAt[position, default: []].insert(index) }
    offsets[candidate.offset, default: 0] += 1
  }
  var matches: [Int] = []
  for (index, candidate) in candidates.enumerated() {
    guard candidate.offset >= 0, offsets[candidate.offset] == 1, !candidate.name.isEmpty else {
      continue
    }
    let candidatePositions = positions(candidate)
    guard !candidatePositions.isEmpty else { continue }
    let candidateIndices = candidatePositions.reduce(into: Set<Int>()) {
      $0.formUnion(candidatesAt[$1, default: []])
    }
    guard candidateIndices == [index] else { continue }
    let rowIndices = candidatePositions.flatMap { rowsAt[$0, default: []] }
    guard rowIndices.count == 1 else { continue }
    let row = rows[rowIndices[0]]
    let baseName = row.name.utf8.prefix { $0 != 40 }  // "("
    guard row.eligible, baseName.elementsEqual(candidate.name.utf8) else { continue }
    matches.append(candidate.offset)
  }
  return matches.sorted()
}
private final class Occurrences {
  let api: IndexAPI
  let path: IndexPath
  var definitions: Set<Definition> = []
  var witnesses: Set<String> = []
  var extensions: [String: Set<UInt32>] = [:]
  var invalid = false
  init(_ api: IndexAPI, _ path: String) {
    self.api = api
    self.path = IndexPath(path)
  }
}
private final class Relations {
  let api: IndexAPI
  var witness = false
  var parents: [(UInt32, String)] = []
  var extended: [String] = []
  var invalid = false
  init(_ api: IndexAPI) { self.api = api }
}
private let collectRelation: IndexCallback = { context, relation in
  guard let context, let relation else { return false }
  let box = Unmanaged<Relations>.fromOpaque(context).takeUnretainedValue()
  let roles = box.api.relationRoles(relation)
  if roles & IndexRole.overrideOf != 0 { box.witness = true }
  if roles & (IndexRole.childOf | IndexRole.extendedBy) != 0 {
    guard let symbol = box.api.relationSymbol(relation),
      let usr = indexString(box.api.symbolUSR(symbol)), !usr.isEmpty
    else {
      box.invalid = true
      return false
    }
    if roles & IndexRole.childOf != 0 { box.parents.append((box.api.symbolKind(symbol), usr)) }
    if roles & IndexRole.extendedBy != 0 { box.extended.append(usr) }
  }
  return true
}
private let collectOccurrence: IndexCallback = { context, occurrence in
  guard let context, let occurrence else { return false }
  let box = Unmanaged<Occurrences>.fromOpaque(context).takeUnretainedValue()
  let api = box.api
  guard let symbol = api.occurrenceSymbol(occurrence) else {
    box.invalid = true
    return false
  }
  let kind = api.symbolKind(symbol)
  let roles = api.occurrenceRoles(occurrence)
  // extendedBy relates the extended nominal symbol to the extension USR.
  if roles & IndexRole.extendedBy != 0 {
    let rel = Relations(api)
    guard api.relations(occurrence, Unmanaged.passUnretained(rel).toOpaque(), collectRelation),
      !rel.invalid
    else {
      box.invalid = true
      return false
    }
    for ext in rel.extended { box.extensions[ext, default: []].insert(kind) }
  }
  guard IndexKind.methodTypes.contains(kind) else { return true }
  guard let usr = indexString(api.symbolUSR(symbol)), !usr.isEmpty else {
    box.invalid = true
    return false
  }
  let rel = Relations(api)
  guard api.relations(occurrence, Unmanaged.passUnretained(rel).toOpaque(), collectRelation),
    !rel.invalid
  else {
    box.invalid = true
    return false
  }
  if rel.witness || roles & IndexRole.overrideOf != 0 { box.witnesses.insert(usr) }
  // Resolve extension parents after reading all records; protocol extensions
  // and ambiguous or missing extended nominal types remain unknown.
  guard roles & IndexRole.definition != 0,
    let name = indexString(api.symbolName(symbol)), !name.isEmpty
  else { return true }
  let parentKind = rel.parents.count == 1 ? rel.parents[0].0 : nil
  let eligibleParent =
    roles & IndexRole.implicit == 0
    && (parentKind.map { IndexKind.nominalTypes.contains($0) || $0 == IndexKind.extensionType }
      ?? false)
  var line: UInt32 = 0
  var column: UInt32 = 0
  api.lineCol(occurrence, &line, &column)
  guard line > 0, column > 0 else {
    box.invalid = true
    return false
  }
  box.definitions.insert(
    Definition(
      usr: usr, name: name, path: box.path, line: Int(line), column: Int(column),
      extensionUSR: parentKind == IndexKind.extensionType ? rel.parents[0].1 : nil,
      eligibleParent: eligibleParent))
  return true
}

// One inventory is shared across all targets in a request. Units belonging to
// a requested module are opened once and their current record dependencies kept.
private final class IndexInventory {
  var records: [String: String] = [:]
  var coverage: [IndexPath: Int] = [:]
  var invalid = false
}

func ordinaryMethods(library: String, store: String, targets: [IndexTarget]) throws -> [[[Int]]?] {
  guard store.hasPrefix("/") else { throw IndexFailure.invalid }
  let api = try IndexAPI(library)
  var error: IndexPtr?
  let storePtr = store.withCString { api.create($0, &error) }
  if let error {
    api.errorDispose(error)
    throw IndexFailure.invalid
  }
  guard let storePtr else { throw IndexFailure.invalid }
  defer { api.storeDispose(storePtr) }
  let names = UnitNames()
  guard api.units(storePtr, 1, Unmanaged.passUnretained(names).toOpaque(), collectUnit),
    !names.invalid
  else { throw IndexFailure.invalid }

  let requestedModules = Set(targets.map { IndexPath($0.module) })
  var inventories: [IndexPath: IndexInventory] = [:]
  for module in requestedModules { inventories[module] = IndexInventory() }
  for name in names.names {
    let unit = try api.open(api.unitCreate, storePtr, name)
    defer { api.unitDispose(unit) }
    guard let unitModule = indexString(api.unitModule(unit)) else { throw IndexFailure.invalid }
    let module = IndexPath(unitModule)
    guard let inventory = inventories[module] else { continue }
    guard let main = indexString(api.unitMain(unit)) else {
      inventory.invalid = true
      continue
    }
    guard !main.isEmpty else { continue }
    let dependencies = Dependencies(api)
    guard
      api.dependencies(unit, Unmanaged.passUnretained(dependencies).toOpaque(), collectDependency),
      !dependencies.invalid
    else {
      inventory.invalid = true
      continue
    }
    let matches = dependencies.entries.filter { IndexPath($0.1) == IndexPath(main) }
    guard matches.count == 1 else {
      inventory.invalid = true
      continue
    }
    inventory.coverage[IndexPath(main), default: 0] += 1
    let (record, path) = matches[0]
    if let prior = inventory.records[record], IndexPath(prior) != IndexPath(path) {
      inventory.invalid = true
    }
    inventory.records[record] = path
  }

  return targets.map { target in
    try? ordinaryMethods(
      target: target, inventory: inventories[IndexPath(target.module)], api: api, store: storePtr)
  }
}

private func ordinaryMethods(
  target: IndexTarget, inventory: IndexInventory?, api: IndexAPI, store: IndexPtr
) throws -> [[Int]] {
  guard target.files.count == target.candidates.count, !target.module.isEmpty,
    target.files.allSatisfy({ $0.hasPrefix("/") }),
    Set(target.files.map(IndexPath.init)).count == target.files.count
  else { throw IndexFailure.invalid }
  if target.files.isEmpty { return [] }
  guard let inventory, !inventory.invalid,
    target.files.allSatisfy({ inventory.coverage[IndexPath($0)] == 1 }),
    inventory.coverage.values.allSatisfy({ $0 == 1 })
  else { throw IndexFailure.invalid }
  let records = inventory.records
  let storePtr = store
  var definitions: Set<Definition> = []
  var witnesses: Set<String> = []
  var extensions: [String: Set<UInt32>] = [:]
  for (record, path) in records {
    let reader = try api.open(api.recordCreate, storePtr, record)
    defer { api.recordDispose(reader) }
    let box = Occurrences(api, path)
    guard api.occurrences(reader, Unmanaged.passUnretained(box).toOpaque(), collectOccurrence),
      !box.invalid
    else { throw IndexFailure.invalid }
    definitions.formUnion(box.definitions)
    witnesses.formUnion(box.witnesses)
    for (usr, kinds) in box.extensions { extensions[usr, default: []].formUnion(kinds) }
  }
  // Count every definition before eligibility filtering. A repeated USR is
  // ambiguous even if one of its occurrences is a witness.
  var counts: [String: Int] = [:]
  for definition in definitions { counts[definition.usr, default: 0] += 1 }
  let definitionsByPath = Dictionary(grouping: definitions, by: \.path)
  return zip(target.files, target.candidates).map { file, fileCandidates in
    let rows = definitionsByPath[IndexPath(file), default: []].map { def in
      let validExtension: Bool
      if let ext = def.extensionUSR {
        if let kinds = extensions[ext], kinds.count == 1, let kind = kinds.first {
          validExtension = IndexKind.nominalTypes.contains(kind)
        } else {
          validExtension = false
        }
      } else {
        validExtension = true
      }
      return IndexMethodRow(
        name: def.name, line: def.line, column: def.column,
        eligible: def.eligibleParent && counts[def.usr] == 1 && !witnesses.contains(def.usr)
          && validExtension)
    }
    return matchIndexCandidates(fileCandidates, rows: rows)
  }
}
