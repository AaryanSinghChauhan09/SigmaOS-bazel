//! Bazel BUILD-file parser (Starlark subset).
//!
//! Parses the rule-call subset used by BUILD/BUILD.bazel files:
//! `load()`, `package()`, `exports_files()`, `filegroup()`,
//! `cc_library`/`cc_binary`, `genrule()`, `sh_binary`/`sh_test`,
//! `py_library`/`py_binary`, `java_library`, `proto_library`,
//! `alias()`, plus `select()` config-conditioned dicts.
//! Not a full Starlark interpreter — just the declarative surface.

use std::collections::BTreeMap;

/// A BUILD file's contents.
#[derive(Debug, Clone, Default)]
pub struct BuildFile {
    /// Package-relative path of this BUILD file.
    pub path: String,
    /// `load("//pkg:file.bzl", "sym", sym2 = orig)` imports.
    pub loads: Vec<Load>,
    /// `package(default_visibility = [...])` attrs.
    pub package_attrs: BTreeMap<String, StarlarkValue>,
    /// Top-level rule calls in order.
    pub rules: Vec<Rule>,
    /// Bare `exports_files([...])` entries.
    pub exports_files: Vec<String>,
}

/// A load() statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Load {
    /// Label of the .bzl file (e.g. "//tools:defs.bzl").
    pub label: String,
    /// Imported symbols (local name -> original name).
    pub symbols: Vec<(String, String)>,
}

/// A rule invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    /// Rule kind: cc_library, genrule, sh_binary, …
    pub kind: String,
    /// `name` attribute (required for most rules).
    pub name: String,
    /// All attributes as Starlark values.
    pub attrs: BTreeMap<String, StarlarkValue>,
    /// Line number for diagnostics.
    pub line: usize,
}

/// Starlark value subset.
#[derive(Debug, Clone, PartialEq)]
pub enum StarlarkValue {
    Str(String),
    Int(i64),
    Bool(bool),
    List(Vec<StarlarkValue>),
    Dict(BTreeMap<String, StarlarkValue>),
    /// `select({cond: val, ...}, no_match_error=...)` — stored raw.
    Select {
        cases: BTreeMap<String, StarlarkValue>,
        no_match: Option<String>,
    },
    /// `Label("//foo:bar")` — kept as string w/ marker.
    Label(String),
    /// `glob([...])`.
    Glob(Vec<String>),
    /// `None`.
    None,
}

