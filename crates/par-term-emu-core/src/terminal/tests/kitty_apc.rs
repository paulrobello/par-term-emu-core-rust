//! Phase 1 Kitty TGP ingestion tests.
//!
//! Verifies that `Terminal::process` strips Kitty APC sequences from the
//! raw byte stream, feeds them to `KittyParser`, and stores results in the
//! terminal's `GraphicsStore`. Surrounding text and non-Kitty APCs must be
//! unaffected.

use crate::terminal::Terminal;

#[test]
fn ingests_complete_kitty_transmit_apc() {
    let mut term = Terminal::new(80, 24);

    // 16 chars of base64 'A' decode to 12 zero bytes = 2 * 2 * 3 (s*v*RGB)
    term.process(b"\x1b_Ga=t,f=24,i=42,s=2,v=2;AAAAAAAAAAAAAAAA\x1b\\");

    let img = term.graphics.graphics_store.get_kitty_image(42);
    assert!(img.is_some(), "image id 42 should be stored");
    let (w, h, data) = img.unwrap();
    assert_eq!(w, 2);
    assert_eq!(h, 2);
    // 12 bytes RGB are normalized to 16 bytes RGBA on storage.
    assert_eq!(data.len(), 16);
}

#[test]
fn ingests_virtual_placement_apc() {
    let mut term = Terminal::new(80, 24);

    // First transmit the image so it exists.
    term.process(b"\x1b_Ga=t,f=24,i=42,s=2,v=2;AAAAAAAAAAAAAAAA\x1b\\");
    // Then place it virtually.
    term.process(b"\x1b_Ga=p,U=1,i=42,c=10,r=5\x1b\\");

    let placements = term.graphics.graphics_store.all_virtual_placements();
    assert!(
        placements.contains_key(&(42, 0)),
        "virtual placement for (image=42, placement=0) should exist; got keys: {:?}",
        placements.keys().collect::<Vec<_>>()
    );
}

#[test]
fn ingests_transmit_then_regular_placement_apc() {
    let mut term = Terminal::new(80, 24);

    // Transmit a 2x2 RGB image under id 42 (16 base64 'A' chars decode to
    // 12 zero bytes = 2*2*3). Transmit-only stores the shared image.
    term.process(b"\x1b_Ga=t,f=24,i=42,s=2,v=2;AAAAAAAAAAAAAAAA\x1b\\");

    // Regular (non-virtual) placement of the transmitted image.
    // `KittyParser::build_graphic` returns `KittyGraphicResult::Graphic`
    // WITHOUT storing it; the terminal layer must commit it via
    // `GraphicsStore::add_graphic` or the graphic is silently dropped.
    term.process(b"\x1b_Ga=p,i=42\x1b\\");

    let graphics = term.graphics.graphics_store.all_graphics();
    let placed: Vec<_> = graphics
        .iter()
        .filter(|g| g.kitty_image_id == Some(42))
        .collect();
    assert_eq!(
        placed.len(),
        1,
        "placement APC must store exactly one graphic for image 42; got {}",
        placed.len()
    );
    assert_eq!(
        (placed[0].width, placed[0].height),
        (2, 2),
        "stored graphic must carry the transmitted pixel dimensions"
    );
    assert!(
        !placed[0].pixels.is_empty(),
        "stored graphic must carry the transmitted pixels"
    );
}

#[test]
fn handles_apc_split_across_process_calls() {
    let mut term = Terminal::new(80, 24);

    // Split mid-payload — first half ends inside the base64 data.
    term.process(b"\x1b_Ga=t,f=24,i=99,s=2,v=2;AAAA");
    term.process(b"AAAAAAAAAAAA\x1b\\");

    let img = term.graphics.graphics_store.get_kitty_image(99);
    assert!(
        img.is_some(),
        "image id 99 should be stored after split APC"
    );
    let (w, h, data) = img.unwrap();
    assert_eq!(w, 2);
    assert_eq!(h, 2);
    // 12 bytes RGB are normalized to 16 bytes RGBA on storage.
    assert_eq!(data.len(), 16);
}

/// Chunked transmission (m=1 continuation frames) delivered one APC frame
/// per `process()` call — the shape a real PTY read loop produces — must
/// retain the Kitty assembler state across the calls: the final frame
/// dispatches with the concatenated payload, not an empty one.
#[test]
fn chunked_transmission_across_separate_process_calls() {
    let mut term = Terminal::new(80, 24);

    // A 2x2 RGBA image is 16 bytes: 24 base64 chars. Split at a base64
    // block boundary (12 + 12 chars = 9 + 7 decoded bytes).
    let pixel_data: Vec<u8> = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixel_data);
    let (first, rest) = b64.split_at(12);

    // Control: the identical transmission delivered in one process() call.
    term.process(format!("\x1b_Ga=T,f=32,i=41,s=2,v=2,q=1;{b64}\x1b\\").as_bytes());
    let control = term.graphics.graphics_store.get_kitty_image(41);
    assert!(
        control.is_some(),
        "single-frame control must pass; the divergence under test is chunking"
    );

    // Frame 1 (a=T header frame with m=1) arrives in its own process() call.
    term.process(format!("\x1b_Ga=T,f=32,i=42,s=2,v=2,q=1,m=1;{first}\x1b\\").as_bytes());
    // Frame 2 (m=0 final) arrives in the next process() call.
    term.process(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes());

    let img = term.graphics.graphics_store.get_kitty_image(42);
    let (w, h, data) = img.unwrap_or_else(|| {
        panic!(
            "chunked transmission across process() calls must store image 42; \
             got none — assembler state lost across APC frames"
        )
    });
    assert_eq!(w, 2);
    assert_eq!(h, 2);
    assert_eq!(
        data.as_ref(),
        pixel_data.as_slice(),
        "assembled chunked payload must match the single-frame payload"
    );
}

/// The spec allows other escape codes between chunks of a chunked
/// transmission. An interleaved Kitty command — here an icat-style `a=q`
/// capability probe — must not disturb the open transmission: it runs to
/// its own completion while the accumulated chunks stay parked, and the
/// final `m=0` frame still assembles the full payload. Pre-fix, the probe
/// overwrote `action`/params on the shared parser, so the final frame
/// dispatched the query branch and silently discarded the pixel data.
#[test]
fn chunked_transmission_survives_interleaved_probe() {
    let mut term = Terminal::new(80, 24);

    let pixel_data: Vec<u8> = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixel_data);
    let (first, rest) = b64.split_at(12);

    term.process(format!("\x1b_Ga=T,f=32,i=42,s=2,v=2,q=1,m=1;{first}\x1b\\").as_bytes());
    // Capability probe while the transmission is in flight.
    term.process(b"\x1b_Gi=42,a=q,q=1\x1b\\");
    term.process(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes());

    let (w, h, data) = term
        .graphics
        .graphics_store
        .get_kitty_image(42)
        .unwrap_or_else(|| {
            panic!(
                "chunked transmission must survive an interleaved a=q probe; \
                 image 42 missing — assembler state lost across APC frames"
            )
        });
    assert_eq!(w, 2);
    assert_eq!(h, 2);
    assert_eq!(data.as_ref(), pixel_data.as_slice());
}

/// Same contract for an interleaved `a=p` put: pre-fix, a put with an
/// explicit `m=0` dispatched against the open transmission's parser and its
/// reset wiped the accumulated chunks, so the final frame could never
/// assemble them.
#[test]
fn chunked_transmission_survives_interleaved_put() {
    let mut term = Terminal::new(80, 24);

    let pixel_data: Vec<u8> = vec![9u8; 16];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixel_data);
    let (first, rest) = b64.split_at(12);

    term.process(format!("\x1b_Ga=T,f=32,i=43,s=2,v=2,q=1,m=1;{first}\x1b\\").as_bytes());
    // Placement attempt (explicit m=0) while the transmission is in flight;
    // pre-fix its reset wiped the parked chunks.
    term.process(b"\x1b_Ga=p,i=43,q=1,m=0\x1b\\");
    term.process(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes());

    let (w, h, data) = term
        .graphics
        .graphics_store
        .get_kitty_image(43)
        .unwrap_or_else(|| {
            panic!(
                "chunked transmission must survive an interleaved a=p put; \
                 image 43 missing — assembler state lost across APC frames"
            )
        });
    assert_eq!(w, 2);
    assert_eq!(h, 2);
    assert_eq!(data.as_ref(), pixel_data.as_slice());
}

