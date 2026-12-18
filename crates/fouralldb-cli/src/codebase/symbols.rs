// SPDX-License-Identifier: AGPL-3.0-only
//! Symbol extraction with tree-sitter for Rust, Python, TS/JS, Go and Java (FR-131).

use tree_sitter::Node;

/// One extracted symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Symbol {
    pub name: String,
    pub kind: String,
    pub path: String,
    pub language: String,
    pub signature: String,
    pub visibility: String,
    pub start_line: usize,
    pub end_line: usize,
    pub complexity: usize,
    pub calls: Vec<String>,
    pub imports: Vec<String>,
    pub implements: Vec<String>,
    pub references: usize,
    pub is_test: bool,
}

/// The tree-sitter language for one of the supported identifiers.
pub(crate) fn language_for(lang: &str) -> Option<tree_sitter::Language> {
    match lang {
        "rust" => Some(tree_sitter_rust::LANGUAGE.into()),
        "python" => Some(tree_sitter_python::LANGUAGE.into()),
        "typescript" => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        "tsx" => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        "javascript" => Some(tree_sitter_javascript::LANGUAGE.into()),
        "go" => Some(tree_sitter_go::LANGUAGE.into()),
        "java" => Some(tree_sitter_java::LANGUAGE.into()),
        _ => None,
    }
}

fn node_text<'a>(node: Node, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or_default()
}

fn kind_for(lang: &str, node_kind: &str) -> Option<&'static str> {
    let rust = matches!(
        node_kind,
        "function_item"
            | "struct_item"
            | "enum_item"
            | "trait_item"
            | "impl_item"
            | "const_item"
            | "static_item"
            | "type_item"
            | "mod_item"
            | "macro_definition"
            | "union_item"
    );
    if lang == "rust" {
        return rust.then_some(match node_kind {
            "function_item" => "function",
            "struct_item" => "struct",
            "enum_item" => "enum",
            "trait_item" => "trait",
            "impl_item" => "impl",
            "const_item" => "const",
            "static_item" => "static",
            "type_item" => "type",
            "mod_item" => "module",
            "macro_definition" => "macro",
            "union_item" => "union",
            _ => "symbol",
        });
    }
    match lang {
        "python" => match node_kind {
            "function_definition" => Some("function"),
            "class_definition" => Some("class"),
            _ => None,
        },
        "typescript" | "tsx" | "javascript" => match node_kind {
            "function_declaration" | "generator_function_declaration" => Some("function"),
            "method_definition" => Some("method"),
            "class_declaration" => Some("class"),
            "interface_declaration" => Some("interface"),
            "type_alias_declaration" => Some("type"),
            "enum_declaration" => Some("enum"),
            "lexical_declaration" | "variable_declaration" => Some("variable"),
            _ => None,
        },
        "go" => match node_kind {
            "function_declaration" => Some("function"),
            "method_declaration" => Some("method"),
            "type_declaration" | "type_spec" => Some("type"),
            "var_declaration" | "const_declaration" => Some("variable"),
            _ => None,
        },
        "java" => match node_kind {
            "class_declaration" => Some("class"),
            "interface_declaration" => Some("interface"),
            "enum_declaration" => Some("enum"),
            "record_declaration" => Some("record"),
            "method_declaration" => Some("method"),
            "constructor_declaration" => Some("constructor"),
            "field_declaration" => Some("field"),
            _ => None,
        },
        _ => None,
    }
}

fn sanitize_signature(text: &str) -> String {
    let first = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut out = String::new();
    let mut quote: Option<char> = None;
    for ch in first.chars() {
        if let Some(q) = quote {
            if ch == q {
                out.push(ch);
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            out.push(ch);
            out.push_str("...");
            quote = Some(ch);
        } else {
            out.push(ch);
        }
        if out.chars().count() >= 120 {
            break;
        }
    }
    out.trim().to_owned()
}

fn find_name<'a>(node: Node<'a>, src: &str) -> Option<String> {
    if let Some(name) = node.child_by_field_name("name") {
        let t = node_text(name, src).trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "identifier" | "type_identifier" | "field_identifier" | "property_identifier"
        ) {
            let t = node_text(child, src).trim();
            if !t.is_empty() {
                return Some(t.to_owned());
            }
        }
    }
    None
}

