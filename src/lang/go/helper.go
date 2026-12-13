// qs-go-helper is built with the target Go toolchain. Its input and output are JSON.
package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/doc"
	"go/parser"
	"go/scanner"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"
)

// Only the explicitly test-built helper enables the recover negative control.
var qsIdentityTestMode = ""

type pkg struct {
	ImportPath   string   `json:"import_path"`
	Dir          string   `json:"dir"`
	GoFiles      []string `json:"go_files"`
	CgoFiles     []string `json:"cgo_files"`
	TestFiles    []string `json:"test_files"`
	TestGoFiles  []string `json:"test_go_files"`
	XTestGoFiles []string `json:"x_test_go_files"`
}
type request struct {
	Cmd              string       `json:"cmd"`
	Source           string       `json:"source"`
	Fqn              string       `json:"fqn"`
	WorkspaceRoot    string       `json:"workspace_root"`
	IncludeGenerated bool         `json:"include_generated"`
	IncludeTests     bool         `json:"include_tests"`
	Files            []string     `json:"files"`
	Candidates       []candidate  `json:"candidates"`
	RelPath          string       `json:"rel_path"`
	CleanSHA         string       `json:"clean_sha256"`
	Sites            []renderSite `json:"sites"`
	AllowRecover     bool         `json:"allow_recover_for_test"`
	PackageSymbols   []string     `json:"package_symbols"`
	PackageShadowed  []string     `json:"package_shadowed_predeclared"`
	Packages         []pkg        `json:"packages"`
}
type renderVariant struct {
	Index       int      `json:"index"`
	MutantID    string   `json:"mutant_id"`
	Kind        string   `json:"kind"`
	Body        string   `json:"body"`
	Assignments []string `json:"assignments"`
	ReturnStmts []string `json:"return_stmts"`
}
type renderSite struct {
	SiteID          uint32          `json:"site_id"`
	Slot            int             `json:"slot"`
	Fqn             string          `json:"fqn"`
	BodyStart       int             `json:"body_start_byte"`
	BodyEnd         int             `json:"body_end_byte"`
	IdentityVariant *int            `json:"identity_variant"`
	Variants        []renderVariant `json:"variants"`
}
type renderedVariant struct {
	Index       int    `json:"index"`
	MutantID    string `json:"mutant_id"`
	CallStart   int    `json:"call_start"`
	CallEnd     int    `json:"call_end"`
	HelperStart int    `json:"helper_start"`
	HelperEnd   int    `json:"helper_end"`
}
type renderedSite struct {
	SiteID        uint32            `json:"site_id"`
	PrologueStart int               `json:"prologue_start"`
	PrologueEnd   int               `json:"prologue_end"`
	Variants      []renderedVariant `json:"variants"`
}
type rejectedVariant struct {
	SiteID   uint32 `json:"site_id"`
	Variant  int    `json:"variant"`
	MutantID string `json:"mutant_id"`
	Reason   string `json:"reason"`
}
type candidate struct {
	Name    string `json:"name"`
	Fqn     string `json:"fqn"`
	RelPath string `json:"rel_path"`
	FnStart int    `json:"fn_start_byte"`
	FnEnd   int    `json:"fn_end_byte"`
}
type location struct {
	Name  string `json:"name"`
	Line  int    `json:"line"`
	Start int    `json:"start"`
	End   int    `json:"end"`
}
type function struct {
	Package          string       `json:"package"`
	RelPath          string       `json:"rel_path"`
	Fqn              string       `json:"fqn"`
	FnStart          int          `json:"fn_start_byte"`
	FnEnd            int          `json:"fn_end_byte"`
	BodyStart        int          `json:"body_start_byte"`
	BodyEnd          int          `json:"body_end_byte"`
	StartLine        int          `json:"start_line"`
	EndLine          int          `json:"end_line"`
	Void             bool         `json:"void"`
	VarInitReachable bool         `json:"var_init_reachable"`
	Returns          []returnInfo `json:"returns"`
	TrivialBody      string       `json:"trivial_body,omitempty"`
}
type returnInfo struct {
	TypeSrc string `json:"type_src"`
	Kind    string `json:"kind"`
	Named   bool   `json:"named"`
}
type dropped struct {
	Path   string `json:"path"`
	Fqn    string `json:"fqn"`
	Reason string `json:"reason"`
}
type response struct {
	PatchedSource  string              `json:"patched_source,omitempty"`
	AppliedSites   []renderedSite      `json:"applied_sites"`
	Rejected       []rejectedVariant   `json:"rejected_variants"`
	PhysicalChecks []rejectedVariant   `json:"needs_physical_compile_check"`
	Callers        map[string][]string `json:"callers,omitempty"`
	Functions      []function          `json:"functions"`
	Dropped        []dropped           `json:"dropped"`
	TestLines      map[string][]int    `json:"test_lines,omitempty"`
	PackageSymbols map[string][]string `json:"package_symbols,omitempty"`
	Shadowed       map[string][]string `json:"shadowed_predeclared,omitempty"`
	Locations      []location          `json:"locations,omitempty"`
	Ok             bool                `json:"ok"`
	Error          string              `json:"error,omitempty"`
	Tests          map[string][]string `json:"tests,omitempty"`
}

