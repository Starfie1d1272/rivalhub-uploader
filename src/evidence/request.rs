//! Deterministic V1 transport bytes. This consumes an already materialized
//! value, and is deliberately not a substitute for the site's real validator.
use super::{EVIDENCE_SCHEMA, Target, valid_guid};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const SEMANTIC_PROFILE: &str = "dak-stable/3";
pub(crate) const MAX_EVIDENCE_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum RequestError {
    WrongContract,
    TargetMismatch,
    UnsafeNumber,
    Encoding,
    BodyTooLarge,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PreparedRequest {
    pub body: Vec<u8>,
    pub digest: String,
    pub idempotency_key: String,
}

/// Freeze the request body before storing it. A retry must use these bytes
/// and this key, not rebuild the payload from a newer catalog revision.
pub fn prepare_request(target: &Target, evidence: &Value) -> Result<PreparedRequest, RequestError> {
    if evidence
        .pointer("/contract/contractVersion")
        .and_then(Value::as_str)
        != Some(EVIDENCE_SCHEMA)
        || evidence
            .pointer("/contract/semanticProfile")
            .and_then(Value::as_str)
            != Some(SEMANTIC_PROFILE)
    {
        return Err(RequestError::WrongContract);
    }
    let expected = serde_json::to_value(target).map_err(|_| RequestError::Encoding)?;
    if !valid_guid(&target.match_map_id) || evidence.get("target") != Some(&expected) {
        return Err(RequestError::TargetMismatch);
    }
    let mut body = String::new();
    write_value(evidence, &mut body)?;
    if body.len() > MAX_EVIDENCE_BYTES {
        return Err(RequestError::BodyTooLarge);
    }
    let body = body.into_bytes();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest: String = Sha256::digest(&body)
        .iter()
        .flat_map(|&b| {
            [
                char::from(HEX[(b >> 4) as usize]),
                char::from(HEX[(b & 15) as usize]),
            ]
        })
        .collect();
    let idempotency_key = format!("dak:{}:{digest}", target.match_map_id);
    Ok(PreparedRequest {
        body,
        digest,
        idempotency_key,
    })
}

fn append_string(s: &str, out: &mut String) -> Result<(), RequestError> {
    let encoded = serde_json::to_string(s).map_err(|_| RequestError::Encoding)?;
    out.push_str(&encoded);
    Ok(())
}

fn write_value(value: &Value, out: &mut String) -> Result<(), RequestError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            // JSON.stringify numbers are IEEE-754, not arbitrary precision.
            const MAX_SAFE: u64 = 9_007_199_254_740_991;
            if n.as_i64().is_some_and(|x| x.unsigned_abs() > MAX_SAFE)
                || n.as_u64().is_some_and(|x| x > MAX_SAFE)
            {
                return Err(RequestError::UnsafeNumber);
            }
            let x = n
                .as_f64()
                .filter(|x| x.is_finite())
                .ok_or(RequestError::UnsafeNumber)?;
            out.push_str(ryu_js::Buffer::new().format_finite(x));
        }
        Value::String(s) => append_string(s, out)?,
        Value::Array(a) => {
            out.push('[');
            for (index, item) in a.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(item, out)?;
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            let mut entries = o.iter().collect::<Vec<_>>();
            // The legacy comparator uses JavaScript string order (UTF-16).
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                append_string(key, out)?;
                out.push(':');
                write_value(item, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_javascript_key_order_and_number_spelling() {
        let mut out = String::new();
        write_value(
            &json!({"\u{e000}": [-0.0, 1e-6], "\u{10000}": [1e-7, 1e21], "A": "汉"}),
            &mut out,
        )
        .unwrap();
        assert_eq!(out, r#"{"A":"汉","𐀀":[1e-7,1e+21],"":[0,0.000001]}"#);
        assert_eq!(
            write_value(&json!(9007199254740992u64), &mut out),
            Err(RequestError::UnsafeNumber)
        );
    }
}
