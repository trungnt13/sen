//! Terminal-title focused tests for live chatwidget status-surface behavior.

use super::*;
use crate::bottom_pane::goal_status_indicator_line;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn daybreak_status_surfaces_follow_the_model_and_thread_preference() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.local_settings.tui.terminal_title = Some(vec!["daybreak".into()]);
    let status = |chat: &mut ChatWidget| {
        format!(
            "{} | {}",
            chat.status_line_value_for_item(StatusLineItem::Daybreak)
                .unwrap(),
            chat.last_terminal_title.as_deref().unwrap()
        )
    };
    let mut values = Vec::new();
    for enabled in [false, true] {
        chat.daybreak_enabled = enabled;
        chat.refresh_terminal_title();
        values.push(status(&mut chat));
    }
    chat.set_side_conversation_active(/*active*/ true);
    chat.refresh_terminal_title();
    values.push(status(&mut chat));
    chat.set_side_conversation_active(/*active*/ false);
    chat.set_daybreak_enabled(/*enabled*/ false);
    chat.has_chatgpt_account = true;
    chat.set_feature_enabled(Feature::CliDaybreak, /*enabled*/ true);
    let mut required = crate::test_support::TEST_MODEL_PRESETS[0].clone();
    required.model = "daybreak-only".into();
    required.available_access_programs = Some(codex_protocol::openai_models::ModelAccessPrograms {
        daybreak_availability: Default::default(),
        has_unknown_cyber_programs: false,
        cyber: vec![codex_protocol::turn_input::CyberAccessProgram::DaybreakBlue],
    });
    set_test_model_catalog(&mut chat, vec![required]);
    for model in ["daybreak-only", "unlisted-model"] {
        chat.set_model(model);
        values.push(status(&mut chat));
    }
    insta::assert_snapshot!(values.join("\n"), @r"
    Daybreak off | Daybreak off
    Daybreak on | Daybreak on
    Daybreak off | Daybreak off
    Daybreak on | Daybreak on
    Daybreak off | Daybreak off
    ");
}

#[tokio::test]
async fn goal_clock_refresh_redraws_only_when_elapsed_label_changes() {
    let (frame_requester, mut draw_rx) = FrameRequester::test_channel();
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual_with_auth(
        /*model_override*/ None,
        /*has_chatgpt_account*/ false,
        /*has_codex_backend_auth*/ false,
        frame_requester,
    )
    .await;
    chat.set_feature_enabled(Feature::Goals, /*enabled*/ true);
    chat.bottom_pane.set_task_running(/*running*/ true);
    chat.bottom_pane.hide_status_indicator();
    let observed_at = Instant::now() - Duration::from_secs(/*secs*/ 90);
    chat.turn_lifecycle.goal_status_active_turn_started_at = Some(observed_at);
    let goal = AppThreadGoal {
        thread_id: "thread-1".to_string(),
        objective: "Keep improving the benchmark".to_string(),
        status: AppThreadGoalStatus::Active,
        token_budget: None,
        tokens_used: 0,
        time_used_seconds: 60,
        created_at: 0,
        updated_at: 0,
    };
    chat.on_thread_goal_updated(goal.clone(), /*turn_id*/ None);
    let initial_indicator = chat.current_goal_status_indicator.clone();
    while draw_rx.try_recv().is_ok() {}

    chat.current_goal_status = Some(GoalStatusState::new(goal, observed_at));
    chat.refresh_goal_status_indicator_for_time_tick();
    chat.refresh_terminal_title();
    assert!(draw_rx.try_recv().is_ok());
    assert!(chat.terminal_title_next_refresh.is_some());

    chat.refresh_goal_status_indicator_for_time_tick();
    chat.refresh_terminal_title();
    assert_eq!(
        draw_rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    );
    let labels = [
        initial_indicator.as_ref(),
        chat.current_goal_status_indicator.as_ref(),
    ]
    .map(|indicator| {
        let line = goal_status_indicator_line(indicator).expect("active goal indicator");
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
    });
    insta::assert_snapshot!(labels.join("\n"), @r"
    Pursuing goal (1m)
    Pursuing goal (2m)
    ");
}

#[tokio::test]
async fn thread_identity_renders_names_and_fallbacks_on_both_surfaces() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::from_string("550e8400-e29b-41d4-a716-446655440000").unwrap());
    chat.local_settings.tui.animations = false;
    let mut rendered = Vec::new();
    for (mode, name) in [
        (crate::ThreadParamsMode::Embedded, None),
        (crate::ThreadParamsMode::Embedded, Some("Fix login timeout")),
        (crate::ThreadParamsMode::Cloud, None),
        (crate::ThreadParamsMode::Cloud, Some("Fix login timeout")),
        (
            crate::ThreadParamsMode::Cloud,
            Some("A long thread name that must leave room for the cloud icon"),
        ),
    ] {
        chat.thread_params_mode = mode;
        chat.thread_name = name.map(str::to_owned);
        chat.refresh_status_surfaces();
        let status = [
            StatusLineItem::ThreadName,
            StatusLineItem::ThreadTitle,
            StatusLineItem::SessionId,
        ]
        .into_iter()
        .map(|item| chat.status_line_value_for_item(item).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" | ");
        let title = [
            TerminalTitleItem::ThreadName,
            TerminalTitleItem::Thread,
            TerminalTitleItem::SessionId,
        ]
        .into_iter()
        .map(|item| {
            chat.terminal_title_value_for_item(item, Instant::now())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" | ");
        rendered.push(format!(
            "{mode:?} name={name:?}\nstatus: {status}\ntitle: {title}\ndefault title: {}",
            chat.last_terminal_title.as_deref().unwrap()
        ));
    }
    insta::assert_snapshot!("thread_identity_status_surfaces", rendered.join("\n\n"));
    chat.thread_name = Some("  ".to_string());
    assert_eq!(
        chat.status_line_value_for_item(StatusLineItem::ThreadName),
        None
    );
    assert_eq!(
        chat.terminal_title_value_for_item(TerminalTitleItem::ThreadName, Instant::now()),
        None
    );
}

