//! JSON-RPC 2.0 plumbing (one JSON object per line, no Content-Length framing).

use std::collections::HashMap;

use serde_json::{Value, json};

/// What an incoming line is.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// Response to one of our requests.
    Response {
        id: i64,
        result: Result<Value, RpcError>,
    },
    /// Server-initiated request: we must answer with the same `id`.
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

/// Parse a stdout line. Returns `None` for anything that is not a usable JSON-RPC message.
pub fn parse_line(line: &str) -> Option<Incoming> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let obj = v.as_object()?;
    let method = obj.get("method").and_then(Value::as_str);
    let id = obj.get("id").filter(|i| !i.is_null());
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    match (method, id) {
        (Some(m), Some(id)) => Some(Incoming::ServerRequest {
            id: id.clone(),
            method: m.to_string(),
            params,
        }),
        (Some(m), None) => Some(Incoming::Notification {
            method: m.to_string(),
            params,
        }),
        (None, Some(id)) => {
            let id = id.as_i64()?;
            if let Some(err) = obj.get("error") {
                let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_string();
                Some(Incoming::Response {
                    id,
                    result: Err(RpcError { code, message }),
                })
            } else {
                let result = obj.get("result").cloned().unwrap_or(Value::Null);
                Some(Incoming::Response {
                    id,
                    result: Ok(result),
                })
            }
        }
        (None, None) => None,
    }
}

/// Allocates request ids and remembers what each in-flight request was for.
#[derive(Debug)]
pub struct Requests<K> {
    next: i64,
    pending: HashMap<i64, K>,
}

impl<K> Default for Requests<K> {
    fn default() -> Self {
        Self {
            next: 0,
            pending: HashMap::new(),
        }
    }
}

impl<K> Requests<K> {
    /// Build the line (without newline) for a request and register `kind` for its response.
    pub fn request(&mut self, kind: K, method: &str, params: Value) -> String {
        self.next += 1;
        self.pending.insert(self.next, kind);
        json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}).to_string()
    }

    pub fn take(&mut self, id: i64) -> Option<K> {
        self.pending.remove(&id)
    }
}

pub fn notification(method: &str, params: Option<Value>) -> String {
    match params {
        Some(p) => json!({"jsonrpc": "2.0", "method": method, "params": p}).to_string(),
        None => json!({"jsonrpc": "2.0", "method": method}).to_string(),
    }
}

pub fn response(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

pub fn error_response(id: &Value, code: i64, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_three_shapes() {
        assert!(matches!(
            parse_line(r#"{"id":1,"result":{"a":1}}"#),
            Some(Incoming::Response {
                id: 1,
                result: Ok(_)
            })
        ));
        assert!(matches!(
            parse_line(r#"{"id":2,"error":{"code":-1,"message":"boom"}}"#),
            Some(Incoming::Response {
                id: 2,
                result: Err(RpcError { code: -1, .. })
            })
        ));
        assert!(matches!(
            parse_line(
                r#"{"id":"x","method":"item/commandExecution/requestApproval","params":{}}"#
            ),
            Some(Incoming::ServerRequest { .. })
        ));
        assert!(matches!(
            parse_line(r#"{"method":"turn/started","params":{}}"#),
            Some(Incoming::Notification { .. })
        ));
        assert_eq!(parse_line("not json"), None);
        assert_eq!(parse_line("[1]"), None);
        assert_eq!(parse_line("{}"), None);
    }

    #[test]
    fn request_ids_are_tracked() {
        let mut r: Requests<&str> = Requests::default();
        let l = r.request("a", "m", json!({}));
        assert!(l.contains(r#""id":1"#));
        assert_eq!(r.take(1), Some("a"));
        assert_eq!(r.take(1), None);
    }
}