/// Two chunked `a=T` transmissions for different images, with the chunks
/// alternating between them, must both complete: each image is stored with
/// its own payload and dimensions, as if the other transmission were not
/// in flight. Chunks name their image with `i=`. (f=24 RGB: `AQID` is one
/// pixel, `BwgJ` + `CgsMDQ4P` the 1x3 image's bytes.)
#[test]
fn chunked_by_id_interleaves_transmit_display() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=T,f=24,i=1,s=2,v=1,q=2,m=1;AQID\x1b\\");
    term.process(b"\x1b_Ga=T,f=24,i=2,s=1,v=3,q=2,m=1;BwgJ\x1b\\");
    term.process(b"\x1b_Gi=1,m=0;BAUG\x1b\\");
    term.process(b"\x1b_Gi=2,m=0;CgsMDQ4P\x1b\\");

    assert_eq!(term.graphics_count(), 2, "both images must be displayed");
    let store = &term.graphics.graphics_store;
    let (w, h, pixels) = store.get_kitty_image(1).expect("image 1 must complete");
    assert_eq!((w, h), (2, 1));
    assert_eq!(pixels.as_slice(), [1, 2, 3, 255, 4, 5, 6, 255]);
    let (w, h, pixels) = store.get_kitty_image(2).expect("image 2 must complete");
    assert_eq!((w, h), (1, 3));
    assert_eq!(
        pixels.as_slice(),
        [7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255]
    );
}

/// The kitty-doom animation shape: chunked `a=f` edits of two placed
/// images, interleaved, each chunk re-announcing `a=f` and its image. Both
/// images must show their own edited pixels afterwards.
#[test]
fn chunked_by_id_interleaves_frame_edits() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=T,f=24,i=1,s=2,v=1,q=2;AAAAAAAA\x1b\\");
    term.process(b"\x1b_Ga=T,f=24,i=2,s=1,v=3,q=2;AAAAAAAAAAAA\x1b\\");
    term.process(b"\x1b_Ga=f,r=1,i=1,f=24,s=2,v=1,q=2,m=1;AQID\x1b\\");
    term.process(b"\x1b_Ga=f,r=1,i=2,f=24,s=1,v=3,q=2,m=1;BwgJ\x1b\\");
    term.process(b"\x1b_Ga=f,r=1,i=1,q=2,m=0;BAUG\x1b\\");
    term.process(b"\x1b_Ga=f,r=1,i=2,q=2,m=0;CgsMDQ4P\x1b\\");

    let graphics = term.graphics.graphics_store.all_graphics();
    let first = graphics
        .iter()
        .find(|g| g.kitty_image_id == Some(1))
        .unwrap();
    let second = graphics
        .iter()
        .find(|g| g.kitty_image_id == Some(2))
        .unwrap();
    assert_eq!(first.pixels.as_slice(), [1, 2, 3, 255, 4, 5, 6, 255]);
    assert_eq!(
        second.pixels.as_slice(),
        [7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255]
    );
}

/// A bare `m=0` frame carries no `a=` or `i=` and so continues the
/// transmission fed most recently; a second one then completes the only
/// transmission left open. Neither may be merged into the other.
#[test]
fn chunked_by_id_preserves_bare_continuations() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=t,f=24,i=1,s=2,v=1,q=2,m=1;AQID\x1b\\");
    term.process(b"\x1b_Ga=t,f=24,i=2,s=2,v=1,q=2,m=1;BwgJ\x1b\\");
    term.process(b"\x1b_Gm=0;CgsM\x1b\\");
    term.process(b"\x1b_Gm=0;BAUG\x1b\\");

    let store = &term.graphics.graphics_store;
    let (_, _, pixels) = store
        .get_kitty_image(2)
        .expect("bare final chunk must complete the newest open stream");
    assert_eq!(pixels.as_slice(), [7, 8, 9, 255, 10, 11, 12, 255]);
    let (_, _, pixels) = store
        .get_kitty_image(1)
        .expect("remaining stream must accept a bare final chunk");
    assert_eq!(pixels.as_slice(), [1, 2, 3, 255, 4, 5, 6, 255]);
}

/// A chunked transmission that names no image keeps its single-slot
/// behavior: the bare final chunk completes it, and the displayed graphic
/// carries no kitty image id.
#[test]
fn chunked_by_id_preserves_anonymous_transmit_display() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=T,f=24,s=2,v=1,q=2,m=1;AQID\x1b\\");
    term.process(b"\x1b_Gm=0;BAUG\x1b\\");

    let graphics = term.graphics.graphics_store.all_graphics();
    assert_eq!(graphics.len(), 1);
    assert_eq!(graphics[0].kitty_image_id, None);
    assert_eq!((graphics[0].width, graphics[0].height), (2, 1));
    assert_eq!(graphics[0].pixels.as_slice(), [1, 2, 3, 255, 4, 5, 6, 255]);
}

/// A same-action command for another image that completes in one frame
/// while a chunked transmission is open is a command of its own: it stores
/// its image, and the open transmission still completes with its chunks.
#[test]
fn chunked_by_id_single_frame_command_mid_transmission_leaves_stream_intact() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=T,f=24,i=1,s=2,v=1,q=2,m=1;AQID\x1b\\");
    // Same action, other image, complete in one frame: a command of its own.
    term.process(b"\x1b_Ga=T,f=24,i=2,s=2,v=1,q=2;AQIDBAUG\x1b\\");
    term.process(b"\x1b_Gi=1,m=0;BAUG\x1b\\");

    let store = &term.graphics.graphics_store;
    for id in 1..=2 {
        let (_, _, pixels) = store
            .get_kitty_image(id)
            .unwrap_or_else(|| panic!("image {id} must complete"));
        assert_eq!(pixels.as_slice(), [1, 2, 3, 255, 4, 5, 6, 255]);
    }
}

/// At most `MAX_OPEN_KITTY_TRANSMISSIONS` (8) chunked transmissions stay
/// open; a ninth takes the slot of the one fed least recently.
#[test]
fn chunked_by_id_drops_the_oldest_transmission_at_capacity() {
    let mut term = Terminal::new(80, 24);
    for id in 1..=9 {
        term.process(format!("\x1b_Ga=t,f=24,i={id},s=2,v=1,q=2,m=1;AQID\x1b\\").as_bytes());
    }
    for id in (1..=9).rev() {
        term.process(format!("\x1b_Gi={id},m=0;BAUG\x1b\\").as_bytes());
    }

    let store = &term.graphics.graphics_store;
    for id in 2..=9 {
        let (_, _, pixels) = store
            .get_kitty_image(id)
            .unwrap_or_else(|| panic!("open image {id} must complete"));
        assert_eq!(pixels.as_slice(), [1, 2, 3, 255, 4, 5, 6, 255]);
    }
    assert!(
        store.get_kitty_image(1).is_none(),
        "the oldest stream was dropped"
    );
}

/// The protocol has any delete command abort a partial upload.
#[test]
fn a_delete_command_aborts_open_uploads() {
    for delete in ["a=d", "a=d,d=A", "a=d,d=i,i=77"] {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b_Ga=t,f=24,i=1,s=2,v=1,q=2,m=1;AQID\x1b\\");
        term.process(format!("\x1b_G{delete}\x1b\\").as_bytes());
        assert_eq!(term.kitty_parser.open_transmissions(), 0, "{delete}");
    }
}

/// A new header for an id that is open under another action replaces it.
#[test]
fn a_new_upload_replaces_an_abandoned_one_with_its_id() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=T,f=24,i=5,s=2,v=2,q=2,m=1;AQID\x1b\\");
    term.process(b"\x1b_Ga=t,f=24,i=5,s=2,v=1,q=2,m=1;AQID\x1b\\");
    term.process(b"\x1b_Gi=5,m=0;BAUG\x1b\\");
    let image = term.graphics.graphics_store.get_kitty_image(5);
    assert_eq!(image.map(|(w, h, _)| (w, h)), Some((2, 1)));
}

/// SEC-116: the in-flight payload budget is one `MAX_KITTY_PAYLOAD_BYTES`
/// shared by every open transmission, not one per transmission, so
/// concurrent streams cannot multiply what a program can hold in memory.
/// Two streams that each fit the cap but exceed it together: the chunk that
/// crosses the shared total refuses the stream it belongs to (which then
/// never completes), and the other stream still completes intact. Each
/// APC carries ~45 MiB of base64, within the per-APC cap.
#[test]
fn chunked_by_id_shares_one_payload_budget_across_transmissions() {
    // 34 MiB decoded per stream (f=32 RGBA, 4096 x 2176 pixels): two of
    // them are 68 MiB, past the 64 MiB cap.
    const BYTES: usize = 34 * 1024 * 1024;
    let pixels = vec![7u8; BYTES];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixels);
    let mut term = Terminal::new(80, 24);
    for id in 1..=2 {
        term.process(format!("\x1b_Ga=t,f=32,i={id},s=4096,v=2176,q=2,m=1;{b64}\x1b\\").as_bytes());
    }
    term.process(b"\x1b_Gi=2,m=0;\x1b\\");
    term.process(b"\x1b_Gi=1,m=0;\x1b\\");

    let store = &term.graphics.graphics_store;
    let (w, h, actual) = store
        .get_kitty_image(1)
        .expect("the first stream must complete");
    assert_eq!((w, h), (4096, 2176));
    assert_eq!(actual.as_slice(), pixels.as_slice());
    assert!(
        store.get_kitty_image(2).is_none(),
        "the second stream exceeded the shared budget and must not complete"
    );
}

