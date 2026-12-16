//! Catalog display names are presentation only; model selection retains wire slugs.

use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn model_command_popup_tracks_current_display_name() {
    let (mut chat, _events, _ops) = make_chatwidget_manual(Some("provider-model")).await;
    let mut preset = get_available_model(&chat, "gpt-5.5");
    preset.model = "provider-model".to_string();
    preset.display_name = "Custom Model".to_string();
    set_test_model_catalog(&mut chat, vec![preset]);
    chat.set_model("provider-model");
    chat.bottom_pane
        .set_composer_text("/m".into(), vec![], vec![]);
    let popup = render_bottom_popup(&chat, /*width*/ 100);
    assert!(popup.contains("Custom Model · choose model"), "{popup}");

    chat.set_model("other-model");
    let popup = render_bottom_popup(&chat, /*width*/ 100);
    assert!(popup.contains("other-model · choose model"));
    assert!(!popup.contains("Custom Model"));
}

#[tokio::test]
async fn custom_model_display_name_in_pickers_preserves_selection_slug() {
    let slug = "us.openai.gpt-5.6-luna";
    let (mut chat, mut events, _ops) = make_chatwidget_manual(Some(slug)).await;
    let mut preset = get_available_model(&chat, "gpt-5.5");
    preset.id = slug.to_string();
    preset.model = slug.to_string();
    preset.display_name = "GPT-5.6 Luna".to_string();
    preset.description = "Custom provider model".to_string();
    preset.default_reasoning_effort = ReasoningEffortConfig::High;
    preset.supported_reasoning_efforts = vec![
        ReasoningEffortPreset {
            effort: ReasoningEffortConfig::Low,
            description: "Quick answers".to_string(),
        },
        ReasoningEffortPreset {
            effort: ReasoningEffortConfig::High,
            description: "Deeper reasoning".to_string(),
        },
    ];
    let mut auto = preset.clone();
    auto.id = "codex-auto-fast".to_string();
    auto.model = auto.id.clone();
    auto.display_name = "Auto Fast".to_string();
    set_test_model_catalog(&mut chat, vec![auto, preset.clone()]);
    chat.set_reasoning_effort(Some(ReasoningEffortConfig::High));
    chat.open_model_popup_with_presets(chat.model_catalog.models().to_vec());
    assert_chatwidget_snapshot!(
        "custom_model_display_name_quick_picker",
        render_bottom_popup(&chat, /*width*/ 80)
    );
    chat.handle_key_event(KeyCode::Enter.into());
    assert_matches!(events.try_recv(), Ok(AppEvent::OpenAllModelsPopup));
    chat.open_all_models_popup();
    assert_chatwidget_snapshot!(
        "custom_model_display_name_all_models",
        render_bottom_popup(&chat, /*width*/ 80)
    );
    chat.handle_key_event(KeyCode::Enter.into());
    let selected =
        assert_matches!(events.try_recv(), Ok(AppEvent::OpenReasoningPopup { model }) => model);
    assert_eq!(selected, preset);
    chat.open_reasoning_popup(selected);
    assert_chatwidget_snapshot!(
        "custom_model_display_name_reasoning",
        render_bottom_popup(&chat, /*width*/ 80)
    );
    chat.handle_key_event(KeyCode::Enter.into());
    let persisted = assert_matches!(events.try_recv(), Ok(AppEvent::ApplyModelSelection { model, effort }) => (model, effort));
    assert_eq!(
        persisted,
        (slug.to_string(), Some(ReasoningEffortConfig::High))
    );
}

#[tokio::test]
async fn custom_model_display_name_in_status_line_and_fallback() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let slug = "us.openai.gpt-5.6-luna";
    let (mut chat, _events, _ops) = make_chatwidget_manual(Some(slug)).await;
    let mut preset = get_available_model(&chat, "gpt-5.5");
    preset.model = slug.to_string();
    preset.display_name = "GPT-5.6 Luna".to_string();
    preset.show_in_picker = false;
    set_test_model_catalog(&mut chat, vec![preset]);
    chat.show_welcome_banner = false;
    chat.local_settings.tui.status_line = Some(vec![
        "model-name".to_string(),
        "model-with-reasoning".to_string(),
    ]);
    chat.set_reasoning_effort(Some(ReasoningEffortConfig::High));
    chat.refresh_status_line();
    let width = 80;
    let mut terminal = Terminal::new(TestBackend::new(width, chat.desired_height(width)))
        .expect("create terminal");
    terminal
        .draw(|frame| chat.render(frame.area(), frame.buffer_mut()))
        .expect("draw model status line");
    assert_chatwidget_snapshot!(
        "custom_model_display_name_status_line",
        normalized_backend_snapshot(terminal.backend())
    );

    Arc::make_mut(&mut chat.model_catalog).set_models(Vec::new());
    assert_eq!(chat.model_display_name(), slug);
    chat.set_model(crate::model_catalog::LUNA_RESERVE_MODEL);
    assert_eq!(chat.model_display_name(), "Luna Reserve");
    chat.set_model("");
    assert_eq!(chat.model_display_name(), DEFAULT_MODEL_DISPLAY_NAME);
}

