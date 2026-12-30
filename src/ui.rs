//! Shared terminal presentation helpers for command line tools.

use std::io::IsTerminal;

use serde::Serialize;

use crate::output::Envelope;

/// Shared status symbols for terminal output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Icon {
    Ok,
    Warn,
    Err,
    Info,
    Active,
    Done,
    Blocked,
}

impl Icon {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "✓",
            Self::Warn => "⚠",
            Self::Err => "✗",
            Self::Info => "ℹ",
            Self::Active => "●",
            Self::Done => "✓",
            Self::Blocked => "⊘",
        }
    }
}

impl std::fmt::Display for Icon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Style {
    color: bool,
}

impl Style {
    /// Detect terminal color support from the output stream and `NO_COLOR`.
    pub fn for_stdout() -> Self {
        Self::for_stream(std::io::stdout().is_terminal())
    }

    pub fn for_stderr() -> Self {
        Self::for_stream(std::io::stderr().is_terminal())
    }

    fn for_stream(terminal: bool) -> Self {
        let nonempty = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        Self {
            color: nonempty("FORCE_COLOR") || (terminal && !nonempty("NO_COLOR")),
        }
    }

    /// Construct explicitly, useful for callers with a custom output stream.
    pub fn new(is_terminal: bool, no_color: bool) -> Self {
        Self {
            color: is_terminal && !no_color,
        }
    }

    pub fn ok(self, text: &str) -> String {
        self.paint(text, "32")
    }
    pub fn warn(self, text: &str) -> String {
        self.paint(text, "33")
    }
    pub fn err(self, text: &str) -> String {
        self.paint(text, "31")
    }
    pub fn info(self, text: &str) -> String {
        self.accent(text)
    }
    pub fn active(self, text: &str) -> String {
        self.accent(text)
    }
    pub fn done(self, text: &str) -> String {
        self.ok(text)
    }
    pub fn blocked(self, text: &str) -> String {
        self.err(text)
    }

    /// Render a status icon using its corresponding palette color.
    pub fn icon(self, icon: Icon) -> String {
        match icon {
            Icon::Ok => self.ok(icon.as_str()),
            Icon::Warn => self.warn(icon.as_str()),
            Icon::Err => self.err(icon.as_str()),
            Icon::Info => self.info(icon.as_str()),
            Icon::Active => self.active(icon.as_str()),
            Icon::Done => self.done(icon.as_str()),
            Icon::Blocked => self.blocked(icon.as_str()),
        }
    }
    pub fn dim(self, text: &str) -> String {
        self.paint(text, "2")
    }
    pub fn accent(self, text: &str) -> String {
        self.paint(text, "36")
    }
    pub fn heading(self, text: &str) -> String {
        self.paint(text, "1")
    }

    pub fn color_enabled(self) -> bool {
        self.color
    }

    pub fn paint(self, text: &str, code: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }
}

pub fn header(tool: &str, version: &str, style: Style) -> String {
    format!(
        "{} {}",
        style.paint(tool, "1;36"),
        style.paint(version, "2")
    )
}

fn visible_width(text: &str) -> usize {
    let mut chars = text.chars().peekable();
    let mut width = 0;
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for code in chars.by_ref() {
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
        } else {
            width += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        }
    }
    width
}

