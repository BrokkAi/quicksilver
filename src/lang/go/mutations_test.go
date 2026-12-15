package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

func testFn(kinds ...string) function {
	f := function{}
	for _, kind := range kinds {
		f.Returns = append(f.Returns, returnInfo{Kind: kind})
	}
	return f
}
func TestVariants(t *testing.T) {
	tests := []struct {
		kinds []string
		want  []string
	}{
		{nil, []string{"{}"}},
		{[]string{"bool"}, []string{"{ return true }", "{ return false }"}},
		{[]string{"signed_int"}, []string{"{ return 0 }", "{ return 1 }", "{ return -1 }"}},
		{[]string{"float"}, []string{"{ return 0 }", "{ return 1 }", "{ return -1 }"}},
		{[]string{"unsigned_int"}, []string{"{ return 0 }", "{ return 1 }"}},
		{[]string{"string"}, []string{"{ return \"\" }", "{ return \"xyzzy\" }"}},
		{[]string{"error"}, []string{"{ return nil }", "{ return __qs_rt_err() }"}},
		{[]string{"nilable"}, []string{"{ return nil }"}},
		{[]string{"other"}, []string{"{ return }"}},
		{[]string{"bool", "error"}, []string{"{ return }", "{ __qs_r1 = __qs_rt_err(); return }", "{ __qs_r0 = true; return }"}},
		{[]string{"other", "bool"}, []string{"{ return }", "{ __qs_r1 = true; return }"}},
		{[]string{"other", "other"}, []string{"{ return }"}},
	}
	for _, tt := range tests {
		got := []string{}
		for _, v := range variants(testFn(tt.kinds...), nil) {
			got = append(got, v.Replacement)
		}
		if !reflect.DeepEqual(got, tt.want) {
			t.Errorf("%v: got %q want %q", tt.kinds, got, tt.want)
		}
	}
	for _, name := range []string{"bool", "true", "false"} {
		got := variants(testFn("bool"), []string{name})
		if len(got) != 1 || got[0].Replacement != "{ return }" {
			t.Errorf("shadow %s: %v", name, got)
		}
	}
	if got := variants(testFn("other", "error"), nil)[1].Assignments; !reflect.DeepEqual(got, []string{"__qs_r1 = __qs_rt_err()"}) {
		t.Fatal(got)
	}
}
func TestExpandConservative(t *testing.T) {
	f := testFn("bool")
	cases := []struct {
		source string
		want   int
	}{
		{"{ return true }", 1}, {"{\n return true\n}", 1}, {"{ return false }", 1}, {"{ return /* comment */ true }", 2}, {"{ returntrue }", 2}, {"{ return \"unfinished }", 2},
	}
	for _, tt := range cases {
		f.BodyEnd = len(tt.source)
		r := expand(f, nil, []byte(tt.source))
		if len(r) != tt.want {
			t.Errorf("%q: %v", tt.source, r)
		}
	}
	for _, src := range []string{"return-1", "1.0", "\"unfinished"} {
		if _, ok := comparableTokens([]byte(src)); ok {
			t.Errorf("expected conservative rejection %q", src)
		}
	}
	f.BodyStart = 100
	f.BodyEnd = 101
	if len(expand(f, nil, []byte("x"))) != 2 {
		t.Fatal("invalid bounds suppressed")
	}
}
func TestProductionOperations(t *testing.T) {
	dir := t.TempDir()
	source := "package p\nfunc F() bool { return true }\n"
	testSource := "package p\nimport \"testing\"\nfunc TestF(t *testing.T) { F() }\n"
	if err := os.WriteFile(filepath.Join(dir, "p.go"), []byte(source), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "p_test.go"), []byte(testSource), 0600); err != nil {
		t.Fatal(err)
	}
	p := pkg{ImportPath: "example/p", Dir: dir, GoFiles: []string{"p.go"}, TestGoFiles: []string{"p_test.go"}}
	sum := sha256.Sum256([]byte(source))
	requests := []request{
		{Cmd: "scan", WorkspaceRoot: dir, Packages: []pkg{p}},
		{Cmd: "scan-discovery", WorkspaceRoot: dir, Packages: []pkg{p}},
		{Cmd: "catalog-tests", Packages: []pkg{p}},
		{Cmd: "callers", WorkspaceRoot: dir, Files: []string{"p_test.go"}, IncludeTests: true, Candidates: []candidate{{Name: "F", Fqn: "example/p::F", RelPath: "p.go"}}},
		{Cmd: "render-file-schema", WorkspaceRoot: dir, RelPath: "p.go", CleanSHA: hex.EncodeToString(sum[:])},
	}

	results := make([]response, 0, len(requests))
	for _, req := range requests {
		req.Version = protocolVersion
		resp := execute(req)
		if !resp.Ok {
			t.Fatalf("%s: %+v", req.Cmd, resp)
		}
		results = append(results, resp)
	}

	if len(results[0].Functions) != 1 || results[0].Functions[0].BuiltinVariants != nil {
		t.Fatalf("scan: %+v", results[0])
	}
	if len(results[1].Functions) != 1 || results[1].Functions[0].BuiltinVariants == nil {
		t.Fatalf("discovery: %+v", results[1])
	}
	want := []builtinVariant{{Replacement: "{ return false }", Assignments: []string{}}}
	if !reflect.DeepEqual(*results[1].Functions[0].BuiltinVariants, want) {
		t.Fatalf("variants: %+v", results[1].Functions[0])
	}
	if !reflect.DeepEqual(results[2].Tests["example/p"], []string{"TestF"}) {
		t.Fatalf("catalog: %+v", results[2])
	}
	if !reflect.DeepEqual(results[3].Callers["example/p::F"], []string{"p_test.go"}) {
		t.Fatalf("callers: %+v", results[3])
	}
	if results[4].PatchedSource != source {
		t.Fatalf("render: %+v", results[4])
	}
}
func TestJSONBoundary(t *testing.T) {
	var out bytes.Buffer
	serve(bytes.NewBufferString(`{"version":2,"cmd":"locate","source":"package p\nfunc F() {}"}`), &out)
	var got response
	if err := json.Unmarshal(out.Bytes(), &got); err != nil || got.Version != protocolVersion || !got.Ok || len(got.Locations) != 1 {
		t.Fatalf("%s: %v", out.String(), err)
	}
	out.Reset()
	serve(bytes.NewBufferString(`{"version":1,"cmd":"locate"}`), &out)
	got = response{}
	if err := json.Unmarshal(out.Bytes(), &got); err != nil || got.Error == "" || got.Ok {
		t.Fatalf("old version: %s: %v", out.String(), err)
	}
	out.Reset()
	serve(bytes.NewBufferString(`{"cmd":"locate"}`), &out)
	got = response{}
	if err := json.Unmarshal(out.Bytes(), &got); err != nil || got.Error == "" || got.Ok {
		t.Fatalf("missing version: %s: %v", out.String(), err)
	}
}