#[test]
fn passes_surrounding_text_through() {
    let mut term = Terminal::new(80, 24);

    // 4 chars of 'A' base64 = 3 zero bytes = 1 * 1 * 3 (1x1 RGB pixel)
    term.process(b"hi\x1b_Ga=t,f=24,i=7,s=1,v=1;AAAA\x1b\\bye");

    // Image should have been stored.
    assert!(
        term.graphics.graphics_store.get_kitty_image(7).is_some(),
        "image id 7 should be stored"
    );

    // Surrounding text should appear on the screen.
    let grid = term.active_grid();
    let cells: String = (0..5)
        .map(|c| grid.get(c, 0).map(|cell| cell.c).unwrap_or(' '))
        .collect();
    assert_eq!(cells, "hibye");
}

#[test]
fn query_emits_ok_response_on_response_buffer() {
    let mut term = Terminal::new(80, 24);

    // Standard kitty TGP detection probe: a=q with a tiny RGB blob.
    // 16 'A' chars decode to 12 zero bytes = 2x2 RGB.
    term.process(b"\x1b_Gi=42,a=q,s=2,v=2,f=24;AAAAAAAAAAAAAAAA\x1b\\");

    assert!(
        term.has_pending_responses(),
        "query should populate response_buffer"
    );
    let response = term.drain_responses();
    assert_eq!(
        response, b"\x1b_Gi=42;OK\x1b\\",
        "response should be APC G i=42;OK ST"
    );

    // Query must not register an image.
    assert!(term.graphics.graphics_store.get_kitty_image(42).is_none());
}

#[test]
fn quiet_mode_query_suppresses_response() {
    let mut term = Terminal::new(80, 24);

    // q=2 means "suppress all replies".
    term.process(b"\x1b_Gi=42,a=q,q=2,s=2,v=2,f=24;AAAAAAAAAAAAAAAA\x1b\\");

    assert!(
        !term.has_pending_responses(),
        "q=2 must suppress response (got: {:?})",
        term.drain_responses()
    );
}

#[test]
fn query_without_image_id_emits_ok_without_id() {
    let mut term = Terminal::new(80, 24);

    // No i= parameter; spec allows omitting i= in the response.
    term.process(b"\x1b_Ga=q,s=2,v=2,f=24;AAAAAAAAAAAAAAAA\x1b\\");

    assert!(term.has_pending_responses());
    let response = term.drain_responses();
    assert_eq!(response, b"\x1b_G;OK\x1b\\");
}

#[test]
fn transmit_emits_ok_response_and_q1_suppresses_it() {
    let mut term = Terminal::new(80, 24);

    // Phase 1-style transmit: registers the image and, at q=0, replies OK
    // per the quietness matrix. q=1 suppresses the OK reply.
    term.process(b"\x1b_Ga=t,f=24,i=77,s=2,v=2;AAAAAAAAAAAAAAAA\x1b\\");
    assert!(
        term.graphics.graphics_store.get_kitty_image(77).is_some(),
        "transmit should still register the image"
    );
    assert_eq!(
        term.drain_responses(),
        b"\x1b_Gi=77;OK\x1b\\",
        "q=0 successful commands reply OK"
    );

    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=t,f=24,i=77,q=1,s=2,v=2;AAAAAAAAAAAAAAAA\x1b\\");
    assert!(term.graphics.graphics_store.get_kitty_image(77).is_some());
    assert!(
        !term.has_pending_responses(),
        "q=1 must suppress the OK reply (got: {:?})",
        term.drain_responses()
    );
}

#[test]
fn failed_put_replies_enoent_and_q2_suppresses_it() {
    let mut term = Terminal::new(80, 24);

    // a=p of an image that was never transmitted: ENOENT, per the spec's
    // `_Gi=<id>;ENOENT:<some detailed error msg>` response example.
    term.process(b"\x1b_Ga=p,i=9,q=0;\x1b\\");
    let response = term.drain_responses();
    assert!(
        response.starts_with(b"\x1b_Gi=9;ENOENT:"),
        "missing-id put must reply ENOENT, got: {:?}",
        String::from_utf8_lossy(&response)
    );

    // q=1 keeps error replies (it suppresses OK replies only).
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=p,i=9,q=1;\x1b\\");
    assert!(
        term.drain_responses().starts_with(b"\x1b_Gi=9;ENOENT:"),
        "q=1 must keep error replies"
    );

    // q=2 suppresses all replies.
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=p,i=9,q=2;\x1b\\");
    assert!(
        !term.has_pending_responses(),
        "q=2 must suppress error replies (got: {:?})",
        term.drain_responses()
    );
}

#[test]
fn placeholder_cells_skip_unicode_normalization() {
    // Placeholder cells (U+10EEEE base + combining diacritics) encode an image
    // ID, not real text. The print/write_char path must accept them without
    // running NFC normalization or grapheme width recalc — both would allocate
    // strings per char and dominate frame time for an N×M placement.
    use crate::graphics::placeholder::{number_to_diacritic, PLACEHOLDER_CHAR};

    let mut term = Terminal::new(80, 24);

    let row_diac = number_to_diacritic(0).unwrap();
    let col_diac = number_to_diacritic(0).unwrap();
    let id_diac = number_to_diacritic(0).unwrap();

    let mut placeholder = String::new();
    placeholder.push(PLACEHOLDER_CHAR);
    placeholder.push(row_diac);
    placeholder.push(col_diac);
    placeholder.push(id_diac);

    term.process(placeholder.as_bytes());

    let grid = term.active_grid();
    let cell = grid.get(0, 0).unwrap();
    assert_eq!(cell.c, PLACEHOLDER_CHAR, "base char preserved");
    assert_eq!(
        cell.combining(),
        [row_diac, col_diac, id_diac],
        "combining marks preserved verbatim (no normalization rewrite)"
    );
    assert_eq!(cell.width(), 1, "no width recalc applied");
}

#[test]
fn placeholder_cells_render_at_scale_quickly() {
    // Smoke check: a 40x20 placeholder rectangle (800 cells × 4 chars =
    // 3200 prints) must complete promptly. Before the fast path, NFC
    // normalization on each char + per-combining-mark grapheme normalize
    // pushed this into hundreds of milliseconds; after, it should be
    // sub-10ms. We assert << 200ms to leave headroom for slow CI.
    use crate::graphics::placeholder::{number_to_diacritic, PLACEHOLDER_CHAR};

    let mut term = Terminal::new(80, 24);
    let mut buf = String::with_capacity(40 * 20 * 8);
    for r in 0..20u16 {
        for c in 0..40u16 {
            buf.push(PLACEHOLDER_CHAR);
            buf.push(number_to_diacritic(r).unwrap());
            buf.push(number_to_diacritic(c).unwrap());
            buf.push(number_to_diacritic(0).unwrap());
        }
        buf.push('\r');
        buf.push('\n');
    }

    let start = std::time::Instant::now();
    term.process(buf.as_bytes());
    let elapsed = start.elapsed();

    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "40x20 placeholder rect took {:?}, expected < 200ms",
        elapsed
    );
}

#[test]
fn scaled_kitty_placement_uses_c_r_for_rows_and_scroll() {
    let mut term = Terminal::new(80, 24);
    term.set_cell_dimensions(5, 4);
    for _ in 0..20 {
        term.process(b"\n");
    }

    // 20x12 RGB pixels (720 bytes, encoded as 960 base64 zero bytes) are
    // deliberately larger than the explicit two-column, one-row footprint.
    let payload = "A".repeat(960);
    let apc = format!("\x1b_Ga=T,f=24,i=7,s=20,v=12,c=2,r=1;{}\x1b\\", payload);
    term.process(apc.as_bytes());

    let graphic = &term.graphics.graphics_store.all_graphics()[0];
    assert_eq!(graphic.cell_dimensions, Some((5, 4)));
    assert_eq!(graphic.cell_span(5, 4), (2, 1));
    assert_eq!(graphic.height_in_rows(1, 2), 1);
    assert_eq!(term.graphics_at_row(20).len(), 1);
    assert_eq!(term.graphics_at_row(21).len(), 0);

    // A 21-line scroll fully removes the one-row placement. Pixel-derived
    // math would incorrectly retain this native 3-row image.
    term.graphics
        .graphics_store
        .adjust_for_scroll_up_with_scrollback(21, 0, 23, 0);
    assert_eq!(term.graphics_count(), 0);
    assert_eq!(term.graphics.graphics_store.scrollback_count(), 1);
}

#[test]
fn non_kitty_apc_is_left_alone() {
    let mut term = Terminal::new(80, 24);

    // ESC _ X ... ST is a non-Kitty APC. Must not panic, must not register
    // any image, and (per vte semantics) should leave the screen untouched.
    term.process(b"\x1b_Xstuff\x1b\\");

    // No image stored.
    assert!(term.graphics.graphics_store.get_kitty_image(0).is_none());
    assert!(term
        .graphics
        .graphics_store
        .all_virtual_placements()
        .is_empty());

    // First cell should still be empty/blank (default).
    let grid = term.active_grid();
    let cell = grid.get(0, 0).unwrap();
    assert_eq!(cell.c, ' ');
}

