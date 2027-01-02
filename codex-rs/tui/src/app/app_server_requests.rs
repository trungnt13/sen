//! Tracks pending approvals and questions on their originating connections.
//! A question or permission reply consumes only the matching thread and RPC ID.

use std::collections::HashMap;

use crate::app_command::AppCommand;
use crate::history_cell;
use codex_app_server_client::AppServerReplyHandle;
use codex_app_server_client::AppServerRequestHandle;
use codex_app_server_protocol::McpServerElicitationRequest;
use codex_app_server_protocol::McpServerElicitationRequestResponse;
use codex_app_server_protocol::RequestId as AppServerRequestId;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ToolRequestUserInputQuestion;

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppServerRequestResolution {
    pub(super) request_id: AppServerRequestId,
    pub(super) result: serde_json::Value,
}

pub(super) const EXECUTION_APPROVALS_UNSUPPORTED: &str =
    "SEN no longer supports execution approvals.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UnsupportedAppServerRequest {
    pub(super) request_id: AppServerRequestId,
    pub(super) message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolvedAppServerRequest {
    UserInput {
        request_id: AppServerRequestId,
    },
    AppSignIn {
        thread_id: String,
        server_name: String,
        request_id: AppServerRequestId,
    },
    McpElicitation {
        server_name: String,
        request_id: AppServerRequestId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedThreadAppServerRequest {
    pub(crate) thread_id: String,
    pub(crate) request: ResolvedAppServerRequest,
}

pub(in crate::app) struct BufferedServerRequest {
    pub(in crate::app) request: ServerRequest,
    pub(in crate::app) reply: AppServerReplyHandle,
}

impl BufferedServerRequest {
    pub(in crate::app) fn new(request: ServerRequest, origin: &AppServerRequestHandle) -> Self {
        Self {
            reply: origin.server_request_reply_handle(request.id().clone()),
            request,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct PendingAppServerRequests {
    user_inputs: HashMap<(String, AppServerRequestId), PendingUserInputRequest>,
    mcp_requests: HashMap<McpRequestKey, PendingServerRequest>,
    pub(super) user_verification: super::user_verification_requests::UserVerificationRequests,
}

impl PendingAppServerRequests {
    fn canonical_thread_id(thread_id: &str) -> String {
        codex_protocol::ThreadId::from_string(thread_id)
            .map(|thread_id| thread_id.to_string())
            .unwrap_or_else(|_| thread_id.to_string())
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.retain_threads(|_| false);
    }

    pub(super) fn retain_threads(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.user_inputs.retain(|(thread, _), _| keep(thread));
        self.mcp_requests.retain(|key, _| keep(&key.thread_id));
        self.user_verification.retain_threads(keep);
    }

    pub(super) fn cancel_thread_verification(&mut self, thread_id: &str) {
        for (server_name, request_id) in self.user_verification.cancel_thread(thread_id) {
            self.mcp_requests.remove(&McpRequestKey {
                thread_id: Self::canonical_thread_id(thread_id),
                server_name,
                request_id,
            });
        }
    }

    #[cfg(test)]
    pub(super) fn note_server_request(
        &mut self,
        request: &ServerRequest,
    ) -> Option<UnsupportedAppServerRequest> {
        self.note_server_request_owned(request, /*reply*/ None)
    }

    fn note_server_request_owned(
        &mut self,
        request: &ServerRequest,
        reply: Option<AppServerReplyHandle>,
    ) -> Option<UnsupportedAppServerRequest> {
        let pending = |request_id: &AppServerRequestId| PendingServerRequest {
            app_sign_in: false,
            request_id: request_id.clone(),
            reply: reply.clone(),
        };
        match request {
            ServerRequest::ToolRequestUserInput { request_id, params } => {
                self.user_inputs.insert(
                    (
                        Self::canonical_thread_id(&params.thread_id),
                        request_id.clone(),
                    ),
                    PendingUserInputRequest {
                        request: pending(request_id),
                        questions: params.questions.clone(),
                    },
                );
                None
            }
            ServerRequest::McpServerElicitationRequest { request_id, params } => {
                let thread_id = Self::canonical_thread_id(&params.thread_id);
                self.user_verification
                    .note_request(&thread_id, request_id, params);
                let mut request = pending(request_id);
                request.app_sign_in =
                    matches!(params.request, McpServerElicitationRequest::Url { .. })
                        && crate::bottom_pane::AppLinkViewParams::is_app_sign_in_url(
                            &params.server_name,
                            params.environment_id.as_deref(),
                        );
                self.mcp_requests.insert(
                    McpRequestKey {
                        thread_id,
                        server_name: params.server_name.clone(),
                        request_id: request_id.clone(),
                    },
                    request,
                );
                None
            }
            ServerRequest::DynamicToolCall { .. } => None,
            ServerRequest::ChatgptAuthTokensRefresh { .. } => None,
            ServerRequest::AttestationGenerate { request_id, .. } => {
                Some(UnsupportedAppServerRequest {
                    request_id: request_id.clone(),
                    message: "Attestation generation is not available in TUI.".to_string(),
                })
            }
            ServerRequest::CommandExecutionRequestApproval { request_id, .. }
            | ServerRequest::FileChangeRequestApproval { request_id, .. }
            | ServerRequest::PermissionsRequestApproval { request_id, .. }
            | ServerRequest::ApplyPatchApproval { request_id, .. }
            | ServerRequest::ExecCommandApproval { request_id, .. } => {
                Some(UnsupportedAppServerRequest {
                    request_id: request_id.clone(),
                    message: EXECUTION_APPROVALS_UNSUPPORTED.to_string(),
                })
            }
        }
    }

    pub(in crate::app) fn note_buffered_request(
        &mut self,
        request: &BufferedServerRequest,
    ) -> Option<UnsupportedAppServerRequest> {
        self.note_server_request_owned(&request.request, Some(request.reply.clone()))
    }

    #[cfg(test)]
    pub(super) fn take_resolution<T>(
        &mut self,
        thread_id: &str,
        op: T,
    ) -> Result<Option<AppServerRequestResolution>, String>
    where
        T: Into<AppCommand>,
    {
        Ok(self
            .take_resolution_record(thread_id, op)?
            .map(|resolution| AppServerRequestResolution {
                request_id: resolution.request.request_id,
                result: resolution.result,
            }))
    }

    pub(in crate::app) fn take_resolution_record<T>(
        &mut self,
        thread_id: &str,
        op: T,
    ) -> Result<Option<PendingResolution>, String>
    where
        T: Into<AppCommand>,
    {
        let thread_id = Self::canonical_thread_id(thread_id);
        let op: AppCommand = match op.into() {
            AppCommand::ResolveAppSignIn {
                server_name,
                request_id,
                decision,
            } => AppCommand::resolve_elicitation(
                server_name,
                request_id,
                decision,
                /*content*/ None,
                /*meta*/ None,
            ),
            AppCommand::ResolveUserVerification {
                server_name,
                request_id,
                response,
            } => {
                let (decision, content, meta) = match response {
                    crate::app_command::UserVerificationResponse::Accept { proof } => (
                        codex_app_server_protocol::McpServerElicitationAction::Accept,
                        Some(
                            serde_json::to_value(proof)
                                .map_err(|_| "Invalid verification proof".to_string())?,
                        ),
                        None,
                    ),
                    crate::app_command::UserVerificationResponse::Cancel => (
                        codex_app_server_protocol::McpServerElicitationAction::Cancel,
                        None,
                        Some(serde_json::json!({"openai/userVerificationReason": "userCancelled"})),
                    ),
                    crate::app_command::UserVerificationResponse::Failed { error } => {
                        // Serialize only the closed protocol reason, never the display message.
                        let error = serde_json::to_value(error)
                            .map_err(|_| "Invalid verification error".to_string())?;
                        (
                            codex_app_server_protocol::McpServerElicitationAction::Cancel,
                            None,
                            Some(
                                serde_json::json!({"openai/userVerificationReason": error["reason"]}),
                            ),
                        )
                    }
                };
                AppCommand::ResolveElicitation {
                    server_name,
                    request_id,
                    decision,
                    content,
                    meta,
                }
            }
            op => op,
        };
        if let AppCommand::ResolveElicitation {
            server_name,
            request_id,
            ..
        } = &op
        {
            self.user_verification
                .remove(&thread_id, server_name, request_id);
        }
        let resolution = match &op {
            AppCommand::UserInputAnswer { id, response } => self
                .user_inputs
                .remove(&(thread_id.clone(), id.clone()))
                .map(|pending| {
                    Ok::<PendingResolution, String>(PendingResolution {
                        request: pending.request,
                        history: Some(Box::new(history_cell::RequestUserInputResultCell {
                            questions: pending.questions,
                            answers: response.answers.clone(),
                            interrupted: false,
                        })),
                        result: serde_json::to_value(response).map_err(|err| {
                            format!("failed to serialize request_user_input response: {err}")
                        })?,
                    })
                })
                .transpose()?,
            AppCommand::ResolveElicitation {
                server_name,
                request_id,
                decision,
                content,
                meta,
            } => self
                .mcp_requests
                .remove(&McpRequestKey {
                    thread_id: thread_id.clone(),
                    server_name: server_name.to_string(),
                    request_id: request_id.clone(),
                })
                .map(|request| {
                    Ok::<PendingResolution, String>(PendingResolution {
                        request,
                        history: None,
                        result: serde_json::to_value(McpServerElicitationRequestResponse {
                            action: *decision,
                            content: content.clone(),
                            meta: meta.clone(),
                        })
                        .map_err(|err| {
                            format!("failed to serialize MCP elicitation response: {err}")
                        })?,
                    })
                })
                .transpose()?,
            _ => None,
        };
        Ok(resolution)
    }

    pub(super) fn resolve_notification(
        &mut self,
        thread_id: &str,
        request_id: &AppServerRequestId,
    ) -> Option<ResolvedThreadAppServerRequest> {
        let thread_id = Self::canonical_thread_id(thread_id);
        let key = (thread_id.clone(), request_id.clone());
        if self.user_inputs.remove(&key).is_some() {
            return Some(ResolvedThreadAppServerRequest {
                thread_id,
                request: ResolvedAppServerRequest::UserInput {
                    request_id: request_id.clone(),
                },
            });
        }

        if let Some(key) = self.mcp_requests.iter().find_map(|(key, value)| {
            (key.thread_id == thread_id && &value.request_id == request_id).then(|| key.clone())
        }) {
            let pending = self.mcp_requests.remove(&key)?;
            self.user_verification
                .remove(&key.thread_id, &key.server_name, &key.request_id);
            return Some(ResolvedThreadAppServerRequest {
                thread_id: key.thread_id,
                request: if pending.app_sign_in {
                    ResolvedAppServerRequest::AppSignIn {
                        thread_id,
                        server_name: key.server_name,
                        request_id: key.request_id,
                    }
                } else {
                    ResolvedAppServerRequest::McpElicitation {
                        server_name: key.server_name,
                        request_id: key.request_id,
                    }
                },
            });
        }

        None
    }

    pub(super) fn contains_server_request(&self, request: &ServerRequest) -> bool {
        matches!(request, ServerRequest::ChatgptAuthTokensRefresh { .. })
            || self.pending_request(request).is_some()
    }

    fn pending_request(&self, request: &ServerRequest) -> Option<&PendingServerRequest> {
        match request {
            ServerRequest::ToolRequestUserInput { request_id, params } => self
                .user_inputs
                .get(&(
                    Self::canonical_thread_id(&params.thread_id),
                    request_id.clone(),
                ))
                .map(|pending| &pending.request),
            ServerRequest::McpServerElicitationRequest { request_id, params } => {
                self.mcp_requests.get(&McpRequestKey {
                    thread_id: Self::canonical_thread_id(&params.thread_id),
                    server_name: params.server_name.clone(),
                    request_id: request_id.clone(),
                })
            }
            ServerRequest::ChatgptAuthTokensRefresh { .. } => None,
            ServerRequest::DynamicToolCall { .. }
            | ServerRequest::AttestationGenerate { .. }
            | ServerRequest::CommandExecutionRequestApproval { .. }
            | ServerRequest::FileChangeRequestApproval { .. }
            | ServerRequest::PermissionsRequestApproval { .. }
            | ServerRequest::ApplyPatchApproval { .. }
            | ServerRequest::ExecCommandApproval { .. } => None,
        }
    }

    pub(in crate::app) fn buffered_request(
        &self,
        request: ServerRequest,
    ) -> Option<BufferedServerRequest> {
        let reply = self.pending_request(&request)?.reply.clone()?;
        Some(BufferedServerRequest { request, reply })
    }
}

#[derive(Debug)]
struct PendingUserInputRequest {
    questions: Vec<ToolRequestUserInputQuestion>,
    request: PendingServerRequest,
}

#[derive(Debug)]
pub(in crate::app) struct PendingServerRequest {
    app_sign_in: bool,
    pub(in crate::app) request_id: AppServerRequestId,
    pub(in crate::app) reply: Option<AppServerReplyHandle>,
}

pub(in crate::app) struct PendingResolution {
    pub(in crate::app) request: PendingServerRequest,
    pub(in crate::app) result: serde_json::Value,
    /// Only publish the decision after the original connection accepts the reply.
    pub(in crate::app) history: Option<Box<dyn history_cell::HistoryCell>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct McpRequestKey {
    thread_id: String,
    server_name: String,
    request_id: AppServerRequestId,
}

#[cfg(test)]
mod tests {
    use super::PendingAppServerRequests;
    use super::ResolvedAppServerRequest;
    use super::ResolvedThreadAppServerRequest;
    use crate::app_command::AppCommand as Op;
    use codex_app_server_protocol::McpElicitationObjectType;
    use codex_app_server_protocol::McpElicitationSchema;
    use codex_app_server_protocol::McpServerElicitationAction;
    use codex_app_server_protocol::McpServerElicitationRequest;
    use codex_app_server_protocol::McpServerElicitationRequestParams;
    use codex_app_server_protocol::RequestId as AppServerRequestId;
    use codex_app_server_protocol::ServerRequest;
    use codex_app_server_protocol::ToolRequestUserInputParams;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn correlates_mcp_elicitation_server_request_with_resolution() {
        let mut pending = PendingAppServerRequests::default();

        assert_eq!(
            pending.note_server_request(&ServerRequest::McpServerElicitationRequest {
                request_id: AppServerRequestId::Integer(12),
                params: McpServerElicitationRequestParams {
                    environment_id: None,
                    thread_id: "thread-1".to_string(),
                    turn_id: Some("turn-1".to_string()),
                    server_name: "example".to_string(),
                    request: McpServerElicitationRequest::Form {
                        meta: None,
                        message: "Need input".to_string(),
                        requested_schema: McpElicitationSchema {
                            schema_uri: None,
                            type_: McpElicitationObjectType::Object,
                            properties: BTreeMap::new(),
                            required: None,
                        },
                    },
                },
            }),
            None
        );

        let resolution = pending
            .take_resolution(
                "thread-1",
                &Op::ResolveElicitation {
                    server_name: "example".to_string(),
                    request_id: AppServerRequestId::Integer(12),
                    decision: McpServerElicitationAction::Accept,
                    content: Some(json!({ "answer": "yes" })),
                    meta: Some(json!({ "source": "tui" })),
                },
            )
            .expect("elicitation response should serialize")
            .expect("elicitation request should be pending");

        assert_eq!(resolution.request_id, AppServerRequestId::Integer(12));
        assert_eq!(
            resolution.result,
            json!({
                "action": "accept",
                "content": { "answer": "yes" },
                "_meta": { "source": "tui" }
            })
        );
    }

    #[test]
    fn does_not_mark_chatgpt_auth_refresh_as_unsupported() {
        let mut pending = PendingAppServerRequests::default();

        assert_eq!(
            pending.note_server_request(&ServerRequest::ChatgptAuthTokensRefresh {
                request_id: AppServerRequestId::Integer(100),
                params: codex_app_server_protocol::ChatgptAuthTokensRefreshParams {
                    reason: codex_app_server_protocol::ChatgptAuthTokensRefreshReason::Unauthorized,
                    previous_account_id: Some("workspace-1".to_string()),
                },
            }),
            None
        );
    }

    #[test]
    fn resolve_notification_returns_resolved_mcp_request() {
        let mut pending = PendingAppServerRequests::default();
        assert_eq!(
            pending.note_server_request(&ServerRequest::McpServerElicitationRequest {
                request_id: AppServerRequestId::Integer(12),
                params: McpServerElicitationRequestParams {
                    environment_id: None,
                    thread_id: "thread-1".to_string(),
                    turn_id: Some("turn-1".to_string()),
                    server_name: "example".to_string(),
                    request: McpServerElicitationRequest::Form {
                        meta: None,
                        message: "Need input".to_string(),
                        requested_schema: McpElicitationSchema {
                            schema_uri: None,
                            type_: McpElicitationObjectType::Object,
                            properties: BTreeMap::new(),
                            required: None,
                        },
                    },
                },
            }),
            None
        );

        assert_eq!(
            pending.resolve_notification("thread-1", &AppServerRequestId::Integer(12)),
            Some(ResolvedThreadAppServerRequest {
                thread_id: "thread-1".to_string(),
                request: ResolvedAppServerRequest::McpElicitation {
                    server_name: "example".to_string(),
                    request_id: AppServerRequestId::Integer(12),
                },
            })
        );
    }

    #[test]
    fn resolve_notification_returns_resolved_user_input_request_id() {
        let mut pending = PendingAppServerRequests::default();
        pending.note_server_request(&ServerRequest::ToolRequestUserInput {
            request_id: AppServerRequestId::Integer(8),
            params: ToolRequestUserInputParams {
                thread_id: "thread-1".to_string(),
                turn_id: "turn-1".to_string(),
                item_id: "tool-1".to_string(),
                questions: Vec::new(),
                is_blocking: true,
                auto_resolution_ms: None,
            },
        });

        assert_eq!(
            pending.resolve_notification("thread-1", &AppServerRequestId::Integer(8)),
            Some(ResolvedThreadAppServerRequest {
                thread_id: "thread-1".to_string(),
                request: ResolvedAppServerRequest::UserInput {
                    request_id: AppServerRequestId::Integer(8),
                },
            })
        );
    }
}

#[cfg(test)]
#[path = "retained_reply_tests.rs"]
mod retained_reply_tests;
