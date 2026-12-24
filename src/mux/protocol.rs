//! Macros adapter over the standalone [`mux_protocol`] wire protocol crate.
//!
//! Re-exports the entire [`mux_protocol`] API and bridges [`EncodedWsFrame`] to
//! [`crate::net::ws::Message`] for the host WebSocket server.

pub use mux_protocol::*;

/// Encode a [`ServerMsg`] into a [`crate::net::ws::Message`] (text JSON or
/// `BIN_TAG_DEFLATE_JSON` binary frame when `allow_deflate` is enabled and the
/// serialized payload exceeds [`COMPRESS_THRESHOLD_BYTES`]).
pub fn encode_server_ws_message(
    msg: &ServerMsg,
    allow_deflate: bool,
) -> Result<crate::net::ws::Message, String> {
    match encode_server_frame(msg, allow_deflate)? {
        EncodedWsFrame::Text(json) => Ok(crate::net::ws::Message::Text(json)),
        EncodedWsFrame::Binary(bin) => Ok(crate::net::ws::Message::Binary(bin)),
    }
}