/// Herdr sends `CSI row;col H` before each `a=p` APC. The APC filter must
/// advance the passthrough bytes (cursor moves) that precede each APC so
/// slices at different rows get distinct terminal positions.
#[test]
fn interleaved_cursor_moves_produce_distinct_graphic_rows() {
    let mut term = Terminal::new(80, 24);

    // Transmit a 2×4 image (24 bytes RGB → 32 base64 chars).
    term.process(b"\x1b_Ga=t,f=24,i=9,s=2,v=4;AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\x1b\\");

    // Two placement APCs, each preceded by a cursor move to a different row.
    // Stream: CSI 5;10H → a=p(y=0,h=2) → CSI 7;10H → a=p(y=2,h=2)
    term.process(
        b"\x1b[5;10H\x1b_Ga=p,i=9,p=1,c=2,r=1,y=0,h=2\x1b\\\
          \x1b[7;10H\x1b_Ga=p,i=9,p=2,c=2,r=1,y=2,h=2\x1b\\",
    );

    let graphics = term.graphics.graphics_store.all_graphics();
    assert_eq!(graphics.len(), 2, "two slices should be stored");

    // Slice 1 should be at row 4 (0-indexed from CSI row 5).
    assert_eq!(
        graphics[0].position.1, 4,
        "first slice should be at row 4 (CSI row 5, 0-indexed)"
    );
    // Slice 2 should be at row 6 (0-indexed from CSI row 7).
    assert_eq!(
        graphics[1].position.1, 6,
        "following slice should be at row 6 (CSI row 7, 0-indexed)"
    );
}

/// A default Kitty placement moves the cursor to the first line below the
/// image (Kitty TGP cursor movement), spanning the placement's row count.
#[test]
fn placement_advances_cursor_to_line_below() {
    let mut term = Terminal::new(80, 24);
    term.set_cell_dimensions(1, 1);

    // 1×3 pixel image: cell dimensions (1,1) make the span 1 col × 3 rows.
    term.process(b"\x1b_Ga=t,f=24,i=5,s=1,v=3;AAAAAAAAAAAA\x1b\\");
    assert_eq!(
        (term.cursor().col, term.cursor().row),
        (0, 0),
        "transmit alone never moves the cursor"
    );

    term.process(b"\x1b_Ga=p,i=5\x1b\\");
    assert_eq!(
        (term.cursor().col, term.cursor().row),
        (0, 3),
        "cursor must land on the first line below the 3-row image"
    );
}

/// `C=1` suppresses the post-placement cursor move; `C=0` and an omitted `C=`
/// keep the default advance. Covers the parser field and the end-to-end path.
#[test]
fn placement_c_key_controls_cursor_movement() {
    let mut term = Terminal::new(80, 24);
    term.set_cell_dimensions(1, 1);
    term.process(b"\x1b_Ga=t,f=24,i=5,s=1,v=3;AAAAAAAAAAAA\x1b\\");

    term.process(b"\x1b_Ga=p,i=5,C=1\x1b\\");
    assert_eq!(
        (term.cursor().col, term.cursor().row),
        (0, 0),
        "C=1 must suppress the cursor move"
    );
    assert!(
        term.graphics.graphics_store.all_graphics().len() == 1,
        "C=1 suppresses only the cursor move, not the placement"
    );

    term.process(b"\x1b_Ga=p,i=5,C=0\x1b\\");
    assert_eq!(
        (term.cursor().col, term.cursor().row),
        (0, 3),
        "C=0 keeps the default (cursor advances)"
    );

    term.process(b"\x1b_Ga=p,i=5\x1b\\");
    assert_eq!(
        (term.cursor().col, term.cursor().row),
        (0, 6),
        "omitted C= keeps the default; advances accumulate across placements"
    );
}

/// The post-placement advance flows through the ordinary newline path, so a
/// placement that runs into the scroll region's bottom margin scrolls the
/// region instead of moving the cursor past it.
#[test]
fn placement_advance_respects_scroll_region() {
    let mut term = Terminal::new(80, 24);
    // Scroll region rows 0..=9 (1-indexed 1;10). Park the cursor on the
    // region's last row and place a 3-row image: two of the three advance
    // newlines scroll the region.
    term.set_cell_dimensions(1, 1);
    term.process(b"\x1b[1;10r\x1b[10;1H");
    assert_eq!((term.cursor().col, term.cursor().row), (0, 9));

    term.process(b"\x1b_Ga=t,f=24,i=5,s=1,v=3;AAAAAAAAAAAA\x1b\\");
    term.process(b"\x1b_Ga=p,i=5\x1b\\");

    assert_eq!(
        (term.cursor().col, term.cursor().row),
        (0, 9),
        "cursor clamps to the scroll region's bottom margin after scrolling"
    );
    // The scrolled placement rides the scroll like any multi-row write:
    // placed at the region's bottom row, each advance newline scrolls it up.
    assert_eq!(
        term.graphics_at_row(6).len(),
        1,
        "placement moved up with the scroll"
    );
    assert_eq!(term.graphics_at_row(9).len(), 0);
}

/// Virtual placements (U=1) occupy cells via placeholder bookkeeping but do
/// not move the cursor — kitty applies the same rule to unicode placements.
#[test]
fn virtual_placement_does_not_advance_cursor() {
    let mut term = Terminal::new(80, 24);
    term.set_cell_dimensions(1, 1);
    term.process(b"\x1b_Ga=t,f=24,i=5,s=1,v=3;AAAAAAAAAAAA\x1b\\");

    term.process(b"\x1b_Ga=p,i=5,U=1,c=2,r=2\x1b\\");
    assert_eq!(
        (term.cursor().col, term.cursor().row),
        (0, 0),
        "U=1 virtual placement must not move the cursor"
    );
    assert!(
        !term
            .graphics
            .graphics_store
            .all_virtual_placements()
            .is_empty(),
        "virtual placement is still registered"
    );
}

/// a=T (transmit-and-display) and a=p (put) must emit GraphicsAdded like the
/// Sixel (DCS) and iTerm2 inline paths do — otherwise observers subscribed to
/// graphics_added and the streaming server's graphics subscribers never hear
/// kitty placements (a=t is transmit-only and displays nothing, so it stays
/// silent). The event carries the placement row, captured before the cursor
/// advance, plus the store id the frame's pixels are fetched by.
#[test]
fn display_paths_emit_graphics_added() {
    use crate::terminal::TerminalEvent;

    let mut term = Terminal::new(80, 24);
    term.set_cell_dimensions(1, 1);

    // a=T: transmit a 2x2 image and display it at the cursor (0, 0).
    term.process(b"\x1b_Ga=T,f=24,i=42,s=2,v=2;AAAAAAAAAAAAAAAA\x1b\\");
    let (image_id, row) = term
        .poll_events()
        .into_iter()
        .find_map(|e| match e {
            TerminalEvent::GraphicsAdded { image_id, row } => Some((image_id, row)),
            _ => None,
        })
        .expect("a=T must emit GraphicsAdded");
    assert_eq!(row, 0, "a=T at cursor (0, 0) reports the placement row");
    assert!(
        term.all_graphics().iter().any(|g| g.id == image_id),
        "the event's image_id must resolve to the stored graphic"
    );

    // a=p: re-displaying the stored image is a new placement at the
    // current cursor row.
    let row_before = term.cursor().row;
    term.process(b"\x1b_Ga=p,i=42\x1b\\");
    let (image_id, row) = term
        .poll_events()
        .into_iter()
        .find_map(|e| match e {
            TerminalEvent::GraphicsAdded { image_id, row } => Some((image_id, row)),
            _ => None,
        })
        .expect("a=p must emit GraphicsAdded");
    assert_eq!(row, row_before, "a=p reports the placement row");
    assert!(
        term.all_graphics().iter().any(|g| g.id == image_id),
        "the re-display's image_id must resolve too"
    );
}

/// Card 01a0d9e6f012, criterion 3: after displaying an image the cursor row
/// must match between a daemon-side terminal and the client-side mirror
/// rendering it. Both derive rows from the cell size, so a terminal whose
/// host reported real text-area pixels (`set_pixel_size`, what the daemon's
/// cell-pixel resize drives on `refresh-client -p`) advances
/// by pixel-height / cell-height — not by the (1, 2) no-information default,
/// which would put the daemon dozens of rows past the mirror.
#[test]
fn image_cursor_advance_uses_the_reported_cell_size() {
    let mut term = Terminal::new(80, 24);
    // The client's metrics: an 80x24 grid at 12x24 px cells.
    term.set_pixel_size(80 * 12, 24 * 24);
    assert_eq!(
        term.graphics.cell_dimensions,
        (12, 24),
        "reporting text-area pixels derives the graphics cell size"
    );

    // a=T transmits and displays a 2x24 px image: 2*24*3 = 144 zero bytes
    // = 192 base64 'A' chars. The length is computed, not hand-counted —
    // a payload short of the declared dimensions is silently rejected (see
    // `short_payload_for_declared_dims_is_silently_rejected` below).
    let sequence = format!("\x1b_Ga=T,f=24,i=7,s=2,v=24;{}\x1b\\", "A".repeat(192));
    term.process(sequence.as_bytes());
    assert_eq!(
        term.cursor().row, 1,
        "a 24 px image over 24 px cells advances one row — the mirror's advance, where the (1, 2) default would advance 12 and desync the grids"
    );
}

