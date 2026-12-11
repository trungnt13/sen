//! Select a billing policy without changing the thread's model or saved defaults.

use super::ChatWidget;
use crate::ThreadParamsMode;
use crate::app_event::AppEvent;
use crate::bottom_pane::SelectionItem;
use crate::bottom_pane::SelectionViewParams;
use crate::model_catalog::LUNA_RESERVE_MODEL;
use codex_app_server_protocol::OpenaiBillingMode;
use codex_app_server_protocol::ThreadOpenaiBillingResponse;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_protocol::ThreadId;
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

    pub(super) fn openai_billing_item(&self) -> Option<SelectionItem> {
        let thread_id = self.openai_billing_thread()?;
        let scoped = self.scope_model_picker_event();
        Some(SelectionItem {
            name: "OpenAI billing…".into(),
            description: Some("Choose how this thread uses ChatGPT or the OpenAI API".into()),
            actions: vec![Box::new(move |tx| {
                tx.send(scoped(AppEvent::OpenaiBilling {
                    thread_id,
                    mode: None,
                }));
            })],
            dismiss_parent_on_child_accept: true,
            ..Default::default()
        })
    }

    pub(crate) fn on_openai_billing(
        &mut self,
        thread_id: ThreadId,
        requested: Option<OpenaiBillingMode>,
        response: ThreadOpenaiBillingResponse,
    ) {
        let route = if response.using_api { "API" } else { "ChatGPT" };
        if requested.is_some() {
            let (label, _) = billing_option(response.mode);
            self.add_info_message(
                format!("OpenAI billing: {label} (current route: {route})"),
                /*hint*/ None,
            );
            return;
        }

        let items = [
            OpenaiBillingMode::Subscription,
            OpenaiBillingMode::Api,
            OpenaiBillingMode::AfterCredits,
            OpenaiBillingMode::BeforeCredits,
        ]
        .into_iter()
        .map(|mode| {
            let (label, description) = billing_option(mode);
            let scoped = self.scope_model_picker_event();
            SelectionItem {
                name: label.into(),
                description: Some(description.into()),
                is_current: response.mode == mode,
                disabled_reason: (mode != OpenaiBillingMode::Subscription
                    && !response.api_available)
                    .then(|| "Requires OPENAI_API_KEY and portable thread history".into()),
                actions: vec![Box::new(move |tx| {
                    tx.send(scoped(AppEvent::OpenaiBilling {
                        thread_id,
                        mode: Some(mode),
                    }));
                })],
                require_explicit_confirmation: mode != OpenaiBillingMode::Subscription,
                dismiss_on_select: true,
                ..Default::default()
            }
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

fn billing_option(mode: OpenaiBillingMode) -> (&'static str, &'static str) {
    match mode {
        OpenaiBillingMode::Subscription => (
            "Subscription",
            "Use only ChatGPT plan usage and credits (default)",
        ),
        OpenaiBillingMode::Api => ("API", "Use only the separately billed OpenAI API"),
        OpenaiBillingMode::AfterCredits => (
            "API after credits",
            "Switch to the API after ChatGPT limits are reached; return at reset",
        ),
        OpenaiBillingMode::BeforeCredits => (
            "API before credits",
            "Try to switch to the API before spending ChatGPT credits; return at reset",
        ),
    }
}
