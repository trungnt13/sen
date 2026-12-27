//! Isolate transcript paint and terminal diff from PTY transport and process startup.

use codex_tui::bench_support;
use codex_tui::bench_support::TranscriptFixture;
use divan::Bencher;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

const SCREEN: Rect = Rect::new(
    /*x*/ 0, /*y*/ 0, /*width*/ 172, /*height*/ 46,
);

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
        bench_support::bench_diff(divan::black_box(&previous), divan::black_box(&next))
    });
}

fn terminal_frame(offset: u16) -> Buffer {
    let mut buffer = Buffer::empty(SCREEN);
    for row in 0..SCREEN.height - 1 {
        let number = row + offset;
        let line = format!("{number:>3}  結果: system output and a short transcript reply");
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

#[divan::bench(args = ["long", "expanded", "cold", "repeat", "resize_width_only"])]
fn transcript_frame(bencher: Bencher, scenario: &str) {
    let count = if scenario == "long" { 1200 } else { 160 };
    let mut fixture = TranscriptFixture::new(count);
    if scenario == "expanded" {
        let mut output: String = (0..256)
            .map(|index| {
                format!("INFO workspace dependency {index:03}: checked configuration, no errors\n")
            })
            .collect();
        output.truncate(16 * 1024);
        fixture.push_expanded_command(output);
    }
    let mut buffer = Buffer::empty(SCREEN);
    fixture.paint(&mut buffer);
    match scenario {
        "cold" => bencher
            .with_inputs(|| TranscriptFixture::new(count))
            .bench_local_refs(|fixture| fixture.paint(divan::black_box(&mut buffer))),
        "resize_width_only" => {
            let mut wide = Buffer::empty(Rect::new(
                /*x*/ 0, /*y*/ 0, /*width*/ 115, /*height*/ 28,
            ));
            let mut narrow = Buffer::empty(Rect::new(
                /*x*/ 0, /*y*/ 0, /*width*/ 90, /*height*/ 28,
            ));
            let mut widen = false;
            bencher.bench_local(|| {
                widen = !widen;
                let buffer = if widen { &mut wide } else { &mut narrow };
                fixture.paint(divan::black_box(buffer));
            });
        }
        "long" | "expanded" | "repeat" => {
            bencher.bench_local(|| fixture.paint(divan::black_box(&mut buffer)));
        }
        _ => unreachable!("unknown transcript fixture: {scenario}"),
    }
}
