//! Lightweight code-fence lexer. Scope names use TextMate conventions for theme lookup.

use super::convert_style;
use ratatui::style::Style;
use ratatui::text::Span;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::OnceLock;
use syntect::highlighting::Highlighter;
use syntect::highlighting::Theme;
use syntect::parsing::Scope;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Language {
    Shell,
    Rust,
    Python,
    JavaScript,
    C,
    Go,
    Java,
    Kotlin,
    Swift,
    Ruby,
    Php,
    Sql,
    Json,
    Toml,
    Yaml,
    Diff,
    Markdown,
    Html,
    Css,
}

impl Language {
    fn from_label(label: &str) -> Option<Self> {
        Some(match label {
            "sh" | "bash" | "zsh" | "shell" | "console" | "shellsession" => Self::Shell,
            "rs" | "rust" => Self::Rust,
            "py" | "python" | "py3" | "python3" => Self::Python,
            "js" | "javascript" | "mjs" | "cjs" | "jsx" | "ts" | "typescript" | "tsx" => {
                Self::JavaScript
            }
            "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "c++" | "cu" | "cuh" | "cppm" | "cxxm"
            | "ixx" => Self::C,
            "go" | "golang" => Self::Go,
            "java" => Self::Java,
            "kotlin" | "kt" | "kts" => Self::Kotlin,
            "swift" => Self::Swift,
            "ruby" | "rb" => Self::Ruby,
            "php" => Self::Php,
            "sql" => Self::Sql,
            "json" | "jsonc" => Self::Json,
            "toml" => Self::Toml,
            "yaml" | "yml" => Self::Yaml,
            "diff" | "patch" => Self::Diff,
            "md" | "markdown" => Self::Markdown,
            "html" | "xml" | "svg" => Self::Html,
            "css" | "scss" => Self::Css,
            _ => return None,
        })
    }

    fn is_code(self) -> bool {
        !matches!(
            self,
            Self::Json
                | Self::Toml
                | Self::Yaml
                | Self::Markdown
                | Self::Html
                | Self::Css
                | Self::Diff
        )
    }

    fn is_keyword(self, word: &str) -> bool {
        if self == Self::Sql {
            return [
                "select", "from", "where", "order", "by", "group", "limit", "offset", "as", "join",
                "on", "and", "or", "not", "having", "with", "distinct", "union", "case", "when",
                "then", "else", "end", "insert", "into", "values", "update", "set", "delete",
                "create", "table", "alter", "drop", "index", "view", "left", "right", "inner",
                "outer", "is", "in", "like", "exists",
            ]
            .iter()
            .any(|keyword| word.eq_ignore_ascii_case(keyword));
        }
        #[rustfmt::skip]
        const COMMON: &[&str] = &[
            "async", "await", "break", "case", "catch", "class", "const", "continue", "default",
            "else", "enum", "export", "finally", "for", "if", "import", "interface", "let",
            "match", "new", "private", "public", "return", "static", "struct", "switch",
            "throw", "try", "var", "while", "yield",
        ];
        if COMMON.binary_search(&word).is_ok() {
            return true;
        }

        #[rustfmt::skip]
        let specific: &[&str] = match self {
            Self::Shell => &[
                "do", "done", "elif", "esac", "fi", "function", "in", "local", "then", "until",
            ],
            Self::Rust => &[
                "as", "crate", "dyn", "extern", "fn", "impl", "loop", "mod", "move", "mut",
                "pub", "ref", "super", "trait", "type", "unsafe", "use", "where",
            ],
            Self::Python => &[
                "and", "as", "assert", "def", "del", "elif", "except", "from", "global", "in",
                "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "with",
            ],
            Self::JavaScript => &[
                "as", "declare", "delete", "extends", "from", "function", "implements", "in",
                "instanceof", "namespace", "of", "readonly", "type", "typeof",
            ],
            Self::C => &[
                "constexpr", "delete", "extern", "goto", "namespace", "sizeof", "template",
                "typedef", "typename", "union", "using", "volatile",
            ],
            Self::Go => &[
                "chan", "defer", "fallthrough", "func", "go", "goto", "map", "package", "range",
                "select", "type",
            ],
            Self::Java | Self::Kotlin | Self::Swift => &[
                "abstract", "as", "extends", "extension", "final", "fun", "func", "guard",
                "implements", "in", "is", "override", "package", "protocol", "suspend",
                "throws", "val", "when",
            ],
            Self::Ruby | Self::Php => &[
                "def", "do", "echo", "elsif", "end", "extends", "foreach", "function", "module",
                "namespace", "raise", "require", "rescue", "then", "unless", "until", "use",
            ],
            Self::Sql | Self::Json | Self::Toml | Self::Yaml | Self::Diff | Self::Markdown
            | Self::Html | Self::Css => &[],
        };
        specific.binary_search(&word).is_ok()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    Plain,
    Keyword,
    Type,
    Function,
    String,
    Comment,
    Number,
    Constant,
    Variable,
    Parameter,
    Operator,
    Punctuation,
    Placeholder,
    Attribute,
    Macro,
    Heading,
    RawMarkup,
    Tag,
    Inserted,
    Deleted,
    DiffHeader,
}

const SCOPE_NAMES: [&str; Token::DiffHeader as usize + 1] = [
    "meta",
    "keyword.control",
    "storage.type",
    "entity.name.function",
    "string.quoted.double",
    "comment",
    "constant.numeric",
    "constant.language",
    "variable.other",
    "variable.parameter",
    "keyword.operator",
    "punctuation",
    "constant.other.placeholder",
    "entity.other.attribute-name",
    "support.macro",
    "markup.heading",
    "markup.raw.inline",
    "entity.name.tag",
    "markup.inserted.diff",
    "markup.deleted.diff",
    "meta.diff.header",
];

pub(super) struct Palette([Style; SCOPE_NAMES.len()]);

impl Palette {
    pub(super) fn new(theme: &Theme) -> Self {
        static SCOPES: OnceLock<[Option<Scope>; SCOPE_NAMES.len()]> = OnceLock::new();
        let scopes = SCOPES.get_or_init(|| SCOPE_NAMES.map(|name| Scope::new(name).ok()));
        let highlighter = Highlighter::new(theme);
        Self(scopes.map(|scope| convert_style(highlighter.style_for_stack(scope.as_slice()))))
    }
}

#[derive(Clone, Copy)]
enum Continuation {
    Code,
    BlockComment {
        depth: u32,
    },
    HtmlComment,
    Quoted {
        mark: u8,
        width: u8,
        multiline: bool,
    },
    RawRust {
        hashes: usize,
    },
}

struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
}

