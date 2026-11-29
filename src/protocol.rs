//! Wire protocol shared by agent (Rust), CLI (Rust) and GUI (Swift via Codable).
//!
//! JSON-RPC-style frames over NDJSON: one JSON object per `\n`-terminated
//! line.  The types here are transport-agnostic; see [`StreamTransport`] and
//! the docs in `docs/protocol.md` (authoritative copy for the Swift client).

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};

/// Request frame: `{"id":1,"method":"EngineStart"}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: Method,
    /// Reserved for future extra parameters; omitted/null on the wire today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

impl Request {
    pub fn new(id: u64, method: Method) -> Self {
        Self {
            id,
            method,
            params: None,
        }
    }
}

/// RPC methods.  Serialization is serde's default externally-tagged form:
/// unit variants become a plain string (`"EngineStart"`), data variants an
/// object (`{"Hello":{"version":"1.0"}}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Method {
    /// First frame any client must send; negotiates the protocol version.
    Hello {
        version: String,
    },
    EngineStart,
    EngineStop,
    EngineStatus,
    ConfigGet,
    ConfigSave {
        json: serde_json::Value,
    },
    ConfigReload,
    LogTail {
        follow: bool,
    },
    TccStatus,
    TccTriggerPrompt {
        which: String,
    },
    DeviceDiscover {
        selector: DiscoverySelector,
        index: u32,
    },
    TrustList,
    TrustPin {
        device_id: String,
        lease_token: String,
    },
    TrustBlock {
        device_id: String,
        lease_token: String,
    },
}

/// Response frame: exactly one of `result` / `error` is set.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Response {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl<'de> Deserialize<'de> for Response {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| serde::de::Error::custom("response must be an object"))?;
        let has_result = object.contains_key("result");
        let has_error = object.contains_key("error");
        if has_result == has_error {
            return Err(serde::de::Error::custom(
                "response must contain exactly one of result or error",
            ));
        }
        let id = object
            .get("id")
            .cloned()
            .ok_or_else(|| serde::de::Error::custom("response missing id"))
            .and_then(|id| serde_json::from_value(id).map_err(serde::de::Error::custom))?;
        let result = has_result.then(|| object.get("result").cloned().unwrap());
        let error = has_error
            .then(|| object.get("error").cloned().unwrap())
            .map(|error| serde_json::from_value(error).map_err(serde::de::Error::custom))
            .transpose()?;
        Ok(Self { id, result, error })
    }
}

impl Response {
    pub fn ok(id: u64, result: serde_json::Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, code: i64, msg: impl Into<String>) -> Self {
        Self {
            id,
            result: None,
            error: Some(RpcError {
                code,
                msg: msg.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub msg: String,
}

/// Unsolicited push frame: `{"event":"LogLine","payload":{...}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub event: Event,
    /// Event-specific data; shapes documented in `docs/protocol.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

impl Notification {
    pub fn new(event: Event, payload: Option<serde_json::Value>) -> Self {
        Self { event, payload }
    }
}

/// Push events.  Unit enum: the per-event data lives in
/// [`Notification::payload`] so the frame shape stays Swift-friendly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    EngineStateChanged,
    DeviceAttached,
    DeviceSeized,
    DeviceRejected,
    TccDenied,
    ConfigReloaded,
    TrustPinRequest,
    LogLine,
}

/// Any frame on the wire.  Untagged: variants are told apart by shape
/// (`method` => Request, `event` => Notification, else `id` => Response).
/// Order below is significant — a Request/Notification must be tried before
/// the lenient Response arm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Frame {
    Request(Request),
    Notification(Notification),
    Response(Response),
}

/// Serialize a message to a single NDJSON line (no trailing newline).
pub fn encode<T: Serialize>(msg: &T) -> Result<String, serde_json::Error> {
    serde_json::to_string(msg)
}

/// Deserialize a line, tolerating blank/whitespace-only lines (`Ok(None)`).
pub fn decode<T: DeserializeOwned>(line: &str) -> Result<Option<T>, serde_json::Error> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(line)?))
}

