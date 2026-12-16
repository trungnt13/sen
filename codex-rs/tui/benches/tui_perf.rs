//! TUI drawing, reflow, and highlighting microbenchmarks.
//! Run `just bench -p codex-tui --bench tui_perf` from the repository root.

#![allow(clippy::expect_used)]

use codex_tui::bench_support;
use codex_tui::bench_support::DiffFixture;
use codex_tui::bench_support::StreamingHighlightFixture;
use codex_tui::bench_support::TranscriptFixture;
use codex_tui::bench_support::TranscriptStream;
use codex_tui::render_markdown_text;
use crossterm::event::KeyCode;
use divan::Bencher;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use std::fmt::Write;

const SCREEN: Rect = Rect::new(
    /*x*/ 0, /*y*/ 0, /*width*/ 172, /*height*/ 46,
);
const COMMAND_FIXTURES: [(&str, usize); 4] = [
    ("folded", 4 * 1024),
    ("expanded", 4 * 1024),
    ("folded", 16 * 1024),
    ("expanded", 16 * 1024),
];
const LANGUAGES: [&str; 5] = ["rust", "python", "bash", "json", "diff"];
const MARKDOWN: &str = "A **summary** of the `just check` results. The dependency was rebuilt with the new configuration and diagnostics remained available in the command output.\n\n- Build completed\n- Unit checks passed\n\n```rust\nlet mut output = Vec::new();\noutput.push(\"hello\");\n```\n";

fn main() {
    bench_support::init_terminal_palette();
    divan::main();
}

#[divan::bench(args = ["unchanged", "typing", "switch"])]
fn terminal_diff(bencher: Bencher, scenario: &str) {
    let previous = terminal_frame(/*offset*/ 0);
    let next = match scenario {
        "unchanged" => previous.clone(),
        "typing" => {
            let mut next = previous.clone();
            next.set_string(
                /*x*/ 2,
                SCREEN.height - 1,
                "› draft a reply",
                Style::default(),
            );
            next
        }
        "switch" => terminal_frame(/*offset*/ 50),
        _ => unreachable!("unknown terminal fixture: {scenario}"),
    };
    bencher.bench_local(|| {
        bench_support::diff_buffers(divan::black_box(&previous), divan::black_box(&next))
    });
}

fn terminal_frame(offset: u16) -> Buffer {
    let mut buffer = Buffer::empty(SCREEN);
    for row in 0..SCREEN.height - 1 {
        let label = row + offset;
        let marker = if row.is_multiple_of(9) { "•" } else { " " };
        let line = if offset == 0 {
            format!("{label:>3} {marker} results: system output and a short transcript reply")
        } else {
            format!("{label:>3} {marker} dependency check: compile succeeded without warnings")
        };
        buffer.set_string(/*x*/ 2, row, line, Style::default());
    }
    buffer.set_string(
        /*x*/ 2,
        SCREEN.height - 1,
        "› draft a repl",
        Style::default(),
    );
    buffer
}

#[divan::bench(args = LANGUAGES)]
fn syntax_highlight(bencher: Bencher, language: &str) {
    let input = code(language, /*lines*/ 96);
    bencher.bench_local(|| bench_support::highlight_code(divan::black_box(&input), language));
}

#[divan::bench(args = LANGUAGES)]
fn streaming_highlight(bencher: Bencher, language: &str) {
    let prefix = code(language, /*lines*/ 96);
    let delta = code(language, /*lines*/ 8);
    bencher
        .with_inputs(|| {
            StreamingHighlightFixture::new(&prefix, language).expect("highlight fixture")
        })
        .bench_local_values(|fixture| fixture.append(&delta).expect("complete code lines"));
}

fn code(language: &str, lines: usize) -> String {
    let snippet = match language {
        "rust" => "let tip: Option<String> = items.iter().next().map(ToString::to_string);\n",
        "python" => "result = [f'{item.name}: {item.value}' for item in dataset if item.ready]\n",
        "bash" => "printf '%s\\n' \"${HOME}/logs/$(date +%F)\" # destination\n",
        "json" => "{\"name\": \"entry\", \"retry\": false, \"duration\": 42}\n",
        "diff" => "@@ -1,2 +1,2 @@\n- old configuration\n+ new configuration\n unchanged line\n",
        _ => unreachable!("unknown language fixture: {language}"),
    };
    snippet.repeat(lines)
}

#[divan::bench]
fn large_markdown(bencher: Bencher) {
    let mut input = "# Build report\n\n".to_string();
    for section in 0..20 {
        writeln!(input, "## Stage {section}\n\n{MARKDOWN}").expect("write to String");
        input.push_str("| Check | Result | Duration |\n| --- | :---: | ---: |\n");
        for check in 0..12 {
            writeln!(input, "| Task {check} | **Passed** | {check} ms |").expect("write to String");
        }
        input.push('\n');
    }
    for language in LANGUAGES {
        let block = code(language, /*lines*/ 96);
        writeln!(input, "## {language}\n\n```{language}\n{block}```\n").expect("write to String");
    }
    bencher.bench_local(|| render_markdown_text(divan::black_box(&input)));
}