impl Heredoc {
    fn parse(tail: &str) -> Option<(Self, usize, usize)> {
        let after_operator = tail.strip_prefix("<<")?;
        let strip_tabs = after_operator.starts_with('-');
        let word = after_operator
            .strip_prefix('-')
            .unwrap_or(after_operator)
            .trim_start_matches([' ', '\t']);
        if word.starts_with('#') {
            return None;
        }
        let mut delimiter = String::new();
        let mut quote = None;
        let mut chars = word.char_indices();
        let mut end = word.len();
        while let Some((index, ch)) = chars.next() {
            match (quote, ch) {
                (Some(mark), ch) if ch == mark => quote = None,
                (None, '\'' | '"') => quote = Some(ch),
                (None, '\\') => delimiter.push(chars.next()?.1),
                (None, ' ' | '\t' | '<' | '>' | ';' | '&' | '|' | '(' | ')') => {
                    end = index;
                    break;
                }
                _ => delimiter.push(ch),
            }
        }
        if end == 0 || quote.is_some() {
            return None;
        }
        let start = tail.len() - word.len();
        Some((
            Self {
                delimiter,
                strip_tabs,
            },
            start,
            start + end,
        ))
    }
}

pub(super) struct LexerState {
    lang: Language,
    continuation: Continuation,
    fence: Option<(u8, usize)>,
    in_tag: bool,
    heredocs: VecDeque<Heredoc>,
    shell_arithmetic_depth: usize,
}

