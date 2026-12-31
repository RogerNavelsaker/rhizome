use serde::Serialize;
use std::io::IsTerminal;

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum OutputMode {
    Table,
    Json,
    #[value(skip)]
    Robot,
    Toon,
}

/// Shared output flags. Explicit robot flag takes precedence over format.
#[derive(Clone, Debug, Default, clap::Args)]
pub struct OutputArgs {
    #[arg(
        long,
        help = "Non-interactive machine mode override (suppresses interactive behavior, forces machine output)"
    )]
    pub robot: bool,
    #[arg(long, value_enum)]
    pub format: Option<OutputMode>,
    #[arg(long)]
    pub quiet: bool,
}

impl OutputArgs {
    pub fn resolve(&self) -> OutputMode {
        self.resolve_for_terminal(std::io::stdout().is_terminal())
    }

    pub fn resolve_for_terminal(&self, terminal: bool) -> OutputMode {
        if self.robot {
            OutputMode::Robot
        } else if let Some(format) = self.format {
            format
        } else if terminal {
            OutputMode::Table
        } else {
            OutputMode::Json
        }
    }
}

impl OutputMode {
    /// Resolve explicit output flags, then default to JSON for piped output.
    pub fn resolve<I, S>(args: I, stdout_is_terminal: bool) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let args: Vec<_> = args
            .into_iter()
            .map(|arg| arg.as_ref().to_owned())
            .collect();
        let mut format = None;
        let mut index = 0;
        while index < args.len() {
            match args[index].as_str() {
                "--robot" => return Ok(Self::Robot),
                "--format" => {
                    index += 1;
                    let value = args
                        .get(index)
                        .ok_or_else(|| "--format requires a value".to_owned())?;
                    format = Some(parse_output_mode(value)?);
                }
                value if value.starts_with("--format=") => {
                    format = Some(parse_output_mode(&value[9..])?);
                }
                _ => {}
            }
            index += 1;
        }
        Ok(format.unwrap_or(if stdout_is_terminal {
            Self::Table
        } else {
            Self::Json
        }))
    }

    pub fn for_stdout<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::resolve(args, std::io::stdout().is_terminal())
    }
}

fn parse_output_mode(value: &str) -> Result<OutputMode, String> {
    match value {
        "table" => Ok(OutputMode::Table),
        "json" => Ok(OutputMode::Json),
        "toon" => Ok(OutputMode::Toon),
        _ => Err(format!("unknown output format: {value}")),
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    Usage,
    NotFound,
    Conflict,
    General,
    CommandFailed,
}

impl ErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::General => "error",
            Self::CommandFailed => "command_failed",
        }
    }
}

/// Maps common standard and store errors to the stable CLI error contract.
pub fn std_error_code(error: &(dyn std::error::Error + 'static)) -> ErrorCode {
    if let Some(lock) = error.downcast_ref::<crate::lock::LockError>() {
        return match lock {
            crate::lock::LockError::TimedOut | crate::lock::LockError::Conflict => {
                ErrorCode::Conflict
            }
            crate::lock::LockError::Io(_) => ErrorCode::General,
        };
    }
    if let Some(store) = error.downcast_ref::<crate::jsonl::StoreError>() {
        return match store {
            crate::jsonl::StoreError::Lock(lock) => std_error_code(lock),
            crate::jsonl::StoreError::Conflict => ErrorCode::Conflict,
            crate::jsonl::StoreError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
                ErrorCode::NotFound
            }
            _ => ErrorCode::General,
        };
    }
    if let Some(io) = error.downcast_ref::<std::io::Error>() {
        return match io.kind() {
            std::io::ErrorKind::NotFound => ErrorCode::NotFound,
            _ => ErrorCode::General,
        };
    }
    ErrorCode::General
}

pub fn apply_global_output_flags(mut cmd: clap::Command) -> clap::Command {
    for id in ["robot", "format", "quiet"] {
        if cmd.get_arguments().any(|arg| arg.get_id() == id) {
            cmd = cmd.mut_arg(id, |arg| arg.global(true));
        }
    }
    cmd
}

pub fn emit_success<T: Serialize>(
    mode: OutputMode,
    value: &T,
    quiet: bool,
) -> serde_json::Result<()> {
    if quiet {
        return Ok(());
    }
    match mode {
        OutputMode::Json | OutputMode::Robot | OutputMode::Toon => {
            let serialized = Envelope::success(value).serialize(mode)?;
            println!("{serialized}");
        }
        OutputMode::Table => {
            println!("{}", serde_json::to_string_pretty(value)?);
        }
    }
    Ok(())
}

