use serde::Serialize;
use std::io::IsTerminal;

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum OutputMode {
    #[value(name = "table")]
    Human,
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
        } else if let Some(env_mode) = output_mode_from_env() {
            env_mode
        } else if terminal {
            OutputMode::Human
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
        Ok(format.or_else(output_mode_from_env).unwrap_or(
            if stdout_is_terminal {
                Self::Human
            } else {
                Self::Json
            },
        ))
    }

    pub fn for_stdout<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::resolve(args, std::io::stdout().is_terminal())
    }
}

fn output_mode_from_env() -> Option<OutputMode> {
    std::env::var("RHIZOME_OUTPUT")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .and_then(|v| parse_output_mode(&v).ok())
}

fn parse_output_mode(value: &str) -> Result<OutputMode, String> {
    match value {
        "table" => Ok(OutputMode::Human),
        "json" => Ok(OutputMode::Json),
        "toon" => Ok(OutputMode::Toon),
        _ => Err(format!("unknown output format: {value}")),
    }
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
            OutputMode::Json | OutputMode::Robot => self.to_json(),
            OutputMode::Toon => self.to_toon(),
            OutputMode::Human => self.to_json(),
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
        let _guard = ENV_LOCK.lock().unwrap();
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
        let _guard = ENV_LOCK.lock().unwrap();
        assert_eq!(
            OutputMode::resolve(std::iter::empty::<&str>(), true).unwrap(),
            OutputMode::Human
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
            OutputMode::Human
        );
        assert_eq!(
            OutputMode::resolve(["--format=table"], false).unwrap(),
            OutputMode::Human
        );
        assert!(OutputMode::resolve(["--format=human"], false).is_err());
        assert!(OutputMode::resolve(["--format", "robot"], false).is_err());
        assert!(OutputMode::resolve(["--format"], true).is_err());
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        assert_eq!(flags.format, Some(OutputMode::Human));
        assert_eq!(flags.resolve_for_terminal(false), OutputMode::Human);

        let flags_eq = Cli::try_parse_from(["test", "--format=table"])
            .unwrap()
            .output;
        assert_eq!(flags_eq.format, Some(OutputMode::Human));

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

    #[test]
    fn rhizome_output_env_var_fallback_and_precedence() {
        let _guard = ENV_LOCK.lock().unwrap();
        let prev = std::env::var_os("RHIZOME_OUTPUT");

        // Fallback when no CLI flags are given
        unsafe { std::env::set_var("RHIZOME_OUTPUT", "toon") };
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(true),
            OutputMode::Toon
        );
        assert_eq!(
            OutputMode::resolve(std::iter::empty::<&str>(), true).unwrap(),
            OutputMode::Toon
        );

        // "table" and "json" in env var resolve to Human and Json
        unsafe { std::env::set_var("RHIZOME_OUTPUT", "table") };
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(false),
            OutputMode::Human
        );
        unsafe { std::env::set_var("RHIZOME_OUTPUT", "json") };
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(true),
            OutputMode::Json
        );

        // "human" and "robot" in env var are rejected (fall back to TTY/piped default)
        unsafe { std::env::set_var("RHIZOME_OUTPUT", "human") };
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(false),
            OutputMode::Json
        );
        unsafe { std::env::set_var("RHIZOME_OUTPUT", "robot") };
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(true),
            OutputMode::Human
        );

        // CLI flags override RHIZOME_OUTPUT
        unsafe { std::env::set_var("RHIZOME_OUTPUT", "toon") };
        let with_format = OutputArgs {
            format: Some(OutputMode::Json),
            ..Default::default()
        };
        assert_eq!(with_format.resolve_for_terminal(true), OutputMode::Json);
        let with_robot = OutputArgs {
            robot: true,
            ..Default::default()
        };
        assert_eq!(with_robot.resolve_for_terminal(true), OutputMode::Robot);
        assert_eq!(
            OutputMode::resolve(["--format", "table"], false).unwrap(),
            OutputMode::Human
        );

        // Empty or invalid RHIZOME_OUTPUT falls back to TTY/piped default
        unsafe { std::env::set_var("RHIZOME_OUTPUT", "") };
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(true),
            OutputMode::Human
        );
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(false),
            OutputMode::Json
        );

        unsafe { std::env::set_var("RHIZOME_OUTPUT", "invalid-mode") };
        assert_eq!(
            OutputArgs::default().resolve_for_terminal(true),
            OutputMode::Human
        );
        assert_eq!(
            OutputMode::resolve(std::iter::empty::<&str>(), false).unwrap(),
            OutputMode::Json
        );

        unsafe {
            match prev {
                Some(val) => std::env::set_var("RHIZOME_OUTPUT", val),
                None => std::env::remove_var("RHIZOME_OUTPUT"),
            }
        }
    }
}
