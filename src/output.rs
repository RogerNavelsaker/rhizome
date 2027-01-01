use serde::{Deserialize, Serialize};
use std::io::{self, IsTerminal, Write};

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
    #[arg(long = "stats", global = true)]
    pub stats: bool,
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
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(lock) = error.downcast_ref::<crate::lock::LockError>() {
            return crate::lock::lock_error_code(lock);
        }
        if let Some(store) = error.downcast_ref::<crate::jsonl::StoreError>() {
            return store.error_code();
        }
        if let Some(doctor) = error.downcast_ref::<crate::doctor::DoctorError>() {
            return doctor.error_code();
        }
        if error.downcast_ref::<std::io::Error>().is_some() {
            return ErrorCode::General;
        }
        current = error.source();
    }
    ErrorCode::General
}

pub fn apply_global_output_flags(mut cmd: clap::Command) -> clap::Command {
    for id in ["robot", "format", "quiet", "stats"] {
        if cmd.get_arguments().any(|arg| arg.get_id() == id) {
            cmd = cmd.mut_arg(id, |arg| arg.global(true));
        }
    }
    cmd
}

/// Emits a success value and, when requested, compact JSON/TOON byte statistics.
pub fn emit_with_stats<T: Serialize>(
    mode: OutputMode,
    value: &T,
    quiet: bool,
    stats: bool,
) -> serde_json::Result<()> {
    let stdout = io::stdout();
    let stderr = io::stderr();
    write_success_with_stats(
        mode,
        value,
        quiet,
        stats,
        &mut stdout.lock(),
        &mut stderr.lock(),
    )
}

