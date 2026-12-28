//! Shared terminal presentation helpers for command line tools.

use std::io::IsTerminal;

use serde::Serialize;

use crate::output::Envelope;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Style {
    color: bool,
}

impl Style {
    /// Detect terminal color support from the output stream and `NO_COLOR`.
    pub fn for_stdout() -> Self {
        Self::new(
            std::io::stdout().is_terminal(),
            std::env::var_os("NO_COLOR").is_some(),
        )
    }

    /// Construct explicitly, useful for callers with a custom output stream.
    pub fn new(is_terminal: bool, no_color: bool) -> Self {
        Self {
            color: is_terminal && !no_color,
        }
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

pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let widths: Vec<usize> = (0..headers.len())
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(String::len)
                .chain(std::iter::once(headers[column].len()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let render_row = |cells: &[String]| {
        widths
            .iter()
            .enumerate()
            .map(|(i, width)| {
                format!(
                    "{:<width$}",
                    cells.get(i).map_or("", String::as_str),
                    width = width
                )
            })
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let mut lines = vec![render_row(
        &headers.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
    )];
    lines.push(
        widths
            .iter()
            .map(|w| "─".repeat(*w))
            .collect::<Vec<_>>()
            .join("  "),
    );
    lines.extend(rows.iter().map(|row| render_row(row)));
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
}
