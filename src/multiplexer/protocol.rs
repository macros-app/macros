//! Macros adapter over the standalone [`multiplexer_protocol`] wire protocol crate.
//!
//! Re-exports the entire [`multiplexer_protocol`] API and bridges [`EncodedWsFrame`] to
//! [`net::ws::Message`] for the host WebSocket server.

pub use multiplexer_protocol::*;

/// Encode a [`ServerMsg`] into a [`net::ws::Message`] (text JSON or
/// `BIN_TAG_DEFLATE_JSON` binary frame when `allow_deflate` is enabled and the
/// serialized payload exceeds [`COMPRESS_THRESHOLD_BYTES`]).
pub fn encode_server_ws_message(
    msg: &ServerMsg,
    allow_deflate: bool,
) -> Result<net::ws::Message, String> {
    match encode_server_frame(msg, allow_deflate)? {
        EncodedWsFrame::Text(json) => Ok(net::ws::Message::Text(json)),
        EncodedWsFrame::Binary(bin) => Ok(net::ws::Message::Binary(bin)),
    }
}