func isTestName(name, prefix string) bool {
	if !strings.HasPrefix(name, prefix) {
		return false
	}
	if len(name) == len(prefix) {
		return true
	}
	r, _ := utf8.DecodeRuneInString(name[len(prefix):])
	return !unicode.IsLower(r)
}

func isTestFunc(fn *ast.FuncDecl, arg string) bool {
	if fn.Recv != nil || (fn.Type.TypeParams != nil && fn.Type.TypeParams.NumFields() != 0) ||
		(fn.Type.Results != nil && len(fn.Type.Results.List) != 0) || fn.Type.Params == nil ||
		len(fn.Type.Params.List) != 1 || len(fn.Type.Params.List[0].Names) > 1 {
		return false
	}
	ptr, ok := fn.Type.Params.List[0].Type.(*ast.StarExpr)
	if !ok {
		return false
	}
	if name, ok := ptr.X.(*ast.Ident); ok && name.Name == arg {
		return true
	}
	sel, ok := ptr.X.(*ast.SelectorExpr)
	return ok && sel.Sel.Name == arg
}
func catalog(req request) (response, error) {
	result := response{Ok: true, Tests: map[string][]string{}}
	for _, p := range req.Packages {
		names := map[string]bool{}
		internalNames := map[string]bool{}
		externalNames := map[string]bool{}
		add := func(seen map[string]bool, name string) error {
			if seen[name] {
				return fmt.Errorf("duplicate test name %s in %s", name, p.ImportPath)
			}
			seen[name] = true
			names[name] = true
			return nil
		}
		fset := token.NewFileSet()
		for i, name := range append(append([]string{}, p.TestGoFiles...), p.XTestGoFiles...) {
			seen := internalNames
			if i >= len(p.TestGoFiles) {
				seen = externalNames
			}
			file, err := parser.ParseFile(fset, filepath.Join(p.Dir, name), nil, parser.ParseComments)
			if err != nil {
				return response{}, err
			}
			for _, decl := range file.Decls {
				fn, ok := decl.(*ast.FuncDecl)
				if !ok {
					continue
				}
				name := fn.Name.Name
				eligible := false
				if name == "TestMain" {
					eligible = isTestFunc(fn, "T")
				} else {
					eligible = (isTestName(name, "Test") && isTestFunc(fn, "T")) || (isTestName(name, "Fuzz") && isTestFunc(fn, "F"))
				}
				if eligible {
					if err := add(seen, name); err != nil {
						return response{}, err
					}
				}
			}
			for _, ex := range doc.Examples(file) {
				if ex.Output != "" || ex.EmptyOutput {
					if err := add(seen, "Example"+ex.Name); err != nil {
						return response{}, err
					}
				}
			}
		}
		list := make([]string, 0, len(names))
		for name := range names {
			list = append(list, name)
		}
		sort.Strings(list)
		result.Tests[p.ImportPath] = list
	}
	return result, nil
}
func locate(req request) (response, error) {
	fset := token.NewFileSet()
	f, err := parser.ParseFile(fset, "source.go", req.Source, parser.ParseComments)
	if err != nil {
		return response{}, err
	}
	result := response{Ok: true, Locations: []location{}}
	for _, d := range f.Decls {
		fn, ok := d.(*ast.FuncDecl)
		if !ok || fn.Body == nil {
			continue
		}
		name := fn.Name.Name
		if fn.Recv != nil && len(fn.Recv.List) > 0 {
			t := fn.Recv.List[0].Type
			pointer := false
			for {
				switch v := t.(type) {
				case *ast.ParenExpr:
					t = v.X
				case *ast.StarExpr:
					pointer = true
					t = v.X
				case *ast.IndexExpr:
					t = v.X
				case *ast.IndexListExpr:
					t = v.X
				default:
					goto peeled
				}
			}
		peeled:
			if id, ok := t.(*ast.Ident); ok {
				if pointer {
					name = "(*" + id.Name + ")." + name
				} else {
					name = "(" + id.Name + ")." + name
				}
			}
		}
		if req.Fqn != "" && req.Fqn != name && !strings.HasSuffix(req.Fqn, "::"+name) {
			continue
		}
		result.Locations = append(result.Locations, location{Name: name, Line: fset.PositionFor(fn.Pos(), false).Line, Start: fset.PositionFor(fn.Body.Lbrace, false).Offset, End: fset.PositionFor(fn.Body.End(), false).Offset})
	}
	return result, nil
}
func main() {
	var req request
	if err := json.NewDecoder(os.Stdin).Decode(&req); err != nil {
		_ = json.NewEncoder(os.Stdout).Encode(response{Error: err.Error()})
		return
	}
	var result response
	var err error
	switch req.Cmd {
	case "render-file-schema":
		result, err = render(req)
	case "callers":
		result, err = callers(req)
	case "scan", "scan-discovery":
		result, err = scan(req)
	case "locate":
		result, err = locate(req)
	case "catalog-tests":
		result, err = catalog(req)
	default:
		err = fmt.Errorf("unsupported helper command: %s", req.Cmd)
	}
	if err != nil {
		result = response{Error: err.Error()}
	}
	_ = json.NewEncoder(os.Stdout).Encode(result)
}

