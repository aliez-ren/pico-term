//! Rex control (`rex.control.v1`) and terminal data (`rex.data.terminal.v1`)
//! wire protocol codecs, `#![no_std]` + `alloc`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CONTROL_PATH: &str = "/api/control";
pub const CONTROL_SUBPROTOCOL: &str = "rex.control.v1";

pub const DATA_PATH: &str = "/api/data";
pub const DATA_SUBPROTOCOL: &str = "rex.data.terminal.v1";

pub const TERMINAL_CREATOR: &str = "com.superlogical.terminal";
pub const TERMINAL_SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";
pub const TERMINAL_DATA_REF: &str = "terminal";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    Json,
    InvalidTicket,
    Rejected(u8),
    InvalidWelcome,
}

#[derive(Serialize)]
struct ControlHello<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    api_revision: u32,
    api_min_revision: u32,
    client: ControlClientInfo<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reconnect_token: Option<&'a str>,
}

#[derive(Serialize)]
struct ControlClientInfo<'a> {
    kind: &'static str,
    platform: &'a str,
    name: &'a str,
    version: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
}

#[derive(Serialize)]
struct ControlRequest<'a, P> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'a str,
    method: &'a str,
    payload: &'a P,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ControlWelcome {
    pub protocol: String,
    pub limits: ControlLimits,
    #[serde(default)]
    pub api_revision: u32,
    #[serde(default)]
    pub client: Option<WelcomeClient>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ControlLimits {
    pub max_message_bytes: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WelcomeClient {
    pub id: String,
    pub reconnect_token: String,
    #[serde(default)]
    pub resumed: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WireError {
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub status: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlIncoming {
    Welcome(ControlWelcome),
    Response {
        id: String,
        #[serde(default)]
        seq: u64,
        #[serde(default)]
        payload: Option<Value>,
        #[serde(default)]
        error: Option<WireError>,
    },
    Event {
        seq: u64,
        payload: Value,
    },
    #[serde(other)]
    Unknown,
}

/// Encodes the initial `rex.control.v1` HELLO frame.
pub fn encode_control_hello(
    platform: &str,
    label: Option<&str>,
    reconnect_token: Option<&str>,
) -> String {
    let msg = ControlHello {
        kind: "hello",
        api_revision: 31,
        api_min_revision: 0,
        client: ControlClientInfo {
            kind: "app",
            platform,
            name: "pico-rex",
            version: env!("CARGO_PKG_VERSION"),
            label,
        },
        reconnect_token,
    };
    serde_json::to_string(&msg).expect("hello serialization cannot fail")
}

/// Encodes a `rex.control.v1` JSON RPC request frame.
pub fn encode_control_request<P: Serialize>(
    id: u64,
    method: &str,
    payload: &P,
) -> Result<(String, String), ProtocolError> {
    let id_str = format!("{id}");
    let req = ControlRequest {
        kind: "request",
        id: &id_str,
        method,
        payload,
    };
    let text = serde_json::to_string(&req).map_err(|_| ProtocolError::Json)?;
    Ok((id_str, text))
}

pub fn decode_control_incoming(text: &str) -> Result<ControlIncoming, ProtocolError> {
    serde_json::from_str(text).map_err(|_| ProtocolError::Json)
}

#[derive(Serialize)]
pub struct BootstrapPayload<'a> {
    pub event_scope: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach_session_ids: Option<Vec<&'a str>>,
}

#[derive(Serialize)]
pub struct EmptyPayload {}

#[derive(Serialize)]
pub struct SessionAttachPayload<'a> {
    pub session_id: &'a str,
}

#[derive(Serialize)]
pub struct SessionOwnBlockPayload<'a> {
    pub session_id: &'a str,
    pub block_ids: [&'a str; 1],
    pub mode: &'a str,
}

#[derive(Serialize)]
pub struct SessionDisownBlockPayload<'a> {
    pub session_id: &'a str,
    pub block_ids: [&'a str; 1],
}

#[derive(Serialize)]
pub struct BlockSpec<'a> {
    pub flavor: &'a str,
}