/// Card 01a0db7800637762b6c3189dee5c9189: a 1-wide, 24-tall RGB image
/// (`s=1,v=24`, 1*24*3 = 72 bytes = exactly 96 base64 chars) must store a
/// graphic and emit GraphicsAdded like every other well-formed shape — the
/// card's "silently produces no graphic" did not reproduce at HEAD in any
/// context (fresh terminal, with/without `set_pixel_size`, parser-direct).
/// Pins the shape so a regression of exactly this dimension pair is caught.
#[test]
fn w1_h24_exact_payload_stores_graphic_and_emits_event() {
    use crate::terminal::TerminalEvent;

    let mut term = Terminal::new(80, 24);
    term.set_pixel_size(80 * 12, 24 * 24);

    let sequence = format!("\x1b_Ga=T,f=24,i=7,s=1,v=24;{}\x1b\\", "A".repeat(96));
    term.process(sequence.as_bytes());

    let graphics = term.graphics.graphics_store.all_graphics();
    assert_eq!(graphics.len(), 1, "the 1x24 placement must be stored");
    assert_eq!(
        (graphics[0].width, graphics[0].height),
        (1, 24),
        "stored graphic carries the transmitted pixel dimensions"
    );
    assert!(
        term.poll_events()
            .into_iter()
            .any(|e| matches!(e, TerminalEvent::GraphicsAdded { .. })),
        "a=T must emit GraphicsAdded for the 1x24 shape"
    );
    assert_eq!(
        term.cursor().row,
        1,
        "24 px over 24 px cells advances one row, same rule as the 2x24 shape"
    );
}

/// The rejection the filing session actually hit (misattributed to 1x24):
/// a payload whose decoded length disagrees with the declared dimensions is
/// rejected by `KittyParser::decode_pixels` ("Data size mismatch") inside
/// `build_graphic`, whose error the terminal layer swallows by design
/// ("Errors here are non-fatal" — a malformed graphic must never kill the
/// emulator). The rejection is silent on purpose: no graphic, no event, no
/// cursor move. Kitty TGP error replies (`_G...;ENOCI`-style APC responses)
/// are a separate, unimplemented contract.
#[test]
fn short_payload_for_declared_dims_is_silently_rejected() {
    use crate::terminal::TerminalEvent;

    let mut term = Terminal::new(80, 24);
    term.set_pixel_size(80 * 12, 24 * 24);

    // 96 chars decode to 72 bytes, but s=2,v=24 RGB declares 2*24*3 = 144.
    let sequence = format!("\x1b_Ga=T,f=24,i=7,s=2,v=24;{}\x1b\\", "A".repeat(96));
    term.process(sequence.as_bytes());

    assert!(
        term.graphics.graphics_store.all_graphics().is_empty(),
        "mismatched payload must not produce a placement"
    );
    assert!(
        !term
            .poll_events()
            .into_iter()
            .any(|e| matches!(e, TerminalEvent::GraphicsAdded { .. })),
        "no GraphicsAdded for a rejected graphic"
    );
    assert_eq!(
        (term.cursor().col, term.cursor().row),
        (0, 0),
        "a rejected graphic never moves the cursor"
    );
}

/// A program that animates one image by editing its root frame, as kitty-doom
/// does (`a=T` sized in cells with `C=1`, then `a=f,r=1` and `a=a,c=1` for every frame, all
/// sent in chunks), keeps one placement at home with its cell size, and the cursor stays.
#[test]
fn root_frame_edits_repaint_the_placement_in_place() {
    const ST: &str = "\x1b\\";
    let mut term = Terminal::new(80, 24);
    term.set_cell_dimensions(10, 20);
    // A 4×2 RGB image is 24 bytes, 32 base64 characters: two chunks of 12 bytes each.
    let chunks = |value: u8| {
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [value; 24]);
        (b64[..16].to_string(), b64[16..].to_string())
    };
    let (first, rest) = chunks(1);
    term.process(b"\x1b[2J\x1b[H");
    term.process(
        format!("\x1b_Ga=T,i=9,f=24,s=4,v=2,q=2,c=80,r=24,C=1,m=1;{first}{ST}\x1b_Gm=0;{rest}{ST}")
            .as_bytes(),
    );
    let placed = term.graphics.graphics_store.all_graphics()[0].id;

    for value in 2..=4u8 {
        let (first, rest) = chunks(value);
        term.process(
            format!(
                "\x1b_Ga=f,r=1,i=9,f=24,q=2,x=0,y=0,s=4,v=2,m=1;{first}{ST}\
                 \x1b_Ga=f,r=1,q=2,m=0;{rest}{ST}\x1b_Ga=a,q=2,c=1,i=9;{ST}"
            )
            .as_bytes(),
        );
        let graphics = term.graphics.graphics_store.all_graphics();
        assert_eq!(graphics.len(), 1, "frame {value}: still one placement");
        let graphic = &graphics[0];
        assert_eq!(graphic.id, placed);
        assert_eq!(graphic.position, (0, 0));
        assert_eq!(
            (graphic.placement.columns, graphic.placement.rows),
            (Some(80), Some(24))
        );
        assert!(
            graphic
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [value, value, value, 255]),
            "frame {value} shows"
        );
        assert_eq!((term.cursor().col, term.cursor().row), (0, 0));
    }
}

#[test]
fn frame_edits_and_frame_switches_freeze_the_scrollback_copy() {
    // Kitty's model freezes history: a scrollback copy keeps the frame it
    // showed at scroll time, even after the image is edited or switches
    // frames, while live placements follow the current frame.
    let mut term = Terminal::new(80, 24);
    let red = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        [255u8, 0, 0, 255],
    );
    let green = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        [0u8, 255, 0, 255],
    );
    let blue = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        [0u8, 0, 255, 255],
    );

    // Place a red image (row 0) and scroll it into history.
    term.process(format!("\x1b_Ga=T,f=32,s=1,v=1,i=7;{red}\x1b\\").as_bytes());
    term.process(b"\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n");
    assert!(
        term.graphics
            .graphics_store
            .scrollback_entries()
            .iter()
            .any(|g| g.kitty_image_id == Some(7)),
        "the placement should have scrolled into history"
    );

    // A second, live placement of the same image on the new screen.
    term.process(b"\x1b_Ga=p,i=7,p=2;\x1b\\");

    // Edit the root frame in place: the live placement follows, the
    // scrollback copy stays frozen at red.
    term.process(format!("\x1b_Ga=f,f=32,s=1,v=1,i=7,r=1,X=1;{green}\x1b\\").as_bytes());
    let store = &term.graphics.graphics_store;
    let live = store
        .all_graphics()
        .iter()
        .find(|g| g.kitty_image_id == Some(7))
        .expect("live placement");
    assert_eq!(
        live.pixels.as_slice(),
        [0, 255, 0, 255],
        "live placement shows the edit"
    );
    let scrolled = store
        .scrollback_entries()
        .iter()
        .find(|g| g.kitty_image_id == Some(7))
        .expect("scrollback copy");
    assert_eq!(
        scrolled.pixels.as_slice(),
        [255, 0, 0, 255],
        "scrollback copy must stay frozen at the frame it showed at scroll time"
    );

    // A frame switch (a=a,c=N) likewise leaves the scrollback copy alone.
    // Frame 2 carries blue so a follow would repaint the scrollback copy to
    // blue and the freeze assertion below would catch it.
    term.process(format!("\x1b_Ga=f,f=32,s=1,v=1,i=7;{blue}\x1b\\").as_bytes());
    term.process(b"\x1b_Ga=a,i=7,c=2;\x1b\\");
    let store = &term.graphics.graphics_store;
    let live = store
        .all_graphics()
        .iter()
        .find(|g| g.kitty_image_id == Some(7))
        .unwrap();
    assert_eq!(
        live.pixels.as_slice(),
        [0, 0, 255, 255],
        "frame switch shows frame 2"
    );
    let scrolled = store
        .scrollback_entries()
        .iter()
        .find(|g| g.kitty_image_id == Some(7))
        .unwrap();
    assert_eq!(
        scrolled.pixels.as_slice(),
        [255, 0, 0, 255],
        "scrollback copy still frozen at its original frame"
    );
}

/// RC-001: `r=`/`c=` come from program output and must not size a loop.
#[test]
fn huge_kitty_placement_span_is_bounded() {
    let mut term = Terminal::with_scrollback(80, 24, 100_000);
    term.process(b"\x1b_Ga=T,f=24,i=1,s=1,v=1,r=60000,c=60000;AAAA\x1b\\");

    assert!(
        term.grid().scrollback_len() <= crate::graphics::MAX_PLACEMENT_LINE_FEEDS,
        "scrolled {} lines",
        term.grid().scrollback_len()
    );
    let graphic = &term.graphics.graphics_store.all_graphics()[0];
    let (cols, rows) = graphic.cell_span(10, 20);
    assert!(cols <= crate::graphics::MAX_IMAGE_DIMENSION);
    assert!(rows <= crate::graphics::MAX_IMAGE_DIMENSION);
}