impl StarlarkValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            StarlarkValue::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_list(&self) -> Option<&[StarlarkValue]> {
        match self {
            StarlarkValue::List(l) => Some(l),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            StarlarkValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

/// Parse a BUILD file. Tolerant: skips comments (# to EOL) and
/// string-aware tokenization; unknown calls become rules too.
pub fn parse(path: &str, text: &str) -> BuildFile {
    let mut bf = BuildFile {
        path: path.to_string(),
        ..Default::default()
    };
    let toks = tokenize(text);
    let mut i = 0usize;
    // track line numbers via token positions
    while i < toks.len() {
        let t = &toks[i];
        let line = t.line;
        if t.text == "load" {
            if let Some((load, ni)) = parse_load(&toks, i) {
                bf.loads.push(load);
                i = ni;
                continue;
            }
        }
        if t.text == "package" {
            if let Some((attrs, ni)) = parse_call_attrs(&toks, i) {
                bf.package_attrs = attrs;
                i = ni;
                continue;
            }
        }
        if t.text == "exports_files" {
            if let Some((files, ni)) = parse_exports(&toks, i) {
                bf.exports_files.extend(files);
                i = ni;
                continue;
            }
        }
        // generic rule call: IDENT ( ... )
        if is_ident(&t.text) && toks.get(i + 1).map(|x| x.text.as_str()) == Some("(") {
            if let Some((rule, ni)) = parse_rule(&toks, i, line) {
                bf.rules.push(rule);
                i = ni;
                continue;
            }
        }
        i += 1;
    }
    bf
}

#[derive(Debug)]
struct Tok {
    text: String,
    line: usize,
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars().next().unwrap().is_ascii_alphabetic()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !matches!(s, "load" | "package" | "exports_files")
}

/// Tokenize: idents, strings, numbers, punctuation, newlines-as-space.
/// Strings keep quotes stripped; comments removed.
fn tokenize(text: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut line = 1usize;
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i] as char;
        match c {
            '\n' => {
                line += 1;
                i += 1;
            }
            ' ' | '\t' | '\r' => i += 1,
            '#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            '"' | '\'' => {
                let start_line = line;
                let quote = c;
                i += 1;
                let mut s = String::new();
                while i < b.len() {
                    let ch = b[i] as char;
                    if ch == '\\' && i + 1 < b.len() {
                        // keep escape pair raw-ish
                        s.push(ch);
                        i += 1;
                        s.push(b[i] as char);
                        i += 1;
                        continue;
                    }
                    if ch == quote {
                        i += 1;
                        break;
                    }
                    if ch == '\n' {
                        line += 1;
                    }
                    s.push(ch);
                    i += 1;
                }
                out.push(Tok {
                    text: s,
                    line: start_line,
                });
            }
            '(' | ')' | '[' | ']' | '{' | '}' | ',' | '=' | ':' | '+' | '*' | '/' | '@' | '%'
            | '!' | '?' | '<' | '>' | '-' | '&' | '|' | '^' | '~' => {
                // multi-char ops
                if i + 1 < b.len() {
                    let two = &text[i..i + 2];
                    if matches!(
                        two,
                        "==" | "!=" | "<=" | ">=" | "//" | "+=" | "-=" | "*=" | "/="
                    ) {
                        out.push(Tok {
                            text: two.to_string(),
                            line,
                        });
                        i += 2;
                        continue;
                    }
                }
                out.push(Tok {
                    text: c.to_string(),
                    line,
                });
                i += 1;
            }
            _ => {
                let start = i;
                let start_line = line;
                while i < b.len() {
                    let ch = b[i] as char;
                    if ch.is_whitespace()
                        || matches!(
                            ch,
                            '#' | '('
                                | ')'
                                | '['
                                | ']'
                                | '{'
                                | '}'
                                | ','
                                | '"'
                                | '\''
                                | '='
                                | ':'
                                | '+'
                                | '*'
                                | '/'
                                | '@'
                                | '%'
                                | '!'
                                | '?'
                                | '<'
                                | '>'
                                | '-'
                                | '&'
                                | '|'
                                | '^'
                                | '~'
                        )
                    {
                        break;
                    }
                    i += 1;
                }
                if i > start {
                    out.push(Tok {
                        text: text[start..i].to_string(),
                        line: start_line,
                    });
                } else {
                    i += 1;
                }
            }
        }
    }
    out
}

fn parse_load(toks: &[Tok], i: usize) -> Option<(Load, usize)> {
    // load( "//label", "sym", alias = orig, ... )
    let mut j = i + 1;
    if toks.get(j)?.text != "(" {
        return None;
    }
    j += 1;
    let label = toks.get(j)?.text.clone();
    // label token may be a bare word starting with //
    if !label.starts_with("//") && !label.starts_with('@') && !label.contains('/') {
        return None;
    }
    j += 1;
    if toks.get(j)?.text == "," {
        j += 1;
    }
    let mut symbols = Vec::new();
    while j < toks.len() && toks[j].text != ")" {
        if toks[j].text == "," {
            j += 1;
            continue;
        }
        if toks[j].text == "=" {
            // alias = orig — handled when we see ident = ident pattern
            j += 1;
            continue;
        }
        // pattern: IDENT or IDENT = IDENT
        let first = toks[j].text.clone();
        j += 1;
        if toks.get(j).map(|t| t.text.as_str()) == Some("=") {
            let orig = toks.get(j + 1)?.text.clone();
            symbols.push((first, orig));
            j += 2;
        } else {
            symbols.push((first.clone(), first));
        }
    }
    Some((Load { label, symbols }, j + 1))
}