fn write_success_with_stats<T: Serialize>(
    mode: OutputMode,
    value: &T,
    quiet: bool,
    stats: bool,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> serde_json::Result<()> {
    let envelope = Envelope::success(value);
    if stats {
        let json = envelope.to_json()?;
        let toon = envelope.to_toon()?;
        write_stats(json.as_bytes().len(), toon.as_bytes().len(), stderr)
            .map_err(serde_json::Error::io)?;
    }
    if quiet {
        return Ok(());
    }
    let serialized = match mode {
        OutputMode::Table => serde_json::to_string_pretty(value)?,
        OutputMode::Json | OutputMode::Robot | OutputMode::Toon => envelope.serialize(mode)?,
    };
    writeln!(stdout, "{serialized}").map_err(serde_json::Error::io)
}

/// Emits a stable failure envelope and returns its process exit code.
pub fn emit_error_code(
    mode: OutputMode,
    code: ErrorCode,
    message: &str,
    quiet: bool,
    stats: bool,
) -> ExitCode {
    let stdout = io::stdout();
    let stderr = io::stderr();
    let _ = write_error_with_stats(
        mode,
        code,
        message,
        quiet,
        stats,
        &mut stdout.lock(),
        &mut stderr.lock(),
    );
    code.into()
}

fn write_error_with_stats(
    mode: OutputMode,
    code: ErrorCode,
    message: &str,
    quiet: bool,
    stats: bool,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> serde_json::Result<ExitCode> {
    let envelope = Envelope::<()>::failure(code.as_str(), message);
    if stats {
        let json = envelope.to_json()?;
        let toon = envelope.to_toon()?;
        write_stats(json.as_bytes().len(), toon.as_bytes().len(), stderr)
            .map_err(serde_json::Error::io)?;
    }
    let exit_code = code.into();
    if quiet && mode != OutputMode::Table {
        return Ok(exit_code);
    }
    match mode {
        OutputMode::Json | OutputMode::Robot | OutputMode::Toon => {
            let serialized = envelope.serialize(mode)?;
            writeln!(stdout, "{serialized}").map_err(serde_json::Error::io)?;
        }
        OutputMode::Table => {
            writeln!(stderr, "{message}").map_err(serde_json::Error::io)?;
        }
    }
    Ok(exit_code)
}

fn write_stats(json_bytes: usize, toon_bytes: usize, stderr: &mut impl Write) -> io::Result<()> {
    let json_bytes = json_bytes as i128;
    let toon_bytes = toon_bytes as i128;
    let saved = json_bytes - toon_bytes;
    let pct = if json_bytes == 0 {
        0
    } else {
        (2 * saved * 100 + if saved >= 0 { json_bytes } else { -json_bytes }) / (2 * json_bytes)
    };
    writeln!(
        stderr,
        "stats: json={json_bytes}B toon={toon_bytes}B saved={saved}B ({pct}%)"
    )
}

impl From<ErrorCode> for ExitCode {
    fn from(code: ErrorCode) -> Self {
        match code {
            ErrorCode::Usage => Self::Usage,
            ErrorCode::NotFound => Self::NotFound,
            ErrorCode::Conflict => Self::Conflict,
            ErrorCode::General | ErrorCode::CommandFailed => Self::General,
        }
    }
}

impl From<ErrorCode> for std::process::ExitCode {
    fn from(code: ErrorCode) -> Self {
        ExitCode::from(code).into()
    }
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

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound(deserialize = "T: serde::Deserialize<'de>"))]
pub struct Envelope<T> {
    pub ok: bool,
    pub data: Option<T>,
    pub error: Option<OutputError>,
}
#[derive(Debug, Serialize, Deserialize)]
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
    fn stats_count_utf8_bytes_and_render_signed_rounded_percentages() {
        let value = serde_json::json!({"message": "é🌱"});
        let envelope = Envelope::success(&value);
        let json = envelope.to_json().unwrap();
        let toon = envelope.to_toon().unwrap();
        assert_ne!(json.len(), json.chars().count());

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        write_success_with_stats(
            OutputMode::Json,
            &value,
            false,
            true,
            &mut stdout,
            &mut stderr,
        )
        .unwrap();
        assert_eq!(stdout, format!("{json}\n").as_bytes());
        let json_bytes = json.len() as i128;
        let toon_bytes = toon.len() as i128;
        let saved = json_bytes - toon_bytes;
        let pct = (2 * saved * 100 + if saved >= 0 { json_bytes } else { -json_bytes })
            / (2 * json_bytes);
        assert_eq!(
            String::from_utf8(stderr).unwrap(),
            format!("stats: json={json_bytes}B toon={toon_bytes}B saved={saved}B ({pct}%)\n")
        );

        for (json_bytes, toon_bytes, expected) in [(200, 199, 1), (200, 201, -1), (100, 110, -10)] {
            let mut stats = Vec::new();
            write_stats(json_bytes, toon_bytes, &mut stats).unwrap();
            assert!(
                String::from_utf8(stats)
                    .unwrap()
                    .contains(&format!("({expected}%)"))
            );
        }
    }

    #[test]
    fn stats_are_emitted_with_quiet_and_errors_keep_their_exit_codes() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        write_success_with_stats(
            OutputMode::Table,
            &serde_json::json!({"ok": true}),
            true,
            true,
            &mut stdout,
            &mut stderr,
        )
        .unwrap();
        assert!(stdout.is_empty());
        assert!(
            String::from_utf8(stderr)
                .unwrap()
                .starts_with("stats: json=")
        );

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = write_error_with_stats(
            OutputMode::Json,
            ErrorCode::Conflict,
            "stale plan",
            false,
            true,
            &mut stdout,
            &mut stderr,
        )
        .unwrap();
        assert_eq!(code, ExitCode::Conflict);
        assert_eq!(code as i32, 4);
        assert_eq!(
            String::from_utf8(stdout).unwrap(),
            "{\"ok\":false,\"data\":null,\"error\":{\"code\":\"conflict\",\"message\":\"stale plan\"}}\n"
        );
        let error_envelope = Envelope::<()>::failure("conflict", "stale plan");
        let error_json = error_envelope.to_json().unwrap();
        let error_toon = error_envelope.to_toon().unwrap();
        let error_stats = String::from_utf8(stderr).unwrap();
        assert!(error_stats.starts_with(&format!(
            "stats: json={}B toon={}B saved=",
            error_json.len(),
            error_toon.len()
        )));

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        write_error_with_stats(
            OutputMode::Table,
            ErrorCode::Usage,
            "bad input",
            false,
            true,
            &mut stdout,
            &mut stderr,
        )
        .unwrap();
        assert!(stdout.is_empty());
        let table_error = String::from_utf8(stderr).unwrap();
        assert!(table_error.starts_with("stats: json="));
        assert!(table_error.ends_with("bad input\n"));

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        write_error_with_stats(
            OutputMode::Table,
            ErrorCode::Usage,
            "quiet table diagnostic",
            true,
            true,
            &mut stdout,
            &mut stderr,
        )
        .unwrap();
        assert!(stdout.is_empty());
        let table_error = String::from_utf8(stderr).unwrap();
        assert!(table_error.starts_with("stats: json="));
        assert!(table_error.ends_with("quiet table diagnostic\n"));

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = write_error_with_stats(
            OutputMode::Json,
            ErrorCode::Usage,
            "quiet machine error",
            true,
            true,
            &mut stdout,
            &mut stderr,
        )
        .unwrap();
        assert_eq!(code, ExitCode::Usage);
        assert!(stdout.is_empty());
        assert!(
            String::from_utf8(stderr)
                .unwrap()
                .starts_with("stats: json=")
        );
        assert_eq!(ExitCode::from(ErrorCode::Usage), ExitCode::Usage);
        assert_eq!(ExitCode::from(ErrorCode::NotFound), ExitCode::NotFound);
        assert_eq!(ExitCode::from(ErrorCode::General), ExitCode::General);
        assert_eq!(ExitCode::from(ErrorCode::CommandFailed), ExitCode::General);
        let _: std::process::ExitCode = ErrorCode::Conflict.into();
    }

    #[test]
    fn stats_flag_is_global_before_and_after_a_subcommand() {
        use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            output: OutputArgs,
            #[command(subcommand)]
            command: Action,
        }

        #[derive(Subcommand)]
        enum Action {
            List,
        }

        let command = apply_global_output_flags(Cli::command());
        for args in [
            vec!["tool", "--stats", "--quiet", "list"],
            vec!["tool", "list", "--stats", "--quiet"],
        ] {
            let matches = command.clone().try_get_matches_from(args).unwrap();
            let cli = Cli::from_arg_matches(&matches).unwrap();
            assert!(cli.output.stats);
            assert!(cli.output.quiet);
            assert!(matches!(cli.command, Action::List));
        }
    }

    #[test]
    fn lock_errors_map_to_conflict_and_io_errors_keep_existing_codes() {
        assert_eq!(
            std_error_code(&crate::lock::LockError::TimedOut),
            ErrorCode::Conflict
        );
        assert_eq!(
            std_error_code(&crate::lock::LockError::Conflict("fixture".into())),
            ErrorCode::Conflict
        );
        assert_eq!(
            std_error_code(&crate::jsonl::StoreError::Lock(
                crate::lock::LockError::TimedOut
            )),
            ErrorCode::Conflict
        );
        assert_eq!(
            std_error_code(&std::io::Error::from(std::io::ErrorKind::NotFound)),
            ErrorCode::General
        );
        assert_eq!(
            std_error_code(&crate::jsonl::StoreError::Io(std::io::Error::from(
                std::io::ErrorKind::NotFound
            ))),
            ErrorCode::General
        );
        assert_eq!(
            std_error_code(&crate::jsonl::StoreError::Conflict("typed".into())),
            ErrorCode::Conflict
        );
    }

    #[test]
    fn envelopes_deserialize_without_changing_their_json_shape() {
        let success: Envelope<serde_json::Value> =
            serde_json::from_str(r#"{"ok":true,"data":{"n":1},"error":null}"#).unwrap();
        assert!(success.ok);
        assert_eq!(success.data.unwrap()["n"], 1);
        let failure: Envelope<()> = serde_json::from_str(
            r#"{"ok":false,"data":null,"error":{"code":"conflict","message":"stale"}}"#,
        )
        .unwrap();
        assert!(!failure.ok);
        let error = failure.error.unwrap();
        assert_eq!(error.code, "conflict");
        assert_eq!(error.message, "stale");
        assert_eq!(
            serde_json::to_string(&OutputError {
                code: "bad".into(),
                message: "no".into(),
            })
            .unwrap(),
            r#"{"code":"bad","message":"no"}"#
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
