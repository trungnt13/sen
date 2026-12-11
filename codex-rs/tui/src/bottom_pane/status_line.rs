//! Measure and paint native and extension status lines within the caller's content rectangle.

use crate::line_truncation::truncate_line_with_ellipsis;
use crate::render::highlight::with_syntax_theme;
use crate::terminal_hyperlinks::HyperlinkLine;
use crate::ui_tree::PreparedUiTree;
use crate::ui_tree::UiTree;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::layout::Size;
use ratatui::style::Style;
use ratatui::text::Line;
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusLineFocus {
    Focused,
    Unfocused,
}

/// A status line and the cached layout for its content.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StatusLine(StatusContent);

#[derive(Clone, Debug, PartialEq)]
enum StatusContent {
    Native(Box<HyperlinkLine>),
    Extension(PreparedUiTree),
}

impl From<UiTree> for StatusLine {
    fn from(tree: UiTree) -> Self {
        Self(StatusContent::Extension(tree.prepare()))
    }
}

impl From<HyperlinkLine> for StatusLine {
    fn from(line: HyperlinkLine) -> Self {
        Self(StatusContent::Native(Box::new(line)))
    }
}

impl From<Line<'static>> for StatusLine {
    fn from(line: Line<'static>) -> Self {
        Self::from(HyperlinkLine::from(line))
    }
}

impl From<&'static str> for StatusLine {
    fn from(text: &'static str) -> Self {
        Self::from(Line::from(text))
    }
}

impl StatusLine {
    pub(crate) fn with_extension_suffix(&self, suffix: &str, separator: &str) -> Self {
        match &self.0 {
            StatusContent::Extension(extension) => {
                let separator = if extension.preferred_width() > 0 {
                    separator
                } else {
                    ""
                };
                Self(StatusContent::Extension(
                    extension.with_suffix(format!("{separator}{suffix}")),
                ))
            }
            StatusContent::Native(_) => self.clone(),
        }
    }

    pub(crate) fn as_native(&self) -> Option<&HyperlinkLine> {
        match &self.0 {
            StatusContent::Native(native) => Some(native),
            StatusContent::Extension(_) => None,
        }
    }

    /// Measure within the space available for content after the caller applies padding.
    pub(crate) fn height(&self, bounds: Size) -> u16 {
        if bounds.width == 0 || bounds.height == 0 {
            return 0;
        }
        match &self.0 {
            StatusContent::Native(native) => u16::from(native.width() > 0),
            StatusContent::Extension(extension) => extension.measure(bounds).height,
        }
    }

    /// Paint within the final content rectangle after the caller applies padding.
    pub(crate) fn render(&self, area: Rect, buf: &mut Buffer, focus: StatusLineFocus) {
        if area.is_empty() {
            return;
        }
        match &self.0 {
            StatusContent::Native(native) => {
                render_status_row(native, Rect { height: 1, ..area }, buf, focus);
            }
            StatusContent::Extension(extension) => {
                let plain_style =
                    (focus == StatusLineFocus::Unfocused).then(|| Style::reset().dim());
                with_syntax_theme(|theme| extension.render(area, theme, buf, plain_style));
            }
        }
    }
}

fn render_status_row(line: &HyperlinkLine, area: Rect, buf: &mut Buffer, focus: StatusLineFocus) {
    let mut line = Cow::Borrowed(line);
    let width = usize::from(area.width);
    if line.width() > width {
        let line = line.to_mut();
        line.line = truncate_line_with_ellipsis(std::mem::take(&mut line.line), width);
        line.clip_hyperlinks_to_width(line.width().saturating_sub(1));
    }
    if focus == StatusLineFocus::Unfocused {
        let line = line.to_mut();
        line.hyperlinks.clear();
        line.line.style = Style::reset().dim();
        for span in &mut line.line.spans {
            span.style = Style::default();
        }
    }
    line.render_fitted(area, buf);
}

#[cfg(test)]
#[path = "status_line_tests.rs"]
mod tests;
