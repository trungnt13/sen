//! Negotiates a per-session tool catalog at cell admission. Concurrent admissions
//! can always send a self-contained request without changing the shared catalog.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Weak;

use codex_code_mode_protocol::CodeModeToolKind;
use codex_code_mode_protocol::ToolDefinition;
use codex_code_mode_protocol::grpc;
use codex_protocol::ToolName;
use tokio::sync::Mutex;
use tokio::sync::OwnedMutexGuard;

#[derive(Default)]
pub(crate) struct Catalog {
    revision: u64,
    tools: Option<Vec<Arc<ToolDefinition>>>,
    namespace_instructions: HashMap<String, String>,
    source_catalog: Option<Weak<[Arc<ToolDefinition>]>>,
    allowlist: Option<Arc<HashMap<ToolName, i32>>>,
}

struct CatalogReplacement {
    tools: Vec<Arc<ToolDefinition>>,
    source_catalog: Option<Weak<[Arc<ToolDefinition>]>>,
}

pub(crate) struct CatalogAdmission {
    cache: OwnedMutexGuard<Catalog>,
    replacement: Option<CatalogReplacement>,
    allowlist: Arc<HashMap<ToolName, i32>>,
}

impl CatalogAdmission {
    /// Takes ownership of a new snapshot until the host acknowledges admission.
    /// Clearing the old snapshot first keeps cancellation from reusing a stale revision.
    pub(crate) fn prepare(
        cache: &Arc<Mutex<Catalog>>,
        tools: &[ToolDefinition],
        namespace_instructions: &HashMap<String, String>,
    ) -> Option<Self> {
        if tools.is_empty() {
            return None;
        }
        let mut cache = Arc::clone(cache).try_lock_owned().ok()?;
        if cache.namespace_instructions == *namespace_instructions
            && let (Some(cached), Some(allowlist)) = (&cache.tools, &cache.allowlist)
        {
            if cached.len() == tools.len() && cached.iter().map(Arc::as_ref).eq(tools.iter()) {
                let allowlist = Arc::clone(allowlist);
                return Some(Self {
                    cache,
                    replacement: None,
                    allowlist,
                });
            }
        }

        *cache = Catalog {
            revision: cache.revision.checked_add(1)?,
            namespace_instructions: namespace_instructions.clone(),
            ..Catalog::default()
        };
        Some(Self {
            cache,
            replacement: Some(CatalogReplacement {
                tools: ToolDefinition::shared_catalog(tools),
                source_catalog: None,
            }),
            allowlist: build_allowlist(tools),
        })
    }

    pub(crate) fn prepare_shared(
        cache: &Arc<Mutex<Catalog>>,
        tools: &Arc<[Arc<ToolDefinition>]>,
        namespace_instructions: &HashMap<String, String>,
    ) -> Option<Self> {
        if tools.is_empty() {
            return None;
        }
        let mut cache = Arc::clone(cache).try_lock_owned().ok()?;
        if cache.namespace_instructions == *namespace_instructions
            && let (Some(cached), Some(allowlist)) = (&cache.tools, &cache.allowlist)
        {
            let same_source = cache
                .source_catalog
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|cached| Arc::ptr_eq(&cached, tools));
            if same_source
                || (cached.len() == tools.len()
                    && cached
                        .iter()
                        .zip(tools.iter())
                        .all(|(left, right)| Arc::ptr_eq(left, right) || left == right))
            {
                let allowlist = Arc::clone(allowlist);
                if !same_source {
                    cache.source_catalog = Some(Arc::downgrade(tools));
                }
                return Some(Self {
                    cache,
                    replacement: None,
                    allowlist,
                });
            }
        }

        *cache = Catalog {
            revision: cache.revision.checked_add(1)?,
            namespace_instructions: namespace_instructions.clone(),
            ..Catalog::default()
        };
        Some(Self {
            cache,
            replacement: Some(CatalogReplacement {
                tools: tools.to_vec(),
                source_catalog: Some(Arc::downgrade(tools)),
            }),
            allowlist: build_allowlist(tools.iter().map(Arc::as_ref)),
        })
    }

    pub(crate) fn revision(&self) -> u64 {
        self.cache.revision
    }

    pub(crate) fn reuses_catalog(&self) -> bool {
        self.replacement.is_none()
    }

    pub(crate) fn allowlist(&self) -> Arc<HashMap<ToolName, i32>> {
        Arc::clone(&self.allowlist)
    }

    pub(crate) fn accepted(mut self) {
        if let Some(replacement) = self.replacement {
            self.cache.tools = Some(replacement.tools);
            self.cache.source_catalog = replacement.source_catalog;
            self.cache.allowlist = Some(self.allowlist);
        }
    }
}

pub(crate) fn build_allowlist<'a>(
    tools: impl IntoIterator<Item = &'a ToolDefinition>,
) -> Arc<HashMap<ToolName, i32>> {
    Arc::new(
        tools
            .into_iter()
            .map(|tool| {
                let kind = match tool.kind {
                    CodeModeToolKind::Function => grpc::ToolKind::Function as i32,
                    CodeModeToolKind::Freeform => grpc::ToolKind::Freeform as i32,
                };
                (tool.tool_name.clone().with_default_namespace(), kind)
            })
            .collect(),
    )
}

#[cfg(test)]
#[path = "tool_catalog_tests.rs"]
mod tests;
