//! Framing is independent of dispatch. Neither malformed frames nor arbitrary
//! stderr text should make their way to the host's logs.
use std::{
    fmt,
    io::{self, BufRead, Read, Write},
    thread::{self, JoinHandle},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_PENDING: usize = 64;
pub const MAX_ID: u64 = (1 << 53) - 1;
pub const MAX_CHUNK: usize = 64 * 1024;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

// Even a remote error's message can contain credentials. Callers that
// understand the method can decode the typed error and apply host redaction.
impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.code {
            -32601 => "Unknown native module method",
            -32602 => "Invalid native module arguments or handle",
            -32800 => "Native module call cancelled",
            -32001 => "Native module disconnected",
            -32002 => "Native module timed out",
            -32003 => "Too many pending native module calls",
            -32004 => "Invalid native module protocol frame",
            _ => "Native module request failed",
        })
    }
}

impl fmt::Debug for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for RpcError {}

impl RpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Preserve the method's error type across a round trip without
    /// embedding its potentially sensitive text in transport diagnostics.
    pub fn typed(error: &impl Serialize) -> Self {
        let mut wire = Self::new(-32000, "Module operation failed");
        wire.data = serde_json::to_value(error).ok();
        wire
    }

    pub fn decode<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        (self.code == -32000)
            .then(|| serde_json::from_value(self.data.clone()?).ok())
            .flatten()
    }

    pub fn disconnected() -> Self {
        Self::new(-32001, "Disconnected")
    }
    pub fn timeout() -> Self {
        Self::new(-32002, "Timeout")
    }
    pub fn busy() -> Self {
        Self::new(-32003, "Too many pending calls")
    }
    pub fn protocol() -> Self {
        Self::new(-32004, "Invalid protocol frame")
    }
    pub fn cancelled() -> Self {
        Self::new(-32800, "Cancelled")
    }
    pub fn invalid() -> Self {
        Self::new(-32602, "Invalid arguments or handle")
    }
    pub fn unknown() -> Self {
        Self::new(-32601, "Unknown method")
    }
}

const CANCEL: &str = "$/cancelRequest";

#[derive(PartialEq, Eq)]
pub(crate) enum Frame {
    Request {
        id: u64,
        method: String,
        params: Value,
    },
    Reply {
        id: u64,
        result: Result<Value, RpcError>,
    },
    Cancel {
        id: u64,
    },
}

// Explicit null is a result. Use a custom presence check rather than
// Option<Value>'s default decoder which loses that distinction.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    jsonrpc: String,
    #[serde(default, deserialize_with = "present")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    method: Option<String>,
    #[serde(default, deserialize_with = "present")]
    params: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    error: Option<RpcError>,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl Frame {
    pub(crate) fn read(input: &mut impl BufRead) -> Result<Option<Self>, RpcError> {
        let mut bytes = Vec::new();
        let count = input
            .take(MAX_FRAME as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| RpcError::disconnected())?;
        if count == 0 {
            return Ok(None);
        }
        if bytes.pop() != Some(b'\n') {
            return Err(RpcError::protocol());
        }
        if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return Err(RpcError::protocol());
        }
        let envelope: Envelope =
            serde_json::from_slice(&bytes).map_err(|_| RpcError::protocol())?;
        if envelope.jsonrpc != "2.0" {
            return Err(RpcError::protocol());
        }
        let frame = match (
            envelope.id,
            envelope.method,
            envelope.params,
            envelope.result,
            envelope.error,
        ) {
            (Some(id), Some(method), Some(params), None, None) => {
                Self::Request { id, method, params }
            }
            (Some(id), None, None, Some(value), None) => Self::Reply {
                id,
                result: Ok(value),
            },
            (Some(id), None, None, None, Some(error)) => Self::Reply {
                id,
                result: Err(error),
            },
            (None, Some(method), Some(params), None, None) if method == CANCEL => Self::Cancel {
                id: params
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or_else(RpcError::protocol)?,
            },
            _ => return Err(RpcError::protocol()),
        };
        frame.validate()?;
        Ok(Some(frame))
    }

    fn validate(&self) -> Result<u64, RpcError> {
        let id = match self {
            Self::Request { id, method, params } => {
                if method.is_empty() || method == CANCEL || !params.is_object() {
                    return Err(RpcError::protocol());
                }
                *id
            }
            Self::Reply { id, .. } | Self::Cancel { id } => *id,
        };
        if !(1..=MAX_ID).contains(&id) {
            return Err(RpcError::protocol());
        }
        Ok(id)
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>, RpcError> {
        self.validate()?;
        let mut bytes = Limited(Vec::new());
        serde_json::to_writer(&mut bytes, self).map_err(|_| RpcError::protocol())?;
        bytes.0.push(b'\n');
        Ok(bytes.0)
    }
}

