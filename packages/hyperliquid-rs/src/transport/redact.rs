//! Iterative signature redaction for request snapshots attached to transport errors.
//!
//! Mirrors `packages/hyperliquid/src/transport/_redact.ts`.

use serde_json::{Map, Value};

/// Placeholder that replaces every `"signature"` and `"signatures"` entry in redacted payloads.
pub const REDACTED_SIGNATURE: &str = "0x<redacted>";

/// Placeholder used when a request payload failed to serialize before transport send.
pub const UNSERIALIZABLE_REQUEST: &str = "[unserializable request]";

/// Returns a deep copy of `value` with every `"signature"` property value replaced by
/// [`REDACTED_SIGNATURE`] and every `"signatures"` property replaced either by an array of
/// [`REDACTED_SIGNATURE`] of the same length (when it is a JSON array) or by
/// [`REDACTED_SIGNATURE`] directly (when it is any other JSON value).
///
/// Uses an explicit heap stack rather than recursion, so arbitrarily deep payloads cannot
/// overflow the call stack.
pub fn redact_signature(value: &Value) -> Value {
    match value {
        Value::Array(_) | Value::Object(_) => {}
        _ => return value.clone(),
    }

    enum Frame<'a> {
        Array {
            src: &'a [Value],
            index: usize,
            out: Vec<Value>,
        },
        Object {
            iter: serde_json::map::Iter<'a>,
            out: Map<String, Value>,
            pending_key: Option<&'a str>,
        },
    }

    let mut stack: Vec<Frame<'_>> = Vec::with_capacity(8);
    match value {
        Value::Array(arr) => stack.push(Frame::Array {
            src: arr,
            index: 0,
            out: Vec::with_capacity(arr.len()),
        }),
        Value::Object(map) => stack.push(Frame::Object {
            iter: map.iter(),
            out: Map::with_capacity(map.len()),
            pending_key: None,
        }),
        _ => unreachable!(),
    }

    loop {
        enum Step<'a> {
            Push(Frame<'a>),
            Finish(Value),
            Continue,
        }

        let step = match stack.last_mut().expect("redaction stack cannot be empty") {
            Frame::Array { src, index, out } => {
                if *index < src.len() {
                    let child = &src[*index];
                    *index += 1;
                    match child {
                        Value::Array(arr) => Step::Push(Frame::Array {
                            src: arr,
                            index: 0,
                            out: Vec::with_capacity(arr.len()),
                        }),
                        Value::Object(map) => Step::Push(Frame::Object {
                            iter: map.iter(),
                            out: Map::with_capacity(map.len()),
                            pending_key: None,
                        }),
                        _ => {
                            out.push(child.clone());
                            Step::Continue
                        }
                    }
                } else {
                    let finished = Value::Array(std::mem::take(out));
                    Step::Finish(finished)
                }
            }
            Frame::Object {
                iter,
                out,
                pending_key,
            } => {
                if let Some((k, child)) = iter.next() {
                    if k == "signature" {
                        out.insert(k.clone(), Value::String(REDACTED_SIGNATURE.to_owned()));
                        Step::Continue
                    } else if k == "signatures" {
                        let redacted = match child {
                            Value::Array(arr) => {
                                Value::Array(vec![Value::String(REDACTED_SIGNATURE.to_owned()); arr.len()])
                            }
                            _ => Value::String(REDACTED_SIGNATURE.to_owned()),
                        };
                        out.insert(k.clone(), redacted);
                        Step::Continue
                    } else {
                        match child {
                            Value::Array(arr) => {
                                *pending_key = Some(k.as_str());
                                Step::Push(Frame::Array {
                                    src: arr,
                                    index: 0,
                                    out: Vec::with_capacity(arr.len()),
                                })
                            }
                            Value::Object(map) => {
                                *pending_key = Some(k.as_str());
                                Step::Push(Frame::Object {
                                    iter: map.iter(),
                                    out: Map::with_capacity(map.len()),
                                    pending_key: None,
                                })
                            }
                            _ => {
                                out.insert(k.clone(), child.clone());
                                Step::Continue
                            }
                        }
                    }
                } else {
                    let finished = Value::Object(std::mem::take(out));
                    Step::Finish(finished)
                }
            }
        };

        match step {
            Step::Continue => {}
            Step::Push(frame) => stack.push(frame),
            Step::Finish(finished) => {
                stack.pop();
                match stack.last_mut() {
                    None => return finished,
                    Some(Frame::Array { out, .. }) => out.push(finished),
                    Some(Frame::Object {
                        out, pending_key, ..
                    }) => {
                        let key = pending_key
                            .take()
                            .expect("object frame must have a pending key for finished child");
                        out.insert(key.to_owned(), finished);
                    }
                }
            }
        }
    }
}