#[derive(Serialize)]
pub struct LayoutNodeSpec<'a> {
    pub block: BlockSpec<'a>,
}

#[derive(Serialize)]
pub struct InitialWindowSpec<'a> {
    pub layout: LayoutNodeSpec<'a>,
}

#[derive(Serialize)]
pub struct SessionCreatePayload<'a> {
    pub initial_windows: [InitialWindowSpec<'a>; 1],
}

pub fn session_create_shell_payload() -> SessionCreatePayload<'static> {
    SessionCreatePayload {
        initial_windows: [InitialWindowSpec {
            layout: LayoutNodeSpec {
                block: BlockSpec {
                    flavor: TERMINAL_SHELL_FLAVOR,
                },
            },
        }],
    }
}

#[derive(Serialize)]
pub struct DataConnectPayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub data_ref_id: &'a str,
    pub subprotocol: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DataConnectResponse {
    pub ticket: String,
    pub expires_in_ms: u32,
}

#[derive(Serialize)]
pub struct TerminalWritePayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: TerminalWriteArgs<'a>,
}

#[derive(Serialize)]
pub struct TerminalWriteArgs<'a> {
    pub data: &'a str,
}

#[derive(Serialize)]
pub struct TerminalResizePayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: TerminalResizeArgs,
}

#[derive(Serialize)]
pub struct TerminalResizeArgs {
    pub columns: u16,
    pub rows: u16,
    pub cell_width_px: u16,
    pub cell_height_px: u16,
}

/// Flattened pane item shown in the PicoCalc session/pane picker UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneEntry {
    pub session_id: String,
    pub session_label: String,
    pub window_id: String,
    pub window_label: String,
    pub block_id: String,
    pub creator_name: String,
    pub title: String,
    pub focused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: String,
    pub label: String,
}

/// Parses `session.list` response (`{"sessions": [...]}`) into session summaries.
pub fn parse_session_list(value: &Value) -> Vec<SessionSummary> {
    let mut sessions = Vec::new();
    if let Some(arr) = value.get("sessions").and_then(|v| v.as_array()) {
        for s in arr {
            if let (Some(id), Some(label)) = (
                s.get("session_id").and_then(|v| v.as_str()),
                s.get("label").and_then(|v| v.as_str()),
            ) {
                sessions.push(SessionSummary {
                    session_id: id.to_string(),
                    label: label.to_string(),
                });
            }
        }
    }
    sessions
}

/// Parses `session.bootstrap` response into session summaries and initial terminal panes.
pub fn parse_bootstrap_response(value: &Value) -> (Vec<SessionSummary>, Vec<PaneEntry>) {
    let mut sessions = Vec::new();
    if let Some(arr) = value
        .get("attach_all")
        .and_then(|v| v.get("sessions"))
        .and_then(|v| v.as_array())
    {
        for s in arr {
            if let (Some(id), Some(label)) = (
                s.get("session_id").and_then(|v| v.as_str()),
                s.get("label").and_then(|v| v.as_str()),
            ) {
                sessions.push(SessionSummary {
                    session_id: id.to_string(),
                    label: label.to_string(),
                });
            }
        }
    }

    let mut panes = Vec::new();
    if let Some(view) = value.get("selected_session").and_then(|v| v.get("view")) {
        extract_panes_from_view(view, &mut panes);
    }
    if let Some(attached) = value.get("attached_sessions").and_then(|v| v.as_array()) {
        for item in attached {
            if let Some(view) = item.get("view") {
                extract_panes_from_view(view, &mut panes);
            }
        }
    }

    (sessions, panes)
}