fn parse_exports(toks: &[Tok], i: usize) -> Option<(Vec<String>, usize)> {
    let mut j = i + 1;
    if toks.get(j)?.text != "(" {
        return None;
    }
    j += 1;
    let mut files = Vec::new();
    while j < toks.len() && toks[j].text != ")" {
        if toks[j].text == "," {
            j += 1;
            continue;
        }
        if toks[j].text == "[" {
            // list of strings
            j += 1;
            while j < toks.len() && toks[j].text != "]" {
                if toks[j].text != "," {
                    files.push(toks[j].text.clone());
                }
                j += 1;
            }
            j += 1;
            continue;
        }
        files.push(toks[j].text.clone());
        j += 1;
    }
    Some((files, j + 1))
}

/// Parse `( attr = value, ... )` after `IDENT (`.
fn parse_call_attrs(toks: &[Tok], i: usize) -> Option<(BTreeMap<String, StarlarkValue>, usize)> {
    let mut j = i + 1;
    if toks.get(j)?.text != "(" {
        return None;
    }
    j += 1;
    let (v, nj) = parse_dict_body(toks, j)?;
    Some((v, nj + 1)) // skip ')'
}

/// Parse `name = value` pairs until `)` at depth 0.
fn parse_dict_body(toks: &[Tok], mut j: usize) -> Option<(BTreeMap<String, StarlarkValue>, usize)> {
    let mut map = BTreeMap::new();
    while j < toks.len() {
        if toks[j].text == ")" {
            return Some((map, j));
        }
        if toks[j].text == "," {
            j += 1;
            continue;
        }
        let key = toks[j].text.clone();
        j += 1;
        if toks.get(j)?.text != "=" {
            return None;
        }
        j += 1;
        let (val, nj) = parse_value(toks, j)?;
        map.insert(key, val);
        j = nj;
    }
    None
}

/// Parse a Starlark value starting at token j. Returns (value, next_idx).
fn parse_value(toks: &[Tok], j: usize) -> Option<(StarlarkValue, usize)> {
    let t = toks.get(j)?;
    match t.text.as_str() {
        "[" => {
            let mut items = Vec::new();
            let mut k = j + 1;
            while k < toks.len() && toks[k].text != "]" {
                if toks[k].text == "," {
                    k += 1;
                    continue;
                }
                let (v, nk) = parse_value(toks, k)?;
                items.push(v);
                k = nk;
            }
            Some((StarlarkValue::List(items), k + 1))
        }
        "(" => {
            // dict or tuple — treat as dict of k=v
            let (m, nk) = parse_dict_body(toks, j + 1)?;
            Some((StarlarkValue::Dict(m), nk + 1))
        }
        "{" => {
            // inline dict {k: v, ...}
            let mut m = BTreeMap::new();
            let mut k = j + 1;
            while k < toks.len() && toks[k].text != "}" {
                if toks[k].text == "," {
                    k += 1;
                    continue;
                }
                let key = toks[k].text.clone();
                k += 1;
                if toks.get(k)?.text == ":" {
                    k += 1;
                }
                let (v, nk) = parse_value(toks, k)?;
                m.insert(key, v);
                k = nk;
            }
            Some((StarlarkValue::Dict(m), k + 1))
        }
        "True" => Some((StarlarkValue::Bool(true), j + 1)),
        "False" => Some((StarlarkValue::Bool(false), j + 1)),
        "None" => Some((StarlarkValue::None, j + 1)),
        "select" => parse_select(toks, j),
        "glob" => parse_glob(toks, j),
        "Label" => {
            // Label("//x:y")
            if toks.get(j + 1)?.text == "(" {
                let inner = toks.get(j + 2)?.text.clone();
                Some((StarlarkValue::Label(inner), j + 4))
            } else {
                None
            }
        }
        s => {
            // string tokens are already unquoted; numbers; bare labels
            if let Ok(n) = s.parse::<i64>() {
                Some((StarlarkValue::Int(n), j + 1))
            } else if s.starts_with("//") || s.starts_with(':') || s.starts_with('@') {
                Some((StarlarkValue::Label(s.to_string()), j + 1))
            } else {
                Some((StarlarkValue::Str(s.to_string()), j + 1))
            }
        }
    }
}

