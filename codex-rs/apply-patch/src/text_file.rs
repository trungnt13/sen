pub(super) type Replacement<'a> = (usize, usize, &'a [String]);

#[derive(Clone, Copy)]
enum LineEnding {
    Lf,
    CrLf,
    Cr,
}

impl LineEnding {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
            Self::Cr => "\r",
        }
    }
}

pub(super) struct SourceLine<'a> {
    text: &'a str,
    ending: Option<LineEnding>,
}

impl AsRef<str> for SourceLine<'_> {
    fn as_ref(&self) -> &str {
        self.text
    }
}

pub(super) struct SourceFile<'a> {
    lines: Vec<SourceLine<'a>>,
    preferred_ending: LineEnding,
}

impl<'a> SourceFile<'a> {
    /// Splits contents into logical lines while retaining each line ending.
    ///
    /// The first existing ending becomes the preferred style for inserted
    /// lines; files without an ending default to LF.
    pub(super) fn parse(contents: &'a str) -> Self {
        let mut lines = Vec::new();
        let mut preferred_ending = None;
        let mut line_start = 0;
        let bytes = contents.as_bytes();

        while let Some(offset) = memchr::memchr2(b'\n', b'\r', &bytes[line_start..]) {
            let ending_start = line_start + offset;
            let ending = if bytes[ending_start] == b'\n' {
                LineEnding::Lf
            } else if bytes.get(ending_start + 1) == Some(&b'\n') {
                LineEnding::CrLf
            } else {
                LineEnding::Cr
            };
            preferred_ending.get_or_insert(ending);
            lines.push(SourceLine {
                text: &contents[line_start..ending_start],
                ending: Some(ending),
            });
            line_start = ending_start + ending.as_str().len();
        }

        if line_start < contents.len() {
            lines.push(SourceLine {
                text: &contents[line_start..],
                ending: None,
            });
        }

        Self {
            lines,
            preferred_ending: preferred_ending.unwrap_or(LineEnding::Lf),
        }
    }

    pub(super) fn lines(&self) -> &[SourceLine<'a>] {
        &self.lines
    }

    /// Rebuilds the file from source-ordered, non-overlapping replacements.
    ///
    /// Unchanged lines retain their original endings, inserted lines use the
    /// preferred ending, and every resulting line receives an ending to match
    /// apply-patch's historical trailing-newline behavior.
    pub(super) fn apply_replacements(&mut self, replacements: &[Replacement<'a>]) {
        let mut source_lines = std::mem::take(&mut self.lines).into_iter();
        let mut new_lines = Vec::new();
        let mut source_index = 0;

        for (start_idx, old_len, new_segment) in replacements {
            debug_assert!(*start_idx >= source_index);
            for line in source_lines.by_ref().take(*start_idx - source_index) {
                new_lines.push(line);
            }
            for _ in source_lines.by_ref().take(*old_len) {}
            new_lines.extend(new_segment.iter().map(|text| SourceLine {
                text,
                ending: Some(self.preferred_ending),
            }));
            source_index = start_idx + old_len;
        }
        new_lines.extend(source_lines);
        self.lines = new_lines;

        // Updates have historically added a trailing newline. This also gives
        // an unterminated last line an ending if an insertion moved it inward.
        for line in &mut self.lines {
            line.ending.get_or_insert(self.preferred_ending);
        }
    }

    pub(super) fn into_contents(self) -> String {
        let capacity = self
            .lines
            .iter()
            .map(|line| line.text.len() + line.ending.map_or(0, |ending| ending.as_str().len()))
            .sum();
        let mut contents = String::with_capacity(capacity);
        for line in self.lines {
            contents.push_str(line.text);
            if let Some(ending) = line.ending {
                contents.push_str(ending.as_str());
            }
        }
        contents
    }
}