#[tokio::test]
async fn compact_status_line_labels_preserve_model_and_title() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut snapshots = Vec::new();
    for (model, display_name, effort, expected) in [
        (
            "gpt-6.1-sol",
            "GPT-6.1-Sol",
            ReasoningEffortConfig::Medium,
            "sol61·med·sol61 med",
        ),
        (
            "gpt-6-astra",
            "GPT-6-Astra",
            ReasoningEffortConfig::High,
            "ast6·hig·ast6 hig",
        ),
        (
            "gpt-6-luna",
            "GPT-6-Luna",
            ReasoningEffortConfig::XHigh,
            "lun6·xhi·lun6 xhi",
        ),
        (
            "gpt-5.6-luna",
            "GPT-5.6 Luna",
            ReasoningEffortConfig::Low,
            "lun56·low·lun56 low",
        ),
        (
            "gpt-5.2",
            "GPT-5.2",
            ReasoningEffortConfig::None,
            "52·def·52 def",
        ),
        (
            "gpt-reserve",
            "Luna Reserve",
            ReasoningEffortConfig::Custom("deeper".into()),
            "lun·dee·lun dee",
        ),
        (
            "custom-model",
            "Custom.V2",
            ReasoningEffortConfig::Ultra,
            "cus2·ult·cus2 ult",
        ),
    ] {
        let (mut chat, _events, _ops) = make_chatwidget_manual(Some(model)).await;
        let mut preset = get_available_model(&chat, "gpt-5.5");
        preset.model = model.to_string();
        preset.display_name = display_name.to_string();
        set_test_model_catalog(&mut chat, vec![preset]);
        chat.set_service_tier(Some(
            codex_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE.into(),
        ));
        chat.show_welcome_banner = false;
        chat.local_settings.tui.status_line = Some(vec![
            "model".into(),
            "reasoning".into(),
            "model-with-reasoning".into(),
        ]);
        chat.local_settings.tui.terminal_title = Some(vec!["model-with-reasoning".into()]);
        chat.set_reasoning_effort(Some(effort.clone()));
        chat.refresh_status_line();
        chat.refresh_terminal_title();
        let title_effort = match effort {
            ReasoningEffortConfig::None => "default",
            _ => effort.as_str(),
        };
        assert_eq!(
            (
                status_line_text(&chat),
                chat.last_terminal_title.clone(),
                chat.model_display_name(),
                chat.current_model()
            ),
            (
                Some(expected.to_string()),
                Some(format!("{display_name} {title_effort}")),
                display_name,
                model
            ),
        );
        let preview = chat
            .status_surface_preview_data()
            .status_line_for_items(
                [
                    StatusLineItem::ModelName,
                    StatusLineItem::Reasoning,
                    StatusLineItem::ModelWithReasoning,
                ],
                /*use_theme_colors*/ false,
            )
            .expect("status preview");
        assert_eq!(
            preview
                .line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            expected,
        );
        let width = 80;
        let mut terminal = Terminal::new(TestBackend::new(width, chat.desired_height(width)))
            .expect("create terminal");
        terminal
            .draw(|frame| chat.render(frame.area(), frame.buffer_mut()))
            .expect("draw compact labels");
        snapshots.push(format!(
            "{display_name}\n{}",
            normalized_backend_snapshot(terminal.backend())
        ));
    }
    let placeholders = crate::bottom_pane::StatusSurfacePreviewData::default()
        .status_line_for_items(
            [
                StatusLineItem::ModelName,
                StatusLineItem::Reasoning,
                StatusLineItem::ModelWithReasoning,
            ],
            /*use_theme_colors*/ false,
        )
        .expect("placeholder preview")
        .line
        .to_string();
    assert_eq!(placeholders, "cod52·med·cod52 med");
    snapshots.push(format!("Placeholder preview\n{placeholders}"));
    assert_chatwidget_snapshot!("compact_status_line_labels", snapshots.join("\n\n"));
}