/// Redacts `"signature"` and `"signatures"` fields in place without recursion.
pub fn redact_signature_in_place(value: &mut Value) {
    let mut stack: Vec<&mut Value> = Vec::with_capacity(8);
    stack.push(value);

    while let Some(node) = stack.pop() {
        match node {
            Value::Array(arr) => {
                for item in arr.iter_mut() {
                    if matches!(item, Value::Array(_) | Value::Object(_)) {
                        stack.push(item);
                    }
                }
            }
            Value::Object(map) => {
                for (k, v) in map.iter_mut() {
                    if k == "signature" {
                        *v = Value::String(REDACTED_SIGNATURE.to_owned());
                    } else if k == "signatures" {
                        *v = match v {
                            Value::Array(arr) => {
                                Value::Array(vec![Value::String(REDACTED_SIGNATURE.to_owned()); arr.len()])
                            }
                            _ => Value::String(REDACTED_SIGNATURE.to_owned()),
                        };
                    } else if matches!(v, Value::Array(_) | Value::Object(_)) {
                        stack.push(v);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_top_level_and_nested_signatures() {
        let original = json!({
            "action": {
                "type": "multiSig",
                "signatures": [
                    { "r": "0x1", "s": "0x2", "v": 27 },
                    { "r": "0x3", "s": "0x4", "v": 28 }
                ],
                "payload": {
                    "action": { "type": "order", "orders": [{ "a": 0, "b": true }] }
                }
            },
            "signature": { "r": "0xaaa", "s": "0xbbb", "v": 27 },
            "nonce": 123456
        });

        let redacted = redact_signature(&original);
        assert_eq!(redacted["signature"], json!(REDACTED_SIGNATURE));
        assert_eq!(
            redacted["action"]["signatures"],
            json!([REDACTED_SIGNATURE, REDACTED_SIGNATURE])
        );
        assert_eq!(redacted["nonce"], json!(123456));
        assert_eq!(redacted["action"]["payload"]["action"]["type"], json!("order"));
        // Original must remain untouched
        assert!(original["signature"].is_object());
    }

    #[test]
    fn redacts_scalar_signatures_and_empty_array() {
        let payload = json!({
            "a": { "signatures": "0xdeadbeef" },
            "b": { "signatures": [] },
            "c": [{ "signature": null }]
        });

        let redacted = redact_signature(&payload);
        assert_eq!(redacted["a"]["signatures"], json!(REDACTED_SIGNATURE));
        assert_eq!(redacted["b"]["signatures"], json!([]));
        assert_eq!(redacted["c"][0]["signature"], json!(REDACTED_SIGNATURE));
    }

    #[test]
    fn handles_deep_nesting_without_stack_overflow() {
        let mut val = json!({ "signature": "0xsecret" });
        for _ in 0..5_000 {
            let mut m = Map::new();
            m.insert("wrap".to_owned(), val);
            val = Value::Object(m);
        }

        let mut redacted = redact_signature(&val);
        let mut cursor = &redacted;
        for _ in 0..5_000 {
            cursor = &cursor["wrap"];
        }
        assert_eq!(cursor["signature"], json!(REDACTED_SIGNATURE));

        // Iterative drop to avoid default recursive Drop on 5000-deep test value
        let mut to_drop = vec![val, std::mem::take(&mut redacted)];
        while let Some(v) = to_drop.pop() {
            match v {
                Value::Object(m) => {
                    for (_, child) in m {
                        to_drop.push(child);
                    }
                }
                Value::Array(a) => to_drop.extend(a),
                _ => {}
            }
        }
    }
}