fn parse_select(toks: &[Tok], j: usize) -> Option<(StarlarkValue, usize)> {
    // select({ "//cond": value, ... }, no_match_error = "...")
    let mut k = j + 1;
    if toks.get(k)?.text != "(" {
        return None;
    }
    k += 1;
    // first arg is dict {cond: val}
    if toks.get(k)?.text != "{" {
        return None;
    }
    let mut cases = BTreeMap::new();
    k += 1;
    while k < toks.len() && toks[k].text != "}" {
        if toks[k].text == "," {
            k += 1;
            continue;
        }
        let cond = toks[k].text.clone();
        k += 1;
        if toks.get(k)?.text == ":" {
            k += 1;
        }
        let (v, nk) = parse_value(toks, k)?;
        cases.insert(cond, v);
        k = nk;
    }
    k += 1; // '}'
    let mut no_match = None;
    // optional no_match_error
    while k < toks.len() && toks[k].text != ")" {
        if toks[k].text == "no_match_error" {
            k += 1;
            if toks.get(k)?.text == "=" {
                k += 1;
            }
            no_match = Some(toks.get(k)?.text.clone());
            k += 1;
        } else {
            k += 1;
        }
    }
    Some((StarlarkValue::Select { cases, no_match }, k + 1))
}

fn parse_glob(toks: &[Tok], j: usize) -> Option<(StarlarkValue, usize)> {
    let mut k = j + 1;
    if toks.get(k)?.text != "(" {
        return None;
    }
    k += 1;
    if toks.get(k)?.text != "[" {
        return None;
    }
    k += 1;
    let mut pats = Vec::new();
    while k < toks.len() && toks[k].text != "]" {
        if toks[k].text != "," {
            pats.push(toks[k].text.clone());
        }
        k += 1;
    }
    // expect ) ]
    Some((StarlarkValue::Glob(pats), k + 2))
}

fn parse_rule(toks: &[Tok], i: usize, line: usize) -> Option<(Rule, usize)> {
    let kind = toks[i].text.clone();
    let mut j = i + 2; // skip IDENT (
    let mut attrs = BTreeMap::new();
    let mut name = String::new();
    // parse attrs until matching ')'
    while j < toks.len() {
        if toks[j].text == ")" {
            j += 1;
            break;
        }
        if toks[j].text == "," {
            j += 1;
            continue;
        }
        let key = toks[j].text.clone();
        j += 1;
        if toks.get(j)?.text != "=" {
            return None;
        }
        j += 1;
        let (v, nj) = parse_value(toks, j)?;
        if key == "name" {
            if let Some(s) = v.as_str() {
                name = s.to_string();
            }
        }
        attrs.insert(key, v);
        j = nj;
    }
    if name.is_empty() && !matches!(kind.as_str(), "filegroup" | "alias") {
        name = format!("_{kind}_{line}");
    }
    Some((
        Rule {
            kind,
            name,
            attrs,
            line,
        },
        j,
    ))
}

/// Convenience: all rules of a given kind.
pub fn rules_of<'a>(bf: &'a BuildFile, kind: &'a str) -> impl Iterator<Item = &'a Rule> + 'a {
    bf.rules.iter().filter(move |r| r.kind == kind)
}