func reserved(s string) bool {
	return strings.HasPrefix(s, "__qs_rt_") || strings.HasPrefix(s, "__qs_v_") || strings.HasPrefix(s, "__qs_r")
}
func pos(fset *token.FileSet, p token.Pos) int { return fset.PositionFor(p, false).Offset }
func sourceExpr(fset *token.FileSet, src []byte, n ast.Node) string {
	a, b := pos(fset, n.Pos()), pos(fset, n.End())
	if a < 0 || b < a || b > len(src) {
		return ""
	}
	return string(src[a:b])
}
func recvInfo(fn *ast.FuncDecl) (string, bool) {
	if fn.Recv == nil || len(fn.Recv.List) == 0 {
		return "", false
	}
	t := fn.Recv.List[0].Type
	ptr, generic := false, false
	for {
		switch n := t.(type) {
		case *ast.ParenExpr:
			t = n.X
		case *ast.StarExpr:
			ptr = true
			t = n.X
		case *ast.IndexExpr:
			generic = true
			t = n.X
		case *ast.IndexListExpr:
			generic = true
			t = n.X
		default:
			id, ok := t.(*ast.Ident)
			if !ok {
				return "", generic
			}
			if ptr {
				return "(*" + id.Name + ").", generic
			}
			return "(" + id.Name + ").", generic
		}
	}
}
func directiveText(file *ast.File) (bool, map[string]bool) {
	line := false
	linked := map[string]bool{}
	for _, group := range file.Comments {
		for _, c := range group.List {
			s := c.Text
			if strings.HasPrefix(s, "//line ") || strings.HasPrefix(s, "/*line ") {
				line = true
			}
			if strings.HasPrefix(s, "//go:linkname ") {
				parts := strings.Fields(s)
				if len(parts) > 1 {
					linked[parts[1]] = true
				}
			}
		}
	}
	return line, linked
}
func sensitive(fn *ast.FuncDecl) bool {
	if fn.Doc == nil {
		return false
	}
	for _, c := range fn.Doc.List {
		for _, d := range []string{"//go:nosplit", "//go:norace", "//go:systemstack", "//go:uintptrkeepalive", "//go:uintptrescapes", "//export"} {
			if c.Text == d || strings.HasPrefix(c.Text, d+" ") {
				return true
			}
		}
	}
	return false
}
func dangerous(body *ast.BlockStmt, runtimeAliases map[string]bool, runtimeDot bool) string {
	return dangerousAllow(body, runtimeAliases, runtimeDot, false)
}
func dangerousAllow(body *ast.BlockStmt, runtimeAliases map[string]bool, runtimeDot bool, allowRecover bool) string {
	collision := false
	ast.Inspect(body, func(n ast.Node) bool {
		if id, ok := n.(*ast.Ident); ok && reserved(id.Name) {
			collision = true
		}
		return true
	})
	if collision {
		return "reserved identifier collision"
	}
	reason := ""
	ast.Inspect(body, func(n ast.Node) bool {
		if n == nil || reason != "" {
			return false
		}
		if _, ok := n.(*ast.FuncLit); ok {
			return false
		}
		if id, ok := n.(*ast.Ident); ok && reserved(id.Name) {
			reason = "reserved identifier collision"
			return false
		}
		call, ok := n.(*ast.CallExpr)
		if !ok {
			return true
		}
		expr := call.Fun
		for {
			p, ok := expr.(*ast.ParenExpr)
			if !ok {
				break
			}
			expr = p.X
		}
		if id, ok := expr.(*ast.Ident); ok {
			if id.Name == "recover" && !allowRecover {
				reason = "direct recover() depends on call frame depth"
			}
			if runtimeDot && (id.Name == "Caller" || id.Name == "Callers") {
				reason = "stack-sensitive runtime call"
			}
		}
		if sel, ok := expr.(*ast.SelectorExpr); ok {
			if sel.Sel.Name == "Helper" {
				reason = "stack-sensitive Helper call"
			}
			if id, ok := sel.X.(*ast.Ident); ok && runtimeAliases[id.Name] && (sel.Sel.Name == "Caller" || sel.Sel.Name == "Callers") {
				reason = "stack-sensitive runtime call"
			}
		}
		return true
	})
	return reason
}
func scan(req request) (response, error) {
	out := response{Ok: true, Functions: []function{}, Dropped: []dropped{}, TestLines: map[string][]int{}, PackageSymbols: map[string][]string{}, Shadowed: map[string][]string{}}
	for _, p := range req.Packages {
		type parsed struct {
			file    *ast.File
			src     []byte
			name    string
			mutable bool
		}
		var files []parsed
		fset := token.NewFileSet()
		symbols := map[string]bool{}
		shadow := map[string]bool{}
		runtimeBlocked := false
		runtimeReserved := false
		names := append(append(append(append([]string{}, p.GoFiles...), p.CgoFiles...), p.TestGoFiles...), p.XTestGoFiles...)
		names = append(names, p.TestFiles...)
		seen := map[string]bool{}
		for _, name := range names {
			if seen[name] {
				continue
			}
			seen[name] = true
			path := filepath.Join(p.Dir, name)
			src, err := os.ReadFile(path)
			if err != nil {
				return response{}, err
			}
			file, err := parser.ParseFile(fset, path, src, parser.ParseComments)
			if err != nil {
				return response{}, err
			}
			mutable := false
			for _, x := range p.GoFiles {
				if x == name {
					mutable = true
				}
			}
			files = append(files, parsed{file, src, name, mutable})
			if strings.HasSuffix(name, "_test.go") {
				rel, err := filepath.Rel(req.WorkspaceRoot, path)
				if err != nil {
					return response{}, err
				}
				count := strings.Count(string(src), "\n")
				if len(src) > 0 && src[len(src)-1] != '\n' {
					count++
				}
				out.TestLines[filepath.ToSlash(rel)] = []int{1, count}
			}
		}
		var packageName string
		for _, f := range files {
			if f.mutable {
				packageName = f.file.Name.Name
				break
			}
		}
		for _, f := range files {
			if f.file.Name.Name != packageName {
				continue
			}
			for _, d := range f.file.Decls {
				switch x := d.(type) {
				case *ast.FuncDecl:
					if x.Recv == nil {
						symbols[x.Name.Name] = true
					}
				case *ast.GenDecl:
					for _, spec := range x.Specs {
						switch v := spec.(type) {
						case *ast.TypeSpec:
							symbols[v.Name.Name] = true
						case *ast.ValueSpec:
							for _, n := range v.Names {
								symbols[n.Name] = true
							}
						}
					}
				}
			}
		}
		for n := range symbols {
			if reserved(n) {
				runtimeReserved = true
			}
			for _, v := range []string{"error", "bool", "int", "int8", "int16", "int32", "int64", "uint", "uint8", "uint16", "uint32", "uint64", "uintptr", "float32", "float64", "byte", "rune", "string", "nil", "true", "false", "any", "comparable"} {
				if n == v {
					shadow[n] = true
				}
			}
			for _, v := range []string{"uint32", "int32", "bool", "string", "error", "nil", "true", "false"} {
				if n == v {
					runtimeBlocked = true
				}
			}
			out.PackageSymbols[p.ImportPath] = append(out.PackageSymbols[p.ImportPath], n)
		}
		sort.Strings(out.PackageSymbols[p.ImportPath])
		for n := range shadow {
			out.Shadowed[p.ImportPath] = append(out.Shadowed[p.ImportPath], n)
		}
		sort.Strings(out.Shadowed[p.ImportPath])
		// Conservative reachability: package-level initializer names seed a transitive function graph.
		graph := map[string]map[string]bool{}
		reachable := map[string]bool{}
		for _, f := range files {
			if f.file.Name.Name != packageName {
				continue
			}
			for _, d := range f.file.Decls {
				switch x := d.(type) {
				case *ast.FuncDecl:
					if x.Body != nil {
						refs := map[string]bool{}
						ast.Inspect(x.Body, func(n ast.Node) bool {
							if id, ok := n.(*ast.Ident); ok {
								refs[id.Name] = true
							}
							return true
						})
						if graph[x.Name.Name] == nil {
							graph[x.Name.Name] = map[string]bool{}
						}
						for name := range refs {
							graph[x.Name.Name][name] = true
						}
					}
				case *ast.GenDecl:
					if x.Tok == token.VAR {
						for _, spec := range x.Specs {
							v, ok := spec.(*ast.ValueSpec)
							if !ok {
								continue
							}
							for _, init := range v.Values {
								ast.Inspect(init, func(n ast.Node) bool {
									if id, ok := n.(*ast.Ident); ok {
										reachable[id.Name] = true
									}
									return true
								})
							}
						}
					}
				}
			}
		}
		for changed := true; changed; {
			changed = false
			for n := range reachable {
				for ref := range graph[n] {
					if !reachable[ref] {
						reachable[ref] = true
						changed = true
					}
				}
			}
		}
		for _, f := range files {
			if !f.mutable {
				continue
			}
			if ast.IsGenerated(f.file) && !req.IncludeGenerated {
				continue
			}
			lineDirective, linked := directiveText(f.file)
			aliases := map[string]bool{}
			dot := false
			badImport := false
			for _, imp := range f.file.Imports {
				raw, err := strconv.Unquote(imp.Path.Value)
				if err != nil {
					return response{}, fmt.Errorf("invalid import path: %w", err)
				}
				alias := filepath.Base(raw)
				if imp.Name != nil {
					alias = imp.Name.Name
				}
				if reserved(alias) {
					badImport = true
				}
				if raw == "runtime" {
					if alias == "." {
						dot = true
					} else {
						aliases[alias] = true
					}
				}
			}
			rel, err := filepath.Rel(req.WorkspaceRoot, filepath.Join(p.Dir, f.name))
			if err != nil {
				return response{}, err
			}
			rel = filepath.ToSlash(rel)
			for _, d := range f.file.Decls {
				fn, ok := d.(*ast.FuncDecl)
				if !ok {
					continue
				}
				recv, generic := recvInfo(fn)
				fqn := p.ImportPath + "::" + recv + fn.Name.Name
				reason := ""
				switch {
				case lineDirective:
					reason = "line directive"
				case fn.Body == nil:
					reason = "bodyless function"
				case fn.Name.Name == "_":
					reason = "blank function name"
				case fn.Name.Name == "init":
					reason = "package init function not supported"
				case generic:
					reason = "generic receiver method"
				case linked[fn.Name.Name] || sensitive(fn):
					reason = "sensitive compiler directive"
				case runtimeReserved || (runtimeBlocked && req.Cmd != "scan-discovery") || badImport:
					reason = "reserved or shadowed package identifier"
				}
				for _, list := range []*ast.FieldList{fn.Recv, fn.Type.TypeParams, fn.Type.Params, fn.Type.Results} {
					if list == nil {
						continue
					}
					for _, field := range list.List {
						for _, name := range field.Names {
							if reserved(name.Name) {
								reason = "reserved identifier collision"
							}
							if list == fn.Type.TypeParams && name.Name == "_" {
								reason = "blank type parameter"
							}
						}
					}
				}
				if reason == "" {
					reason = dangerous(fn.Body, aliases, dot)
				}
				if reason != "" {
					out.Dropped = append(out.Dropped, dropped{rel, fqn, reason})
					continue
				}
				start, end := fset.PositionFor(fn.Pos(), false), fset.PositionFor(fn.End(), false)
				entry := function{Package: p.ImportPath, RelPath: rel, Fqn: fqn, FnStart: start.Offset, FnEnd: end.Offset, BodyStart: pos(fset, fn.Body.Lbrace), BodyEnd: pos(fset, fn.Body.End()), StartLine: start.Line, EndLine: end.Line, Void: fn.Type.Results == nil || len(fn.Type.Results.List) == 0, VarInitReachable: reachable[fn.Name.Name], Returns: []returnInfo{}}
				if len(fn.Body.List) == 0 {
					entry.TrivialBody = "{}"
				} else if len(fn.Body.List) == 1 {
					if ret, ok := fn.Body.List[0].(*ast.ReturnStmt); ok {
						if len(ret.Results) == 0 {
							entry.TrivialBody = "{return}"
						}
						if len(ret.Results) == 1 {
							switch ret.Results[0].(type) {
							case *ast.Ident, *ast.BasicLit, *ast.UnaryExpr:
								entry.TrivialBody = "{return" + sourceExpr(fset, f.src, ret.Results[0]) + "}"
							}
						}
					}
				}
				params := map[string]bool{}
				if fn.Type.TypeParams != nil {
					for _, field := range fn.Type.TypeParams.List {
						for _, id := range field.Names {
							params[id.Name] = true
						}
					}
				}
				if fn.Type.Results != nil {
					for _, field := range fn.Type.Results.List {
						text := sourceExpr(fset, f.src, field.Type)
						kind := "other"
						if !shadow["nil"] && !params["nil"] {
							switch t := field.Type.(type) {
							case *ast.StarExpr, *ast.MapType, *ast.ChanType, *ast.InterfaceType, *ast.FuncType:
								kind = "nilable"
							case *ast.ArrayType:
								if t.Len == nil {
									kind = "nilable"
								}
							}
						}

						if !shadow[text] && !params[text] && !(text == "bool" && (params["true"] || params["false"])) && !(text == "error" && params["nil"]) {
							switch text {
							case "error":
								kind = "error"
							case "bool":
								kind = "bool"
							case "string":
								kind = "string"
							case "int", "int8", "int16", "int32", "int64", "rune":
								kind = "signed_int"
							case "uint", "uint8", "uint16", "uint32", "uint64", "uintptr", "byte":
								kind = "unsigned_int"
							case "float32", "float64":
								kind = "float"
							}
						}
						count := len(field.Names)
						if count == 0 {
							count = 1
						}
						for i := 0; i < count; i++ {
							entry.Returns = append(entry.Returns, returnInfo{text, kind, len(field.Names) > 0})
						}
					}
				}
				out.Functions = append(out.Functions, entry)
			}
		}
	}
	return out, nil
}