impl Serialize for Frame {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut object = serializer.serialize_map(None)?;
        let id = match self {
            Self::Reply { id, .. } | Self::Request { id, .. } | Self::Cancel { id } => *id,
        };
        object.serialize_entry("jsonrpc", "2.0")?;
        if !matches!(self, Self::Cancel { .. }) {
            object.serialize_entry("id", &id)?;
        }
        match self {
            Self::Request { method, params, .. } => {
                object.serialize_entry("method", method)?;
                object.serialize_entry("params", params)?;
            }
            Self::Reply {
                result: Ok(value), ..
            } => object.serialize_entry("result", value)?,
            Self::Reply {
                result: Err(error), ..
            } => object.serialize_entry("error", error)?,
            Self::Cancel { .. } => {
                object.serialize_entry("method", CANCEL)?;
                object.serialize_entry("params", &serde_json::json!({"id": id}))?;
            }
        }
        object.end()
    }
}

struct Limited(Vec<u8>);
impl Write for Limited {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_FRAME - self.0.len() {
            return Err(io::Error::other("Module frame too large"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Drain diagnostic output independently of the wire. Even before the host
/// knows which secrets to redact, it is safe to report the total byte count.
pub fn drain_stderr(
    mut stderr: impl Read + Send + 'static,
) -> io::Result<JoinHandle<io::Result<u64>>> {
    thread::Builder::new()
        .name("module stderr".into())
        .spawn(move || io::copy(&mut stderr, &mut io::sink()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::BufReader;

    #[test]
    fn even_single_byte_reads_deliver_exactly_one_frame_at_a_time() {
        let examples = include_bytes!("../../../protocol/1.0/examples/requests.ndjson");
        let mut input = BufReader::with_capacity(1, &examples[..]);
        let mut count = 0;
        while let Some(frame) = Frame::read(&mut input).unwrap() {
            let bytes = frame.encode().unwrap();
            assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 1);
            let decoded = Frame::read(&mut &bytes[..]).unwrap();
            assert!(decoded == Some(frame));
            count += 1;
        }
        assert_eq!(count, examples.split_inclusive(|b| *b == b'\n').count());
    }

    #[test]
    fn malformed_envelopes_are_terminal_and_do_not_disclose_payloads() {
        for line in [
            r#"{"jsonrpc":"2.0","id":1,"id":2,"result":null}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":null,"result":null}"#,
            r#"{"jsonrpc":"2.0","id":0,"result":null}"#,
            r#"{"jsonrpc":"2.0","id":9007199254740992,"result":null}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"bad","params":[]}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"bad","params":{},"result":null}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":false,"extra":0}"#,
            r#"{"jsonrpc":"2.0","method":"$/cancelRequest","id":null,"params":{"id":1}}"#,
            r#"{"jsonrpc":"1.0","id":1,"result":null}"#,
            r#"["2.0",1,"method",{}]"#,
            r#"{"secret"#,
            "",
        ] {
            let bytes = format!("{line}\n");
            assert!(
                matches!(Frame::read(&mut bytes.as_bytes()), Err(e) if e == RpcError::protocol())
            );
        }
        assert!(Frame::read(&mut &b"\xff\n"[..]).is_err());
        assert!(Frame::read(&mut &b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":1}"[..]).is_err());
        let mut error = RpcError::new(-32603, "secret");
        error.data = Some(json!({"private":"secret"}));
        assert!(!format!("{error} {error:?}").contains("secret"));
        let drain = drain_stderr(io::Cursor::new(b"secret".to_vec())).unwrap();
        assert_eq!(drain.join().unwrap().unwrap(), 6);
    }

    #[test]
    fn both_directions_limit_frame_bytes_before_finishing_the_line() {
        let oversized = Frame::Reply {
            id: 1,
            result: Ok(Value::String("x".repeat(MAX_FRAME))),
        };
        assert_eq!(oversized.encode(), Err(RpcError::protocol()));
        let bytes = vec![b'x'; MAX_FRAME + 20];
        let mut reader = &bytes[..];
        assert!(Frame::read(&mut reader).is_err());
        assert_eq!(reader.len(), 19);
    }
}