/// Extracts all terminal blocks from a `session.view` or `session.attach` (`{"view": ...}`) JSON object.
pub fn extract_panes_from_view(value: &Value, out: &mut Vec<PaneEntry>) {
    let view = value.get("view").unwrap_or(value);
    let session_id = view
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let session_label = view
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or(session_id);
    let Some(windows) = view.get("windows").and_then(|v| v.as_array()) else {
        return;
    };

    for win in windows {
        let window_id = win
            .get("window_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let window_label = win
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or(window_id);
        let focused_block_id = win.get("focused_block_id").and_then(|v| v.as_str());

        let Some(layers) = win.get("layers").and_then(|v| v.as_array()) else {
            continue;
        };
        for layer in layers {
            let Some(blocks) = layer.get("blocks").and_then(|v| v.as_array()) else {
                continue;
            };
            for block in blocks {
                let creator_name = block
                    .get("creator_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if creator_name != TERMINAL_CREATOR {
                    continue;
                }
                let Some(block_id) = block.get("block_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let title = block
                    .get("title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        block
                            .get("label")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or(window_label);
                out.push(PaneEntry {
                    session_id: session_id.to_string(),
                    session_label: session_label.to_string(),
                    window_id: window_id.to_string(),
                    window_label: window_label.to_string(),
                    block_id: block_id.to_string(),
                    creator_name: creator_name.to_string(),
                    title: title.to_string(),
                    focused: focused_block_id == Some(block_id),
                });
            }
        }
    }
}

/// Binary WELCOME decoded from `/api/data` (`rex.data.terminal.v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataWelcome {
    pub token: [u8; 16],
    pub retention_ms: u32,
    pub nonce: u64,
}

/// Encodes the 17-byte `/api/data` HELLO frame (`[0x01, ticket[16]]`).
pub fn encode_data_hello(ticket_b64url: &str) -> Result<[u8; 17], ProtocolError> {
    let decoded = URL_SAFE_NO_PAD
        .decode(ticket_b64url)
        .map_err(|_| ProtocolError::InvalidTicket)?;
    if decoded.len() != 16 {
        return Err(ProtocolError::InvalidTicket);
    }
    let mut out = [0u8; 17];
    out[0] = 0x01;
    out[1..17].copy_from_slice(&decoded);
    Ok(out)
}

/// Encodes the 25-byte `/api/data` RESUME frame (`[0x02, token[16], offset: u64le]`).
pub fn encode_data_resume(token: &[u8; 16], offset: u64) -> [u8; 25] {
    let mut out = [0u8; 25];
    out[0] = 0x02;
    out[1..17].copy_from_slice(token);
    out[17..25].copy_from_slice(&offset.to_le_bytes());
    out
}

/// Decodes the 32-byte `/api/data` WELCOME (or REJECT `0x82`) frame.
pub fn decode_data_welcome(bytes: &[u8]) -> Result<DataWelcome, ProtocolError> {
    if bytes.first() == Some(&0x82) {
        return Err(ProtocolError::Rejected(*bytes.get(1).unwrap_or(&0)));
    }
    if bytes.len() != 32 || bytes[0] != 0x81 {
        return Err(ProtocolError::InvalidWelcome);
    }
    let mut token = [0u8; 16];
    token.copy_from_slice(&bytes[1..17]);
    let retention_ms = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let nonce = u64::from_le_bytes([
        bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
    ]);
    if nonce == 0 {
        return Err(ProtocolError::InvalidWelcome);
    }
    Ok(DataWelcome {
        token,
        retention_ms,
        nonce,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_hello_and_welcome_roundtrip() {
        let ticket = URL_SAFE_NO_PAD.encode([0xABu8; 16]);
        let hello = encode_data_hello(&ticket).unwrap();
        assert_eq!(hello[0], 0x01);
        assert_eq!(&hello[1..], &[0xABu8; 16]);

        let mut raw_welcome = [0u8; 32];
        raw_welcome[0] = 0x81;
        raw_welcome[1..17].copy_from_slice(&[0x11u8; 16]);
        raw_welcome[20..24].copy_from_slice(&60_000u32.to_le_bytes());
        raw_welcome[24..32].copy_from_slice(&42u64.to_le_bytes());
        let w = decode_data_welcome(&raw_welcome).unwrap();
        assert_eq!(w.token, [0x11u8; 16]);
        assert_eq!(w.retention_ms, 60_000);
        assert_eq!(w.nonce, 42);
    }

    #[test]
    fn control_hello_is_compact() {
        let h = encode_control_hello("other", Some("picocalc"), None);
        assert!(h.len() < 512);
        assert!(h.contains("\"type\":\"hello\""));
    }
}
