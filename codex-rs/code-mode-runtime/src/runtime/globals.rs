use std::collections::HashMap;
use std::sync::Arc;

use super::callbacks::audio_callback;
use super::callbacks::clear_timeout_callback;
use super::callbacks::content_block_callback;
use super::callbacks::exit_callback;
use super::callbacks::generated_image_callback;
use super::callbacks::image_callback;
use super::callbacks::load_callback;
use super::callbacks::notify_callback;
use super::callbacks::set_timeout_callback;
use super::callbacks::store_callback;
use super::callbacks::text_callback;
use super::callbacks::tool_callback;
use super::callbacks::yield_control_callback;
use crate::ToolPreload;
use codex_code_mode_protocol::EnabledToolMetadata;
use v8::MapFnTo;

const MAX_PRELOAD_BINDING_CHARS: usize = 96;

fn host_functions() -> [(&'static str, v8::FunctionCallback); 12] {
    [
        ("clearTimeout", clear_timeout_callback.map_fn_to()),
        ("setTimeout", set_timeout_callback.map_fn_to()),
        ("text", text_callback.map_fn_to()),
        ("content", content_block_callback.map_fn_to()),
        ("image", image_callback.map_fn_to()),
        ("audio", audio_callback.map_fn_to()),
        ("generatedImage", generated_image_callback.map_fn_to()),
        ("store", store_callback.map_fn_to()),
        ("load", load_callback.map_fn_to()),
        ("notify", notify_callback.map_fn_to()),
        ("yield_control", yield_control_callback.map_fn_to()),
        ("exit", exit_callback.map_fn_to()),
    ]
}

pub(super) fn install_globals(scope: &mut v8::PinScope<'_, '_>) -> Result<(), String> {
    let global = scope.get_current_context().global(scope);
    for name in ["console", "Atomics", "SharedArrayBuffer", "WebAssembly"] {
        let key = v8::String::new(scope, name)
            .ok_or_else(|| format!("failed to allocate global `{name}`"))?;
        if global.delete(scope, key.into()) != Some(true) {
            return Err(format!("failed to restrict global `{name}`"));
        }
    }
    for (name, callback) in host_functions() {
        let key = v8::String::new(scope, name)
            .ok_or_else(|| format!("failed to allocate global `{name}`"))?;
        let function = v8::Function::builder_raw(callback)
            .build(scope)
            .ok_or_else(|| format!("failed to create helper function `{name}`"))?;
        if global.set(scope, key.into(), function.into()) != Some(true) {
            return Err(format!("failed to install global `{name}`"));
        }
    }
    for name in ["tools", "ALL_TOOLS"] {
        let key = v8::String::new(scope, name)
            .ok_or_else(|| format!("failed to allocate global `{name}`"))?;
        if global.set_lazy_data_property(scope, key.into(), catalog_global) != Some(true) {
            return Err(format!("failed to install global `{name}`"));
        }
    }
    let helpers = concat!(include_str!("settled.js"), "\n", include_str!("content.js"));
    run_helpers(scope, helpers, "built-in JavaScript helpers")
}

pub(super) fn run_tool_preloads(
    scope: &mut v8::PinScope<'_, '_>,
    tool_preloads: &[ToolPreload],
) -> Result<(), String> {
    for (index, preload) in tool_preloads.iter().enumerate() {
        let binding: String = preload
            .tool
            .chars()
            .take(MAX_PRELOAD_BINDING_CHARS)
            .collect();
        let label = format!("tool preload #{} for `{binding}`", index + 1);
        let enabled = {
            let state = scope
                .get_slot::<super::RuntimeState>()
                .ok_or_else(|| "code-mode catalog is unavailable".to_string())?;
            let mut matches = state
                .enabled_tools
                .iter()
                .filter(|tool| tool.global_name == preload.tool);
            let candidate = matches.next();
            if matches.next().is_some() {
                return Err(format!("ambiguous binding: {label}"));
            }
            candidate.is_some_and(|tool| {
                tool.tool_name.name == preload.tool_name
                    && tool.tool_name.namespace.as_deref() == preload.tool_namespace
            })
        };
        if enabled {
            run_helpers(scope, preload.source, &label)?;
        }
    }
    Ok(())
}

fn run_helpers(scope: &mut v8::PinScope<'_, '_>, helpers: &str, label: &str) -> Result<(), String> {
    // Uncaught V8 diagnostics go to stdout, which may carry the host protocol.
    // Keep the reported error bounded and avoid invoking a thrown value's getters.
    let tc = std::pin::pin!(v8::TryCatch::new(scope));
    let mut tc = tc.init();
    tc.set_verbose(/*value*/ false);
    tc.set_capture_message(/*value*/ false);
    let source =
        v8::String::new(&tc, helpers).ok_or_else(|| format!("failed to allocate {label}"))?;
    let script = v8::Script::compile(&tc, source, /*origin*/ None)
        .ok_or_else(|| format!("failed to compile {label}"))?;
    script
        .run(&tc)
        .ok_or_else(|| format!("failed to execute {label}"))?;
    Ok(())
}

/// V8 replaces the lazy property with its writable value on the first read.
fn catalog_global(
    scope: &mut v8::PinScope<'_, '_>,
    key: v8::Local<v8::Name>,
    _args: v8::PropertyCallbackArguments,
    mut retval: v8::ReturnValue<v8::Value>,
) {
    let Some(state) = scope.get_slot::<super::RuntimeState>() else {
        super::value::throw_type_error(scope, "code-mode catalog is unavailable");
        return;
    };
    let tools = Arc::clone(&state.enabled_tools);
    let value = if key.to_rust_string_lossy(scope) == "tools" {
        build_tools_object(scope, &tools).map(Into::into)
    } else {
        build_all_tools_value(scope, &tools)
    };
    match value {
        Ok(value) => retval.set(value),
        Err(message) => super::value::throw_type_error(scope, &message),
    }
}

fn build_tools_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    enabled_tools: &[Arc<EnabledToolMetadata>],
) -> Result<v8::Local<'s, v8::Object>, String> {
    let prototype = v8::Object::new(scope)
        .get_prototype(scope)
        .ok_or_else(|| "failed to get tool object prototype".to_string())?;
    let mut names = Vec::with_capacity(enabled_tools.len());
    let mut functions = Vec::with_capacity(enabled_tools.len());

    // Cache only the callback and numeric index. Functions and their
    // prototypes belong to the current realm, never to the catalog cache.
    let mut templates = scope
        .remove_slot::<Vec<v8::Global<v8::FunctionTemplate>>>()
        .unwrap_or_default();
    for (tool_index, tool) in enabled_tools.iter().enumerate() {
        let name = v8::String::new(scope, &tool.global_name)
            .ok_or_else(|| "failed to allocate tool name".to_string())?;
        let template = if let Some(template) = templates.get(tool_index) {
            v8::Local::new(scope, template)
        } else {
            let index = i32::try_from(tool_index)
                .map_err(|_| "tool callback index exceeds the tool limit".to_string())?;
            let data = v8::Integer::new(scope, index);
            let template = v8::FunctionTemplate::builder(tool_callback)
                .data(data.into())
                .build(scope);
            if tool_index < 256 {
                templates.push(v8::Global::new(scope, template));
            }
            template
        };
        let function = template
            .get_function(scope)
            .ok_or_else(|| "failed to create tool function".to_string())?;
        names.push(name.into());
        functions.push(function.into());
    }
    scope.set_slot(templates);
    Ok(v8::Object::with_prototype_and_properties(
        scope, prototype, &names, &functions,
    ))
}