func callers(req request) (response, error) {
	result := response{Ok: true, Callers: map[string][]string{}}
	for _, path := range req.Files {
		if (!req.IncludeTests && strings.HasSuffix(path, "_test.go")) || !strings.HasSuffix(path, ".go") {
			continue
		}
		src, err := os.ReadFile(filepath.Join(req.WorkspaceRoot, path))
		if err != nil {
			return response{}, err
		}
		fset := token.NewFileSet()
		f := fset.AddFile(path, -1, len(src))
		var scan scanner.Scanner
		scan.Init(f, src, nil, scanner.ScanComments)
		matched := map[string]bool{}
		for {
			p, tok, literal := scan.Scan()
			if tok == token.EOF {
				break
			}
			if tok != token.IDENT {
				continue
			}
			offset := f.Offset(p)
			for _, c := range req.Candidates {
				if literal == c.Name && !(path == c.RelPath && offset >= c.FnStart && offset < c.FnEnd) {
					matched[c.Fqn] = true
				}
			}
		}
		for name := range matched {
			result.Callers[name] = append(result.Callers[name], path)
		}
	}
	for name := range result.Callers {
		sort.Strings(result.Callers[name])
	}
	return result, nil
}

func selectorCounts(node ast.Node, aliases map[string]bool) map[string]int {
	counts := map[string]int{}
	ast.Inspect(node, func(n ast.Node) bool {
		sel, ok := n.(*ast.SelectorExpr)
		if !ok {
			return true
		}
		id, ok := sel.X.(*ast.Ident)
		if ok && id.Obj == nil && aliases[id.Name] {
			counts[id.Name]++
		}
		return true
	})
	return counts
}