/// Labels a rule depends on (deps + data + srcs labels only).
pub fn deps_of(rule: &Rule) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["deps", "data", "srcs", "hdrs", "deps"] {
        if let Some(v) = rule.attrs.get(key) {
            collect_labels(v, &mut out);
        }
    }
    out.sort();
    out.dedup();
    out
}

fn collect_labels(v: &StarlarkValue, out: &mut Vec<String>) {
    match v {
        StarlarkValue::Label(l) => out.push(l.clone()),
        StarlarkValue::Str(s) if s.starts_with("//") || s.starts_with(':') => out.push(s.clone()),
        StarlarkValue::List(items) => {
            for i in items {
                collect_labels(i, out);
            }
        }
        StarlarkValue::Select { cases, .. } => {
            for cv in cases.values() {
                collect_labels(cv, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: &str = r#"
load("//tools:defs.bzl", "sigmaos_cc_library", my_macro = orig)

package(default_visibility = ["//visibility:public"])

cc_library(
    name = "core",
    srcs = ["core.c", "util.c"],
    hdrs = glob(["include/**/*.h"]),
    deps = [":base", "//lib:common"],
    copts = ["-O2"],
)

genrule(
    name = "gen",
    srcs = ["template.txt"],
    outs = ["generated.h"],
    cmd = "sed s/@X@/1/ $< > $@",
)

sh_binary(
    name = "tool",
    srcs = ["tool.sh"],
    data = [":gen"],
)

cc_library(
    name = "plat",
    srcs = select({
        "//os:linux": ["linux.o"],
        "//os:bsd":   ["bsd.o"],
    }, no_match_error = "no os"),
)
"#;

    #[test]
    fn parses_loads_and_package() {
        let bf = parse("//pkg:BUILD", BUILD);
        assert_eq!(bf.loads.len(), 1);
        assert_eq!(bf.loads[0].label, "//tools:defs.bzl");
        assert_eq!(
            bf.loads[0].symbols,
            vec![
                (
                    "sigmaos_cc_library".to_string(),
                    "sigmaos_cc_library".to_string()
                ),
                ("my_macro".to_string(), "orig".to_string()),
            ]
        );
        assert!(bf.package_attrs.contains_key("default_visibility"));
    }

    #[test]
    fn parses_rules() {
        let bf = parse("//pkg:BUILD", BUILD);
        let kinds: Vec<&str> = bf.rules.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["cc_library", "genrule", "sh_binary", "cc_library"]
        );
        let core = &bf.rules[0];
        assert_eq!(core.name, "core");
        assert!(core.attrs.contains_key("copts"));
        let deps = deps_of(core);
        assert!(deps.contains(&":base".to_string()));
        assert!(deps.contains(&"//lib:common".to_string()));
    }

    #[test]
    fn glob_and_select_values() {
        let bf = parse("//pkg:BUILD", BUILD);
        let core = &bf.rules[0];
        match core.attrs.get("hdrs").unwrap() {
            StarlarkValue::Glob(pats) => assert_eq!(pats, &vec!["include/**/*.h".to_string()]),
            _ => panic!("expected glob"),
        }
        let plat = &bf.rules[3];
        match plat.attrs.get("srcs").unwrap() {
            StarlarkValue::Select { cases, no_match } => {
                assert_eq!(cases.len(), 2);
                assert_eq!(no_match.as_deref(), Some("no os"));
            }
            _ => panic!("expected select"),
        }
    }

    #[test]
    fn comments_and_strings() {
        let bf = parse(
            "//x:BUILD",
            "# comment\ncc_library(name = \"a # b\", srcs = [\"x.c\"]) # trailing\n",
        );
        assert_eq!(bf.rules.len(), 1);
        assert_eq!(bf.rules[0].name, "a # b");
    }

    #[test]
    fn empty_and_garbage() {
        let bf = parse("//x:BUILD", "");
        assert!(bf.rules.is_empty());
        let bf = parse("//x:BUILD", "not a rule (((");
        assert!(bf.rules.is_empty());
    }
}