fn build_all_tools_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    enabled_tools: &[Arc<EnabledToolMetadata>],
) -> Result<v8::Local<'s, v8::Value>, String> {
    let mut items = Vec::with_capacity(enabled_tools.len());
    let name_key = v8::String::new(scope, "name")
        .ok_or_else(|| "failed to allocate ALL_TOOLS name key".to_string())?;
    let description_key = v8::String::new(scope, "description")
        .ok_or_else(|| "failed to allocate ALL_TOOLS description key".to_string())?;

    let signature_key = v8::String::new(scope, "signature")
        .ok_or_else(|| "failed to allocate ALL_TOOLS signature key".to_string())?;

    // Keep a single V8 string per namespace. Concatenation lets V8 share the
    // instructions while preserving the original, searchable description.
    let mut instructions = HashMap::new();
    for tool in enabled_tools {
        let item = v8::Object::new(scope);
        let name = v8::String::new(scope, &tool.global_name)
            .ok_or_else(|| "failed to allocate ALL_TOOLS name".to_string())?;
        let description = if let (Some(namespace), Some(guidance)) = (
            tool.tool_name.namespace.as_deref(),
            tool.namespace_instructions.as_deref(),
        ) {
            let shared = *instructions
                .entry(namespace)
                .or_insert_with(|| v8::String::new(scope, &format!("\n\n{guidance}")));
            let (text, declaration) = codex_code_mode_protocol::split_tool_declaration(
                &tool.description,
                tool.signature.as_deref(),
            );
            let text = v8::String::new(scope, text)
                .ok_or_else(|| "failed to allocate ALL_TOOLS description".to_string())?;
            let shared =
                shared.ok_or_else(|| "failed to allocate namespace instructions".to_string())?;
            let combined = v8::String::concat(scope, text, shared)
                .ok_or_else(|| "failed to append namespace instructions".to_string())?;
            if declaration.is_empty() {
                Some(combined)
            } else {
                v8::String::new(scope, declaration)
                    .and_then(|suffix| v8::String::concat(scope, combined, suffix))
            }
        } else {
            v8::String::new(scope, &tool.description)
        }
        .ok_or_else(|| "failed to allocate ALL_TOOLS description".to_string())?;

        if item.create_data_property(scope, name_key.into(), name.into()) != Some(true) {
            return Err("failed to set ALL_TOOLS name".to_string());
        }
        if item.create_data_property(scope, description_key.into(), description.into())
            != Some(true)
        {
            return Err("failed to set ALL_TOOLS description".to_string());
        }
        if let Some(signature) = &tool.signature {
            let signature = v8::String::new(scope, signature)
                .ok_or_else(|| "failed to allocate ALL_TOOLS signature".to_string())?;
            if item.create_data_property(scope, signature_key.into(), signature.into())
                != Some(true)
            {
                return Err("failed to set ALL_TOOLS signature".to_string());
            }
        }
        items.push(item.into());
    }

    Ok(v8::Array::new_with_elements(scope, &items).into())
}