fn count_branches(node: Node, src: &str) -> usize {
    let kind = node.kind();
    let is_branch = matches!(
        kind,
        "if_expression"
            | "if_statement"
            | "elif_clause"
            | "for_expression"
            | "for_statement"
            | "while_expression"
            | "while_statement"
            | "loop_expression"
            | "match_expression"
            | "switch_statement"
            | "case"
            | "catch_clause"
            | "except_clause"
            | "conditional_expression"
            | "ternary_expression"
            | "and"
            | "or"
            | "&&"
            | "||"
    );
    let mut n = usize::from(is_branch);
    if kind == "binary_expression"
        && matches!(node_text(node, src), t if t.contains("&&") || t.contains("||"))
    {
        n += 1;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        n += count_branches(child, src);
    }
    n
}

fn callee_name(text: &str) -> Option<String> {
    let t = text.trim();
    let name = t
        .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .next()
        .unwrap_or("");
    (!name.is_empty()).then(|| name.to_owned())
}

fn collect_calls(node: Node, src: &str, out: &mut Vec<String>) {
    let kind = node.kind();
    if kind == "call_expression" || kind == "call" {
        let callee = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"))
            .map(|n| node_text(n, src))
            .or_else(|| node.child(0).map(|n| node_text(n, src)))
            .unwrap_or("");
        if let Some(name) = callee_name(callee)
            && !out.contains(&name)
            && out.len() < 60
        {
            out.push(name);
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_calls(child, src, out);
    }
}

fn collect_node_texts(root: Node, src: &str, kinds: &[&str], out: &mut Vec<String>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if kinds.contains(&node.kind()) {
            let text = node_text(node, src);
            let first = text.lines().next().unwrap_or(text).trim();
            if !first.is_empty() && out.len() < 60 && !out.iter().any(|x| x == first) {
                out.push(first.to_owned());
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
}

fn visibility(source: &str, node: Node, lang: &str, name: &str) -> String {
    let start_line = node.start_position().row;
    let line = source.lines().nth(start_line).unwrap_or("");
    if line.contains("pub ") || line.trim_start().starts_with("pub(") {
        return "public".into();
    }
    if line.contains("public ") || line.trim_start().starts_with("public") {
        return "public".into();
    }
    if line.contains("private ") || line.trim_start().starts_with("private") {
        return "private".into();
    }
    if line.contains("protected ") || line.trim_start().starts_with("protected") {
        return "protected".into();
    }
    if lang == "python" && name.starts_with('_') {
        return "private".into();
    }
    "default".into()
}

fn is_test(node: Node, source: &str, name: &str, path: &str) -> bool {
    let start = node.start_position().row;
    let lines: Vec<&str> = source.lines().collect();
    let from = start.saturating_sub(2);
    let prefix = lines[from..=start.min(lines.len().saturating_sub(1))].join("\n");
    prefix.contains("#[test]")
        || prefix.contains("@Test")
        || prefix.contains("@pytest")
        || name.starts_with("test_")
        || name.starts_with("Test")
        || path.contains("/tests/")
        || path.starts_with("tests/")
        || path.ends_with("_test.rs")
        || path.contains(".test.")
        || path.ends_with("_test.py")
}

fn walk(
    node: Node,
    src: &str,
    lang: &str,
    path: &str,
    out: &mut Vec<Symbol>,
    inheritance: &mut Vec<String>,
) {
    if let Some(kind) = kind_for(lang, node.kind())
        && let Some(name) = find_name(node, src)
    {
        let mut calls = Vec::new();
        collect_calls(node, src, &mut calls);
        let mut signature = sanitize_signature(node_text(node, src));
        if matches!(kind, "const" | "static" | "variable" | "field") {
            signature = format!("{kind} {name}");
        }
        let refs = src
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| *w == name)
            .count()
            .saturating_sub(1);
        out.push(Symbol {
            name: name.clone(),
            kind: kind.to_owned(),
            path: path.to_owned(),
            language: lang.to_owned(),
            signature,
            visibility: visibility(src, node, lang, &name),
            start_line: node.start_position().row + 1,
            end_line: node.end_position().row + 1,
            complexity: 1 + count_branches(node, src),
            calls,
            imports: Vec::new(),
            implements: Vec::new(),
            references: refs,
            is_test: is_test(node, src, &name, path),
        });
        if node.kind() == "impl_item"
            && let Some(trait_node) = node.child_by_field_name("trait")
        {
            let t = node_text(trait_node, src).trim().to_owned();
            if !t.is_empty() {
                inheritance.push(t);
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, src, lang, path, out, inheritance);
    }
}

/// Extracts symbols and imports from one source file.
pub(crate) fn extract(language: &str, path: &str, source: &str) -> Vec<Symbol> {
    let Some(lang) = language_for(language) else {
        return Vec::new();
    };
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&lang).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let root = tree.root_node();
    let import_kinds: &[&str] = match language {
        "rust" => &["use_declaration"],
        "python" => &["import_statement", "import_from_statement"],
        "typescript" | "tsx" | "javascript" => &["import_statement"],
        "go" => &["import_spec"],
        "java" => &["import_declaration"],
        _ => &[],
    };
    let mut imports = Vec::new();
    collect_node_texts(root, source, import_kinds, &mut imports);
    let mut inheritance = inheritance_from_source(language, source);
    let mut out = Vec::new();
    walk(root, source, language, path, &mut out, &mut inheritance);
    for s in &mut out {
        s.imports = imports.clone();
        s.implements = inheritance.clone();
    }
    out
}

fn inheritance_from_source(language: &str, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in source.lines() {
        let line = line.trim();
        match language {
            "python" => {
                if let Some(rest) = line.strip_prefix("class ")
                    && let Some(open) = rest.find('(')
                    && let Some(close) = rest.find(')')
                    && close > open
                {
                    for base in rest[open + 1..close].split(',') {
                        let b = base.trim();
                        if !b.is_empty() && !out.iter().any(|x| x == b) {
                            out.push(b.to_owned());
                        }
                    }
                }
            }
            "typescript" | "tsx" | "javascript" | "java"
                if (line.starts_with("class ") || line.contains(" class ")) =>
            {
                let words = line.split_whitespace().peekable();
                let mut capture = false;
                for w in words {
                    let w_clean = w.trim_end_matches('{').trim();
                    if capture {
                        if w_clean == "implements" || w_clean == "extends" {
                            capture = false;
                            continue;
                        }
                        if w_clean
                            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
                            .next()
                            .is_some_and(|x| !x.is_empty())
                        {
                            let name = w_clean
                                .split(|c: char| {
                                    !(c.is_ascii_alphanumeric() || c == '_' || c == '.')
                                })
                                .next()
                                .unwrap_or("")
                                .to_owned();
                            if !name.is_empty() && !out.iter().any(|x| x == &name) {
                                out.push(name);
                            }
                        }
                    }
                    if w_clean == "extends" || w_clean == "implements" {
                        capture = true;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        missing_docs,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;

    // @id TEST-UNIT-codebase-symbols-004 @fr FR-131 @type UNIT
    #[test]
    fn extracts_rust_and_python_symbols_with_calls_imports_and_inheritance() {
        let rust = "use std::fs;\npub fn helper() {}\npub fn main() { helper(); if true {} }\nstruct Book {}\nimpl Book { fn new() {} }\n";
        let syms = extract("rust", "src/main.rs", rust);
        assert!(
            syms.iter()
                .any(|s| s.name == "helper" && s.kind == "function" && s.visibility == "public")
        );
        let main = syms.iter().find(|s| s.name == "main").unwrap();
        assert!(main.calls.contains(&"helper".to_owned()));
        assert!(main.complexity >= 2);
        assert!(main.imports.iter().any(|i| i.contains("use std::fs")));
        assert!(syms.iter().any(|s| s.name == "Book" && s.kind == "struct"));
        let py = "import os\nclass Child(Base):\n    def run(self):\n        return foo()\n";
        let ps = extract("python", "a.py", py);
        assert!(ps.iter().any(|s| s.name == "Child" && s.kind == "class"));
        let run = ps.iter().find(|s| s.name == "run").unwrap();
        assert!(run.calls.contains(&"foo".to_owned()));
        assert!(run.imports.iter().any(|i| i.contains("import os")));
        assert!(run.implements.contains(&"Base".to_owned()));
    }
}