pub fn emit_failure(
    mode: OutputMode,
    code: ErrorCode,
    message: impl Into<String>,
    quiet: bool,
) -> serde_json::Result<()> {
    if quiet {
        return Ok(());
    }
    let message = message.into();
    match mode {
        OutputMode::Json | OutputMode::Robot | OutputMode::Toon => {
            let serialized = Envelope::<()>::failure(code.as_str(), message).serialize(mode)?;
            println!("{serialized}");
        }
        OutputMode::Table => {
            eprintln!("{message}");
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Envelope<T> {
    pub ok: bool,
    pub data: Option<T>,
    pub error: Option<OutputError>,
}
#[derive(Debug, Serialize)]
pub struct OutputError {
    pub code: String,
    pub message: String,
}
impl<T: Serialize> Envelope<T> {
    pub fn success(data: T) -> Self {
        Self {
            ok: true,
            data: Some(data),
            error: None,
        }
    }
    pub fn failure(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(OutputError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string(self)
    }

    pub fn to_toon(&self) -> serde_json::Result<String> {
        let ok = serde_json::to_value(self.ok)?;
        let data = serde_json::to_value(&self.data)?;
        let error = serde_json::to_value(&self.error)?;
        Ok(format!(
            "ok: {}\n{}\n{}",
            encode_toon(&ok, 0),
            encode_envelope_field("data", &data),
            encode_envelope_field("error", &error),
        ))
    }

    pub fn serialize(&self, mode: OutputMode) -> serde_json::Result<String> {
        match mode {
            OutputMode::Json | OutputMode::Robot | OutputMode::Table => self.to_json(),
            OutputMode::Toon => self.to_toon(),
        }
    }
}

fn encode_toon(value: &serde_json::Value, depth: usize) -> String {
    match value {
        serde_json::Value::Object(object) => {
            let mut lines = Vec::new();
            for (key, value) in object {
                let prefix = format!("{}{}:", "  ".repeat(depth), key);
                match value {
                    serde_json::Value::Object(nested) if !nested.is_empty() => {
                        lines.push(prefix);
                        lines.push(encode_toon(
                            &serde_json::Value::Object(nested.clone()),
                            depth + 1,
                        ));
                    }
                    serde_json::Value::Array(items) if !items.is_empty() => {
                        lines.push(format!("{prefix} [{}]", items.len()));
                        for item in items {
                            lines.push(format!(
                                "{}- {}",
                                "  ".repeat(depth + 1),
                                encode_toon(item, depth + 2).trim_start()
                            ));
                        }
                    }
                    _ => lines.push(format!("{prefix} {}", encode_scalar(value))),
                }
            }
            lines.join("\n")
        }
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| {
                format!(
                    "{}- {}",
                    "  ".repeat(depth),
                    encode_toon(item, depth + 1).trim_start()
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => encode_scalar(value),
    }
}

fn encode_envelope_field(key: &str, value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(object) if !object.is_empty() => {
            format!("{key}:\n{}", encode_toon(value, 1))
        }
        serde_json::Value::Array(items) if !items.is_empty() => format!(
            "{key}: [{}]\n{}",
            items.len(),
            items
                .iter()
                .map(|item| format!("  - {}", encode_toon(item, 2).trim_start()))
                .collect::<Vec<_>>()
                .join("\n")
        ),
        _ => format!("{key}: {}", encode_scalar(value)),
    }
}

fn encode_scalar(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(value) => {
            serde_json::to_string(value).expect("string serializes")
        }
        _ => value.to_string(),
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum ExitCode {
    Success = 0,
    General = 1,
    Usage = 2,
    NotFound = 3,
    Conflict = 4,
}
impl From<ExitCode> for std::process::ExitCode {
    fn from(code: ExitCode) -> Self {
        Self::from(code as u8)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_flags_and_nested_arrays() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            output: OutputArgs,
        }
        let flags = Cli::try_parse_from(["test", "--format", "toon", "--robot", "--quiet"])
            .unwrap()
            .output;
        assert_eq!(flags.resolve_for_terminal(true), OutputMode::Robot);
        assert!(flags.quiet);
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(false),
            OutputMode::Json
        );
        assert_eq!(
            Envelope::success(serde_json::json!({"items": [{"a": 1, "b": 2}]}))
                .to_toon()
                .unwrap(),
            "ok: true\ndata:\n  items: [1]\n    - a: 1\n      b: 2\nerror: null"
        );
        for mode in [OutputMode::Json, OutputMode::Robot, OutputMode::Toon] {
            assert!(Envelope::<()>::failure("bad", "no").serialize(mode).is_ok());
        }
    }
    #[test]
    fn stable_envelope() {
        assert_eq!(
            Envelope::success(serde_json::json!({"n":1}))
                .to_json()
                .unwrap(),
            r#"{"ok":true,"data":{"n":1},"error":null}"#
        );
        assert_eq!(
            Envelope::<()>::failure("bad", "no").to_json().unwrap(),
            r#"{"ok":false,"data":null,"error":{"code":"bad","message":"no"}}"#
        );
        assert_eq!(ExitCode::Conflict as i32, 4);
    }

    #[test]
    fn lock_errors_map_to_conflict_and_io_errors_keep_existing_codes() {
        assert_eq!(
            std_error_code(&crate::lock::LockError::TimedOut),
            ErrorCode::Conflict
        );
        assert_eq!(
            std_error_code(&crate::lock::LockError::Conflict),
            ErrorCode::Conflict
        );
        assert_eq!(
            std_error_code(&crate::jsonl::StoreError::Lock(
                crate::lock::LockError::TimedOut
            )),
            ErrorCode::Conflict
        );
    }

    #[test]
    fn toon_serializes_envelopes_and_nested_values() {
        assert_eq!(
            Envelope::success(
                serde_json::json!({"n": 1, "tags": ["oak", "ash"], "meta": {"active": true}})
            )
            .to_toon()
            .unwrap(),
            "ok: true\ndata:\n  meta:\n    active: true\n  n: 1\n  tags: [2]\n    - \"oak\"\n    - \"ash\"\nerror: null"
        );
        assert_eq!(
            Envelope::<()>::failure("bad", "no")
                .serialize(OutputMode::Toon)
                .unwrap(),
            "ok: false\ndata: null\nerror:\n  code: \"bad\"\n  message: \"no\""
        );
        assert_eq!(
            Envelope::success(7).serialize(OutputMode::Json).unwrap(),
            r#"{"ok":true,"data":7,"error":null}"#
        );
    }

    #[test]
    fn resolves_output_mode_from_flags_and_tty() {
        assert_eq!(
            OutputMode::resolve(std::iter::empty::<&str>(), true).unwrap(),
            OutputMode::Table
        );
        assert_eq!(
            OutputMode::resolve(std::iter::empty::<&str>(), false).unwrap(),
            OutputMode::Json
        );
        assert_eq!(
            OutputMode::resolve(["--robot"], true).unwrap(),
            OutputMode::Robot
        );
        assert_eq!(
            OutputMode::resolve(["--format", "toon"], true).unwrap(),
            OutputMode::Toon
        );
        assert_eq!(
            OutputMode::resolve(["--format", "json"], true).unwrap(),
            OutputMode::Json
        );
        assert_eq!(
            OutputMode::resolve(["--format", "table"], false).unwrap(),
            OutputMode::Table
        );
        assert_eq!(
            OutputMode::resolve(["--format=table"], false).unwrap(),
            OutputMode::Table
        );
        assert!(OutputMode::resolve(["--format=human"], false).is_err());
        assert!(OutputMode::resolve(["--format", "robot"], false).is_err());
        assert!(OutputMode::resolve(["--format"], true).is_err());
    }

    #[test]
    fn clap_parses_allowed_formats_and_rejects_removed_flags() {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            output: OutputArgs,
        }

        let flags = Cli::try_parse_from(["test", "--format", "table"])
            .unwrap()
            .output;
        assert_eq!(flags.format, Some(OutputMode::Table));
        assert_eq!(flags.resolve_for_terminal(false), OutputMode::Table);

        let flags_eq = Cli::try_parse_from(["test", "--format=table"])
            .unwrap()
            .output;
        assert_eq!(flags_eq.format, Some(OutputMode::Table));

        let flags_json = Cli::try_parse_from(["test", "--format", "json"])
            .unwrap()
            .output;
        assert_eq!(flags_json.format, Some(OutputMode::Json));

        let flags_toon = Cli::try_parse_from(["test", "--format", "toon"])
            .unwrap()
            .output;
        assert_eq!(flags_toon.format, Some(OutputMode::Toon));

        let flags_robot = Cli::try_parse_from(["test", "--robot"]).unwrap().output;
        assert_eq!(flags_robot.resolve_for_terminal(true), OutputMode::Robot);

        assert!(Cli::try_parse_from(["test", "--format", "human"]).is_err());
        assert!(Cli::try_parse_from(["test", "--format", "robot"]).is_err());
        assert!(Cli::try_parse_from(["test", "--json"]).is_err());
    }
}
