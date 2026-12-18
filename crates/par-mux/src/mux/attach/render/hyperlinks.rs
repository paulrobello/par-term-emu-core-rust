//! OSC 8 hyperlinks on the host terminal.
//!
//! Every pane emulator stores the links its pane writes (a per-cell id and
//! an id-to-URI table), but a ratatui cell cannot carry one. The frame
//! keeps a [`LinkRef`] beside every cell ([`super::frame::FrameBuffers`]),
//! [`PaneRenderer::frame_links`] resolves the diff's linked cells to their
//! URIs, and [`encode_frame`](super::cell_borders::encode_frame) brackets
//! each linked run with OSC 8 open and close sequences, so a downstream
//! terminal resolves a labeled link (text differing from the URI) exactly
//! as it would outside the multiplexer.

use super::PaneRenderer;
use ratatui::buffer::Cell as RtCell;
use std::fmt::Write as _;

/// The longest URI a frame re-emits. Longer ones are dropped: the text
/// still paints, unlinked.
const MAX_URI_BYTES: usize = 4096;

/// One frame cell's link as painted: the pane whose grid the cell came
/// from and the link id in that pane's table (0: none). Ids are per
/// emulator, so the pane rides along.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LinkRef {
    pub pane: u32,
    pub id: u32,
}

/// One diff cell's resolved link: the OSC 8 `id` parameter (so a link
/// split across rows highlights as one) and the URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CellLink {
    pub key: String,
    pub uri: String,
}

/// Whether `uri` is safe to put inside an OSC string: no control
/// character can end the sequence early or smuggle another one.
fn emittable(uri: &str) -> bool {
    !uri.is_empty() && uri.len() <= MAX_URI_BYTES && !uri.chars().any(char::is_control)
}

/// The sequence that opens `link` (`None` closes the open one).
pub(super) fn push_link(out: &mut String, link: Option<&CellLink>) {
    match link {
        Some(link) => {
            let _ = write!(out, "\x1b]8;id={};{}\x1b\\", link.key, link.uri);
        }
        None => out.push_str("\x1b]8;;\x1b\\"),
    }
}

impl PaneRenderer {
    /// The linked cells of a diff [`Self::render_frame`] just handed out,
    /// by index into it and in order: each cell's link resolved against
    /// the table of the pane it was painted from (the popup's pane
    /// included). Empty when no painted cell carries one.
    pub(crate) fn frame_links(&self, diff: &[(u16, u16, RtCell)]) -> Vec<(u32, CellLink)> {
        let mut links = Vec::new();
        for (index, &(x, y, ref cell)) in diff.iter().enumerate() {
            let reference = self.frames.link_at(x, y);
            if reference.id == 0 || cell.symbol().is_empty() {
                continue;
            }
            let terminal = self
                .emulators
                .get(&reference.pane)
                .map(|emulator| emulator.terminal())
                .or_else(|| {
                    self.popup
                        .as_ref()
                        .filter(|view| view.pane == Some(reference.pane))
                        .and_then(|view| view.emulator.as_ref())
                        .map(|emulator| emulator.terminal())
                });
            let Some(uri) = terminal.and_then(|t| t.get_hyperlink_url(reference.id)) else {
                continue;
            };
            if emittable(&uri) {
                links.push((
                    index as u32,
                    CellLink {
                        key: format!("p{}i{}", reference.pane, reference.id),
                        uri,
                    },
                ));
            }
        }
        links
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_never_reach_the_wire() {
        assert!(emittable("https://example.com/a?b=c;d"));
        assert!(!emittable(""));
        assert!(!emittable("https://x\x1b]52;c;AAAA\x07"));
        assert!(!emittable("https://x\u{9c}"));
        assert!(!emittable(&"a".repeat(MAX_URI_BYTES + 1)));
    }
}
