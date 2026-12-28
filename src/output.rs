use serde::Serialize;
use std::io::IsTerminal;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputMode {
    Human,
    Json,
    Robot,
    Toon,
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
                "--json" => return Ok(Self::Json),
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
            Self::Human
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
        "human" => Ok(OutputMode::Human),
        "json" => Ok(OutputMode::Json),
        "robot" => Ok(OutputMode::Robot),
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
#[cfg(test)]
mod tests {
    use super::*;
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
    fn resolves_output_mode_from_flags_and_tty() {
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
            OutputMode::resolve(["--json"], true).unwrap(),
            OutputMode::Json
        );
        assert_eq!(
            OutputMode::resolve(["--format", "toon"], true).unwrap(),
            OutputMode::Toon
        );
        assert_eq!(
            OutputMode::resolve(["--format=human"], false).unwrap(),
            OutputMode::Human
        );
        assert!(OutputMode::resolve(["--format"], true).is_err());
    }
}
