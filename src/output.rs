use serde::Serialize;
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
}
