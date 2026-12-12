//! Completion metadata rendering, date selection, and muted styling coverage.

use super::*;
use chrono::NaiveDateTime;
use chrono::TimeZone;
use chrono::Timelike;
use codex_otel::RuntimeMetricTotals;
use pretty_assertions::assert_eq;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

fn completed_at() -> DateTime<Local> {
    let datetime = NaiveDateTime::parse_from_str("2000-09-06 14:32:00", "%Y-%m-%d %H:%M:%S")
        .expect("valid completion time");
    Local
        .from_local_datetime(&datetime)
        .single()
        .expect("unambiguous completion time")
}

#[test]
fn completion_label_shows_known_durations_including_short_turns() {
    let completed_at = completed_at();
    let labels = [
        None,
        Some(0),
        Some(12),
        Some(60),
        Some(61),
        Some(125),
        Some(3_605),
    ]
    .into_iter()
    .map(|elapsed_seconds| {
        FinalMessageSeparator::new(elapsed_seconds, /*runtime_metrics*/ None)
            .with_completed_at(completed_at)
            .label(completed_at.date_naive())
            .expect("completion label")
    })
    .collect::<Vec<_>>();

    insta::assert_snapshot!(labels.join("\n"), @"
    14:32
    Worked <1s • 14:32
    Worked 12s • 14:32
    Worked 1m 0s • 14:32
    Worked 1m 1s • 14:32
    Worked 2m 5s • 14:32
    Worked 1h 0m 5s • 14:32
    ");
}

#[test]
fn completion_label_includes_date_when_viewed_on_another_day() {
    let completed_at = completed_at();
    let cell = FinalMessageSeparator::new(
        /*elapsed_seconds*/ Some(125),
        /*runtime_metrics*/ None,
    )
    .with_completed_at(completed_at);
    let tomorrow = completed_at.date_naive().succ_opt().expect("next day");

    insta::assert_snapshot!(cell.label(tomorrow).expect("completion label"), @"Worked 2m 5s • Sep 6 at 14:32");
    let next_year = tomorrow.with_year(/*year*/ 2001).expect("valid next year");
    insta::assert_snapshot!(cell.label(next_year).expect("completion label"), @"Worked 2m 5s • Sep 6, 2000 at 14:32");
}

#[test]
fn completion_uses_twenty_four_hour_time_at_midnight_noon_and_afternoon() {
    let labels = [0, 12, 15].map(|hour| {
        let completed_at = completed_at().with_hour(hour).expect("valid hour");
        FinalMessageSeparator::new(/*elapsed_seconds*/ None, /*runtime_metrics*/ None)
            .with_completed_at(completed_at)
            .label(completed_at.date_naive())
            .expect("completion label")
    });
    insta::assert_snapshot!(labels.join("\n"), @"
    00:32
    12:32
    15:32
    ");
}

#[test]
fn completion_uses_twenty_four_hour_time_with_dates_and_wrapping() {
    let today = completed_at().date_naive();
    let tomorrow = today.succ_opt().unwrap();
    let next_year = today.with_year(/*year*/ 2001).unwrap();
    let mut labels = Vec::new();
    for hour in [0, 12, 23] {
        let completed_at = completed_at()
            .with_hour(hour)
            .unwrap()
            .with_minute(/*min*/ 25)
            .unwrap();
        let mut cell = FinalMessageSeparator::new(Some(125), /*runtime_metrics*/ None)
            .with_completed_at(completed_at);
        for date in [today, tomorrow, next_year] {
            labels.push(cell.label(date).unwrap());
        }
        cell.display_date = next_year;
        labels.push(
            cell.display_lines(/*width*/ 24)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        );
        assert_eq!(
            cell.raw_lines(),
            vec![Line::from(cell.label(next_year).unwrap())]
        );
    }
    insta::assert_snapshot!(labels.join("\n"));
}

#[test]
fn completion_without_metadata_has_no_visible_or_raw_lines() {
    let cell =
        FinalMessageSeparator::new(/*elapsed_seconds*/ None, /*runtime_metrics*/ None);
    assert_eq!(cell.display_lines(/*width*/ 80), Vec::<Line>::new());
    assert_eq!(cell.raw_lines(), Vec::<Line>::new());
}

#[test]
fn completion_without_timestamp_retains_known_elapsed_duration() {
    let cell = FinalMessageSeparator::new(
        /*elapsed_seconds*/ Some(125),
        /*runtime_metrics*/ None,
    );
    insta::assert_snapshot!(cell.raw_lines()[0].to_string(), @"Worked 2m 5s");
}

#[test]
fn completion_wraps_metadata_and_preserves_unwrapped_raw_text() {
    let cell = FinalMessageSeparator::new(
        /*elapsed_seconds*/ Some(125),
        /*runtime_metrics*/ None,
    )
    .with_completed_at(completed_at())
    .with_runtime_metrics(Some(RuntimeMetricsSummary {
        tool_calls: RuntimeMetricTotals {
            count: 3,
            duration_ms: 2_450,
        },
        ..RuntimeMetricsSummary::default()
    }));
    let mut cell = cell
        .with_token_usage(Some(TokenUsageBreakdown {
            input_tokens: 12_400,
            cached_input_tokens: 9_800,
            cache_write_input_tokens: 0,
            output_tokens: 820,
            reasoning_output_tokens: 600,
            total_tokens: 13_220,
        }))
        .with_session_id(Some(
            ThreadId::from_string("019abc12-3456-7890-abcd-1234567890ab").unwrap(),
        ))
        .with_turn_id("completed-turn".to_string());
    cell.set_agent_count(Some(3));
    let lines = cell.display_lines(/*width*/ 24);
    let rendered = lines.iter().map(ToString::to_string).collect::<Vec<_>>();

    insta::assert_snapshot!(rendered.join("\n"), @"
    Worked 2m 5s • Sep 6,
    2000 at 14:32 • Local
    tools: 3 calls (2.5s)
    • 12.4k in • 9.8k cc
    • 820|600 ou • 3ag •
    019abc12-3456-7890-
    abcd-1234567890ab
    ");
    insta::assert_snapshot!(cell.raw_lines()[0].to_string(), @"Worked 2m 5s • Sep 6, 2000 at 14:32 • Local tools: 3 calls (2.5s) • 12.4k in • 9.8k cc • 820|600 ou • 3ag • 019abc12-3456-7890-abcd-1234567890ab");
    for width in [0, 1, 5, 24] {
        assert!(
            cell.display_lines(width)
                .iter()
                .all(|line| line.width() <= usize::from(width))
        );
    }
}

#[test]
fn completion_renders_with_dim_default_colors() {
    let mut cell =
        FinalMessageSeparator::new(/*elapsed_seconds*/ None, /*runtime_metrics*/ None)
            .with_completed_at(completed_at())
            .with_token_usage(Some(TokenUsageBreakdown {
                input_tokens: 12_400,
                cached_input_tokens: 9_800,
                cache_write_input_tokens: 0,
                output_tokens: 820,
                reasoning_output_tokens: 600,
                total_tokens: 13_220,
            }))
            .with_session_id(Some(
                ThreadId::from_string("019abc12-3456-7890-abcd-1234567890ab").unwrap(),
            ))
            .with_turn_id("completed-turn".to_string());
    cell.set_agent_count(Some(3));
    let cell: Box<dyn HistoryCell> = Box::new(cell);
    let area = Rect::new(
        /*x*/ 0, /*y*/ 0, /*width*/ 160, /*height*/ 1,
    );
    let mut buffer = Buffer::empty(area);
    cell.render(area, &mut buffer);
    let text_width = cell.display_lines(area.width)[0].width();
    let styles = (0..text_width)
        .map(|x| {
            let rendered = &buffer[(x as u16, 0)];
            (rendered.fg, rendered.bg, rendered.modifier)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        styles,
        vec![(Color::Reset, Color::Reset, Modifier::DIM); text_width]
    );
}

#[test]
fn completion_rendering_uses_the_captured_display_date() {
    let completed_at = completed_at();
    let mut cell =
        FinalMessageSeparator::new(/*elapsed_seconds*/ None, /*runtime_metrics*/ None)
            .with_completed_at(completed_at);
    cell.display_date = completed_at.date_naive();

    insta::assert_snapshot!(cell.display_lines(/*width*/ 80)[0].to_string(), @"  14:32");
    assert_eq!(cell.raw_lines(), vec![Line::from("14:32")]);
}