// Every response uses sequences for the required list fields, including protocol errors.
func TestResponseJSONSequences(t *testing.T) {
	for _, input := range []string{`{"cmd":"scan-discovery"}`, `{"version":1,"cmd":"scan"}`, `{`, `{"version":2,"cmd":"scan","packages":[]}`, `{"version":2,"cmd":"catalog-tests","packages":[]}`} {
		var out bytes.Buffer
		serve(bytes.NewBufferString(input), &out)
		var fields map[string]json.RawMessage
		if err := json.Unmarshal(out.Bytes(), &fields); err != nil {
			t.Fatalf("%s: %v", input, err)
		}
		for _, name := range []string{"functions", "dropped", "applied_sites", "rejected_variants", "needs_physical_compile_check"} {
			var values []json.RawMessage
			if err := json.Unmarshal(fields[name], &values); err != nil || values == nil {
				t.Fatalf("%s: %s=%s: %v", input, name, fields[name], err)
			}
		}
	}
}
func TestReservedDeclaredImportDiscovery(t *testing.T) {
	dir := t.TempDir()
	files := map[string]string{
		"implicit.go": "package res\nimport \"example.com/res/safe\"\nvar _ = __qs_rt_dep.Value\nfunc F() int { return 1 }\n",
		"aliased.go":  "package res\nimport ok \"example.com/res/safe\"\nvar _ = ok.Value\nfunc G() int { return 2 }\n",
	}
	for name, source := range files {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(source), 0600); err != nil {
			t.Fatal(err)
		}
	}
	for _, cmd := range []string{"scan", "scan-discovery"} {
		req := request{Version: protocolVersion, Cmd: cmd, WorkspaceRoot: dir, ImportNames: map[string]string{"example.com/res/safe": "__qs_rt_dep"}, Packages: []pkg{{ImportPath: "example.com/res", Dir: dir, GoFiles: []string{"implicit.go", "aliased.go"}}}}
		raw, err := json.Marshal(req)
		if err != nil {
			t.Fatal(err)
		}
		var out bytes.Buffer
		serve(bytes.NewReader(raw), &out)
		var result response
		if err := json.Unmarshal(out.Bytes(), &result); err != nil {
			t.Fatal(err)
		}
		if !result.Ok || result.Version != protocolVersion {
			t.Fatalf("%s: %s", cmd, out.String())
		}
		if len(result.Dropped) != 1 || result.Dropped[0].Fqn != "example.com/res::F" || result.Dropped[0].Reason != "reserved or shadowed package identifier" {
			t.Fatalf("%s dropped: %+v", cmd, result.Dropped)
		}
		if len(result.Functions) != 1 || result.Functions[0].Fqn != "example.com/res::G" {
			t.Fatalf("%s functions: %+v", cmd, result.Functions)
		}
		if cmd == "scan-discovery" && result.Functions[0].BuiltinVariants == nil {
			t.Fatal("missing discovery variants")
		}
	}
}