fn sanitize_cell(cell: &str) -> String {
    let mut out = String::with_capacity(cell.len());
    let mut chars = cell.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x1b' => {
                if chars.peek() == Some(&'[') {
                    out.push(c);
                    out.push(chars.next().unwrap());
                    while let Some(&next) = chars.peek() {
                        out.push(chars.next().unwrap());
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let clean_headers: Vec<String> = headers.iter().map(|h| sanitize_cell(h)).collect();
    let clean_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(|cell| sanitize_cell(cell)).collect())
        .collect();
    let widths: Vec<usize> = (0..clean_headers.len())
        .map(|column| {
            clean_rows
                .iter()
                .filter_map(|row| row.get(column))
                .map(|cell| visible_width(cell))
                .chain(std::iter::once(visible_width(&clean_headers[column])))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let render_row = |cells: &[String]| {
        widths
            .iter()
            .enumerate()
            .map(|(i, width)| {
                let cell = cells.get(i).map_or("", String::as_str);
                format!(
                    "{}{}",
                    cell,
                    " ".repeat(width.saturating_sub(visible_width(cell)))
                )
            })
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let mut lines = vec![render_row(&clean_headers)];
    lines.push(
        widths
            .iter()
            .map(|w| "─".repeat(*w))
            .collect::<Vec<_>>()
            .join("  "),
    );
    lines.extend(clean_rows.iter().map(|row| render_row(row)));
    lines.join("\n")
}

pub fn list(items: &[String]) -> String {
    items
        .iter()
        .map(|item| format!("• {item}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn sections(sections: &[(&str, &[(&str, &str)])]) -> String {
    sections
        .iter()
        .map(|(title, fields)| {
            let body = fields
                .iter()
                .map(|(key, value)| format!("{key}: {value}"))
                .collect::<Vec<_>>()
                .join("\n");
            if body.is_empty() {
                (*title).to_owned()
            } else {
                format!("{title}\n{body}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticLevel {
    Error,
    Warning,
}

pub fn diagnostic(level: DiagnosticLevel, message: &str, style: Style) -> String {
    let (label, code) = match level {
        DiagnosticLevel::Error => ("error", "1;31"),
        DiagnosticLevel::Warning => ("warning", "1;33"),
    };
    format!("{}: {message}", style.paint(label, code))
}

pub fn json_success<T: Serialize>(data: T) -> serde_json::Result<String> {
    Envelope::success(data).to_json()
}

pub fn json_error(
    code: impl Into<String>,
    message: impl Into<String>,
) -> serde_json::Result<String> {
    Envelope::<()>::failure(code, message).to_json()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_icons_use_shared_colors() {
        let plain = Style::new(false, false);
        let color = Style::new(true, false);
        for (icon, code) in [
            (Icon::Ok, "32"),
            (Icon::Warn, "33"),
            (Icon::Err, "31"),
            (Icon::Info, "36"),
            (Icon::Active, "36"),
            (Icon::Done, "32"),
            (Icon::Blocked, "31"),
        ] {
            assert_eq!(plain.icon(icon), icon.to_string());
            assert_eq!(color.icon(icon), format!("\x1b[{code}m{icon}\x1b[0m"));
        }
    }

    #[test]
    fn table_handles_unicode_and_ansi() {
        assert_eq!(
            table(
                &["Name", "Value"],
                &[vec!["\x1b[31mé\x1b[0m".into(), "x".into()]]
            ),
            "Name  Value\n────  ─────\n\x1b[31mé\x1b[0m     x"
        );
    }
    #[test]
    fn stderr_style_uses_stream_and_environment() {
        assert_eq!(
            Style::for_stderr(),
            Style::for_stream(std::io::stderr().is_terminal())
        );
        let exe = std::env::current_exe().unwrap();
        for (no, force, expected) in [("", "", false), ("1", "", false), ("1", "1", true)] {
            let status = std::process::Command::new(&exe)
                .args(["--exact", "ui::tests::color_child"])
                .env("NO_COLOR", no)
                .env("FORCE_COLOR", force)
                .env("RHIZOME_EXPECT_COLOR", expected.to_string())
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
    #[test]
    fn color_child() {
        if let Ok(expected) = std::env::var("RHIZOME_EXPECT_COLOR") {
            assert_eq!(
                Style::for_stream(false).color_enabled().to_string(),
                expected
            );
            assert_eq!(
                Style::for_stream(true).color_enabled(),
                std::env::var("FORCE_COLOR").is_ok_and(|v| !v.is_empty())
                    || std::env::var("NO_COLOR").is_ok_and(|v| v.is_empty())
            );
        }
    }
    #[test]
    fn no_color_and_non_terminal_suppress_ansi() {
        assert_eq!(Style::new(true, true).paint("name", "1;36"), "name");
        assert_eq!(Style::new(false, false).paint("name", "1;36"), "name");
        assert!(
            Style::new(true, false)
                .paint("name", "1;36")
                .contains("\x1b[")
        );
    }

    #[test]
    fn formats_header_table_and_sections() {
        assert_eq!(
            header("seeds", "1.2", Style::new(false, false)),
            "seeds 1.2"
        );
        assert_eq!(
            table(&["ID", "Name"], &[vec!["7".into(), "Oak".into()]]),
            "ID  Name\n──  ────\n7   Oak"
        );
        assert_eq!(
            sections(&[("Item", &[("ID", "7"), ("Name", "Oak")])]),
            "Item\nID: 7\nName: Oak"
        );
    }

    #[test]
    fn json_helpers_use_shared_envelope() {
        assert_eq!(
            json_success(serde_json::json!({"id": 7})).unwrap(),
            r#"{"ok":true,"data":{"id":7},"error":null}"#
        );
        assert_eq!(
            json_error("missing", "not found").unwrap(),
            r#"{"ok":false,"data":null,"error":{"code":"missing","message":"not found"}}"#
        );
    }

    #[test]
    fn table_sanitizes_control_chars_and_ansi_sequences() {
        let rendered = table(
            &["ID", "Note"],
            &[vec![
                "1".into(),
                "a\nb\rc\td\x1b[31mred\x1b[0m\x07".into(),
            ]],
        );
        assert_eq!(
            rendered,
            "ID  Note\n──  ─────────────\n1   a\\nb\\rc\\td\x1b[31mred\x1b[0m"
        );
    }
}