type pendingHelper struct {
	site    int
	variant int
	text    string
}

func render(req request) (response, error) {
	if req.AllowRecover && qsIdentityTestMode != "enabled" {
		return response{}, fmt.Errorf("identity recover bypass requires test helper")
	}
	path := filepath.Join(req.WorkspaceRoot, req.RelPath)
	src, err := os.ReadFile(path)
	if err != nil {
		return response{}, err
	}
	digest := sha256.Sum256(src)
	if hex.EncodeToString(digest[:]) != strings.ToLower(req.CleanSHA) {
		return response{}, fmt.Errorf("clean sha256 mismatch")
	}
	fset := token.NewFileSet()
	file, err := parser.ParseFile(fset, path, src, parser.ParseComments)
	if err != nil {
		return response{}, err
	}
	lineDirective, linked := directiveText(file)
	if lineDirective {
		return response{}, fmt.Errorf("line directives are unsupported")
	}
	aliases := map[string]bool{}
	dot := false
	for _, imp := range file.Imports {
		raw, err := strconv.Unquote(imp.Path.Value)
		if err != nil {
			return response{}, fmt.Errorf("invalid import path: %w", err)
		}
		alias := filepath.Base(raw)
		if imp.Name != nil {
			alias = imp.Name.Name
		}
		if reserved(alias) {
			return response{}, fmt.Errorf("reserved import alias")
		}
		if raw == "runtime" {
			if alias == "." {
				dot = true
			} else {
				aliases[alias] = true
			}
		}
	}
	importAliases := map[string]bool{}
	ambiguousImports := false
	for _, imp := range file.Imports {
		raw, err := strconv.Unquote(imp.Path.Value)
		if err != nil {
			return response{}, fmt.Errorf("invalid import path: %w", err)
		}
		name := filepath.Base(raw)
		if imp.Name != nil {
			name = imp.Name.Name
		}
		if name == "_" {
			continue
		}
		if name == "." {
			ambiguousImports = true
			continue
		}
		if !token.IsIdentifier(name) {
			ambiguousImports = true
			continue
		}
		importAliases[name] = true
		if imp.Name == nil && selectorCounts(file, map[string]bool{name: true})[name] == 0 {
			ambiguousImports = true
		}
	}
	functions := map[int]*ast.FuncDecl{}
	for _, d := range file.Decls {
		if fn, ok := d.(*ast.FuncDecl); ok && fn.Body != nil {
			functions[pos(fset, fn.Body.Lbrace)] = fn
		}
	}
	sort.Slice(req.Sites, func(i, j int) bool { return req.Sites[i].BodyStart < req.Sites[j].BodyStart })
	result := response{Ok: true, AppliedSites: []renderedSite{}, Rejected: []rejectedVariant{}, PhysicalChecks: []rejectedVariant{}}
	out := make([]byte, 0, len(src))
	cursor := 0
	pending := []pendingHelper{}
	slots := map[int]bool{}
	for _, site := range req.Sites {
		fn := functions[site.BodyStart]
		if fn == nil || site.BodyStart < cursor || site.BodyEnd != pos(fset, fn.Body.End()) || site.Slot < 0 || slots[site.Slot] {
			return response{}, fmt.Errorf("invalid or overlapping schema site")
		}
		slots[site.Slot] = true
		for _, name := range req.PackageSymbols {
			if reserved(name) {
				return response{}, fmt.Errorf("reserved package identifier")
			}
		}
		for _, name := range req.PackageShadowed {
			for _, blocked := range []string{"uint32", "int32", "bool", "string", "error", "nil", "true", "false"} {
				if name == blocked {
					return response{}, fmt.Errorf("shadowed runtime identifier: %s", name)
				}
			}
		}
		recv, generic := recvInfo(fn)
		if site.Fqn != "" && !strings.HasSuffix(site.Fqn, "::"+recv+fn.Name.Name) {
			return response{}, fmt.Errorf("schema function name mismatch")
		}
		if generic || fn.Name.Name == "_" || fn.Name.Name == "init" || sensitive(fn) || linked[fn.Name.Name] {
			return response{}, fmt.Errorf("unsupported original function")
		}
		originalProblem := dangerous(fn.Body, aliases, dot)
		if originalProblem != "" && !(originalProblem == "direct recover() depends on call frame depth" && req.AllowRecover && len(site.Variants) == 1 && site.Variants[0].Kind == "identity_clone" && dangerousAllow(fn.Body, aliases, dot, true) == "") {
			return response{}, fmt.Errorf("unsupported original body: %s", originalProblem)
		}
		// Construct helper signatures from the original physical declaration.
		tpDecl, tpArgs := "", ""
		typeNames := map[string]bool{}
		if fn.Type.TypeParams != nil {
			tpDecl = sourceExpr(fset, src, fn.Type.TypeParams)
			var names []string
			for _, f := range fn.Type.TypeParams.List {
				for _, n := range f.Names {
					names = append(names, n.Name)
					typeNames[n.Name] = true
				}
			}
			tpArgs = "[" + strings.Join(names, ", ") + "]"
		}
		var decls, args []string
		for _, fields := range []*ast.FieldList{fn.Recv, fn.Type.Params} {
			if fields == nil {
				continue
			}
			for _, field := range fields.List {
				typ := sourceExpr(fset, src, field.Type)
				for _, name := range field.Names {
					if name.Name == "_" {
						continue
					}
					if reserved(name.Name) {
						return response{}, fmt.Errorf("reserved signature identifier")
					}
					decls = append(decls, name.Name+" "+typ)
					arg := name.Name
					if _, ok := field.Type.(*ast.Ellipsis); ok {
						arg += "..."
					}
					args = append(args, arg)
				}
			}
		}
		results := ""
		if fn.Type.Results != nil {
			results = " " + sourceExpr(fset, src, fn.Type.Results)
		}
		hasResults := fn.Type.Results != nil && len(fn.Type.Results.List) > 0
		out = append(out, src[cursor:site.BodyStart+1]...)
		entry := renderedSite{SiteID: site.SiteID, PrologueStart: len(out), Variants: []renderedVariant{}}
		out = append(out, fmt.Sprintf(" switch __qs_rt_active(0x%08x, %d) {", site.SiteID, site.Slot)...)
		for _, variant := range site.Variants {
			reason := ""
			needsPhysical := ambiguousImports
			body := variant.Body
			if variant.Kind == "identity_clone" {
				body = string(src[site.BodyStart:site.BodyEnd])
			}
			if variant.Kind != "edited" && variant.Kind != "identity_clone" && variant.Kind != "builtin_result" {
				reason = "unknown variant kind"
			}
			if variant.Kind == "edited" || variant.Kind == "identity_clone" {
				physical := append(append(append([]byte{}, src[:site.BodyStart]...), []byte(body)...), src[site.BodyEnd:]...)
				fs := token.NewFileSet()
				parsed, e := parser.ParseFile(fs, path, physical, parser.ParseComments)
				if e != nil {
					reason = "invalid physical edit: " + e.Error()
				} else {
					if has, _ := directiveText(parsed); has {
						reason = "edited file has line directive"
					}
					for _, group := range parsed.Comments {
						for _, comment := range group.List {
							start, end := pos(fs, comment.Pos()), pos(fs, comment.End())
							if start < site.BodyStart+len(body) && end > site.BodyStart && (strings.HasPrefix(comment.Text, "//go:") || strings.HasPrefix(comment.Text, "//export")) {
								reason = "edited body contains directive"
							}
						}
					}
					var found *ast.FuncDecl
					for _, d := range parsed.Decls {
						if f, ok := d.(*ast.FuncDecl); ok && f.Body != nil && pos(fs, f.Body.Lbrace) == site.BodyStart {
							found = f
							break
						}
					}
					if found == nil || pos(fs, found.Body.End()) != site.BodyStart+len(body) {
						reason = "edited body did not preserve function"
					} else {
						before, after := selectorCounts(fn.Body, importAliases), selectorCounts(found.Body, importAliases)
						for name, count := range before {
							if after[name] < count {
								needsPhysical = true
							}
						}
						problem := dangerousAllow(found.Body, aliases, dot, variant.Kind == "identity_clone" && req.AllowRecover)
						if problem != "" {
							reason = problem
						}
					}
				}
			}
			if reason != "" {
				result.Rejected = append(result.Rejected, rejectedVariant{site.SiteID, variant.Index, variant.MutantID, reason})
				continue
			}
			if variant.Kind == "edited" && needsPhysical {
				result.PhysicalChecks = append(result.PhysicalChecks, rejectedVariant{site.SiteID, variant.Index, variant.MutantID, "physical compile required"})
			}
			helperName := fmt.Sprintf("__qs_v_%08x_%d", site.SiteID, variant.Index)
			callStart := len(out)
			arglist := strings.Join(args, ", ")
			if variant.Kind == "builtin_result" {
				arglist = ""
			}
			call := helperName + tpArgs + "(" + arglist + ")"
			if hasResults {
				out = append(out, fmt.Sprintf(" case %d: return %s;", variant.Index, call)...)
			} else {
				out = append(out, fmt.Sprintf(" case %d: %s; return;", variant.Index, call)...)
			}
			rv := renderedVariant{Index: variant.Index, MutantID: variant.MutantID, CallStart: callStart, CallEnd: len(out)}
			entry.Variants = append(entry.Variants, rv)
			signature := "func " + helperName + tpDecl + "(" + strings.Join(decls, ", ") + ")" + results + " " + body
			if variant.Kind == "builtin_result" {
				var ret []string
				if fn.Type.Results != nil {
					index := 0
					for _, field := range fn.Type.Results.List {
						count := len(field.Names)
						if count == 0 {
							count = 1
						}
						for i := 0; i < count; i++ {
							name := fmt.Sprintf("__qs_r%d", index)
							for typeNames[name] {
								index++
								name = fmt.Sprintf("__qs_r%d", index)
							}
							ret = append(ret, name+" "+sourceExpr(fset, src, field.Type))
							index++
						}
					}
				}
				resultDecl := ""
				if len(ret) > 0 {
					resultDecl = " (" + strings.Join(ret, ", ") + ")"
				}
				stmts := append(append([]string{}, variant.Assignments...), variant.ReturnStmts...)
				stmts = append(stmts, "return")
				signature = "func " + helperName + tpDecl + "()" + resultDecl + " { " + strings.Join(stmts, "; ") + " }"
			}
			pending = append(pending, pendingHelper{len(result.AppliedSites), len(entry.Variants) - 1, "\n" + signature + "\n"})
		}
		if site.IdentityVariant != nil {
			out = append(out, fmt.Sprintf(" case %d: ;", *site.IdentityVariant)...)
		}
		out = append(out, []byte(" };")...)
		entry.PrologueEnd = len(out)
		result.AppliedSites = append(result.AppliedSites, entry)
		cursor = site.BodyStart + 1
	}
	out = append(out, src[cursor:]...)
	for _, helper := range pending {
		start := len(out)
		out = append(out, []byte(helper.text)...)
		v := &result.AppliedSites[helper.site].Variants[helper.variant]
		v.HelperStart = start
		v.HelperEnd = len(out)
	}
	result.PatchedSource = string(out)
	return result, nil
}
