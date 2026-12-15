package main

import (
	"go/scanner"
	"go/token"
	"slices"
	"strings"
)

type builtinVariant struct {
	Replacement string   `json:"replacement"`
	Assignments []string `json:"builtin_assignments"`
}

func variants(f function, shadowed []string) []builtinVariant {
	available := func(names ...string) bool {
		for _, n := range names {
			for _, s := range shadowed {
				if n == s {
					return false
				}
			}
		}
		return true
	}
	out := []builtinVariant{}
	add := func(replacement, assignment string) {
		assignments := []string{}
		if assignment != "" {
			assignments = append(assignments, assignment)
		}
		out = append(out, builtinVariant{replacement, assignments})
	}
	r := f.Returns
	switch {
	case len(r) == 0:
		add("{}", "")
	case len(r) == 1:
		switch r[0].Kind {
		case "bool":
			if available("bool", "true", "false") {
				add("{ return true }", "__qs_r0 = true")
				add("{ return false }", "")
				break
			}
			add("{ return }", "")
		case "signed_int", "float":
			add("{ return 0 }", "")
			add("{ return 1 }", "__qs_r0 = 1")
			add("{ return -1 }", "__qs_r0 = -1")
		case "unsigned_int":
			add("{ return 0 }", "")
			add("{ return 1 }", "__qs_r0 = 1")
		case "string":
			add("{ return \"\" }", "")
			add("{ return \"xyzzy\" }", "__qs_r0 = \"xyzzy\"")
		case "error":
			if available("error", "nil") {
				add("{ return nil }", "")
				add("{ return __qs_rt_err() }", "__qs_r0 = __qs_rt_err()")
				break
			}
			add("{ return }", "")
		case "nilable":
			if available("nil") {
				add("{ return nil }", "")
				break
			}
			add("{ return }", "")
		default:
			add("{ return }", "")
		}
	case len(r) == 2 && r[1].Kind == "error" && available("error", "nil"):
		add("{ return }", "")
		add("{ __qs_r1 = __qs_rt_err(); return }", "__qs_r1 = __qs_rt_err()")
		switch r[0].Kind {
		case "bool":
			if available("bool", "true", "false") {
				add("{ __qs_r0 = true; return }", "__qs_r0 = true")
			}
		case "signed_int", "unsigned_int", "float":
			add("{ __qs_r0 = 1; return }", "__qs_r0 = 1")
		case "string":
			add("{ __qs_r0 = \"xyzzy\"; return }", "__qs_r0 = \"xyzzy\"")
		}
	case len(r) == 2 && r[1].Kind == "bool" && available("bool", "true", "false"):
		add("{ return }", "")
		add("{ __qs_r1 = true; return }", "__qs_r1 = true")
	default:
		add("{ return }", "")
	}
	return out
}

type scannedToken struct {
	kind token.Token
	text string
}

// Preserve the previous comparison's conservative treatment of adjacent minus
// and ambiguous numeric boundaries; comments remain significant. Implicit
// semicolons are omitted because whitespace was previously ignored.
func comparableTokens(src []byte) ([]scannedToken, bool) {
	fset := token.NewFileSet()
	file := fset.AddFile("body.go", -1, len(src))
	var s scanner.Scanner
	valid := true
	s.Init(file, src, func(_ token.Position, _ string) { valid = false }, scanner.ScanComments)
	result := []scannedToken{}
	for {
		pos, tok, lit := s.Scan()
		if tok == token.EOF {
			break
		}
		offset := file.Offset(pos)
		if tok == token.SEMICOLON && lit == "\n" {
			continue
		}
		if tok == token.SUB && offset > 0 && !strings.ContainsRune(" \t\n\r\v\f", rune(src[offset-1])) {
			valid = false
		}
		if tok == token.FLOAT || tok == token.IMAG {
			valid = false
		}
		if lit == "" {
			lit = tok.String()
		}
		result = append(result, scannedToken{tok, lit})
	}
	return result, valid
}
func expand(f function, shadowed []string, source []byte) []builtinVariant {
	choices := variants(f, shadowed)
	start, end := f.BodyStart, f.BodyEnd
	if start < 0 || end < start || end > len(source) {
		return choices
	}
	original, ok := comparableTokens(source[start:end])
	if !ok {
		return choices
	}
	kept := make([]builtinVariant, 0, len(choices))
	for _, v := range choices {
		other, valid := comparableTokens([]byte(v.Replacement))
		if !valid || !slices.Equal(original, other) {
			kept = append(kept, v)
		}
	}
	return kept
}
