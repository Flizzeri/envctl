//! Redacting a dotenv file. See `docs/redaction.md`.
//!
//! Pure functions: bytes in, text out. Errors name a line number and a
//! fixed reason, never the file's content.

use crate::EnvVarName;
use std::fmt;

/// The note an agent sees in place of a hidden path (a file, or `NOTE.md`
/// in a folder). The same for every hidden path.
pub const HIDDEN_NOTE: &str = "This path is hidden on purpose. Its real contents are not available to you. Ask the user if you need something from it.\n";

/// Largest file redaction accepts, in bytes (1 MiB).
const MAX_BYTES: usize = 1024 * 1024;

/// A file that was refused. Says where and why, never what the file held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactError {
    /// The 1-based line, or `None` for a refusal about the whole file (its
    /// size).
    pub line: Option<usize>,
    pub reason: &'static str,
}

impl fmt::Display for RedactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(n) => write!(f, "line {n}: {}", self.reason),
            None => f.write_str(self.reason),
        }
    }
}

impl std::error::Error for RedactError {}

fn refuse(line: Option<usize>, reason: &'static str) -> RedactError {
    RedactError { line, reason }
}

/// One thing in the file. Lines are counted from 0 here.
enum Item<'a> {
    Blank,
    Comment,
    Assign {
        name: &'a str,
        export: bool,
        /// The assignment's lines: `start..end`, more than one for a quoted
        /// value spanning lines.
        start: usize,
        end: usize,
    },
}

/// A checked file: its lines (CR removed), what each is, and whether it
/// ended with a newline.
struct Scanned<'a> {
    lines: Vec<&'a str>,
    items: Vec<Item<'a>>,
    trailing_newline: bool,
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `NAME`, blanks, `=`, then the value: `(name, value)`.
fn name_and_value(s: &str) -> Option<(&str, &str)> {
    let end = s.find(|c: char| !is_name_char(c)).unwrap_or(s.len());
    let (name, rest) = s.split_at(end);
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let value = rest.trim_start_matches(is_blank).strip_prefix('=')?;
    Some((name, value))
}

/// `[export ]NAME = value`: `(name, value, exported)`. A name that merely
/// starts with `export` is a name.
fn assignment(line: &str) -> Option<(&str, &str, bool)> {
    if let Some(after) = line
        .strip_prefix("export")
        .filter(|a| a.starts_with(is_blank))
        && let Some((name, value)) = name_and_value(after.trim_start_matches(is_blank))
    {
        return Some((name, value, true));
    }
    name_and_value(line).map(|(name, value)| (name, value, false))
}

/// Whether `quote` closes within `text`. Inside `"` a backslash escapes
/// the next character; elsewhere nothing is escaped.
fn closes_in(text: &str, quote: char) -> bool {
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if quote == '"' && c == '\\' {
            chars.next();
        } else if c == quote {
            return true;
        }
    }
    false
}

/// Check the whole file, failing on the first line that cannot be read
/// with certainty.
fn scan(input: &[u8]) -> Result<Scanned<'_>, RedactError> {
    if input.len() > MAX_BYTES {
        return Err(refuse(None, "the file is larger than 1 MiB"));
    }
    let line_of = |offset: usize| input[..offset].iter().filter(|&&b| b == b'\n').count() + 1;
    let text = std::str::from_utf8(input)
        .map_err(|e| refuse(Some(line_of(e.valid_up_to())), "not valid UTF-8"))?;
    if let Some(at) = input.iter().position(|&b| b == 0) {
        return Err(refuse(Some(line_of(at)), "contains a NUL byte"));
    }
    let trailing_newline = text.ends_with('\n');
    let body = text.strip_suffix('\n').unwrap_or(text);
    let lines: Vec<&str> = if text.is_empty() {
        vec![]
    } else {
        body.split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect()
    };

    let mut items = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_start_matches(is_blank);
        if line.is_empty() {
            items.push(Item::Blank);
            i += 1;
        } else if line.starts_with('#') {
            items.push(Item::Comment);
            i += 1;
        } else {
            let Some((name, value, export)) = assignment(line) else {
                return Err(refuse(
                    Some(i + 1),
                    "not a blank line, a comment or an assignment",
                ));
            };
            let value = value.trim_start_matches(is_blank);
            let mut end = i + 1;
            if let Some(quote) = value
                .chars()
                .next()
                .filter(|c| matches!(c, '"' | '\'' | '`'))
                && !closes_in(&value[1..], quote)
            {
                match (i + 1..lines.len()).find(|&j| closes_in(lines[j], quote)) {
                    Some(j) => end = j + 1,
                    None => return Err(refuse(Some(i + 1), "a quote is never closed")),
                }
            }
            items.push(Item::Assign {
                name,
                export,
                start: i,
                end,
            });
            i = end;
        }
    }
    Ok(Scanned {
        lines,
        items,
        trailing_newline,
    })
}

/// A copy of a dotenv file with every value replaced by `REDACTED`, except
/// the names in `show`. See `docs/redaction.md` for every rule.
///
/// Output has one line per input line and `\n` line endings. It ends with a
/// newline exactly when the input did.
pub fn redact(input: &[u8], show: &[EnvVarName]) -> Result<String, RedactError> {
    let scanned = scan(input)?;
    let mut out: Vec<String> = Vec::with_capacity(scanned.lines.len());
    for item in &scanned.items {
        match item {
            // Comments are emptied: they often hold old values.
            Item::Blank | Item::Comment => out.push(String::new()),
            Item::Assign {
                name,
                export,
                start,
                end,
            } => {
                if show.iter().any(|s| s.as_str() == *name) {
                    out.extend(scanned.lines[*start..*end].iter().map(|l| (*l).to_owned()));
                } else {
                    let prefix = if *export { "export " } else { "" };
                    out.push(format!("{prefix}{name}=REDACTED"));
                    out.extend((start + 1..*end).map(|_| String::new()));
                }
            }
        }
    }
    let mut text = out.join("\n");
    if scanned.trailing_newline {
        text.push('\n');
    }
    Ok(text)
}

/// The names in `show` that the file never assigns, in `show`'s order. A
/// file that is refused lists nothing: the refusal is the error to report.
pub fn shown_but_absent(input: &[u8], show: &[EnvVarName]) -> Vec<EnvVarName> {
    let Ok(scanned) = scan(input) else {
        return vec![];
    };
    show.iter()
        .filter(|s| {
            !scanned
                .items
                .iter()
                .any(|i| matches!(i, Item::Assign { name, .. } if *name == s.as_str()))
        })
        .cloned()
        .collect()
}
