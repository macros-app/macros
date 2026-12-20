//! Macros adapter over the standalone [`mux_protocol`] wire protocol crate.
//!
//! Re-exports the entire [`mux_protocol`] API and bridges [`EncodedWsFrame`] to
//! [`tungstenite::Message`] for the host WebSocket server.

pub use mux_protocol::*;

/// Encode a [`ServerMsg`] into a [`tungstenite::Message`] (text JSON or
/// `BIN_TAG_DEFLATE_JSON` binary frame when `allow_deflate` is enabled and the
/// serialized payload exceeds [`COMPRESS_THRESHOLD_BYTES`]).
pub fn encode_server_ws_message(
    msg: &ServerMsg,
    allow_deflate: bool,
) -> Result<tungstenite::Message, String> {
    match encode_server_frame(msg, allow_deflate)? {
        EncodedWsFrame::Text(json) => Ok(tungstenite::Message::Text(json.into())),
        EncodedWsFrame::Binary(bin) => Ok(tungstenite::Message::Binary(bin.into())),
    }
}
