//! Scheduling hint for short, straight-line tool calls, not an isolation
//! boundary. Even text() can serialize a large result. Keep loops, callbacks,
//! transformations, preloads and unknown syntax on exclusive workers. V8
//! always executes the original source.

use std::time::Duration;
use std::time::Instant;

use tree_sitter::Node;
use tree_sitter::ParseOptions;
use tree_sitter::Parser;

use crate::session_runtime::CreateCellRequest;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    Exclusive,
    Foreground,
    Yielding,
}

pub(super) enum Admission {
    Immediate,
    Handoff,
    Share(Lane),
}

pub(super) fn classify(request: &CreateCellRequest) -> Admission {
    if !request.tool_preloads.is_empty() || request.source.len() > 4096 {
        return Admission::Immediate;
    }
    let deadline = Instant::now() + Duration::from_micros(/*micros*/ 500);
    let source = request.source.as_bytes();
    let mut parser = Parser::new();
    if parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .is_err()
    {
        return Admission::Immediate;
    }
    let mut expired = |_: &tree_sitter::ParseState| Instant::now() >= deadline;
    let Some(tree) = parser.parse_with_options(
        &mut |offset, _| &source[offset..],
        /*old_tree*/ None,
        Some(ParseOptions::new().progress_callback(&mut expired)),
    ) else {
        return Admission::Immediate;
    };
    let root = tree.root_node();
    let mut calls = Calls {
        source: &request.source,
        bindings: Vec::new(),
        deadline,
        lane: Lane::Foreground,
    };
    if root.has_error() || root.end_byte() != source.len() {
        return Admission::Immediate;
    }
    if calls.accepts(root, /*depth*/ 0) {
        return Admission::Share(calls.lane);
    }

    // Only actual calls on tools can justify waiting for a draining worker.
    // Property reads such as report.tools are not tool pipelines.
    let mut cursor = root.walk();
    let mut awaits = false;
    let mut calls_tool = false;
    loop {
        if Instant::now() >= deadline {
            return Admission::Immediate;
        }
        let node = cursor.node();
        match node.kind() {
            "await_expression" => awaits = true,
            "identifier" | "property_identifier"
                if &source[node.byte_range()] == b"yield_control" =>
            {
                return Admission::Immediate;
            }
            "call_expression" if !calls_tool => {
                calls_tool = node
                    .child_by_field_name("function")
                    .and_then(|callee| callee.child_by_field_name("object"))
                    .is_some_and(|object| {
                        object.kind() == "identifier" && &source[object.byte_range()] == b"tools"
                    });
            }
            _ => {}
        }
        if !cursor.goto_first_child() {
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return if awaits && calls_tool {
                        Admission::Handoff
                    } else {
                        Admission::Immediate
                    };
                }
            }
        }
    }
}

struct Calls<'a> {
    source: &'a str,
    bindings: Vec<&'a str>,
    deadline: Instant,
    lane: Lane,
}

impl Calls<'_> {
    fn accepts(&mut self, node: Node<'_>, depth: usize) -> bool {
        if depth > 32 || Instant::now() >= self.deadline {
            return false;
        }
        let source = self.source;
        let text = |n: Node<'_>| &source[n.byte_range()];
        let field = |key| node.child_by_field_name(key);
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
                return self.bindings.contains(&text(node));
            }
            "variable_declarator" => {
                let (Some(name), Some(value)) = (field("name"), field("value")) else {
                    return false;
                };
                if name.kind() != "identifier"
                    || text(name).contains('\\')
                    || matches!(text(name), "tools" | "Promise")
                    || host_call(text(name))
                    || !self.accepts(value, depth + 1)
                {
                    return false;
                }
                self.bindings.push(text(name));
                return true;
            }
            "call_expression" => {
                let (Some(function), Some(args)) = (field("function"), field("arguments")) else {
                    return false;
                };
                let allowed = match function.child_by_field_name("object").map(text) {
                    Some("tools") => function
                        .child_by_field_name("index")
                        .is_none_or(|key| self.accepts(key, depth + 1)),
                    Some("Promise") => matches!(
                        function.child_by_field_name("property").map(text),
                        Some("all" | "allSettled" | "race" | "any")
                    ),
                    Some(_) => false,
                    None => {
                        if text(function) == "yield_control" {
                            self.lane = Lane::Yielding;
                        }
                        host_call(text(function))
                    }
                };
                return allowed && args.kind() == "arguments" && self.accepts(args, depth + 1);
            }
            "spread_element" if node.parent().is_some_and(|p| p.kind() == "object") => {}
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
            | "template_string"
            | "template_substitution" => {}
            _ => return false,
        }
        node.named_children(&mut node.walk())
            .all(|part| self.accepts(part, depth + 1))
    }
}

fn host_call(name: &str) -> bool {
    matches!(
        name,
        "text" | "store" | "load" | "notify" | "yield_control" | "image" | "audio"
    )
}
