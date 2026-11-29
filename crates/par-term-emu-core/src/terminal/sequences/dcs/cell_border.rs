//! Cell border protocol (`DCS 1 + b`) payload handling.
//!
//! The framing (one parameter `1`, intermediate `+`, final `b`, the 256-byte
//! payload cap) lives in `mod.rs`; this module takes one complete payload and
//! either answers the capability query into the reply buffer or hands the
//! parsed pen or rectangle command back for the terminal to apply.

use crate::cell_borders::{
    parse_cell_border, CellBorderCommand, CellBorderFeatures, CELL_BORDER_NAMESPACE,
    CELL_BORDER_VERSION,
};

// Capability boundary (ARC-002): the handler reads only the DCS payload and
// the configured feature list, and writes into the reply buffer.

/// Handle a complete `cell-border` DCS payload.
///
/// A payload that is not one well-formed command is ignored whole, and
/// returns `None`. A query (`q`) is answered
/// `DCS 1 + b cell-border;ok;VERSION;FEATURES ST` into `response` only when
/// `features` is `Some`, and then only if `enabled`: a terminal that never
/// answers lets the application fall back, which is what a `None` feature
/// list means. Any other command is returned for the caller to apply when
/// `enabled`, and dropped otherwise.
pub(crate) fn handle_cell_border_payload(
    payload: &[u8],
    enabled: bool,
    features: Option<CellBorderFeatures>,
    response: &mut Vec<u8>,
) -> Option<CellBorderCommand> {
    let command = parse_cell_border(payload)?;
    match command {
        CellBorderCommand::Query => {
            if let Some(features) = features.filter(|_| enabled) {
                let reply = format!(
                    "\x1bP1+b{CELL_BORDER_NAMESPACE};ok;{CELL_BORDER_VERSION};{features}\x1b\\"
                );
                response.extend_from_slice(reply.as_bytes());
            }
            None
        }
        _ if enabled => Some(command),
        _ => None,
    }
}
