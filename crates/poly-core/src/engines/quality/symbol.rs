//! The name of the function, method or type a definition node declares, as a byte range into the
//! source. Findings carry the range and resolve it to text only when a diagnostic is built, so the
//! default path (no finding) allocates nothing.

use tree_sitter::Node;

/// Kinds a nameless declaration node keeps its identifier under (Kotlin and Swift declare
/// functions without a `name` field).
const IDENTIFIER_KINDS: &[&str] = &["identifier", "simple_identifier", "type_identifier", "name"];

/// Parts of a node kind that mark a function or type declaration; a variable or import
/// declaration also holds identifiers but names no symbol.
const NAMED_KIND_PARTS: &[&str] = &[
    "function",
    "method",
    "class",
    "struct",
    "interface",
    "enum",
    "trait",
    "object",
    "constructor",
    "record",
];

/// Depth cap for the `declarator` chain of C-family functions (`pointer_declarator` ->
/// `function_declarator` -> `identifier`).
const MAX_DECLARATOR_DEPTH: usize = 6;

/// Byte range of the name `node` declares, or `None` for an anonymous construct.
///
/// A function expression bound by `const f = () => {}` takes the binding's name.
pub fn name_range(node: Node) -> Option<(usize, usize)> {
    declared_name(node).or_else(|| bound_name(node))
}

fn declared_name(node: Node) -> Option<(usize, usize)> {
    // Only a declaration supplies a declared name. A statement can carry a `name` field of its
    // own (`for (int item : xs)` does), and reading it would report the loop variable as the
    // symbol. A function expression's name comes from its binding, through `bound_name`.
    if !is_declaration(node) {
        return None;
    }
    let mut current = node;
    for _ in 0..MAX_DECLARATOR_DEPTH {
        if let Some(name) = current.child_by_field_name("name") {
            return Some((name.start_byte(), name.end_byte()));
        }
        match current.child_by_field_name("declarator") {
            Some(next) => current = next,
            None => break,
        }
    }
    if current.id() != node.id() && IDENTIFIER_KINDS.contains(&current.kind()) {
        return Some((current.start_byte(), current.end_byte()));
    }
    let mut cursor = current.walk();
    current
        .children(&mut cursor)
        .find(|child| IDENTIFIER_KINDS.contains(&child.kind()))
        .map(|child| (child.start_byte(), child.end_byte()))
}

fn is_declaration(node: Node) -> bool {
    let kind = node.kind();
    // A function or lambda *expression* declares no name of its own: `const f = () => {}` takes
    // the binding's name, which `bound_name` resolves. Treating it as a declaration returned its
    // first parameter, body identifier, or (for a Go closure) its bare result type instead.
    if matches!(
        kind,
        "arrow_function" | "function_expression" | "generator_function" | "lambda" | "func_literal"
    ) {
        return false;
    }
    NAMED_KIND_PARTS.iter().any(|part| kind.contains(part))
        || matches!(
            kind,
            "type_spec" | "type_declaration" | "type_alias_declaration" | "type_definition"
        )
}

fn bound_name(node: Node) -> Option<(usize, usize)> {
    let parent = node.parent()?;
    if parent.kind() == "variable_declarator" {
        let name = parent.child_by_field_name("name")?;
        return Some((name.start_byte(), name.end_byte()));
    }
    // Go binds a closure through an expression list under a `var` spec or `:=` declaration.
    if parent.kind() != "expression_list" {
        return None;
    }
    let spec = parent.parent()?;
    let (names_field, values_field) = match spec.kind() {
        "var_spec" => ("name", "value"),
        "short_var_declaration" => ("left", "right"),
        _ => return None,
    };
    // Only the sole value of a sole name takes that name: with `var f, g = func(){}, func(){}`
    // the pairing is positional and this node's name is not the first one.
    let values = field_children(spec, values_field);
    let [value_list] = values.as_slice() else {
        return None;
    };
    if value_list.named_child_count() != 1 || value_list.named_child(0)? != node {
        return None;
    }
    let names = field_children(spec, names_field);
    let [name] = names.as_slice() else {
        return None;
    };
    // A `var` spec names directly; a `:=` declaration's left side is another expression list.
    let name = if name.kind() == "identifier" {
        *name
    } else {
        only_named_child(*name)?
    };
    (name.kind() == "identifier").then(|| (name.start_byte(), name.end_byte()))
}

fn field_children<'tree>(node: Node<'tree>, field: &str) -> Vec<Node<'tree>> {
    let mut cursor = node.walk();
    node.children_by_field_name(field, &mut cursor).collect()
}

fn only_named_child(node: Node) -> Option<Node> {
    if node.named_child_count() != 1 {
        return None;
    }
    node.named_child(0)
}

/// The text of `range` in `content`, when it lies on character boundaries.
pub fn text(content: &str, range: Option<(usize, usize)>) -> Option<&str> {
    let (start, end) = range?;
    content.get(start..end)
}