// --- decoded pixels follow the bytes received ---

/// A GIF with a `width`x`height` logical screen and one `frame`-sized frame.
fn small_gif(width: u16, height: u16, frame: (u16, u16)) -> Vec<u8> {
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&width.to_le_bytes());
    gif.extend_from_slice(&height.to_le_bytes());
    gif.extend_from_slice(b"\x80\0\0\0\0\0\xff\0\0,\0\0\0\0");
    gif.extend_from_slice(&frame.0.to_le_bytes());
    gif.extend_from_slice(&frame.1.to_le_bytes());
    gif.extend_from_slice(b"\0\x02\x02\x44\x01\0;");
    gif
}

fn flat_image(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, height)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

fn base64_of(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn kitty_image_command(keys: &str, data: &[u8]) -> Vec<u8> {
    format!("\x1b_Ga=t,f=100,{keys};{}\x1b\\", base64_of(data)).into_bytes()
}

fn iterm_image_command(data: &[u8]) -> Vec<u8> {
    format!("\x1b]1337;File=inline=1:{}\x07", base64_of(data)).into_bytes()
}

/// Full decodes started while processing `command` `count` times.
fn decodes(term: &mut Terminal, command: &[u8], count: usize) -> usize {
    let before = crate::graphics::IMAGE_DECODES.get();
    for _ in 0..count {
        term.process(command);
    }
    crate::graphics::IMAGE_DECODES.get() - before
}

fn budget_events(term: &mut Terminal) -> usize {
    term.poll_events()
        .iter()
        .filter(|event| event.kind() == crate::terminal::TerminalEventKind::OutputBudgetExceeded)
        .count()
}

#[test]
fn a_flood_of_huge_blank_gifs_decodes_at_most_three_times() {
    let mut term = Terminal::new(80, 24);
    let gif = small_gif(5700, 5700, (1, 1));
    let command = kitty_image_command("i=1", &gif);
    assert!(decodes(&mut term, &command, 70) <= 3);
    assert!(budget_events(&mut term) >= 1);
    let replies = String::from_utf8(term.drain_responses()).unwrap();
    assert!(replies.contains("i=1;EINVAL"), "{}", &replies[..80]);
}

#[test]
fn a_reset_does_not_refill_the_decode_allowance() {
    let mut term = Terminal::new(80, 24);
    let mut command = kitty_image_command("i=1,q=2", &small_gif(5700, 5700, (1, 1)));
    command.extend_from_slice(b"\x1bc");
    assert!(decodes(&mut term, &command, 70) <= 3);
}

#[test]
fn a_flood_of_blank_iterm_images_is_bounded() {
    let mut term = Terminal::new(80, 24);
    let command = iterm_image_command(&small_gif(5700, 5700, (1, 1)));
    assert!(decodes(&mut term, &command, 70) <= 3);
    let events = term.poll_events();
    for kind in [
        crate::terminal::TerminalEventKind::OutputBudgetExceeded,
        crate::terminal::TerminalEventKind::InlineImageDropped,
    ] {
        assert!(events.iter().any(|event| event.kind() == kind), "{kind:?}");
    }
}

#[test]
fn a_flood_of_blank_webp_images_is_bounded() {
    let mut term = Terminal::new(80, 24);
    let webp = flat_image(4000, 4000, image::ImageFormat::WebP);
    let command = kitty_image_command("i=1,q=2", &webp);
    let allowed = (64 * 1024 * 1024 + 20 * command.len() * 1024) / (4000 * 4000);
    assert!(decodes(&mut term, &command, 20) <= allowed);
}

#[test]
fn flat_pngs_of_a_normal_size_all_show() {
    let mut term = Terminal::new(80, 24);
    let png = flat_image(1000, 1000, image::ImageFormat::Png);
    let command = kitty_image_command("i=1", &png);
    assert_eq!(decodes(&mut term, &command, 50), 50);
    assert_eq!(term.drain_responses(), b"\x1b_Gi=1;OK\x1b\\".repeat(50));
}

#[test]
fn one_image_of_the_maximum_size_fits() {
    let mut term = Terminal::new(80, 24);
    let png = flat_image(8192, 8192, image::ImageFormat::Png);
    term.process(&kitty_image_command("i=1", &png));
    assert_eq!(term.drain_responses(), b"\x1b_Gi=1;OK\x1b\\");
}

#[test]
fn output_bytes_earn_the_decode_allowance_back() {
    let mut term = Terminal::new(80, 24);
    let command = kitty_image_command("i=1,q=2", &small_gif(5700, 5700, (1, 1)));
    decodes(&mut term, &command, 10);
    // 1024 pixels per byte: 32 KiB of text pays for one more 5700x5700 image.
    term.process(&b"x\r\n".repeat(11_000));
    assert_eq!(decodes(&mut term, &command, 1), 1);
}

#[test]
fn a_gif_frame_far_larger_than_its_screen_is_refused() {
    let mut term = Terminal::new(80, 24);
    term.process(&kitty_image_command("i=1", &small_gif(1, 1, (4000, 4000))));
    let replies = String::from_utf8(term.drain_responses()).unwrap();
    assert!(replies.contains("limit"), "{replies}");
}

#[test]
fn a_declared_sixel_raster_falls_back_to_the_drawn_size_when_short() {
    let mut term = Terminal::new(80, 24);
    term.set_sixel_limits(4096, 4096, 10_000);
    let command = b"\x1bPq\"1;1;4096;4096#0;2;100;0;0#0~~~~\x1b\\";
    for _ in 0..10 {
        term.process(command);
    }
    let graphics = term.graphics.graphics_store.all_graphics();
    assert_eq!((graphics[0].width, graphics[0].height), (4096, 4096));
    let last = graphics.last().unwrap();
    assert_eq!((last.width, last.height), (4, 6));
}

/// The decoder's allocation bound leaves room for the widest formats.
#[test]
fn deep_png_and_tiff_images_stay_inside_the_decoder_bound() {
    for side in [1, 700] {
        let deep = image::DynamicImage::new_rgba16(side, side);
        for format in [image::ImageFormat::Png, image::ImageFormat::Tiff] {
            let mut bytes = std::io::Cursor::new(Vec::new());
            deep.write_to(&mut bytes, format).unwrap();
            let decoded = crate::graphics::decode_bounded_rgba(&bytes.into_inner(), None);
            assert!(decoded.is_ok(), "{side} {format:?}: {:?}", decoded.err());
        }
    }
}

// --- frame edits cost their rectangle ---

/// A terminal showing a `side`x`side` opaque black image with id 1.
fn terminal_with_image(side: usize) -> Terminal {
    let mut term = Terminal::new(80, 24);
    let data = base64_of(&[0, 0, 0, 255].repeat(side * side));
    term.process(format!("\x1b_Ga=T,i=1,q=2,C=1,s={side},v={side};{data}\x1b\\").as_bytes());
    term
}

fn one_pixel_edit(x: usize) -> Vec<u8> {
    format!("\x1b_Ga=f,i=1,r=1,x={x},s=1,v=1,q=2;/wAA/w==\x1b\\").into_bytes()
}

fn image_pixels(term: &Terminal) -> std::sync::Arc<Vec<u8>> {
    term.graphics
        .graphics_store
        .get_kitty_image(1)
        .expect("image 1")
        .2
}

fn drain_decode_allowance(term: &Terminal) {
    let budget = &term.output_budget.budget;
    for bit in (0..40).rev() {
        while budget.spend_pixels(1 << bit).is_ok() {}
    }
}

#[test]
fn frame_edits_keep_the_pixel_buffer() {
    let mut term = terminal_with_image(64);
    let data = image_pixels(&term).as_ptr();
    for x in 0..400 {
        term.process(&one_pixel_edit(x % 64));
    }
    let pixels = image_pixels(&term);
    assert_eq!(pixels.as_ptr(), data);
    assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
    let placed = &term.graphics.graphics_store.all_graphics()[0];
    assert!(std::sync::Arc::ptr_eq(&placed.pixels, &pixels));
}

#[test]
fn a_held_snapshot_keeps_its_pixels_over_an_edit() {
    let mut term = terminal_with_image(4);
    let snapshot = image_pixels(&term);
    term.process(&one_pixel_edit(0));
    assert_eq!(&snapshot[..4], &[0, 0, 0, 255]);
    assert_eq!(&image_pixels(&term)[..4], &[255, 0, 0, 255]);
}

#[test]
fn edits_after_scroll_off_copy_the_canvas_once() {
    let mut term = terminal_with_image(1000);
    term.process(&b"\r\n".repeat(600));
    assert_eq!(term.graphics.graphics_store.scrollback_count(), 1);
    drain_decode_allowance(&term);
    term.process(&b"x\r\n".repeat(1000));
    for x in 0..400 {
        term.process(&one_pixel_edit(x));
    }
    assert_eq!(&image_pixels(&term)[399 * 4..400 * 4], &[255, 0, 0, 255]);
}

#[test]
fn appended_canvases_spend_the_decode_allowance() {
    let mut term = terminal_with_image(1000);
    drain_decode_allowance(&term);
    term.poll_events();
    for _ in 0..10 {
        term.process(b"\x1b_Ga=f,i=1,s=1,v=1;/wAA/w==\x1b\\");
    }
    let frames = term
        .graphics
        .graphics_store
        .get_animation(1)
        .map_or(1, |animation| animation.frame_count());
    assert_eq!(frames, 1);
    assert!(budget_events(&mut term) >= 1);
}

// --- m= defaults to 0 ---

const RED_PIXEL: &str = "/wAA/w==";

#[test]
fn an_interrupted_chunked_upload_does_not_swallow_later_images() {
    for id in ["", ",i=5"] {
        let mut term = Terminal::new(80, 24);
        term.process(format!("\x1b_Ga=T{id},s=2,v=2,m=1;{RED_PIXEL}\x1b\\").as_bytes());
        let complete = format!("\x1b_Ga=T{id},s=1,v=1;{RED_PIXEL}\x1b\\");
        // The first retry ends the cut transmission, as in kitty.
        term.process(complete.as_bytes());
        term.drain_responses();
        term.process(complete.as_bytes());
        assert_eq!(term.graphics_count(), 1, "{id:?}");
        if !id.is_empty() {
            assert_eq!(term.drain_responses(), b"\x1b_Gi=5;OK\x1b\\");
        }
    }
}

// --- commands that name no image are not answered ---

fn reply_to(command: &str) -> Vec<u8> {
    let mut term = Terminal::new(80, 24);
    term.process(format!("\x1b_G{command}\x1b\\").as_bytes());
    term.drain_responses()
}

#[test]
fn commands_without_an_image_id_are_not_answered() {
    for command in [
        "a=T,s=1,v=1;/wAA/w==",
        "a=T,i=0,s=1,v=1;/wAA/w==",
        "a=T,s=9,v=9;/wAA/w==",
        "a=T,s=1,v=1;!!!!",
        "a=d",
        "a=d,d=A",
    ] {
        assert_eq!(reply_to(command), b"", "{command}");
    }
    assert_eq!(reply_to("a=T,i=3,s=1,v=1;/wAA/w=="), b"\x1b_Gi=3;OK\x1b\\");
    assert!(reply_to("a=T,i=3,s=9,v=9;/wAA/w==").starts_with(b"\x1b_Gi=3;EINVAL"));
    assert!(reply_to("a=T,i=3,s=1,v=1;!!!!").starts_with(b"\x1b_Gi=3;EINVAL"));
    assert_eq!(reply_to("a=d,d=I,i=3"), b"");
    assert!(reply_to("a=d,d=f").is_empty());
}

/// The chunks left over from a failed first chunk carry neither q= nor i=.
#[test]
fn later_chunks_of_a_quiet_failed_upload_are_silent() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=T,q=2,s=2,v=2,m=1;!!!!\x1b\\");
    term.process(b"\x1b_Gm=1;/wAA/w==\x1b\\\x1b_Gm=0;/wAA/w==\x1b\\");
    assert_eq!(term.drain_responses(), b"");
}

