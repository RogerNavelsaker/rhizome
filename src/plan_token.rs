use std::collections::BTreeMap;

/// Serializes a JSON value with recursively sorted object keys and preserved array order.
pub fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".into(),
        serde_json::Value::Bool(value) => value.to_string(),
        serde_json::Value::Number(value) => serde_json::to_string(value).expect("JSON number"),
        serde_json::Value::String(value) => serde_json::to_string(value).expect("JSON string"),
        serde_json::Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        serde_json::Value::Object(values) => {
            let sorted: BTreeMap<_, _> = values.iter().collect();
            format!(
                "{{{}}}",
                sorted
                    .into_iter()
                    .map(|(key, value)| format!(
                        "{}:{}",
                        serde_json::to_string(key).expect("JSON object key"),
                        canonical_json(value)
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
    }
}

/// Computes the `pt1:` token for an intent and its input snapshot.
pub fn compute_plan_token(intent: &serde_json::Value, inputs: &serde_json::Value) -> String {
    let bytes = format!(
        "rhizome-plan-v1\0{}\0{}",
        canonical_json(inputs),
        canonical_json(intent)
    );
    format!("pt1:{}", crate::hash::sha256_hex(bytes.as_bytes()))
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("plan token mismatch: expected {expected}, provided {provided}")]
pub struct PlanTokenError {
    pub expected: String,
    pub provided: String,
}

/// Checks token syntax and verifies the token against the supplied values.
pub fn verify_plan_token(
    provided: &str,
    intent: &serde_json::Value,
    inputs: &serde_json::Value,
) -> Result<(), PlanTokenError> {
    let expected = compute_plan_token(intent, inputs);
    let valid_format = provided.strip_prefix("pt1:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    if valid_format && provided == expected {
        Ok(())
    } else {
        Err(PlanTokenError {
            expected,
            provided: provided.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_nested_keys_and_preserves_array_order() {
        let a = serde_json::json!({"z": {"b": 2, "a": 1}, "a": [1, 2]});
        let b = serde_json::json!({"a": [1, 2], "z": {"a": 1, "b": 2}});
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_ne!(
            canonical_json(&a),
            canonical_json(&serde_json::json!({"z":{"a":1,"b":2},"a":[2,1]}))
        );
    }

    #[test]
    fn plan_token_format_and_inputs_are_verified() {
        let intent = serde_json::json!({"op":"close"});
        let inputs = serde_json::json!({"ids":["a"]});
        let token = compute_plan_token(&intent, &inputs);
        assert_eq!(token.len(), 68);
        assert!(token.starts_with("pt1:"));
        assert!(
            token[4..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert!(verify_plan_token(&token, &intent, &inputs).is_ok());
        assert!(verify_plan_token(&token, &intent, &serde_json::json!({"ids":["b"]})).is_err());
        let changed_intent =
            verify_plan_token(&token, &serde_json::json!({"op":"archive"}), &inputs).unwrap_err();
        assert_ne!(changed_intent.expected, changed_intent.provided);
        assert!(
            changed_intent
                .to_string()
                .contains(&changed_intent.expected)
        );
        assert!(
            changed_intent
                .to_string()
                .contains(&changed_intent.provided)
        );
        for invalid in [
            "pt1:",
            "pt1:ABC",
            "pt1:0000",
            &format!("pt1:{}0", &token[4..]),
        ] {
            assert!(verify_plan_token(invalid, &intent, &inputs).is_err());
        }
    }
}