#[tokio::test]
async fn terminal_title_action_required_respects_spinner_setting() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.local_settings.tui.terminal_title = Some(vec!["project".to_string()]);
    chat.bottom_pane.set_task_running(/*running*/ true);
    chat.refresh_terminal_title();

    show_test_mcp_approval(&mut chat);

    chat.pre_draw_tick();

    assert_eq!(chat.last_terminal_title, Some("project".to_string()));
    assert!(!chat.should_animate_terminal_title_action_required());
}

#[tokio::test]
async fn terminal_title_action_required_blinks_when_animations_are_enabled() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.local_settings.tui.effects.title = false;
    chat.bottom_pane.set_task_running(/*running*/ true);
    assert!(chat.should_animate_terminal_title_spinner());
    chat.local_settings.tui.effects.progress = false;
    assert!(!chat.should_animate_terminal_title_spinner());
    chat.local_settings.tui.effects.title = true;
    chat.refresh_terminal_title();

    show_test_mcp_approval(&mut chat);

    chat.terminal_title_animation_origin =
        Instant::now() - std::time::Duration::from_millis(/*millis*/ 1500);
    chat.pre_draw_tick();

    assert_eq!(
        chat.last_terminal_title,
        Some("[ . ] Action Required | project".to_string())
    );
    assert!(chat.should_animate_terminal_title_action_required());
    chat.local_settings.tui.effects.title = false;
    chat.refresh_terminal_title();
    assert_eq!(
        chat.last_terminal_title,
        Some("[ ! ] Action Required | project".into())
    );
    assert!(!chat.should_animate_terminal_title_action_required());
}

#[tokio::test]
async fn terminal_title_activity_indicators_do_not_animate_when_animations_are_disabled() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.local_settings.tui.animations = false;
    chat.bottom_pane.set_task_running(/*running*/ true);
    chat.terminal_title_animation_origin = Instant::now() - std::time::Duration::from_millis(1500);
    chat.refresh_terminal_title();

    assert_eq!(chat.last_terminal_title, Some("project".to_string()));
    assert!(!chat.should_animate_terminal_title_spinner());

    show_test_mcp_approval(&mut chat);

    chat.pre_draw_tick();

    assert_eq!(
        chat.last_terminal_title,
        Some("[ ! ] Action Required | project".to_string())
    );
    assert!(!chat.should_animate_terminal_title_action_required());
}
