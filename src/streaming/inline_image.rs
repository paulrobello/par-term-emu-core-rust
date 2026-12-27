//! Inline-image emission and ingestion: the bridge between a Terminal's
//! graphics events and the size-bounded [`ServerMessage::InlineImage`]
//! frames.
//!
//! [`TerminalEvent::GraphicsAdded`] carries a graphic id, not pixels — the
//! announce stays cheap for every subscriber. The frame fetch happens once
//! per event, here: pixels move into one message and the broadcaster fans
//! it out; the per-subscriber subscription filter (`EventType::Graphics`)
//! never touches the payload. A frame whose payload exceeds
//! [`MAX_INLINE_IMAGE_BYTES`] is logged and skipped — the wire encoder
//! would reject it anyway, and blocking the event pump is never right.

use crate::streaming::protocol::{
    terminal_event_to_server_message, InlineImageFrame, ServerMessage, MAX_INLINE_IMAGE_BYTES,
};
use crate::terminal::{Terminal, TerminalEvent};
use parking_lot::RwLock;
use std::sync::Arc;

/// Build the [`ServerMessage::InlineImage`] frame for a stored graphic —
/// the event-pump form of [`inline_image_frame_struct`].
pub fn inline_image_frame(
    term: &Terminal,
    image_id: u64,
    pane_id: Option<u32>,
) -> Option<ServerMessage> {
    Some(ServerMessage::from(inline_image_frame_struct(
        term, image_id, pane_id,
    )?))
}

/// [`InlineImageFrame`] form of [`inline_image_frame`] — the shape
/// `Connected.graphics` replays to a late joiner. Returns `None` when the id
/// is unknown or the payload would not fit the wire cap (logged, never
/// truncated). Store pixels are RGBA by construction — sixel and kitty
/// decode to RGBA and the iTerm2 path stores its decoder output — so the
/// frame's format tag is always `"rgba"`.
pub fn inline_image_frame_struct(
    term: &Terminal,
    image_id: u64,
    pane_id: Option<u32>,
) -> Option<InlineImageFrame> {
    // Either screen: it may have switched since the image was placed.
    let graphic = term.graphics_store().placement_by_id(image_id)?;
    // The frame has no field for a source crop or for rows that scrolled off
    // the top: send only the pixels on screen.
    let (width, height, data) = graphic.visible_rgba(term.cell_dimensions())?;
    if data.len() > MAX_INLINE_IMAGE_BYTES {
        crate::debug_error!(
            "STREAMING",
            "inline image {} ({}x{}) not streamed: {} payload bytes exceed the {} wire cap",
            image_id,
            width,
            height,
            data.len(),
            MAX_INLINE_IMAGE_BYTES
        );
        return None;
    }
    let width = u32::try_from(width).ok()?;
    let height = u32::try_from(height).ok()?;
    let (col, row) = graphic.position;
    let col = u32::try_from(col).unwrap_or(0);
    let row = u32::try_from(row).unwrap_or(0);
    let (cols, rows) = sized_span(graphic, term.cell_dimensions()).unzip();
    Some(InlineImageFrame {
        image_id,
        pane_id,
        format: "rgba".to_string(),
        width,
        height,
        // One copy per event, never per subscriber: the broadcaster hands
        // the finished frame to each matched client by reference.
        data: data.into_owned(),
        col,
        row,
        pane: None,
        cols,
        rows,
    })
}

/// The cells a placement with a display size still shows, as `(cols, rows)`.
/// `None` for one drawn at its pixel size: a span would change how rows that
/// scroll off are cut from it.
fn sized_span(graphic: &crate::graphics::TerminalGraphic, cell: (u32, u32)) -> Option<(u32, u32)> {
    let sized = |axis: Option<u32>| axis.is_some_and(|cells| cells > 0);
    if !sized(graphic.placement.columns) && !sized(graphic.placement.rows) {
        return None;
    }
    let (cols, rows) = graphic.cell_span(cell.0, cell.1);
    let rows = rows.saturating_sub(graphic.scroll_offset_rows);
    let cols = u32::try_from(cols).ok().filter(|&cols| cols > 0)?;
    let rows = u32::try_from(rows).ok().filter(|&rows| rows > 0)?;
    Some((cols, rows))
}

/// Convert one terminal event into the server messages it streams, with
/// Terminal access for the frame-bearing event. `pane_id` tags mux-mirror
/// frames; the direct-PTY streamer passes `None`.
pub fn event_messages(
    term: &Arc<RwLock<Terminal>>,
    event: TerminalEvent,
    pane_id: Option<u32>,
) -> Vec<ServerMessage> {
    event_messages_locked(&term.read(), event, pane_id)
}