// --- image base64 ignores the spare bits ---

/// `APP=` has bits set past its last byte, where the canonical form is `APM=`;
/// chafa sends it.
#[test]
fn kitty_base64_with_spare_bits_set_decodes() {
    for (last, blue) in [("AP8=", 255), ("APM=", 243), ("APP=", 243), ("APP", 243)] {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b_Ga=t,i=1,f=32,s=1,v=2,m=1;/wAA////\x1b\\");
        term.process(format!("\x1b_Gm=0;{last}\x1b\\").as_bytes());
        let image = term.graphics.graphics_store.get_kitty_image(1);
        let pixels = image.expect(last).2;
        assert_eq!(
            pixels.as_slice(),
            [255, 0, 0, 255, 255, 255, 0, blue],
            "{last}"
        );
    }
}

/// The base64 of `data` with its last character's spare bits set.
fn with_spare_bits(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = base64_of(data).into_bytes();
    let at = encoded.iter().rposition(|&c| c != b'=').unwrap();
    assert!(at + 1 < encoded.len(), "needs padding to have spare bits");
    let value = ALPHABET.iter().position(|&c| c == encoded[at]).unwrap();
    encoded[at] = ALPHABET[value | 1];
    String::from_utf8(encoded).unwrap()
}

#[test]
fn iterm_base64_with_spare_bits_set_decodes() {
    let mut png = flat_image(2, 2, image::ImageFormat::Png);
    while png.len() % 3 == 0 {
        png.push(0);
    }
    let data = with_spare_bits(&png);
    let name = with_spare_bits(b"a.png");
    let size = png.len();

    let mut term = Terminal::new(80, 24);
    term.process(format!("\x1b]1337;File=inline=1:{data}\x07").as_bytes());
    assert_eq!(term.graphics_count(), 1, "File=");

    term.process(format!("\x1b]1337;MultipartFile=inline=1;size={size}\x07").as_bytes());
    term.process(format!("\x1b]1337;FilePart={data}\x07\x1b]1337;FileEnd\x07").as_bytes());
    assert_eq!(term.graphics_count(), 2, "FilePart=");

    term.poll_events();
    term.process(format!("\x1b]1337;File=name={name};inline=0:{data}\x07").as_bytes());
    let events = term.poll_events();
    assert!(
        events.iter().any(|event| matches!(
            event,
            crate::terminal::TerminalEvent::FileTransferStarted { filename, .. }
                if filename.as_deref() == Some("a.png")
        )),
        "{events:?}"
    );
}

// --- a=q answers what the transmission would ---

#[test]
fn a_query_answers_the_error_its_transmission_would() {
    for command in [
        "i=9,a=q,t=s,s=1,v=1;/wAA/w==",
        "i=9,a=q,s=10,v=10;/wAA/w==",
        "i=9,a=q,f=100;bm90IGEgcG5n",
        "i=9,a=q",
    ] {
        let reply = reply_to(command);
        assert!(
            reply.starts_with(b"\x1b_Gi=9;EINVAL:"),
            "{command}: {reply:?}"
        );
    }
}

#[test]
fn a_failing_query_without_an_id_is_answered() {
    let reply = reply_to("a=q,s=9,v=9;/wAA/w==");
    assert!(reply.starts_with(b"\x1b_G;EINVAL:"), "{reply:?}");
}

#[test]
fn a_valid_query_stores_nothing_and_leaves_the_image_with_its_id() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=t,i=9,s=1,v=1,q=2;/wAA/w==\x1b\\");
    term.process(b"\x1b_Ga=q,i=9,s=1,v=2;/wAA/wAA//8=\x1b\\");
    assert_eq!(term.drain_responses(), b"\x1b_Gi=9;OK\x1b\\");
    let image = term.graphics.graphics_store.get_kitty_image(9).unwrap();
    assert_eq!((image.0, image.1), (1, 1));
    assert_eq!(term.graphics_count(), 0);
}

#[test]
fn a_file_query_without_full_file_access_says_nothing_about_files() {
    let file = tempfile::Builder::new()
        .prefix("tty-graphics-protocol-")
        .tempfile()
        .unwrap();
    std::fs::write(file.path(), [255, 0, 0, 255]).unwrap();
    let missing = file.path().with_file_name("tty-graphics-protocol-missing");
    for medium in ["t", "f"] {
        let answer = |path: &std::path::Path| {
            let path = base64_of(path.to_str().unwrap().as_bytes());
            reply_to(&format!("i=9,a=q,t={medium},s=1,v=1;{path}"))
        };
        let existing = answer(file.path());
        assert!(existing.starts_with(b"\x1b_Gi=9;EINVAL:"), "{existing:?}");
        assert_eq!(existing, answer(&missing), "t={medium}");
    }
    assert!(file.path().exists());
}

#[test]
fn a_file_query_with_full_file_access_has_one_read_error() {
    let file = tempfile::Builder::new()
        .prefix("tty-graphics-protocol-")
        .tempfile()
        .unwrap();
    std::fs::write(file.path(), [255, 0, 0, 255]).unwrap();
    let answer = |medium: &str, path: &std::path::Path| {
        let mut term = Terminal::new(80, 24);
        term.set_allow_file_media(crate::graphics::kitty::FileMediaMode::All);
        let path = base64_of(path.to_str().unwrap().as_bytes());
        term.process(format!("\x1b_Gi=9,a=q,t={medium},s=1,v=1;{path}\x1b\\").as_bytes());
        term.drain_responses()
    };
    for medium in ["t", "f"] {
        assert_eq!(answer(medium, file.path()), b"\x1b_Gi=9;OK\x1b\\");
        assert!(file.path().exists(), "a query deletes nothing");
        let missing = answer(
            medium,
            &file.path().with_file_name("tty-graphics-protocol-no"),
        );
        let directory = answer(medium, file.path().parent().unwrap());
        assert!(missing.starts_with(b"\x1b_Gi=9;EINVAL:"), "{missing:?}");
        assert_eq!(missing, directory, "t={medium}");
    }
}

