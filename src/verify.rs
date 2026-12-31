use serde::{Deserialize, Serialize};

/// Shared report returned by verification commands.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifyReport {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub receipts: Vec<Receipt>,
}

/// A v1-compatible verification receipt with optional schema-2 evidence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub kind: String,
    pub id: String,
    pub command: String,
    pub exit_code: Option<i32>,
    pub timestamp: String,
    pub commit: Option<String>,
    pub content_hash: String,
    pub status: String,
    #[serde(
        default = "default_receipt_schema",
        skip_serializing_if = "is_v1_schema"
    )]
    pub schema: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_by: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_clean: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_commit: Option<String>,
}

fn default_receipt_schema() -> u32 {
    1
}

pub(crate) fn is_v1_schema(schema: &u32) -> bool {
    *schema <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1_RECEIPT: &str = r#"{"kind":"spec","id":"demo","command":"echo ok","exit_code":null,"timestamp":"2026-01-02T03:04:05Z","commit":null,"content_hash":"abc123","status":"pass"}"#;

    fn base_receipt() -> Receipt {
        serde_json::from_str(V1_RECEIPT).unwrap()
    }

    #[test]
    fn v1_receipt_round_trips_byte_for_byte_with_nullables_and_field_order() {
        let receipt = base_receipt();
        assert_eq!(receipt.schema, 1);
        assert_eq!(receipt.cwd, None);
        assert_eq!(receipt.stdout_sha256, None);
        assert_eq!(receipt.stderr_sha256, None);
        assert_eq!(receipt.allowed_by, None);
        assert_eq!(receipt.working_tree_clean, None);
        assert_eq!(receipt.policy_commit, None);
        assert_eq!(serde_json::to_string(&receipt).unwrap(), V1_RECEIPT);
    }

    #[test]
    fn v2_receipt_serializes_optional_evidence_and_round_trips() {
        let mut receipt = base_receipt();
        receipt.schema = 2;
        receipt.exit_code = Some(0);
        receipt.cwd = Some("src".into());
        receipt.stdout_sha256 = Some("a".repeat(64));
        receipt.stderr_sha256 = None;
        receipt.allowed_by = Some(vec!["cargo".into(), "test".into()]);
        receipt.working_tree_clean = Some(true);
        receipt.policy_commit = Some("c".repeat(40));

        let serialized = serde_json::to_string(&receipt).unwrap();
        let value: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(value["schema"], 2);
        assert_eq!(value["exit_code"], 0);
        assert_eq!(value["cwd"], "src");
        assert_eq!(value["stdout_sha256"], "a".repeat(64));
        assert!(value.get("stderr_sha256").is_none());
        assert_eq!(value["allowed_by"], serde_json::json!(["cargo", "test"]));
        assert_eq!(value["working_tree_clean"], true);
        assert_eq!(value["policy_commit"], "c".repeat(40));
        let decoded: Receipt = serde_json::from_str(&serialized).unwrap();
        assert_eq!(decoded.schema, 2);
        assert_eq!(decoded.exit_code, Some(0));
        assert_eq!(decoded.cwd.as_deref(), Some("src"));
        assert_eq!(decoded.stderr_sha256, None);
        assert_eq!(
            decoded.allowed_by.as_deref(),
            Some(&["cargo".into(), "test".into()][..])
        );
        assert_eq!(decoded.working_tree_clean, Some(true));
        assert_eq!(
            decoded.policy_commit.as_deref(),
            Some("c".repeat(40).as_str())
        );
    }

    #[test]
    fn report_uses_shared_envelope_data_shape() {
        let report = VerifyReport {
            id: "demo".into(),
            kind: "spec".into(),
            status: "pass".into(),
            receipts: vec![base_receipt()],
        };
        let serialized = serde_json::to_string(&report).unwrap();
        assert!(
            serialized.starts_with(
                "{\"id\":\"demo\",\"kind\":\"spec\",\"status\":\"pass\",\"receipts\":["
            )
        );
        assert_eq!(
            serde_json::from_str::<VerifyReport>(&serialized)
                .unwrap()
                .receipts
                .len(),
            1
        );
        let envelope = crate::output::Envelope::success(report);
        let value: serde_json::Value = serde_json::from_str(&envelope.to_json().unwrap()).unwrap();
        assert!(value["data"]["receipts"][0].get("schema").is_none());
    }
}
