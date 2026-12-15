//! V8 cannot preempt one script to run another on the same isolate. Share
//! only acyclic data pipelines with known calls. The cost of the data itself
//! is not bounded: a large response can still delay other cells. Unknown
//! syntax gets an exclusive worker. V8 evaluates the unmodified module.

use std::time::Duration;
use std::time::Instant;

use tree_sitter::Node;
use tree_sitter::ParseOptions;
use tree_sitter::Parser;

use crate::session_runtime::CreateCellRequest;

pub(super) fn shareable(request: &CreateCellRequest) -> bool {
    if !request.tool_preloads.is_empty() || request.source.len() > 16 * 1024 {
        return false;
    }
    let source = request.source.as_bytes();
    let mut parser = Parser::new();
    if parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .is_err()
    {
        return false;
    }
    // Parsing runs on the caller, which can be a single-threaded executor.
    let start = Instant::now();
    let mut budget =
        |_: &tree_sitter::ParseState| start.elapsed() >= Duration::from_micros(/*micros*/ 500);
    let Some(tree) = parser.parse_with_options(
        &mut |offset, _| &source[offset..],
        /*old_tree*/ None,
        Some(ParseOptions::new().progress_callback(&mut budget)),
    ) else {
        return false;
    };
    let root = tree.root_node();
    root.end_byte() == source.len()
        && !root.has_error()
        && Pipeline {
            source: &request.source,
            values: Vec::new(),
            helpers: Vec::new(),
        }
        .accepts(root, /*depth*/ 0)
}

// Values can flow only forward, from a binding to a later expression. A
// function can be called but must never become data (e.g. a custom thenable).
// Dynamic calls, control-flow cycles and unknown bindings run exclusively.
struct Pipeline<'s> {
    source: &'s str,
    values: Vec<&'s str>,
    helpers: Vec<&'s str>,
}

impl<'s> Pipeline<'s> {
    fn accepts(&mut self, node: Node<'_>, depth: usize) -> bool {
        if depth > 48 {
            return false;
        }
        let source = self.source;
        let text = |node: Node<'_>| &source[node.byte_range()];
        let field = |name| node.child_by_field_name(name);
        let child = depth + 1;
        let scope = self.values.len();
        match node.kind() {
            "string"
            | "number"
            | "true"
            | "false"
            | "null"
            | "undefined"
            | "comment"
            | "string_fragment"
            | "escape_sequence"
            | "property_identifier" => return true,
            "identifier" | "shorthand_property_identifier" => {
                return self.values.contains(&text(node));
            }
            "binary_expression"
                if field("operator").map(text) == Some("in")
                    && field("right").map(text) == Some("globalThis") =>
            {
                return field("left").is_some_and(|key| self.accepts(key, child));
            }
            "assignment_expression" => {
                // No aliases or writes through dynamic names. In particular
                // the callable globals must still have their original values.
                let Some(left) = field("left") else {
                    return false;
                };
                return left.kind() == "member_expression"
                    && left.child_by_field_name("object").map(text) == Some("globalThis")
                    && left
                        .child_by_field_name("property")
                        .is_some_and(|key| !reserved(text(key)))
                    && field("right").is_some_and(|value| self.accepts(value, child));
            }
            "program"
            | "expression_statement"
            | "empty_statement"
            | "lexical_declaration"
            | "parenthesized_expression"
            | "await_expression"
            | "arguments"
            | "object"
            | "pair"
            | "array"
            | "member_expression"
            | "subscript_expression"
            | "optional_chain"
            | "if_statement"
            | "else_clause"
            | "throw_statement"
            | "binary_expression"
            | "unary_expression"
            | "ternary_expression"
            | "template_string"
            | "template_substitution"
            | "spread_element" => {}
            "variable_declarator" => {
                let (Some(name), Some(value)) = (field("name"), field("value")) else {
                    return false;
                };
                if value.kind() == "arrow_function" {
                    if name.kind() != "identifier" || !self.arrow(value, child) || !self.bind(name)
                    {
                        return false;
                    }
                    self.values.truncate(scope);
                    self.helpers.push(text(name));
                    return true;
                }
                return self.accepts(value, child) && self.bind(name);
            }
            "for_in_statement" => {
                let allowed = field("operator").map(text) == Some("of")
                    && field("kind").is_some()
                    && field("right").is_some_and(|right| self.accepts(right, child))
                    && field("left").is_some_and(|left| self.bind(left))
                    && field("body").is_some_and(|body| self.accepts(body, child));
                self.values.truncate(scope);
                return allowed;
            }
            "call_expression" => {
                let (Some(function), Some(args)) = (field("function"), field("arguments")) else {
                    return false;
                };
                if args.kind() != "arguments" {
                    return false;
                }
                let Some(object) = function.child_by_field_name("object") else {
                    return (host_function(text(function))
                        || self.helpers.contains(&text(function)))
                        && self.accepts(args, child);
                };
                let key = function.child_by_field_name("property").map(text);
                let allowed = match text(object) {
                    "tools" => function
                        .child_by_field_name("index")
                        .is_none_or(|index| self.accepts(index, child)),
                    "Promise" => matches!(key, Some("all" | "allSettled" | "race" | "any")),
                    _ if self.accepts(object, child) => match key {
                        Some(
                            "map" | "flatMap" | "filter" | "find" | "some" | "every" | "forEach",
                        ) => {
                            return args.named_child_count() == 1
                                && args
                                    .named_child(/*i*/ 0)
                                    .is_some_and(|arg| self.arrow(arg, child));
                        }
                        Some(
                            "split" | "join" | "slice" | "at" | "includes" | "startsWith"
                            | "endsWith" | "trim" | "toLowerCase" | "toUpperCase" | "indexOf"
                            | "substring" | "replace" | "replaceAll",
                        ) => true,
                        _ => false,
                    },
                    _ => false,
                };
                return allowed && self.accepts(args, child);
            }
            _ => return false,
        }
        node.named_children(&mut node.walk())
            .all(|part| self.accepts(part, child))
    }

    fn arrow(&mut self, node: Node<'_>, depth: usize) -> bool {
        let scope = self.values.len();
        let accepted = node.kind() == "arrow_function"
            && node
                .child_by_field_name("parameters")
                .or_else(|| node.child_by_field_name("parameter"))
                .is_some_and(|args| self.bind(args))
            && node
                .child_by_field_name("body")
                .is_some_and(|body| self.accepts(body, depth + 1));
        self.values.truncate(scope);
        accepted
    }

    fn bind(&mut self, node: Node<'_>) -> bool {
        if matches!(
            node.kind(),
            "formal_parameters" | "object_pattern" | "array_pattern"
        ) {
            return node.named_children(&mut node.walk()).all(|part| {
                matches!(
                    part.kind(),
                    "identifier" | "shorthand_property_identifier_pattern"
                ) && self.bind(part)
            });
        }
        let name = &self.source[node.byte_range()];
        if !matches!(
            node.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ) || reserved(name)
            || self.helpers.contains(&name)
        {
            return false;
        }
        self.values.push(name);
        true
    }
}

fn host_function(name: &str) -> bool {
    matches!(
        name,
        "text" | "store" | "load" | "notify" | "yield_control" | "image" | "audio" | "Error"
    )
}

fn reserved(name: &str) -> bool {
    name.contains('\\')
        || host_function(name)
        || matches!(name, "tools" | "Promise" | "globalThis" | "__proto__")
}