impl LexerState {
    pub(super) fn new(label: &str) -> Option<Self> {
        let label = if label.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(label.to_ascii_lowercase())
        } else {
            Cow::Borrowed(label)
        };
        Some(Self {
            lang: Language::from_label(&label)?,
            continuation: Continuation::Code,
            fence: None,
            in_tag: false,
            heredocs: VecDeque::new(),
            shell_arithmetic_depth: 0,
        })
    }

    pub(super) fn render_line(&mut self, line: &str, palette: &Palette) -> Vec<Span<'static>> {
        let line = line.trim_end_matches('\r');
        let mut spans = Vec::new();
        let mut start = 0;
        let mut end = 0;
        let mut previous = Token::Plain;
        self.lex_line(line, |token, next| {
            if token != previous && end > start {
                spans.push(Span::styled(
                    line[start..end].to_owned(),
                    palette.0[previous as usize],
                ));
                start = end;
            }
            previous = token;
            end = next;
        });
        if end > start {
            spans.push(Span::styled(
                line[start..end].to_owned(),
                palette.0[previous as usize],
            ));
        } else {
            spans.push(Span::raw(String::new()));
        }
        spans
    }

    pub(super) fn skip_line(&mut self, line: &str) {
        self.lex_line(line.trim_end_matches('\r'), |_, _| {});
    }

    fn lex_line(&mut self, line: &str, mut emit: impl FnMut(Token, usize)) {
        use Language::*;
        let lang = self.lang;
        if let Some(heredoc) = self.heredocs.front() {
            let terminator = if heredoc.strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if terminator == heredoc.delimiter {
                self.heredocs.pop_front();
            }
            emit(Token::String, line.len());
            return;
        }
        let mut start = 0;
        let mut emit = |token, end| {
            if lang == Rust && token == Token::String {
                let mut text = &line[start..end];
                let mut offset = start;
                while let Some(open) = text.find('{') {
                    let body = &text[open + 1..];
                    if let Some(escaped) = body.strip_prefix('{') {
                        offset += open + 2;
                        text = escaped;
                        continue;
                    }
                    let Some(close) = body.find('}') else {
                        break;
                    };
                    let field = body[..close].split(':').next().unwrap_or_default();
                    if field.bytes().all(is_word_byte) {
                        emit(Token::String, offset + open);
                        emit(Token::Placeholder, offset + open + close + 2);
                    }
                    offset += open + close + 2;
                    text = &body[close + 1..];
                }
            }
            emit(token, end);
            start = end;
        };
        let trimmed = line.trim_start();
        if lang == Diff {
            let token = if ["@@", "+++", "---", "diff ", "index "]
                .iter()
                .any(|prefix| trimmed.starts_with(*prefix))
            {
                Token::DiffHeader
            } else if line.starts_with('+') {
                Token::Inserted
            } else if line.starts_with('-') {
                Token::Deleted
            } else {
                Token::Plain
            };
            emit(token, line.len());
            return;
        }
        if lang == Markdown {
            let mark = trimmed.as_bytes().first().copied().unwrap_or_default();
            let width = trimmed.bytes().take_while(|&b| b == mark).count();
            if matches!(mark, b'`' | b'~') && width >= 3 && line.len() - trimmed.len() <= 3 {
                match self.fence {
                    None => {
                        self.fence = Some((mark, width));
                        emit(Token::RawMarkup, line.len());
                        return;
                    }
                    Some((open, count))
                        if open == mark && width >= count && trimmed[width..].trim().is_empty() =>
                    {
                        self.fence = None;
                        emit(Token::RawMarkup, line.len());
                        return;
                    }
                    Some(_) => {}
                }
            }
            if self.fence.is_some() || trimmed.starts_with("# ") || trimmed.starts_with("##") {
                emit(
                    if self.fence.is_some() {
                        Token::RawMarkup
                    } else {
                        Token::Heading
                    },
                    line.len(),
                );
                return;
            }
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut shell_command = lang == Shell;
        let mut previous_token = Token::Plain;
        let mut tag_name = false;
        while i < bytes.len() {
            if !matches!(self.continuation, Continuation::Code) {
                let (token, end) = self.resume(line, i);
                emit(token, end);
                i = end;
                continue;
            }
            let tail = &line[i..];
            let b = bytes[i];
            let mut end = i + 1;
            let token = match b {
                b'/' if tail.starts_with("//")
                    && !matches!(
                        lang,
                        Shell | Python | Ruby | Sql | Toml | Yaml | Diff | Markdown | Html
                    ) =>
                {
                    emit(Token::Comment, line.len());
                    return;
                }
                b'#' if matches!(lang, Shell | Python | Ruby | Php | Toml | Yaml)
                    && (lang != Shell || i == 0 || bytes[i - 1].is_ascii_whitespace()) =>
                {
                    emit(Token::Comment, line.len());
                    return;
                }
                b'-' if lang == Sql && tail.starts_with("--") => {
                    emit(Token::Comment, line.len());
                    return;
                }
                b'/' if tail.starts_with("/*")
                    && !matches!(lang, Shell | Python | Ruby | Toml | Yaml | Markdown | Html) =>
                {
                    self.continuation = Continuation::BlockComment { depth: 1 };
                    end += 1;
                    let (_, close) = self.resume(line, end);
                    end = close;
                    Token::Comment
                }
                b'<' if lang == Shell && (tail.starts_with("<<<") || tail.starts_with("<<=")) => {
                    end = i + 3;
                    Token::Operator
                }
                b'<' if lang == Shell && tail.starts_with("<<") => {
                    if self.shell_arithmetic_depth == 0
                        && let Some((heredoc, word_start, word_end)) = Heredoc::parse(tail)
                    {
                        self.heredocs.push_back(heredoc);
                        emit(Token::Operator, i + word_start);
                        end = i + word_end;
                        Token::String
                    } else {
                        end = i + 2;
                        Token::Operator
                    }
                }
                b'(' if lang == Shell && self.shell_arithmetic_depth > 0 => {
                    self.shell_arithmetic_depth += 1;
                    Token::Punctuation
                }
                b'(' if lang == Shell && tail.starts_with("((") => {
                    self.shell_arithmetic_depth = 2;
                    end += 1;
                    Token::Punctuation
                }
                b')' if lang == Shell && self.shell_arithmetic_depth > 0 => {
                    self.shell_arithmetic_depth -= 1;
                    Token::Punctuation
                }
                b'<' if lang == Html && tail.starts_with("<!--") => {
                    self.continuation = Continuation::HtmlComment;
                    let (_, close) = self.resume(line, i + 4);
                    end = close;
                    Token::Comment
                }
                b'<' if lang == Html => {
                    self.in_tag = true;
                    tag_name = true;
                    if tail.starts_with("</") {
                        end += 1;
                    }
                    Token::Operator
                }
                b'>' if lang == Html && self.in_tag => {
                    self.in_tag = false;
                    Token::Operator
                }
                b' ' | b'\t' => Token::Plain,
                _ if lang == Html && !self.in_tag => {
                    end = tail.find('<').map_or(line.len(), |offset| i + offset);
                    Token::Plain
                }
                b'\'' | b'"' | b'`' if accepts_quote(lang, tail) => {
                    let triple = matches!(lang, Python | Kotlin | Swift | Java | Toml)
                        && bytes.get(i + 1..i + 3).is_some_and(|next| next == [b, b]);
                    let width = if triple { 3 } else { 1 };
                    self.continuation = Continuation::Quoted {
                        mark: b,
                        width,
                        multiline: triple
                            || matches!(lang, Shell | Ruby | Php | Sql | Html)
                            || (lang == Rust && b == b'"')
                            || (b == b'`' && matches!(lang, JavaScript | Go)),
                    };
                    let (_, close) = self.resume(line, i + usize::from(width));
                    end = close;
                    if matches!(lang, Json | Toml | Yaml)
                        && line[end..].trim_start().starts_with([':', '='])
                    {
                        Token::Attribute
                    } else if lang == Markdown {
                        Token::RawMarkup
                    } else {
                        Token::String
                    }
                }
                b'$' if matches!(lang, Shell | Php) => {
                    let name = tail.strip_prefix("${").unwrap_or(&tail[1..]);
                    end = line.len() - name.len() + word_len(name);
                    if let Some(b'}') = bytes.get(end)
                        && tail.starts_with("${")
                    {
                        end += 1;
                    }
                    Token::Variable
                }
                b'#' | b'@' if lang.is_code() && (lang != Rust || tail.starts_with("#[")) => {
                    end += word_len(&line[end..]);
                    Token::Macro
                }
                b'0'..=b'9' if lang != Html => {
                    end = i + word_len(tail);
                    if bytes.get(end) == Some(&b'.')
                        && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
                    {
                        end += 1 + word_len(&line[end + 1..]);
                    }
                    Token::Number
                }
                _ if is_word_byte(b) => {
                    end = i + word_len(tail);
                    let word = &line[i..end];
                    let next = line[end..].trim_start();
                    if lang == Html {
                        if std::mem::take(&mut tag_name) {
                            Token::Tag
                        } else {
                            Token::Attribute
                        }
                    } else if lang == Rust && matches!(word, "r" | "br" | "cr") {
                        let after_prefix = &line[end..];
                        let hashes = after_prefix.bytes().take_while(|&b| b == b'#').count();
                        if after_prefix.as_bytes().get(hashes) == Some(&b'"') {
                            self.continuation = Continuation::RawRust { hashes };
                            let (_, close) = self.resume(line, end + hashes + 1);
                            end = close;
                            Token::String
                        } else {
                            Token::Plain
                        }
                    } else if matches!(
                        word,
                        "true" | "false" | "True" | "False" | "null" | "None" | "nil" | "undefined"
                    ) || (lang == Sql
                        && ["true", "false", "null"]
                            .iter()
                            .any(|value| word.eq_ignore_ascii_case(value)))
                    {
                        Token::Constant
                    } else if lang.is_code() && lang.is_keyword(word) {
                        Token::Keyword
                    } else if lang.is_code() && TYPES.binary_search(&word).is_ok() {
                        Token::Type
                    } else if lang == Rust && next.starts_with('!') && !next.starts_with("!=") {
                        if line[end..].starts_with('!') {
                            end += 1;
                        }
                        Token::Macro
                    } else if lang == C
                        && previous_token == Token::Type
                        && next.starts_with([',', ')'])
                    {
                        Token::Parameter
                    } else if shell_command || (lang != Markdown && next.starts_with('(')) {
                        Token::Function
                    } else if matches!(lang, Css | Yaml | Toml) && next.starts_with([':', '=']) {
                        Token::Attribute
                    } else {
                        Token::Plain
                    }
                }
                b'(' | b')' | b'[' | b']' | b'{' | b'}' | b',' | b';' | b':' | b'.' => {
                    Token::Punctuation
                }
                _ if b.is_ascii_punctuation() => Token::Operator,
                _ => Token::Plain,
            };
            if !b.is_ascii_whitespace() {
                if lang == Shell {
                    shell_command = matches!(b, b';' | b'|' | b'&' | b'(');
                }
                previous_token = token;
            }
            emit(token, end);
            i = end;
        }
    }

    fn resume(&mut self, line: &str, start: usize) -> (Token, usize) {
        let rest = &line[start..];
        let bytes = rest.as_bytes();
        let (token, closed_at) = match self.continuation {
            Continuation::Code => unreachable!("only open tokens can continue"),
            Continuation::HtmlComment => (Token::Comment, rest.find("-->").map(|i| i + 3)),
            Continuation::BlockComment { mut depth } => {
                let mut i = 0;
                while i + 1 < bytes.len() {
                    match &bytes[i..i + 2] {
                        b"/*"
                            if matches!(
                                self.lang,
                                Language::Rust | Language::Swift | Language::Kotlin
                            ) =>
                        {
                            depth += 1;
                            i += 2;
                        }
                        b"*/" => {
                            depth -= 1;
                            i += 2;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => i += 1,
                    }
                }
                self.continuation = Continuation::BlockComment { depth };
                (Token::Comment, (depth == 0).then_some(i))
            }
            Continuation::RawRust { hashes } => {
                let close = rest.match_indices('"').find_map(|(i, _)| {
                    let end = i + 1 + hashes;
                    bytes
                        .get(i + 1..end)
                        .filter(|suffix| suffix.iter().all(|&b| b == b'#'))
                        .map(|_| end)
                });
                (Token::String, close)
            }
            Continuation::Quoted {
                mark,
                width,
                multiline,
            } => {
                let width = usize::from(width);
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'\\'
                        && !matches!(
                            (mark, self.lang),
                            (b'`', Language::Go) | (b'\'', Language::Shell) | (_, Language::Html)
                        )
                    {
                        i += 2;
                    } else if bytes
                        .get(i..i + width)
                        .is_some_and(|part| part.iter().all(|&b| b == mark))
                    {
                        break;
                    } else {
                        i += 1;
                    }
                }
                if i < bytes.len() {
                    (Token::String, Some(i + width))
                } else if multiline || i > bytes.len() {
                    (Token::String, None)
                } else {
                    (Token::String, Some(bytes.len()))
                }
            }
        };
        if let Some(end) = closed_at {
            self.continuation = Continuation::Code;
            (token, start + end)
        } else {
            (token, line.len())
        }
    }
}

#[rustfmt::skip]
const TYPES: &[&str] = &[
    "bool", "byte", "char", "double", "f64", "float", "i32", "i64", "int", "long", "str",
    "string", "u32", "u8", "usize", "void",
];

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii()
}

fn word_len(text: &str) -> usize {
    text.bytes().take_while(|&b| is_word_byte(b)).count()
}

fn accepts_quote(lang: Language, text: &str) -> bool {
    match text.as_bytes()[0] {
        b'`' => matches!(
            lang,
            Language::Shell | Language::JavaScript | Language::Go | Language::Markdown
        ),
        b'\'' if lang == Language::Rust => {
            let body = &text[1..];
            body.starts_with('\\')
                || body
                    .chars()
                    .next()
                    .is_some_and(|c| body[c.len_utf8()..].starts_with('\''))
        }
        b'\'' | b'"' => lang != Language::Markdown,
        _ => false,
    }
}