#[test]
fn queries_spend_the_decode_allowance() {
    let mut term = Terminal::new(80, 24);
    let gif = base64_of(&small_gif(5700, 5700, (1, 1)));
    let command = format!("\x1b_Ga=q,i=1,f=100;{gif}\x1b\\").into_bytes();
    assert!(decodes(&mut term, &command, 70) <= 3);
    assert!(budget_events(&mut term) >= 1);
}

fn kitty(term: &mut Terminal, command: &str) -> String {
    term.process(format!("\x1b_G{command}\x1b\\").as_bytes());
    String::from_utf8(term.drain_responses()).unwrap()
}

#[test]
fn a_delete_that_matches_nothing_does_no_parent_work() {
    let mut term = Terminal::with_scrollback(20, 8, 50);
    kitty(&mut term, "a=T,f=32,s=1,v=1,i=1,p=1,q=2,C=1;/wAA/w==");
    kitty(&mut term, "a=p,i=1,p=2,P=1,Q=1,H=2,V=1,q=2");
    kitty(&mut term, "a=p,i=1,p=3,U=1,q=2");
    term.process(b"\x1b[6;10H");
    let settled = term.graphics_store().relative_passes();
    for delete in [
        "d=i,i=9",
        "d=I,i=9",
        "d=i,i=1,p=99",
        "d=I,i=1,p=99",
        "d=r,x=50,y=60",
        "d=R,x=50,y=60",
        "d=c",
        "d=C",
        "d=p,x=15,y=7",
        "d=P,x=15,y=7",
        "d=q,x=15,y=7,z=0",
        "d=Q,x=15,y=7,z=0",
        "d=x,x=19",
        "d=X,x=19",
        "d=y,y=8",
        "d=Y,y=8",
        "d=z,z=77",
        "d=Z,z=77",
        "d=f,i=9",
        "d=F,i=9",
    ] {
        for _ in 0..1000 {
            kitty(&mut term, &format!("a=d,{delete},q=2"));
        }
        assert_eq!(term.graphics_store().relative_passes(), settled, "{delete}");
    }
    assert_eq!(term.graphics_count(), 2);
}

#[test]
fn deleting_a_virtual_parent_removes_its_child() {
    for delete in [
        "d=i,i=2",
        "d=I,i=2",
        "d=i,i=2,p=1",
        "d=I,i=2,p=1",
        "d=r,x=2,y=2",
        "d=R,x=2,y=2",
    ] {
        let mut term = Terminal::new(20, 8);
        kitty(&mut term, "a=t,f=32,s=1,v=1,i=1,q=2;/wAA/w==");
        kitty(&mut term, "a=t,f=32,s=1,v=1,i=2,q=2;/wAA/w==");
        kitty(&mut term, "a=p,i=2,p=1,U=1,q=2");
        kitty(&mut term, "a=p,i=1,p=1,P=2,Q=1,q=2");
        assert_eq!(term.graphics_count(), 1, "{delete}");
        kitty(&mut term, &format!("a=d,{delete},q=2"));
        assert_eq!(term.graphics_count(), 0, "{delete}");
        assert_eq!(term.graphics_store().all_virtual_placements().len(), 0);
    }
}

/// An animation command with `keys`, `a=<action>` put at `at`, its payload
/// split over `chunks`; what it left behind.
fn animation_outcome(action: char, keys: &[&str], at: usize, chunks: usize) -> String {
    let mut term = Terminal::new(80, 24);
    let red = base64_of(&[255, 0, 0, 255, 255, 0, 0, 255]);
    let green = [0, 255, 0, 255, 0, 255, 0, 255];
    kitty(&mut term, &format!("a=T,f=32,s=2,v=1,i=1,q=2;{red}"));
    for _ in 0..2 {
        kitty(
            &mut term,
            &format!("a=f,f=32,s=2,v=1,i=1,z=40,q=2;{}", base64_of(&green)),
        );
    }
    let mut keys: Vec<String> = keys.iter().map(|key| key.to_string()).collect();
    keys.insert(at, format!("a={action}"));
    let keys = keys.join(",");
    let reply = if action != 'f' {
        kitty(&mut term, &keys)
    } else if chunks == 1 {
        kitty(&mut term, &format!("{keys};{}", base64_of(&green)))
    } else {
        let first = kitty(&mut term, &format!("{keys},m=1;{}", base64_of(&green[..3])));
        first + &kitty(&mut term, &format!("m=0;{}", base64_of(&green[3..])))
    };
    let animation = term.graphics_store().get_animation(1).unwrap();
    let mut frames: Vec<_> = animation
        .frames
        .values()
        .map(|f| (f.frame_number, f.delay_ms, f.gapless, f.pixels.to_vec()))
        .collect();
    frames.sort();
    format!(
        "{reply:?} {:?} loops={} current={} shown={:?} root={:?} {frames:?}",
        animation.state,
        animation.loop_count,
        animation.current_frame,
        term.all_graphics()[0].pixels,
        term.graphics_store().get_kitty_image(1),
    )
}

#[test]
fn animation_keys_mean_the_same_wherever_a_stands() {
    let cases: [(char, &[&str]); 4] = [
        ('f', &["i=1", "r=1", "X=1", "s=2", "v=1"]),
        ('f', &["i=1", "c=1", "z=70", "Y=255", "s=2", "v=1", "f=32"]),
        ('a', &["i=1", "s=3", "v=5"]),
        ('a', &["i=1", "c=2", "r=2", "z=90"]),
    ];
    for (action, keys) in cases {
        for chunks in [1, 2] {
            let first = animation_outcome(action, keys, 0, chunks);
            for at in [keys.len() / 2, keys.len()] {
                let moved = animation_outcome(action, keys, at, chunks);
                assert_eq!(moved, first, "a={action},{keys:?} at {at}, {chunks}");
            }
        }
    }
}

#[test]
fn deleting_the_frames_puts_the_image_back_on_screen() {
    for delete in ["f", "F"] {
        let mut term = Terminal::with_scrollback(20, 8, 50);
        kitty(&mut term, "a=T,f=32,s=1,v=1,i=1,p=1,C=1,q=2;/wAA/w==");
        kitty(&mut term, "a=f,f=32,s=1,v=1,i=1,z=50,q=2;AP8A/w==");
        kitty(&mut term, "a=a,i=1,c=2,q=2");
        term.process(b"\x1b[1S");
        kitty(&mut term, "a=p,i=1,p=2,C=1,q=2");
        term.process(b"\x1b[5;5H");
        kitty(&mut term, "a=p,i=1,p=3,C=1,q=2");
        let shown = |term: &Terminal| -> Vec<Vec<u8>> {
            term.all_graphics()
                .iter()
                .map(|g| g.pixels.to_vec())
                .collect()
        };
        let (red, green) = (vec![255, 0, 0, 255], vec![0, 255, 0, 255]);
        // A placement made by `a=p` starts on the root image.
        kitty(&mut term, "a=a,i=1,c=1,q=2");
        kitty(&mut term, "a=a,i=1,c=2,q=2");
        assert_eq!(shown(&term), [green.clone(), green.clone()]);
        let history = |term: &Terminal| {
            let entries = term.graphics_store().scrollback_entries();
            assert_eq!(entries.len(), 1);
            entries[0].pixels.to_vec()
        };
        assert_eq!(history(&term), green);
        let rebuilds = term.graphics_store().ledger_rebuilds();

        kitty(&mut term, &format!("a=d,d={delete},i=1,q=2"));

        assert!(term.graphics_store().get_animation(1).is_none());
        assert_eq!(shown(&term), [red.clone(), red.clone()], "d={delete}");
        assert_eq!(history(&term), green, "d={delete}");
        assert_eq!(term.graphics_store().ledger_rebuilds(), rebuilds);
    }
}

#[test]
fn an_image_id_of_zero_is_no_id() {
    let mut term = Terminal::new(20, 6);
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=0,q=2;/wAA/w==\x1b\\\r\n");
    // A chunked upload names i=0 on every chunk.
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=0,q=2,m=1;/wAA\x1b\\");
    term.process(b"\x1b_Gi=0,q=2,m=0;/w==\x1b\\");
    assert_eq!(term.graphics_count(), 2);
    term.process(b"\x1b_Ga=d,d=i,i=0\x1b\\");
    assert_eq!(term.graphics_count(), 2);
}

#[test]
fn a_parent_id_of_zero_is_no_parent() {
    let mut term = Terminal::new(20, 6);
    term.process(b"\x1b_Ga=t,f=32,s=1,v=1,i=1,q=2;/wAA/w==\x1b\\");
    term.process(b"\x1b_Ga=p,i=1,P=0,q=2\x1b\\");
    assert_eq!(term.graphics_count(), 1);
}
