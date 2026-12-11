//! Select a billing policy without changing the thread's model or saved defaults.

use super::*;
use crate::ThreadParamsMode;
use crate::model_catalog::LUNA_RESERVE_MODEL;
use codex_app_server_protocol::OpenaiBillingMode;
use codex_app_server_protocol::ThreadOpenaiBillingResponse;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_protocol::openai_models::is_native_runtime_model;

pub(super) const OPENAI_BILLING_VIEW_ID: &str = "openai-billing";

impl ChatWidget {
    pub(crate) fn openai_billing_thread(&self) -> Option<ThreadId> {
        self.thread_id.filter(|_| {
            self.thread_params_mode != ThreadParamsMode::Cloud
                && self.config.model_provider_id == OPENAI_PROVIDER_ID
                && self.has_chatgpt_account
                && !self.blocks_direct_input
                && self.current_model() != LUNA_RESERVE_MODEL
                && !is_native_runtime_model(self.current_model())
        })
    }

    pub(crate) fn skip_model_fallback_for_openai_billing(
        &mut self,
        response: &ThreadOpenaiBillingResponse,
    ) -> bool {
        if response.mode == OpenaiBillingMode::Subscription {
            return false;
        }
        // Leaving the banner pending would hold queued input for a model switch that won't occur.
        if self.waiting_for_luna_reserve() {
            self.clear_backend_banner();
        }
        true
    }

    pub(super) fn billing_action(
        &self,
        thread_id: ThreadId,
        mode: Option<OpenaiBillingMode>,
    ) -> SelectionAction {
        let scoped = self.scope_model_picker_event();
        Box::new(move |tx| tx.send(scoped(AppEvent::OpenaiBilling { thread_id, mode })))
    }

    pub(crate) fn on_openai_billing(
        &mut self,
        thread_id: ThreadId,
        requested: Option<OpenaiBillingMode>,
        response: ThreadOpenaiBillingResponse,
    ) {
        let route = if response.using_api { "API" } else { "ChatGPT" };
        if requested.is_some() {
            self.add_info_message(
                format!("OpenAI billing updated. Current route: {route}"),
                /*hint*/ None,
            );
            return;
        }

        use OpenaiBillingMode::*;
        let items = [
            (AfterCredits, "Automatic", "Subscription → credits → API"),
            (Subscription, "ChatGPT only", "Never use the API key"),
            (Api, "API only", "Use the API key immediately"),
        ]
        .into_iter()
        .map(|(mode, label, description)| SelectionItem {
            name: label.into(),
            description: Some(description.into()),
            is_current: response.mode == mode,
            disabled_reason: (mode != Subscription && !response.api_available)
                .then(|| "Requires OPENAI_API_KEY and portable thread history".into()),
            actions: vec![self.billing_action(thread_id, Some(mode))],
            require_explicit_confirmation: mode != Subscription,
            dismiss_on_select: true,
            ..Default::default()
        })
        .collect();
        self.bottom_pane.show_selection_view(SelectionViewParams {
            view_id: Some(OPENAI_BILLING_VIEW_ID),
            title: Some(format!("OpenAI billing · Current route: {route}")),
            subtitle: Some(
                "Applies while this thread is loaded. API use is billed separately.".into(),
            ),
            items,
            ..SelectionViewParams::picker()
        });
    }
}