/// [`event_messages`] for a caller that already holds the terminal.
pub(crate) fn event_messages_locked(
    term: &Terminal,
    event: TerminalEvent,
    pane_id: Option<u32>,
) -> Vec<ServerMessage> {
    match event {
        TerminalEvent::GraphicsAdded { image_id, row } => {
            let mut msgs = vec![ServerMessage::graphics_added(row as u16)];
            if let Some(frame) = inline_image_frame(term, image_id, pane_id) {
                msgs.push(frame);
            }
            msgs
        }
        other => terminal_event_to_server_message(other)
            .into_iter()
            .collect(),
    }
}

/// Ingest a received [`ServerMessage::InlineImage`] frame into a mirror
/// terminal's graphics machinery — the render effect a streaming client
/// applies so the frame shows in the pane's emulator. The frame's own id is
/// kept as the store id (after dropping any previous ingest of the same
/// id), so a re-sent frame replaces rather than stacks. Returns the store
/// id, or `None` when the frame is not an InlineImage or its format is not
/// `"rgba"`: the store holds decoded pixels only, so a compressed format
/// is the sender's to decode.
pub fn apply_inline_image(term: &mut Terminal, message: &ServerMessage) -> Option<u64> {
    let ServerMessage::InlineImage {
        image_id,
        format,
        width,
        height,
        col,
        row,
        data,
        cols,
        rows,
        ..
    } = message
    else {
        return None;
    };
    if format != "rgba" {
        crate::debug_error!(
            "STREAMING",
            "inline image {} not ingested: format '{}' is not rgba",
            image_id,
            format
        );
        return None;
    }
    let width = usize::try_from(*width).ok()?;
    let height = usize::try_from(*height).ok()?;
    let col = usize::try_from(*col).unwrap_or(0);
    let row = usize::try_from(*row).unwrap_or(0);
    term.graphics_store_mut().remove_graphic(*image_id);
    let mut graphic = crate::graphics::TerminalGraphic::new(
        *image_id,
        crate::graphics::GraphicProtocol::ITermInline,
        (col, row),
        width,
        height,
        data.clone(),
    );
    graphic.set_cell_dimensions(term.cell_dimensions().0, term.cell_dimensions().1);
    // The frame's pixels fill these cells, so scrolling cuts them in the same
    // proportion as the sender does.
    graphic.placement.columns = *cols;
    graphic.placement.rows = *rows;
    // The store takes the buffer as given: only the terminal's own placements
    // are stamped with the screen in use.
    if term.is_alt_screen_active() {
        graphic.placement.buffer = crate::graphics::PlacementBuffer::Alternate;
    }
    term.graphics_store_mut().add_graphic(graphic);
    Some(*image_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::{next_graphic_id, GraphicProtocol, TerminalGraphic};

    fn make_graphic(id: u64, width: usize, height: usize) -> TerminalGraphic {
        TerminalGraphic::new(
            id,
            GraphicProtocol::Sixel,
            (0, 0),
            width,
            height,
            vec![7u8; width * height * 4],
        )
    }

    /// criterion (a): the frame fetch resolves the event's id to the stored
    /// pixels without any subscriber fan-out cost — one message, payload
    /// intact, format tagged rgba.
    #[test]
    fn frame_fetch_resolves_the_event_id_to_stored_pixels() {
        let mut term = Terminal::new(80, 24);
        let id = next_graphic_id();
        let mut graphic = make_graphic(id, 4, 2);
        graphic.set_cell_dimensions(8, 16);
        graphic.position = (3, 4);
        term.graphics_store_mut().add_graphic(graphic);

        let frame = inline_image_frame(&term, id, None).expect("stored id fetches a frame");
        let ServerMessage::InlineImage {
            image_id,
            pane_id,
            format,
            width,
            height,
            col,
            row,
            data,
            pane,
            cols,
            rows,
        } = frame
        else {
            panic!("expected an InlineImage frame");
        };
        assert_eq!(image_id, id);
        assert_eq!(pane_id, None);
        assert_eq!(pane, None);
        assert_eq!((cols, rows), (None, None), "no size was asked for");
        assert_eq!(format, "rgba");
        assert_eq!((width, height), (4, 2));
        assert_eq!((col, row), (3, 4), "the frame carries the stored placement");
        assert_eq!(data, vec![7u8; 4 * 2 * 4]);

        // An unknown id fetches nothing rather than fabricating a frame.
        assert!(inline_image_frame(&term, id + 999, None).is_none());
    }

    /// s3-07: a frame carries the visible cell span of a placement with a
    /// display size, and none otherwise.
    #[test]
    fn the_frame_carries_the_cell_span_of_a_sized_placement() {
        let span = |output: &str| {
            let mut term = Terminal::new(40, 12);
            term.set_cell_dimensions(10, 20);
            term.process(output.as_bytes());
            let id = term.all_graphics()[0].id;
            let frame = inline_image_frame_struct(&term, id, None).expect("a frame");
            (frame.cols, frame.rows)
        };
        let kitty = |keys: &str| format!("\x1b_Ga=T,f=24,s=2,v=2{keys};AAAAAAAAAAAAAAAA\x1b\\");
        assert_eq!(span(&kitty("")), (None, None));
        assert_eq!(span(&kitty(",c=20,r=3")), (Some(20), Some(3)));
        assert_eq!(span(&kitty(",c=20")), (Some(20), Some(10)), "rows follow");
        assert_eq!(span(&kitty(",r=3")), (Some(6), Some(3)), "cols follow");
        // Three of the eight rows scrolled off the top.
        let scrolled = kitty(",c=10,r=8") + "\x1b[12;1H\n\n\n";
        assert_eq!(span(&scrolled), (Some(10), Some(5)));
    }

    /// R3-038: the rows of an image that scrolled off the top are not sent;
    /// the frame's first pixel row is the one the terminal shows at `row`.
    #[test]
    fn rows_scrolled_off_the_top_are_cut_from_the_frame() {
        use base64::Engine as _;
        // Ten 20-pixel bands, each a different shade.
        let pixels: Vec<u8> = (0..200u32)
            .flat_map(|y| [(y / 20) as u8 * 20, 0, 0, 255].repeat(8))
            .collect();
        let data = base64::engine::general_purpose::STANDARD.encode(pixels);
        // Native size, scaled by r=, scaled by c= alone: (keys, first band).
        for (keys, rows_high) in [("", 10usize), (",r=20", 20), (",c=2", 25)] {
            let mut term = Terminal::new(20, 6);
            term.set_cell_dimensions(10, 20);
            term.process(format!("\x1b_Ga=T,f=32,s=8,v=200{keys};{data}\x1b\\").as_bytes());
            let graphic = term.all_graphics()[0].clone();
            let hidden = graphic.scroll_offset_rows;
            assert!(hidden > 0, "{keys}: the image did not scroll");
            let frame = inline_image_frame_struct(&term, graphic.id, None).expect(keys);
            let cut = 200 * hidden / rows_high;
            assert_eq!((frame.row, frame.height as usize), (0, 200 - cut), "{keys}");
            assert_eq!(frame.data.len(), 8 * (200 - cut) * 4, "{keys}");
            assert_eq!(frame.data[0], (cut / 20) as u8 * 20, "{keys}");
        }
    }

    /// R3-038: a placement's source crop (`x=`, `y=`, `w=`, `h=`) is what
    /// the terminal shows, and rows scrolled off are cut from the crop.
    #[test]
    fn the_frame_holds_the_placements_source_crop() {
        use base64::Engine as _;
        // 40x80: each pixel's red is its column, green its row.
        let pixels: Vec<u8> = (0..80u8)
            .flat_map(|y| (0..40u8).flat_map(move |x| [x, y, 0, 255]))
            .collect();
        let data = base64::engine::general_purpose::STANDARD.encode(pixels);
        for (keys, scroll, expected) in [
            (",x=10,y=20,w=15,h=40", false, (15, 40, 10, 20)),
            (",y=20,h=40", false, (40, 40, 0, 20)),
            (",x=10,y=20,w=15,h=40", true, (15, 20, 10, 40)),
            // r=4 stretches the crop over four rows.
            (",y=20,h=40,r=4", true, (40, 30, 0, 30)),
        ] {
            let mut term = Terminal::new(20, 4);
            term.set_cell_dimensions(10, 20);
            term.process(format!("\x1b_Ga=T,f=32,s=40,v=80,C=1{keys};{data}\x1b\\").as_bytes());
            if scroll {
                term.process(b"\x1b[4;1H\n");
            }
            let id = term.all_graphics()[0].id;
            let frame = inline_image_frame_struct(&term, id, None).expect(keys);
            let got = (frame.width, frame.height, frame.data[0], frame.data[1]);
            assert_eq!(got, expected, "{keys} scroll {scroll}");
            assert_eq!(frame.data.len() as u32, frame.width * frame.height * 4);
        }
    }

    /// criterion (a): an oversize payload is dropped with a diagnostic, not
    /// sent and not truncated — the wire would reject it at encode anyway.
    #[test]
    fn oversize_payload_is_dropped_not_sent() {
        let mut term = Terminal::new(80, 24);
        let id = next_graphic_id();
        // A 1-pixel graphic whose pixel buffer claims to exceed the cap is
        // not constructible honestly, so build the smallest graphic that
        // trips the check directly against the frame builder's contract:
        // any payload over MAX_INLINE_IMAGE_BYTES must fetch None.
        let mut graphic = make_graphic(id, 1, 1);
        graphic.pixels = Arc::new(vec![0u8; MAX_INLINE_IMAGE_BYTES + 1]);
        term.graphics_store_mut().add_graphic(graphic);
        assert!(inline_image_frame(&term, id, Some(3)).is_none());
    }

    /// criterion (b): the event pump turns GraphicsAdded into the cheap
    /// announce plus the frame, and every other event still converts through
    /// the single-source-of-truth mapping.
    #[test]
    fn event_pump_emits_announce_plus_frame() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b_Ga=T,f=24,s=2,v=2;AAAAAAAAAAAAAAAA\x1b\\");
        let shared = Arc::new(RwLock::new(term));
        let events = shared.write().poll_events();
        let added = events
            .into_iter()
            .find(|e| matches!(e, TerminalEvent::GraphicsAdded { .. }))
            .expect("kitty a=T raises GraphicsAdded");

        let msgs = event_messages(&shared, added, Some(9));
        assert!(
            matches!(msgs[0], ServerMessage::GraphicsAdded { .. }),
            "the announce rides first"
        );
        assert_eq!(msgs.len(), 2, "the frame follows the announce");
        let ServerMessage::InlineImage { pane_id, .. } = &msgs[1] else {
            panic!("expected the InlineImage frame");
        };
        assert_eq!(*pane_id, Some(9));

        // A non-graphics event converts unchanged.
        let msgs = event_messages(&shared, TerminalEvent::TitleChanged("hi".to_string()), None);
        assert_eq!(msgs.len(), 1);
        assert!(matches!(msgs[0], ServerMessage::Title { .. }));
    }

    /// criterion 2: the render half — a fabricated InlineImage message fed
    /// into a pane emulator's graphics machinery lands as a placement the
    /// renderer reads back, with replace-tracking on the frame's id.
    #[test]
    fn fabricated_frame_ingests_into_the_pane_emulator() {
        let mut term = Terminal::new(80, 24);
        let message = ServerMessage::inline_image(
            42,
            Some(1),
            "rgba".to_string(),
            2,
            2,
            vec![9u8; 2 * 2 * 4],
            5,
            6,
            None,
        );
        let store_id = apply_inline_image(&mut term, &message).expect("rgba frame ingests");
        assert_eq!(store_id, 42, "the frame's own id becomes the store id");
        let stored = term
            .all_graphics()
            .iter()
            .find(|g| g.id == 42)
            .expect("the placement is in the store");
        assert_eq!((stored.width, stored.height), (2, 2));
        assert_eq!(stored.position, (5, 6), "the frame's cell places the image");
        assert_eq!(stored.pixels.as_ref(), &vec![9u8; 16]);

        // A re-sent frame with the same id replaces instead of stacking.
        let replacement = ServerMessage::inline_image(
            42,
            Some(1),
            "rgba".to_string(),
            3,
            1,
            vec![1u8; 3 * 4],
            0,
            2,
            None,
        );
        apply_inline_image(&mut term, &replacement).expect("re-ingest");
        assert_eq!(term.all_graphics().iter().filter(|g| g.id == 42).count(), 1);
        let moved = term
            .all_graphics()
            .iter()
            .find(|g| g.id == 42)
            .expect("the replacement is in the store");
        assert_eq!(
            moved.position,
            (0, 2),
            "a re-sent frame re-places the image"
        );

        // A non-rgba frame is refused, not half-applied.
        let png = ServerMessage::inline_image(
            43,
            None,
            "png".to_string(),
            1,
            1,
            vec![0u8; 4],
            0,
            0,
            None,
        );
        assert!(apply_inline_image(&mut term, &png).is_none());
        assert!(!term.all_graphics().iter().any(|g| g.id == 43));

        // A non-InlineImage message is not an ingest request.
        assert!(apply_inline_image(&mut term, &ServerMessage::bell()).is_none());
    }

    /// s3-09: a frame ingested while the alternate screen is up belongs to
    /// that screen.
    #[test]
    fn a_frame_ingested_on_the_alternate_screen_belongs_to_it() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b[?1049h");
        let message = ServerMessage::inline_image(
            7,
            None,
            "rgba".to_string(),
            1,
            1,
            vec![1u8; 4],
            0,
            0,
            None,
        );
        apply_inline_image(&mut term, &message).expect("rgba frame ingests");
        assert_eq!(term.all_graphics().len(), 1, "on the alternate screen");
        term.process(b"\x1b[?1049l");
        assert!(term.all_graphics().is_empty(), "not on the main screen");
    }
}