/// Byte-level line framing over an unreliable-to-type stream (socket, pipe).
/// Future Windows named-pipe transports implement this same trait.
pub trait StreamTransport {
    /// Write one NDJSON line; appends the `\n` terminator.
    fn send_line(&mut self, line: &str) -> io::Result<()>;
    /// Read the next non-blank line (terminator stripped), blank lines
    /// skipped.  `Ok(None)` means end of stream.
    fn read_line(&mut self) -> io::Result<Option<String>>;
}

/// Encode `msg` and push it through a transport in one step.
pub fn write_message<T: Serialize>(t: &mut impl StreamTransport, msg: &T) -> io::Result<()> {
    let line = encode(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    t.send_line(&line)
}

/// Read the next frame of `T`, skipping blank lines, `Ok(None)` on EOF.
pub fn read_message<T: DeserializeOwned>(t: &mut impl StreamTransport) -> io::Result<Option<T>> {
    loop {
        match t.read_line()? {
            None => return Ok(None),
            Some(line) => {
                if let Some(msg) =
                    decode::<T>(&line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
                {
                    return Ok(Some(msg));
                }
            }
        }
    }
}

/// [`StreamTransport`] over a Windows named pipe (byte mode), with newline
/// buffering identical to [`UnixLineTransport`]. Used both by the agent's
/// pipe server (one instance handle per client) and by CLI/GUI clients
/// (`connect`). Frame bound: [`MAX_NDJSON_FRAME_LENGTH`].
#[cfg(windows)]
pub struct PipeLineTransport {
    handle: crate::backend::windows::ffi::HANDLE,
    buf: Vec<u8>,
    pos: usize,
}

#[cfg(windows)]
impl PipeLineTransport {
    /// Wrap an already-connected server-side pipe instance handle.
    pub fn from_handle(handle: crate::backend::windows::ffi::HANDLE) -> Self {
        Self {
            handle,
            buf: Vec::new(),
            pos: 0,
        }
    }

    /// Client: open the agent pipe (`\\.\pipe\…`) for read/write.
    pub fn connect(pipe_name: &str) -> io::Result<Self> {
        use crate::backend::windows::ffi;
        let wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
        let h = unsafe {
            ffi::CreateFileW(
                wide.as_ptr(),
                ffi::GENERIC_READ | ffi::GENERIC_WRITE,
                0,
                std::ptr::null_mut(),
                ffi::OPEN_EXISTING,
                ffi::FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h.is_null() || h == ffi::INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self::from_handle(h))
    }

    /// Duplicate the underlying handle (reader/writer split per connection).
    pub fn duplicate(&self) -> io::Result<Self> {
        use crate::backend::windows::ffi;
        let mut out: ffi::HANDLE = std::ptr::null_mut();
        let ok = unsafe {
            ffi::DuplicateHandle(
                ffi::GetCurrentProcess(),
                self.handle,
                ffi::GetCurrentProcess(),
                &mut out,
                0,
                0,
                ffi::DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self::from_handle(out))
    }

    /// Read more bytes from the pipe into the internal buffer.
    /// `Ok(false)` = orderly EOF (client disconnected).
    fn fill(&mut self) -> io::Result<bool> {
        use crate::backend::windows::ffi;
        let mut chunk = [0u8; 4096];
        let mut read: ffi::DWORD = 0;
        let ok = unsafe {
            ffi::ReadFile(
                self.handle,
                chunk.as_mut_ptr() as *mut std::ffi::c_void,
                chunk.len() as ffi::DWORD,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = unsafe { ffi::GetLastError() };
            if err == ffi::ERROR_BROKEN_PIPE || err == ffi::ERROR_NO_DATA {
                return Ok(false);
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        if read == 0 {
            return Ok(false);
        }
        self.buf.extend_from_slice(&chunk[..read as usize]);
        Ok(true)
    }
}

#[cfg(windows)]
impl StreamTransport for PipeLineTransport {
    fn send_line(&mut self, line: &str) -> io::Result<()> {
        use crate::backend::windows::ffi;
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        let mut written: ffi::DWORD = 0;
        let ok = unsafe {
            ffi::WriteFile(
                self.handle,
                bytes.as_ptr() as *const std::ffi::c_void,
                bytes.len() as ffi::DWORD,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if written as usize != bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short write on named pipe",
            ));
        }
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        loop {
            // Consume the buffered prefix first.
            if self.pos < self.buf.len() {
                if let Some(nl) = self.buf[self.pos..].iter().position(|&b| b == b'\n') {
                    let end = self.pos + nl;
                    let raw = String::from_utf8_lossy(&self.buf[self.pos..end]);
                    self.pos = end + 1;
                    let trimmed = raw.trim_end_matches(['\n', '\r']);
                    if trimmed.trim().is_empty() {
                        continue;
                    }
                    return Ok(Some(trimmed.to_string()));
                }
                if self.buf.len() - self.pos > MAX_NDJSON_FRAME_LENGTH {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "NDJSON frame exceeds maximum length",
                    ));
                }
            }
            // Compact and refill.
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            if self.buf.len() > MAX_NDJSON_FRAME_LENGTH {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "NDJSON frame exceeds maximum length",
                ));
            }
            if !self.fill()? {
                if self.pos < self.buf.len() {
                    // Final unterminated line: deliver it if non-blank.
                    let raw = String::from_utf8_lossy(&self.buf[self.pos..]);
                    let trimmed = raw.trim_end_matches(['\n', '\r']);
                    self.pos = self.buf.len();
                    if trimmed.trim().is_empty() {
                        return Ok(None);
                    }
                    return Ok(Some(trimmed.to_string()));
                }
                return Ok(None);
            }
        }
    }
}

// A pipe HANDLE is a process-wide kernel object reference; moving the
// transport between the reader and writer threads of one connection is safe.
#[cfg(windows)]
unsafe impl Send for PipeLineTransport {}

#[cfg(windows)]
impl Drop for PipeLineTransport {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { crate::backend::windows::ffi::CloseHandle(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// [`StreamTransport`] over a connected `UnixStream` with newline buffering.
#[cfg(unix)]
pub struct UnixLineTransport {
    reader: std::io::BufReader<std::os::unix::net::UnixStream>,
    writer: std::os::unix::net::UnixStream,
}

/// Maximum number of bytes allowed in one NDJSON frame, excluding `\n`.
///
/// The limit is enforced while reading, including for frames that never send
/// a newline, so both agent and CLI readers have a bounded allocation.
pub const MAX_NDJSON_FRAME_LENGTH: usize = 64 * 1024;
pub const MAX_RPC_CONNECTIONS: usize = 32;
pub const RPC_OUTBOUND_QUEUE_CAPACITY: usize = 64;
pub const RPC_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
pub const RPC_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5 * 60);
pub const RPC_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
pub const NDJSON_PROTOCOL: &str = "1.0";
pub const METHOD_DEVICE_DISCOVER: &str = "DeviceDiscover";
pub const MAX_DISCOVERY_RESULTS: usize = 8;
pub const MAX_DISCOVERY_STRING: usize = 256;
pub const MAX_DISCOVERY_INDEX: u32 = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverySelector {
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
}

impl DiscoverySelector {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.vid == 0 || self.pid == 0 || self.usage_page == 0 || self.usage == 0 {
            Err("selector fields must be nonzero")
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceDiscoverRequest {
    pub selector: DiscoverySelector,
    pub index: u32,
}

impl DeviceDiscoverRequest {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.selector.validate()?;
        if self.index > MAX_DISCOVERY_INDEX {
            Err("discovery index out of range")
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub location: u32,
    pub product: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Windows only: SetupAPI container id of the physical device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    /// Windows only: RawInput interface path being pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_id: Option<String>,
}

impl DeviceIdentity {
    pub fn validate(&self) -> Result<(), &'static str> {
        let hex = self
            .device_id
            .strip_prefix("0x")
            .ok_or("device_id is not canonical")?;
        if hex.len() != 8
            || !hex
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
        {
            return Err("device_id is not canonical");
        }
        if self.product.is_empty()
            || self.product.len() > MAX_DISCOVERY_STRING
            || self
                .serial
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > MAX_DISCOVERY_STRING)
        {
            return Err("identity string out of range");
        }
        if self.vid == 0 || self.pid == 0 || self.usage_page == 0 || self.usage == 0 {
            return Err("identity fields must be nonzero");
        }
        if self.location == 0 || self.device_id != format!("0x{:08X}", self.location) {
            return Err("identity location is not canonical");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceDiscoverResult {
    pub status: DeviceDiscoverStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identities: Vec<DeviceIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceDiscoverStatus {
    Complete,
    Error,
    Timeout,
}

impl DeviceDiscoverResult {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self.status {
            DeviceDiscoverStatus::Complete => {
                if self.discovery_id.is_none()
                    || self.lease_token.is_none()
                    || self.expires_in_ms.is_none()
                {
                    return Err("complete discovery requires lease metadata");
                }
                if self.identities.is_empty() {
                    return Err("complete discovery requires identities");
                }
                for identity in &self.identities {
                    identity.validate()?;
                }
                if self.error.is_some() {
                    return Err("complete discovery cannot contain error");
                }
            }
            DeviceDiscoverStatus::Error | DeviceDiscoverStatus::Timeout => {
                if !self.identities.is_empty() {
                    return Err("failed discovery cannot contain identity");
                }
                let error = self
                    .error
                    .as_ref()
                    .ok_or("failed discovery requires error")?;
                if error.is_empty() || error.len() > MAX_DISCOVERY_STRING {
                    return Err("discovery error out of range");
                }
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
impl UnixLineTransport {
    pub fn new(stream: std::os::unix::net::UnixStream) -> io::Result<Self> {
        let writer = stream.try_clone()?;
        Ok(Self {
            reader: std::io::BufReader::new(stream),
            writer,
        })
    }

    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.reader.get_ref().set_read_timeout(timeout)
    }

    /// Clear read/write timeouts on the shared socket description (used
    /// after the bounded handshake, before the blocking reader loop).
    pub fn clear_timeouts(&self) -> io::Result<()> {
        self.reader.get_ref().set_read_timeout(None)?;
        self.writer.set_write_timeout(None)
    }
}

#[cfg(unix)]
impl StreamTransport for UnixLineTransport {
    fn send_line(&mut self, line: &str) -> io::Result<()> {
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut line = Vec::new();

        loop {
            let chunk = self.reader.fill_buf()?;
            if chunk.is_empty() {
                if line.is_empty() {
                    return Ok(None);
                }

                let raw = String::from_utf8_lossy(&line);
                let trimmed = raw.trim_end_matches(['\n', '\r']);
                if trimmed.trim().is_empty() {
                    line.clear();
                    continue;
                }
                return Ok(Some(trimmed.to_string()));
            }

            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let content_len = newline.unwrap_or(chunk.len());
            if line.len() + content_len > MAX_NDJSON_FRAME_LENGTH {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "NDJSON frame exceeds maximum length",
                ));
            }

            line.extend_from_slice(&chunk[..content_len]);
            let consumed = newline.map_or(chunk.len(), |index| index + 1);
            self.reader.consume(consumed);

            if newline.is_none() {
                continue;
            }

            let raw = String::from_utf8_lossy(&line);
            let trimmed = raw.trim_end_matches(['\n', '\r']);
            if trimmed.trim().is_empty() {
                line.clear();
                continue;
            }
            return Ok(Some(trimmed.to_string()));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn protocol_consts_are_stable() {
        // Wire-format constants: NDJSON_PROTOCOL is the single source of
        // truth for the agent's PROTOCOL_VERSION; MAX_DISCOVERY_RESULTS is
        // re-exported by xpc_schema.
        assert_eq!(NDJSON_PROTOCOL, "1.0");
        assert_eq!(MAX_DISCOVERY_RESULTS, 8);
        assert_eq!(crate::agent::PROTOCOL_VERSION, NDJSON_PROTOCOL);
    }

    #[test]
    fn request_roundtrip() {
        let plain = Request::new(7, Method::EngineStart);
        let line = encode(&plain).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(line, r#"{"id":7,"method":"EngineStart"}"#);
        assert_eq!(decode::<Request>(&line).unwrap(), Some(plain));

        let with_data = Request::new(
            1,
            Method::Hello {
                version: "1.0".into(),
            },
        );
        let line = encode(&with_data).unwrap();
        assert_eq!(line, r#"{"id":1,"method":{"Hello":{"version":"1.0"}}}"#);
        assert_eq!(decode::<Request>(&line).unwrap(), Some(with_data));
    }

    #[test]
    fn response_roundtrip_and_payload_shaped_methods() {
        let ok = Response::ok(3, serde_json::json!({"state": "running"}));
        assert!(encode(&ok).unwrap().contains(r#""result""#));
        assert_eq!(decode::<Response>(&encode(&ok).unwrap()).unwrap(), Some(ok));

        let e = Response::err(4, 2, "engine stopped");
        assert_eq!(decode::<Response>(&encode(&e).unwrap()).unwrap(), Some(e));

        let req = Request::new(
            9,
            Method::ConfigSave {
                json: serde_json::json!({"a": 1}),
            },
        );
        assert_eq!(
            decode::<Request>(&encode(&req).unwrap()).unwrap(),
            Some(req)
        );
        let req = Request::new(10, Method::LogTail { follow: true });
        assert_eq!(
            decode::<Request>(&encode(&req).unwrap()).unwrap(),
            Some(req)
        );
        let req = Request::new(
            11,
            Method::TrustPin {
                device_id: "dead:beef".into(),
                lease_token: "0x00".into(),
            },
        );
        assert_eq!(
            decode::<Request>(&encode(&req).unwrap()).unwrap(),
            Some(req)
        );
    }

    #[test]
    fn response_requires_exactly_one_variant_and_preserves_null_result() {
        let response: Response = decode(r#"{"id":1,"result":null}"#).unwrap().unwrap();
        assert_eq!(response.result, Some(serde_json::Value::Null));
        for line in [
            r#"{"id":1,"result":null,"error":{"code":1,"msg":"x"}}"#,
            r#"{"id":1}"#,
        ] {
            assert!(decode::<Response>(line).is_err());
        }
    }

    #[test]
    fn notification_roundtrip_and_blank_line_tolerance() {
        let n = Notification::new(
            Event::LogLine,
            Some(serde_json::json!({"level": "info", "line": "hello"})),
        );
        assert_eq!(
            decode::<Notification>(&encode(&n).unwrap()).unwrap(),
            Some(n)
        );
        assert_eq!(decode::<Notification>("").unwrap(), None::<Notification>);
        assert_eq!(
            decode::<Notification>("   \n").unwrap(),
            None::<Notification>
        );
    }

    #[test]
    fn frame_demultiplexes_by_shape() {
        let req: Frame = decode(&encode(&Request::new(1, Method::EngineStatus)).unwrap())
            .unwrap()
            .unwrap();
        assert!(matches!(req, Frame::Request(_)));
        let res: Frame = decode(&encode(&Response::ok(1, serde_json::Value::Null)).unwrap())
            .unwrap()
            .unwrap();
        assert!(matches!(res, Frame::Response(_)));
        let not: Frame = decode(&encode(&Notification::new(Event::TccDenied, None)).unwrap())
            .unwrap()
            .unwrap();
        assert!(matches!(not, Frame::Notification(_)));
    }

    #[test]
    fn unix_stream_framing_roundtrip() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut tx = UnixLineTransport::new(a).unwrap();
        let mut rx = UnixLineTransport::new(b).unwrap();

        write_message(&mut tx, &Request::new(42, Method::EngineStop)).unwrap();
        write_message(&mut tx, &Notification::new(Event::ConfigReloaded, None)).unwrap();
        tx.send_line("").unwrap(); // blank line must be skipped by the reader
        write_message(&mut tx, &Response::ok(42, serde_json::json!({"ok": true}))).unwrap();

        let frame: Frame = read_message(&mut rx).unwrap().unwrap();
        assert_eq!(frame, Frame::Request(Request::new(42, Method::EngineStop)));
        let frame: Frame = read_message(&mut rx).unwrap().unwrap();
        assert_eq!(
            frame,
            Frame::Notification(Notification::new(Event::ConfigReloaded, None))
        );
        let frame: Frame = read_message(&mut rx).unwrap().unwrap();
        assert_eq!(
            frame,
            Frame::Response(Response::ok(42, serde_json::json!({"ok": true})))
        );

        drop(tx);
        assert_eq!(read_message::<Frame>(&mut rx).unwrap(), None); // EOF
    }

    /// EOF framing + error mapping of the transport helpers: a final line
    /// without a trailing newline must still be delivered exactly once, and
    /// a non-JSON line must surface as InvalidData (not a silent skip).
    #[test]
    fn trailing_newline_less_frame_is_delivered_once_and_garbage_errors() {
        use std::io::Write;

        // (a) peer writes one JSON line WITHOUT "\n" then closes.
        let (sock, mut peer) = UnixStream::pair().unwrap();
        let mut t = UnixLineTransport::new(sock).unwrap();
        let line = encode(&Request::new(5, Method::TccStatus)).unwrap();
        peer.write_all(line.as_bytes()).unwrap(); // deliberately unterminated
        drop(peer);
        let msg = read_message::<Frame>(&mut t).unwrap().unwrap();
        assert_eq!(msg, Frame::Request(Request::new(5, Method::TccStatus)));
        assert_eq!(read_message::<Frame>(&mut t).unwrap(), None);

        // (b) garbage line → InvalidData out of read_message.
        let (sock, mut peer) = UnixStream::pair().unwrap();
        let mut t = UnixLineTransport::new(sock).unwrap();
        peer.write_all(b"{not json\n").unwrap();
        drop(peer);
        let err = read_message::<Frame>(&mut t).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn unix_stream_accepts_frame_at_limit_and_rejects_limit_plus_one() {
        use std::io::Write;
        use std::thread;

        for suffix in [b"\n".as_slice(), b"".as_slice()] {
            let (sock, peer) = UnixStream::pair().unwrap();
            let mut t = UnixLineTransport::new(sock).unwrap();
            let line = "x".repeat(MAX_NDJSON_FRAME_LENGTH);
            let writer = thread::spawn(move || {
                let mut peer = peer;
                peer.write_all(line.as_bytes()).unwrap();
                peer.write_all(suffix).unwrap();
            });
            assert_eq!(
                t.read_line().unwrap().unwrap().len(),
                MAX_NDJSON_FRAME_LENGTH
            );
            writer.join().unwrap();
        }

        let (sock, peer) = UnixStream::pair().unwrap();
        let mut t = UnixLineTransport::new(sock).unwrap();
        let writer = thread::spawn(move || {
            let mut peer = peer;
            peer.write_all("x".repeat(MAX_NDJSON_FRAME_LENGTH + 1).as_bytes())
                .unwrap();
            peer.write_all(b"\n").unwrap();
        });
        assert_eq!(
            t.read_line().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        writer.join().unwrap();
    }

    #[test]
    fn unix_stream_rejects_oversized_newline_free_stream() {
        use std::io::Write;
        use std::thread;

        let (sock, peer) = UnixStream::pair().unwrap();
        let mut t = UnixLineTransport::new(sock).unwrap();
        let writer = thread::spawn(move || {
            let mut peer = peer;
            peer.write_all(b"x".repeat(MAX_NDJSON_FRAME_LENGTH + 1).as_slice())
                .unwrap();
        });

        assert_eq!(
            t.read_line().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        writer.join().unwrap();
    }

    #[test]
    fn unix_stream_handles_fragmented_multiple_frames_blank_lines_and_eof() {
        use std::io::Write;

        let (sock, mut peer) = UnixStream::pair().unwrap();
        let mut t = UnixLineTransport::new(sock).unwrap();
        peer.write_all(b"  \n{").unwrap();
        peer.write_all(b"one}\n\n{").unwrap();
        peer.write_all(b"two}").unwrap();
        drop(peer);

        assert_eq!(t.read_line().unwrap().as_deref(), Some("{one}"));
        assert_eq!(t.read_line().unwrap().as_deref(), Some("{two}"));
        assert_eq!(t.read_line().unwrap(), None);
    }
}