#[divan::bench]
fn diff_render(bencher: Bencher) {
    let lines = 350;
    let mut diff =
        format!("--- a/src/config.rs\n+++ b/src/config.rs\n@@ -1,{lines} +1,{lines} @@\n");
    for index in 0..lines {
        writeln!(
            diff,
            "-let retry_{index} = get_retry(\"OLD_TIMEOUT\");\n\
             +let retry_{index} = get_retry(\"NEW_TIMEOUT\").unwrap_or_default();"
        )
        .expect("write to String");
    }
    let fixture = DiffFixture::new(diff);
    bencher.bench_local(|| divan::black_box(&fixture).render(/*width*/ 90));
}

#[divan::bench(args = [
    "short", "long", "scroll", "select", "expanded", "streaming", "resize", "resize_width_only",
    "cold", "repeat",
])]
fn transcript_frame(bencher: Bencher, scenario: &str) {
    let count = match scenario {
        "short" => 4,
        "long" => 1200,
        _ => 160,
    };
    let (area, alternate_area) = match scenario {
        "resize" => (
            SCREEN,
            Rect::new(
                /*x*/ 0, /*y*/ 0, /*width*/ 120, /*height*/ 36,
            ),
        ),
        "resize_width_only" => (
            Rect::new(
                /*x*/ 0, /*y*/ 0, /*width*/ 90, /*height*/ 28,
            ),
            Rect::new(
                /*x*/ 0, /*y*/ 0, /*width*/ 115, /*height*/ 28,
            ),
        ),
        _ => (SCREEN, SCREEN),
    };
    let mut buffer = Buffer::empty(area);
    let new_transcript = || TranscriptFixture::markdown(count, MARKDOWN);
    match scenario {
        // Cold and repeat use identical history, differing only in cache warmup.
        "cold" => bencher
            .with_inputs(new_transcript)
            .bench_local_refs(|fixture| {
                fixture.paint(area, divan::black_box(&mut buffer));
            }),
        "streaming" => bencher
            .with_inputs(|| {
                let mut fixture = new_transcript();
                let mut stream = TranscriptStream::new(area.width);
                let mut frame = Buffer::empty(area);
                stream.append(
                    &mut fixture,
                    "## Active reply\n\n```rust\nlet retries = 3;\n",
                );
                fixture.paint(area, &mut frame);
                (fixture, stream, frame)
            })
            .bench_local_refs(|(fixture, stream, frame)| {
                stream.append(fixture, "let backoff = retries * 100;\n");
                fixture.paint(area, divan::black_box(frame));
            }),
        _ => {
            let mut fixture = new_transcript();
            if scenario == "expanded" {
                fixture.push_command(command_output(/*bytes*/ 16 * 1024));
                fixture.show_command_details();
            }
            fixture.paint(area, &mut buffer);
            if scenario == "select" {
                assert!(fixture.select(KeyCode::Char('v')));
            }
            let mut alternate_buffer = Buffer::empty(alternate_area);
            let mut alternate = false;
            bencher.bench_local(|| {
                alternate = !alternate;
                match scenario {
                    "scroll" => fixture.scroll(if alternate { -3 } else { 3 }),
                    "select" => {
                        fixture.select(if alternate {
                            KeyCode::Right
                        } else {
                            KeyCode::Left
                        });
                    }
                    "resize" | "resize_width_only" if alternate => {
                        fixture.paint(alternate_area, divan::black_box(&mut alternate_buffer));
                        return;
                    }
                    _ => {}
                }
                fixture.paint(area, divan::black_box(&mut buffer));
            });
        }
    }
}

#[divan::bench(args = COMMAND_FIXTURES)]
fn command_viewport(bencher: Bencher, (presentation, bytes): (&str, usize)) {
    let mut buffer = Buffer::empty(SCREEN);
    let sample = command_output(bytes);
    bencher
        .with_inputs(|| {
            let mut fixture = TranscriptFixture::default();
            fixture.push_command(sample.clone());
            if presentation == "expanded" {
                fixture.show_command_details();
            }
            fixture
        })
        .bench_local_refs(|fixture| fixture.paint(SCREEN, divan::black_box(&mut buffer)));
}

fn command_output(bytes: usize) -> String {
    let mut output = String::new();
    for index in 0.. {
        writeln!(
            output,
            "build/{index:05}.rs: checking dependency and emitting diagnostics"
        )
        .expect("write to String");
        if output.len() >= bytes {
            output.truncate(bytes);
            break;
        }
    }
    output
}
