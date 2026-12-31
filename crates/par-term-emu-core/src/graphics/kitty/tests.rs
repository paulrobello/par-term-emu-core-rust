use std::sync::Arc;

use super::*;

#[test]
fn test_kitty_action_from_char() {
    assert_eq!(KittyAction::from_char('t'), Some(KittyAction::Transmit));
    assert_eq!(
        KittyAction::from_char('T'),
        Some(KittyAction::TransmitDisplay)
    );
    assert_eq!(KittyAction::from_char('q'), Some(KittyAction::Query));
    assert_eq!(KittyAction::from_char('p'), Some(KittyAction::Put));
    assert_eq!(KittyAction::from_char('d'), Some(KittyAction::Delete));
    assert_eq!(KittyAction::from_char('x'), None);
}

#[test]
fn test_kitty_format_from_code() {
    assert_eq!(KittyFormat::from_code(24), Some(KittyFormat::Rgb));
    assert_eq!(KittyFormat::from_code(32), Some(KittyFormat::Rgba));
    assert_eq!(KittyFormat::from_code(100), Some(KittyFormat::Png));
    assert_eq!(KittyFormat::from_code(0), None);
}

#[test]
fn test_kitty_parser_basic() {
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("a=T,f=100,i=1;");
    assert!(result.is_ok());
    assert_eq!(parser.action, KittyAction::TransmitDisplay);
    assert_eq!(parser.format, KittyFormat::Png);
    assert_eq!(parser.image_id, Some(1));
}

#[test]
fn test_kitty_parser_c_key_controls_cursor_movement_flag() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=p,i=1").unwrap();
    assert!(
        !parser.suppress_cursor_move,
        "omitted C= keeps the default (cursor moves)"
    );

    parser.reset();
    let _ = parser.parse_chunk("a=p,i=1,C=1").unwrap();
    assert!(
        parser.suppress_cursor_move,
        "C=1 suppresses the cursor move"
    );

    parser.reset();
    let _ = parser.parse_chunk("a=p,i=1,C=0").unwrap();
    assert!(
        !parser.suppress_cursor_move,
        "C=0 keeps the default (cursor moves)"
    );
}

#[test]
fn test_kitty_parser_chunked() {
    let mut parser = KittyParser::new();

    // First chunk
    let result = parser.parse_chunk("a=T,f=100,m=1;AAAA");
    assert!(result.is_ok());
    assert!(result.unwrap()); // more_chunks = true

    // Final chunk
    let result = parser.parse_chunk("m=0;BBBB");
    assert!(result.is_ok());
    assert!(!result.unwrap()); // more_chunks = false
}

#[test]
fn test_kitty_medium_from_char() {
    assert_eq!(KittyMedium::from_char('d'), Some(KittyMedium::Direct));
    assert_eq!(KittyMedium::from_char('f'), Some(KittyMedium::File));
    assert_eq!(KittyMedium::from_char('t'), Some(KittyMedium::TempFile));
    assert_eq!(KittyMedium::from_char('s'), Some(KittyMedium::SharedMem));
    assert_eq!(KittyMedium::from_char('x'), None);
}

/// `retain_temp_files` is terminal configuration, not per-escape parse
/// state: a mux daemon terminal keeps it across every escape's reset,
/// so the second `t=t` image in a pane retains its file exactly like
/// the first. Pins both that and the default (rendering client) delete.
#[test]
fn retain_temp_files_survives_reset_and_guards_the_delete() {
    use std::io::Write;

    // The t=t gate (SEC-101) requires the spec's marker in the filename.
    let mk_temp_png = || {
        let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 4]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let mut f = tempfile::Builder::new()
            .prefix("tty-graphics-protocol-")
            .tempfile()
            .unwrap();
        f.write_all(&png).unwrap();
        f
    };

    // Default: a decoded payload deletes its file (the rendering
    // client's contract). Deletion rides decode_payload, not the bare
    // read, so a valid PNG is the fixture.
    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let f = mk_temp_png();
    parser
        .decode_payload(f.path().to_str().unwrap().as_bytes().to_vec(), "shm", None)
        .unwrap();
    assert!(!f.path().exists(), "decoded read deletes the t=t file");

    // Retained: the read keeps the file, across resets.
    let mut parser = KittyParser::new();
    parser.retain_temp_files = true;
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let f = mk_temp_png();
    parser
        .decode_payload(f.path().to_str().unwrap().as_bytes().to_vec(), "shm", None)
        .unwrap();
    assert!(f.path().exists(), "retained read keeps the t=t file");
    parser.reset();
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let f2 = mk_temp_png();
    parser
        .decode_payload(f2.path().to_str().unwrap().as_bytes().to_vec(), "shm", None)
        .unwrap();
    assert!(
        f2.path().exists(),
        "reset preserves retain_temp_files — the second escape retains too"
    );
}

#[test]
fn test_kitty_file_transmission() {
    use std::io::Write;
    use tempfile::NamedTempFile;

    // Create a valid 1x1 red PNG using the image crate
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
    let mut png_data = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut png_data),
        image::ImageFormat::Png,
    )
    .expect("Failed to encode PNG");

    // Write to temp file
    let mut temp_file = NamedTempFile::new().expect("Failed to create temp file");
    temp_file
        .write_all(&png_data)
        .expect("Failed to write PNG data");
    let file_path = temp_file.path().to_str().unwrap();

    // Create parser and parse file transmission command
    // Note: file path must be base64-encoded in the protocol (without padding to match Kitty)
    let file_path_b64 =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD_NO_PAD, file_path);
    let mut parser = KittyParser::new();
    // t=f is unrestricted only under `All` (SEC-101 gate).
    parser.allow_file_media = FileMediaMode::All;
    let payload = format!("a=T,f=100,t=f;{}", file_path_b64);
    let result = parser.parse_chunk(&payload);

    assert!(result.is_ok());
    assert_eq!(parser.action, KittyAction::TransmitDisplay);
    assert_eq!(parser.format, KittyFormat::Png);
    assert_eq!(parser.medium, KittyMedium::File);

    // Test file loading
    let data = parser.get_data();
    let data = data.unwrap();
    assert!(!data.is_empty());
    assert_eq!(data, file_path.as_bytes());

    // Load file data
    let file_data = parser.load_file_data(&data);
    assert!(file_data.is_ok());
    let (file_data, pending_delete) = file_data.unwrap();
    assert_eq!(file_data.len(), png_data.len());
    assert!(pending_delete.is_none(), "t=f never deletes");

    // Decode pixels
    let decode_result = parser.decode_pixels(&file_data, None);
    assert!(
        decode_result.is_ok(),
        "Failed to decode: {:?}",
        decode_result.err()
    );
    let (width, height, pixels) = decode_result.unwrap();
    assert_eq!(width, 1);
    assert_eq!(height, 1);
    assert_eq!(pixels.len(), 4); // RGBA
                                 // Verify it's red
    assert_eq!(pixels[0], 255); // R
    assert_eq!(pixels[1], 0); // G
    assert_eq!(pixels[2], 0); // B
    assert_eq!(pixels[3], 255); // A
}

#[test]
fn test_kitty_file_security_directory_traversal() {
    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::File;

    // Test directory traversal attempt
    let malicious_path = b"../../../etc/passwd";
    let result = parser.load_file_data(malicious_path);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Directory traversal"));
}

#[test]
fn test_kitty_file_security_nonexistent() {
    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::File;
    parser.allow_file_media = FileMediaMode::All;

    // Test nonexistent file
    let nonexistent_path = b"/this/file/does/not/exist.png";
    let result = parser.load_file_data(nonexistent_path);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("File not found"));
}

#[test]
fn test_kitty_compression_from_char() {
    assert_eq!(
        KittyCompression::from_char('z'),
        Some(KittyCompression::Zlib)
    );
    assert_eq!(KittyCompression::from_char('x'), None);
}

#[test]
fn test_kitty_compression_default() {
    let parser = KittyParser::new();
    assert_eq!(parser.compression, KittyCompression::None);
    assert!(!parser.is_compressed());
}

#[test]
fn test_kitty_parse_compression_param() {
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("a=T,f=32,o=z,s=2,v=2;");
    assert!(result.is_ok());
    assert_eq!(parser.compression, KittyCompression::Zlib);
    assert!(parser.is_compressed());
}

#[test]
fn test_kitty_zlib_decompression() {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    // Create a 2x2 RGBA image (16 bytes)
    let pixel_data: Vec<u8> = vec![
        255, 0, 0, 255, // Red
        0, 255, 0, 255, // Green
        0, 0, 255, 255, // Blue
        255, 255, 0, 255, // Yellow
    ];

    // Compress with zlib
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pixel_data).unwrap();
    let compressed = encoder.finish().unwrap();

    // Base64 encode the compressed data
    let b64_compressed =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &compressed);

    // Parse with o=z compression flag
    let mut parser = KittyParser::new();
    let payload = format!("a=T,f=32,o=z,s=2,v=2;{}", b64_compressed);
    let result = parser.parse_chunk(&payload);
    assert!(result.is_ok());
    assert_eq!(parser.compression, KittyCompression::Zlib);

    // get_data() should return decompressed data
    let data = parser.get_data().unwrap();
    assert_eq!(data, pixel_data);
}

#[test]
fn test_kitty_zlib_build_graphic() {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    // Create a 2x2 RGBA image (16 bytes)
    let pixel_data: Vec<u8> = vec![
        255, 0, 0, 255, // Red
        0, 255, 0, 255, // Green
        0, 0, 255, 255, // Blue
        255, 255, 0, 255, // Yellow
    ];

    // Compress with zlib
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pixel_data).unwrap();
    let compressed = encoder.finish().unwrap();

    // Base64 encode
    let b64_compressed =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &compressed);

    // Parse and build graphic
    let mut parser = KittyParser::new();
    let payload = format!("a=T,f=32,o=z,s=2,v=2,i=42;{}", b64_compressed);
    let _ = parser.parse_chunk(&payload).unwrap();

    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store);
    assert!(result.is_ok());

    // Transmit-only, no display - should store the image
    let stored = store.get_kitty_image(42);
    assert!(stored.is_some());
    let (w, h, pixels) = stored.unwrap();
    assert_eq!(w, 2);
    assert_eq!(h, 2);
    assert_eq!(*pixels, pixel_data);
}

#[test]
fn test_kitty_zlib_transmit_display_sets_compressed_flag() {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    // Create a 2x2 RGBA image (16 bytes)
    let pixel_data: Vec<u8> = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];

    // Compress with zlib
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pixel_data).unwrap();
    let compressed = encoder.finish().unwrap();

    let b64_compressed =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &compressed);

    // TransmitDisplay with compression
    let mut parser = KittyParser::new();
    let payload = format!("a=T,f=32,o=z,s=2,v=2;{}", b64_compressed);
    let _ = parser.parse_chunk(&payload).unwrap();

    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((5, 10), &mut store).unwrap();

    match result {
        KittyGraphicResult::Graphic(graphic) => {
            assert!(graphic.was_compressed, "was_compressed should be true");
            assert_eq!(graphic.width, 2);
            assert_eq!(graphic.height, 2);
            assert_eq!(*graphic.pixels, pixel_data);
        }
        _ => panic!("Expected Graphic result"),
    }
}

#[test]
fn test_kitty_no_compression_flag_unset() {
    // Uncompressed RGBA data for a 2x2 image
    let pixel_data: Vec<u8> = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];

    let b64_data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixel_data);

    let mut parser = KittyParser::new();
    let payload = format!("a=T,f=32,s=2,v=2;{}", b64_data);
    let _ = parser.parse_chunk(&payload).unwrap();

    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store).unwrap();

    match result {
        KittyGraphicResult::Graphic(graphic) => {
            assert!(!graphic.was_compressed, "was_compressed should be false");
        }
        _ => panic!("Expected Graphic result"),
    }
}

#[test]
fn test_kitty_zlib_chunked_transfer() {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    // Create a 2x2 RGBA image (16 bytes)
    let pixel_data: Vec<u8> = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];

    // Compress with zlib
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pixel_data).unwrap();
    let compressed = encoder.finish().unwrap();

    let b64_compressed =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &compressed);

    // Split base64 into two chunks at a 4-byte boundary (base64 block size)
    let mid = (b64_compressed.len() / 2) & !3; // Round down to nearest multiple of 4
    let chunk1 = &b64_compressed[..mid];
    let chunk2 = &b64_compressed[mid..];

    // First chunk
    let mut parser = KittyParser::new();
    let payload1 = format!("a=T,f=32,o=z,s=2,v=2,m=1;{}", chunk1);
    let more = parser.parse_chunk(&payload1).unwrap();
    assert!(more);
    assert_eq!(parser.compression, KittyCompression::Zlib);

    // Second chunk
    let payload2 = format!("m=0;{}", chunk2);
    let more = parser.parse_chunk(&payload2).unwrap();
    assert!(!more);

    // Data should be decompressed correctly
    let data = parser.get_data().unwrap();
    assert_eq!(data, pixel_data);
}

#[test]
fn test_kitty_decompress_zlib_invalid_data() {
    // Test decompression with invalid zlib data falls back gracefully
    let invalid_data = vec![0x00, 0x01, 0x02, 0x03];
    let result = KittyParser::decompress_zlib(&invalid_data, MAX_KITTY_DECOMPRESSED_BYTES);
    assert!(result.is_err());
}

/// SEC-116: the streaming output bound rejects during inflation.
#[test]
fn test_decompress_zlib_limit_rejects_oversized_output() {
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    let mut enc = ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    enc.write_all(&[0u8; 1024]).unwrap();
    let compressed = enc.finish().unwrap();

    let result = KittyParser::decompress_zlib(&compressed, 16);
    assert!(
        result.is_err(),
        "1 KiB inflating past a 16-byte limit errors"
    );
    let ok = KittyParser::decompress_zlib(&compressed, 1024).unwrap();
    assert_eq!(ok.len(), 1024, "a fitting limit still succeeds");
}

/// SEC-116: a small wire payload that inflates past the transmission's
/// geometry-derived limit errors quickly, never allocating the bomb's
/// full size (`f=32,s=1,v=1` bounds decompression at 4 bytes).
#[test]
fn test_kitty_zlib_bomb_errors_quickly() {
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    let mut enc = ZlibEncoder::new(Vec::new(), flate2::Compression::new(9));
    enc.write_all(&vec![0u8; 4 * 1024 * 1024]).unwrap();
    let compressed = enc.finish().unwrap();
    assert!(
        compressed.len() < 64 * 1024,
        "the bomb stays small on the wire"
    );
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &compressed);
    let mut parser = KittyParser::new();
    parser
        .parse_chunk(&format!("a=T,f=32,s=1,v=1,o=z;{}", b64))
        .unwrap();
    assert!(
        parser.get_data().is_err(),
        "the bomb is rejected at the streaming bound"
    );
}

/// SEC-116: decoded chunks past [`MAX_KITTY_PAYLOAD_BYTES`] error and
/// reset the parser, so the next transmission starts from zero.
#[test]
fn test_chunk_accumulation_cap_resets_parser() {
    let chunk = vec![b'A'; 16 * 1024 * 1024]; // 16 MiB decoded
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &chunk);
    let mut parser = KittyParser::new();
    // Four chunks land exactly at the 64 MiB cap (allowed), the fifth
    // crosses it.
    for i in 0..4 {
        parser
            .parse_chunk(&format!("a=T,m=1;{}", b64))
            .unwrap_or_else(|e| panic!("chunk {i} within cap: {e}"));
    }
    let err = parser
        .parse_chunk(&format!("a=T,m=0;{}", b64))
        .expect_err("the fifth 16 MiB chunk crosses the cap");
    assert!(err.to_string().contains("payload exceeds"));
    assert!(parser.data.is_empty(), "parser reset on overflow");
    assert_eq!(parser.data_bytes, 0, "byte counter reset with it");
    // A fresh small transmission parses cleanly afterward.
    let _ = parser.parse_chunk("a=T;QUFB").unwrap();
    assert_eq!(parser.get_data().unwrap(), b"AAA");
}

#[test]
fn test_kitty_build_placement_defaults() {
    let parser = KittyParser::new();
    let placement = parser.build_placement();
    assert_eq!(
        placement.display_mode,
        crate::graphics::ImageDisplayMode::Inline
    );
    assert!(placement.preserve_aspect_ratio);
    assert!(placement.columns.is_none());
    assert!(placement.rows.is_none());
    assert_eq!(placement.z_index, 0);
    assert_eq!(placement.x_offset, 0);
    assert_eq!(placement.y_offset, 0);
}

#[test]
fn test_kitty_build_placement_with_columns_rows() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,f=100,c=10,r=5;").unwrap();
    let placement = parser.build_placement();
    assert_eq!(placement.columns, Some(10));
    assert_eq!(placement.rows, Some(5));
    assert_eq!(placement.requested_width.value, 10.0);
    assert_eq!(
        placement.requested_width.unit,
        crate::graphics::ImageSizeUnit::Cells
    );
    assert_eq!(placement.requested_height.value, 5.0);
    assert_eq!(
        placement.requested_height.unit,
        crate::graphics::ImageSizeUnit::Cells
    );
}

#[test]
fn test_kitty_build_placement_with_offsets() {
    let mut parser = KittyParser::new();
    parser
        .parse_chunk("a=T,f=100,x=5,y=3,w=40,h=20,X=7,Y=9;")
        .unwrap();
    let placement = parser.build_placement();
    assert_eq!(placement.source_x, 5);
    assert_eq!(placement.source_y, 3);
    assert_eq!(placement.source_width, 40);
    assert_eq!(placement.source_height, 20);
    assert_eq!(placement.x_offset, 7);
    assert_eq!(placement.y_offset, 9);
}

#[test]
fn test_kitty_z_index_for_placement() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=p,i=1,z=-1;").unwrap();
    let placement = parser.build_placement();
    assert_eq!(placement.z_index, -1);
}

#[test]
fn test_kitty_z_as_frame_delay_for_frames() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=f,i=1,z=100;").unwrap();
    // For frames, z is the (signed) frame gap, not z_index
    assert_eq!(parser.frame_gap_ms, Some(100));
    assert!(parser.z_index.is_none());

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=f,i=1,z=-1;").unwrap();
    // Negative creates a gapless frame
    assert_eq!(parser.frame_gap_ms, Some(-1));

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=p,i=1,z=100;").unwrap();
    // For image commands, z is the z-index and takes any i32
    assert_eq!(parser.z_index, Some(100));
    assert!(parser.frame_gap_ms.is_none());
}

#[test]
fn test_kitty_transmit_display_has_placement() {
    let pixel_data: Vec<u8> = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];
    let b64_data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixel_data);

    let mut parser = KittyParser::new();
    let payload = format!("a=T,f=32,s=2,v=2,c=10,r=5,X=2,Y=3;{}", b64_data);
    let _ = parser.parse_chunk(&payload).unwrap();

    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store).unwrap();

    match result {
        KittyGraphicResult::Graphic(graphic) => {
            assert_eq!(graphic.placement.columns, Some(10));
            assert_eq!(graphic.placement.rows, Some(5));
            assert_eq!(graphic.placement.x_offset, 2);
            assert_eq!(graphic.placement.y_offset, 3);
            assert_eq!(
                graphic.placement.display_mode,
                crate::graphics::ImageDisplayMode::Inline
            );
        }
        _ => panic!("Expected Graphic result"),
    }
}

#[test]
fn test_kitty_put_placement_with_z_index() {
    // First store an image
    let pixel_data: Vec<u8> = vec![255, 0, 0, 255];
    let b64_data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixel_data);

    let mut parser = KittyParser::new();
    let payload = format!("a=t,f=32,s=1,v=1,i=42;{}", b64_data);
    let _ = parser.parse_chunk(&payload).unwrap();
    let mut store = GraphicsStore::new();
    parser.build_graphic((0, 0), &mut store).unwrap();

    // Now put with z-index
    let mut parser2 = KittyParser::new();
    let _ = parser2.parse_chunk("a=p,i=42,z=5;").unwrap();
    let result = parser2.build_graphic((0, 0), &mut store).unwrap();

    match result {
        KittyGraphicResult::Graphic(graphic) => {
            assert_eq!(graphic.placement.z_index, 5);
        }
        _ => panic!("Expected Graphic result"),
    }
}

// =========================================================================
// Additional coverage: malformed/edge-case parser input, decompression
// fallback, placement math, delete/query actions, file security, raw
// RGB/RGBA decoding, frame/animation-control error paths.
// =========================================================================

// --- parse_chunk edge cases ---

#[test]
fn test_parse_chunk_empty_payload() {
    // Empty string: no pairs, no data — should succeed, no more_chunks.
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("");
    assert!(result.is_ok());
    assert!(!result.unwrap());
    // Default action preserved
    assert_eq!(parser.action, KittyAction::Transmit);
}

#[test]
fn test_parse_chunk_no_semicolon_uses_entire_payload_as_params() {
    // Without ';' data_str is "" so nothing is decoded.
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("a=q,i=7");
    assert!(result.is_ok());
    assert_eq!(parser.action, KittyAction::Query);
    assert_eq!(parser.image_id, Some(7));
}

#[test]
fn test_parse_chunk_pair_without_equals_is_ignored() {
    // A pair with no '=' should be skipped silently (no panic).
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("garbage,a=q");
    assert!(result.is_ok());
    assert_eq!(parser.action, KittyAction::Query);
}

#[test]
fn test_parse_chunk_empty_value_leaves_action_unchanged() {
    // Empty value -> value.chars().next() is None -> the action match arm's
    // `if let Some(c)` body never runs, so action is UNCHANGED (not reset).
    let mut parser = KittyParser::new();
    parser.action = KittyAction::Query; // pre-set something non-default
    let _ = parser.parse_chunk("a=");
    assert_eq!(parser.action, KittyAction::Query); // unchanged
}

#[test]
fn test_parse_chunk_invalid_format_code_falls_back_to_default() {
    // Format code 99 is invalid -> falls back to default (Rgba).
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,f=99;");
    assert_eq!(parser.format, KittyFormat::Rgba);
}

#[test]
fn test_parse_chunk_non_numeric_format_is_ignored() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Png;
    let _ = parser.parse_chunk("a=T,f=abc;");
    assert_eq!(parser.format, KittyFormat::Png); // unchanged
}

#[test]
fn test_parse_chunk_invalid_medium_char_falls_back_to_default() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,t=x;"); // 'x' is not a valid medium
    assert_eq!(parser.medium, KittyMedium::Direct); // default
}

#[test]
fn test_parse_chunk_invalid_action_char_falls_back_to_default() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=Z;"); // 'Z' is not a valid action
    assert_eq!(parser.action, KittyAction::Transmit); // default
}

#[test]
fn test_parse_chunk_non_numeric_id_is_ignored() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,i=notanumber,p=alsonot;");
    assert_eq!(parser.image_id, None);
    assert_eq!(parser.placement_id, None);
}

#[test]
fn test_parse_chunk_unknown_key_is_ignored() {
    // Unknown key should hit the `_ => {}` arm cleanly.
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("zzz=123,a=q");
    assert!(result.is_ok());
    assert_eq!(parser.action, KittyAction::Query);
}

#[test]
fn test_parse_chunk_more_chunks_explicit_zero() {
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("a=T,m=0;");
    assert!(result.is_ok());
    assert!(!result.unwrap());
}

#[test]
fn test_parse_chunk_more_chunks_non_one_is_false() {
    // m= only true when value == "1"; "2", "true", etc. are false.
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,m=2;");
    assert!(!parser.more_chunks);
}

#[test]
fn test_parse_chunk_width_and_height_for_transmit() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,s=10,v=20;");
    assert_eq!(parser.width, Some(10));
    assert_eq!(parser.height, Some(20));
}

#[test]
fn test_parse_chunk_columns_rows_for_non_frame() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,c=8,r=4;");
    assert_eq!(parser.columns, Some(8));
    assert_eq!(parser.rows, Some(4));
}

#[test]
fn test_parse_chunk_frame_overloads_c_r_x_and_y() {
    // As kitty: for Frame, c= is the base frame, r= the frame to edit, X= the
    // composition mode and Y= the background color.
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=f,c=2,r=5,X=1,Y=4278190335;");
    assert_eq!(parser.base_frame, Some(2));
    assert_eq!(parser.frame_number, Some(5));
    assert_eq!(parser.frame_composition, Some(CompositionMode::Overwrite));
    assert_eq!(parser.background_color, Some(0xFF00_00FF));
    // columns/rows and the cell offsets should NOT be set for frame action
    assert_eq!(parser.columns, None);
    assert_eq!(parser.rows, None);
    assert_eq!(parser.x_offset, None);
    assert_eq!(parser.y_offset, None);
}

#[test]
fn test_parse_chunk_frame_composition_invalid_char() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=f,X=Z;");
    assert_eq!(parser.frame_composition, None);
}

#[test]
fn test_parse_chunk_animation_control_overloads_c_r_and_z() {
    // As kitty: for AnimationControl, c= is the frame to show, r= with z= a
    // frame's gap.
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=a,i=1,c=3,r=2,z=40;");
    assert_eq!(parser.current_frame, Some(3));
    assert_eq!(parser.frame_number, Some(2));
    assert_eq!(parser.frame_gap_ms, Some(40));
    assert_eq!(parser.columns, None);
    assert_eq!(parser.rows, None);
    assert_eq!(parser.z_index, None);
}

#[test]
fn test_parse_chunk_animation_control_overloads_s_and_v() {
    // For AnimationControl: s= is control, v= is num_plays
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=a,s=3,v=5,i=1;");
    assert_eq!(parser.action, KittyAction::AnimationControl);
    assert_eq!(
        parser.animation_control,
        Some(AnimationControl::EnableLooping)
    );
    assert_eq!(parser.num_plays, Some(5));
    // width/height should NOT be set for animation-control action
    assert_eq!(parser.width, None);
    assert_eq!(parser.height, None);
}

#[test]
fn test_parse_chunk_animation_control_invalid_s_value() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=a,s=99;");
    assert_eq!(parser.animation_control, None);
}

#[test]
fn test_parse_chunk_quietness_levels() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,q=2;");
    assert_eq!(parser.quietness, 2);

    let mut parser2 = KittyParser::new();
    let _ = parser2.parse_chunk("a=T,q=notanumber;");
    assert_eq!(parser2.quietness, 0); // default, parse failed
}

#[test]
fn test_parse_chunk_offsets_and_parents() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=p,i=1,P=2,Q=3,H=10;");
    assert_eq!(parser.x_offset, None); // x= not parsed here
    assert_eq!(parser.y_offset, None); // y= not parsed here
    assert_eq!(parser.parent_image_id, Some(2));
    assert_eq!(parser.parent_placement_id, Some(3));
    assert_eq!(parser.relative_x_offset, Some(10));
}

#[test]
fn test_parse_chunk_virtual_placement_flag() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=p,i=1,U=1;");
    assert!(parser.is_virtual);

    let mut parser2 = KittyParser::new();
    let _ = parser2.parse_chunk("a=p,i=1,U=0;");
    assert!(!parser2.is_virtual);
}

#[test]
fn test_parse_chunk_x_y_offsets_parsed() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,x=15,y=25;");
    assert_eq!(parser.source_x, Some(15));
    assert_eq!(parser.source_y, Some(25));
    let _ = parser.parse_chunk("X=35,Y=45;");
    assert_eq!(parser.x_offset, Some(35));
    assert_eq!(parser.y_offset, Some(45));
}

#[test]
fn test_parse_chunk_herdr_scrambled_field_order() {
    // Emitters disagree on key order (Herdr interleaves identifying and
    // display params). Every field must parse regardless of position.
    let mut parser = KittyParser::new();
    let _ =
        parser.parse_chunk("a=T,Y=9,X=7,h=20,w=40,y=3,x=5,r=5,c=10,s=11,v=13,i=9,p=2,z=3,q=1,U=0;");
    assert_eq!(parser.image_id, Some(9));
    assert_eq!(parser.placement_id, Some(2));
    assert_eq!(parser.width, Some(11));
    assert_eq!(parser.height, Some(13));
    assert_eq!(parser.columns, Some(10));
    assert_eq!(parser.rows, Some(5));
    assert_eq!(parser.source_x, Some(5));
    assert_eq!(parser.source_y, Some(3));
    assert_eq!(parser.source_width, Some(40));
    assert_eq!(parser.source_height, Some(20));
    assert_eq!(parser.x_offset, Some(7));
    assert_eq!(parser.y_offset, Some(9));
    assert_eq!(parser.z_index, Some(3));
    assert_eq!(parser.quietness, 1);
    assert!(!parser.is_virtual);
}

#[test]
fn test_parse_chunk_compression_invalid_char_ignored() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,o=Q;"); // 'Q' not a valid compression
    assert_eq!(parser.compression, KittyCompression::None);
}

#[test]
fn test_parse_chunk_base64_invalid_returns_error() {
    // Characters outside the base64 alphabet must produce Base64Error.
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("a=T;!!!!notbase64!!!!");
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("base64") || err.contains("Invalid base64"));
}

#[test]
fn test_parse_chunk_base64_unpadded_decodes() {
    // STANDARD_NO_PAD fallback path: "QUFB" is "AAA" with no padding.
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("a=T;QUFB");
    assert!(result.is_ok());
    let data = parser.get_data().unwrap();
    assert_eq!(data, b"AAA");
}

#[test]
fn test_parse_chunk_base64_padded_decodes() {
    // Standard padded path: 5 bytes (QkFBQPI= is "AAAABBBB" tail) -- use a
    // length that requires padding. 1 byte -> "QQ==" decodes to "A".
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("a=T;QQ==");
    assert!(result.is_ok());
    assert_eq!(parser.get_data().unwrap(), b"A");
}

// --- reset() ---

#[test]
fn test_reset_clears_all_state() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,f=100,i=42,m=1;o=z,s=2,v=2;AAAA");
    assert_eq!(parser.image_id, Some(42));
    assert!(parser.more_chunks);

    parser.reset();
    assert_eq!(parser.action, KittyAction::Transmit);
    assert_eq!(parser.image_id, None);
    assert_eq!(parser.format, KittyFormat::Rgba);
    assert!(!parser.more_chunks);
    assert_eq!(parser.compression, KittyCompression::None);
    // After reset, accumulated data chunks are gone.
    assert!(parser.get_data().unwrap().is_empty());
}

// --- get_data decompression failure (SEC-116) ---

#[test]
fn test_get_data_zlib_failure_propagates() {
    // If o=z is set but the data is not actually zlib, get_data()
    // propagates the error (SEC-116): the old raw-bytes fallback fed
    // compressed bytes to the pixel decoder.
    let mut parser = KittyParser::new();
    // Mark compressed with valid zlib marker but corrupt the body.
    let bad = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"not zlib");
    let _ = parser.parse_chunk(&format!("a=T,o=z;{}", bad));
    assert!(parser.is_compressed());
    assert!(parser.get_data().is_err());
}

#[test]
fn test_get_data_uncompressed_returns_raw_concat() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=T,m=1;QUFB"); // "AAA"
    let _ = parser.parse_chunk("m=0;QkJD"); // "BBC"
    assert_eq!(parser.get_data().unwrap(), b"AAABBC");
}

// --- parse_delete_target variants ---

#[test]
fn test_parse_delete_target_letters_and_case() {
    // Each letter resolves per the spec's deleting grammar; uppercase sets
    // delete_frees_data.
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=A;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::All));
    assert!(parser.delete_frees_data);

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=a;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::All));
    assert!(!parser.delete_frees_data);

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=C;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::AtCursor));
    assert!(parser.delete_frees_data);

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=f,i=3;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::Frames));
    assert!(!parser.delete_frees_data);

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=F,i=3;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::Frames));
    assert!(parser.delete_frees_data);

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=I,i=42;");
    assert_eq!(
        parser.delete_target,
        Some(KittyDeleteTarget::ById(42, None))
    );
    assert!(parser.delete_frees_data);

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=i,i=42,p=7;");
    assert_eq!(
        parser.delete_target,
        Some(KittyDeleteTarget::ById(42, Some(7)))
    );
    assert!(!parser.delete_frees_data);

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=P,x=4,y=6;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::ByCell(4, 6)));

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=q,x=4,y=6,z=-1;");
    assert_eq!(
        parser.delete_target,
        Some(KittyDeleteTarget::ByCellZ(4, 6, -1))
    );

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=R,x=2,y=9;");
    assert_eq!(
        parser.delete_target,
        Some(KittyDeleteTarget::ByIdRange(2, 9))
    );

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=x,x=3;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::ByColumn(3)));

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=y,y=9;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::ByRow(9)));

    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=z,z=-2;");
    assert_eq!(parser.delete_target, Some(KittyDeleteTarget::ByZIndex(-2)));
}

#[test]
fn test_parse_delete_target_unresolvable_letters_are_none() {
    // Letters whose identifying parameter is missing resolve to None.
    let cases = [
        "a=d,d=x;", // no x=
        "a=d,d=p;", // no x=/y=
        "a=d,d=q;", // no x=/y=/z=
        "a=d,d=z;", // no z=
        "a=d,d=i;", // no i=
        "a=d,d=f;", // f resolves without i=; dispatch errors EINVAL
        "a=d,d=r;", // no x=/y=
    ];
    for case in cases {
        let mut parser = KittyParser::new();
        let _ = parser.parse_chunk(case);
        if case.starts_with("a=d,d=f;") {
            assert_eq!(parser.delete_target, Some(KittyDeleteTarget::Frames));
        } else {
            assert_eq!(parser.delete_target, None, "case: {case}");
        }
    }
}

#[test]
fn test_parse_delete_target_empty_value_is_none() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=d,d=;");
    assert_eq!(parser.delete_target, None);
    assert!(!parser.delete_frees_data);
}

#[test]
fn parse_delete_target_by_id_column_row_placement() {
    // d=i -> ById(image_id, placement_id)
    let mut p = KittyParser::new();
    let _ = p.parse_chunk("i=7,d=i;");
    assert_eq!(p.delete_target, Some(KittyDeleteTarget::ById(7, None)));

    // d=x -> ByColumn(source_x)
    let mut p = KittyParser::new();
    let _ = p.parse_chunk("x=3,d=x;");
    assert_eq!(p.delete_target, Some(KittyDeleteTarget::ByColumn(3)));

    // d=y -> ByRow(source_y)
    let mut p = KittyParser::new();
    let _ = p.parse_chunk("y=9,d=y;");
    assert_eq!(p.delete_target, Some(KittyDeleteTarget::ByRow(9)));

    // d=p -> ByCell(x, y)
    let mut p = KittyParser::new();
    let _ = p.parse_chunk("x=1,y=2,d=p;");
    assert_eq!(p.delete_target, Some(KittyDeleteTarget::ByCell(1, 2)));
}

#[test]
fn parse_delete_target_by_id_without_identifying_param_is_none() {
    // d=i with no image_id parsed yet -> no-op (None), not a panic.
    let mut p = KittyParser::new();
    let _ = p.parse_chunk("d=i;");
    assert_eq!(p.delete_target, None);
}
#[test]
fn herdr_by_placement_delete_preserves_sibling_placement() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 42, Some(1), (0, 0));
    place_only(&mut store, 42, 2, (5, 0));
    assert_eq!(store.placements.len(), 2);

    let mut delete = KittyParser::new();
    let _ = delete.parse_chunk("a=d,d=i,i=42,p=1;").unwrap();
    delete.build_graphic((0, 0), &mut store).unwrap();

    assert_eq!(store.placements.len(), 1);
    assert_eq!(store.placements[0].kitty_image_id, Some(42));
    assert_eq!(store.placements[0].kitty_placement_id, Some(2));
}

#[test]
fn herdr_by_id_delete_removes_all_image_placements() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 42, Some(1), (0, 0));
    place_only(&mut store, 42, 2, (5, 0));
    assert_eq!(store.placements.len(), 2);

    let mut delete = KittyParser::new();
    let _ = delete.parse_chunk("a=d,d=I,i=42;").unwrap();
    delete.build_graphic((0, 0), &mut store).unwrap();

    assert!(store.placements.is_empty());
}

// --- V= relative offset regression (was dropped unless P= preceded it) ---

#[test]
fn parse_chunk_v_offset_without_parent_is_parsed() {
    // Regression: V= was silently dropped unless P= had been parsed first
    // (unlike H=). It must be stored unconditionally; the offset is only
    // applied when a parent exists (see build_graphic).
    let mut parser = KittyParser::new();
    let result = parser.parse_chunk("a=t,V=15;");
    assert!(result.is_ok());
    assert_eq!(parser.relative_y_offset, Some(15));
}

// --- decode_pixels dimension-overflow regression ---

#[test]
fn decode_pixels_rejects_rgba_dimension_overflow() {
    // u32::MAX squared fits 64-bit usize (no arithmetic overflow), but the
    // product is far past MAX_IMAGE_PIXELS: the pixel-cap check (SEC-002
    // consistency) now rejects it before the payload-size check that used
    // to raise the overflow error.
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgba;
    parser.width = Some(u32::MAX);
    parser.height = Some(u32::MAX);
    let result = parser.decode_pixels(&[0u8; 8], None);
    match result {
        Err(GraphicsError::ImageTooLarge(pixels, max)) => {
            assert_eq!(max, crate::graphics::MAX_IMAGE_PIXELS);
            assert!(pixels > max, "declared pixels must exceed the cap");
        }
        other => {
            panic!("oversized RGBA dimensions must be rejected with the pixel cap, got {other:?}")
        }
    }
}

#[test]
fn decode_pixels_rejects_rgb_dimension_overflow() {
    // u32::MAX squared fits 64-bit usize (no arithmetic overflow), but the
    // product is far past MAX_IMAGE_PIXELS: the pixel-cap check (card
    // 01a1c2fd, SEC-002 consistency) now rejects it before the payload-size
    // check that used to raise the overflow error.
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgb;
    parser.width = Some(u32::MAX);
    parser.height = Some(u32::MAX);
    let result = parser.decode_pixels(&[0u8; 8], None);
    match result {
        Err(GraphicsError::ImageTooLarge(pixels, max)) => {
            assert_eq!(max, crate::graphics::MAX_IMAGE_PIXELS);
            assert!(pixels > max, "declared pixels must exceed the cap");
        }
        other => {
            panic!("oversized RGB dimensions must be rejected with the pixel cap, got {other:?}")
        }
    }
}

// --- build_graphic: Delete action coverage ---

#[test]
fn test_build_graphic_delete_no_target_returns_none() {
    // Delete with no parsed target should be a no-op -> None.
    let mut parser = KittyParser::new();
    parser.action = KittyAction::Delete;
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store).unwrap();
    assert!(matches!(result, KittyGraphicResult::None));
}

/// Helper: transmit a 1x1 RGBA image with the given id and placement_id at
/// the given position, and add the resulting placement to `store.placements`.
///
/// `build_graphic()` calls `store.store_kitty_image()` internally but does
/// NOT push the returned graphic into `store.placements` — that is the
/// terminal-integration layer's job (see GraphicsStore::add_graphic).
fn transmit_and_add(
    store: &mut GraphicsStore,
    image_id: u32,
    placement_id: Option<u32>,
    position: (usize, usize),
) {
    let pixels: Vec<u8> = vec![255, 0, 0, 255];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixels);
    let mut tx = KittyParser::new();
    let payload = match placement_id {
        Some(pid) => format!("a=T,f=32,s=1,v=1,i={},p={};{}", image_id, pid, b64),
        None => format!("a=T,f=32,s=1,v=1,i={};{}", image_id, b64),
    };
    let _ = tx.parse_chunk(&payload).unwrap();
    match tx.build_graphic(position, store).unwrap() {
        KittyGraphicResult::Graphic(g) => store.add_graphic(g),
        other => panic!("transmit_and_add expected Graphic, got {:?}", other),
    }
}
/// Place an already-transmitted image (a=p) without retransmitting.
fn place_only(
    store: &mut GraphicsStore,
    image_id: u32,
    placement_id: u32,
    position: (usize, usize),
) {
    let mut p = KittyParser::new();
    let payload = format!("a=p,i={},p={};", image_id, placement_id);
    let _ = p.parse_chunk(&payload).unwrap();
    match p.build_graphic(position, store).unwrap() {
        KittyGraphicResult::Graphic(g) => store.add_graphic(g),
        other => panic!("place_only expected Graphic, got {:?}", other),
    }
}

#[test]
fn test_repeated_nonzero_placement_pair_replaces() {
    // A repeated nonzero (image_id, placement_id) pair is an upsert:
    // the second a=p replaces the first in place without retransmitting.
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 5, Some(3), (0, 0));
    place_only(&mut store, 5, 3, (4, 2));
    assert_eq!(store.placements.len(), 1);
    assert_eq!(store.placements[0].position, (4, 2));
    assert_eq!(store.placements[0].kitty_image_id, Some(5));
    assert_eq!(store.placements[0].kitty_placement_id, Some(3));
}

#[test]
fn test_zero_and_omitted_placement_ids_coexist_full_pipeline() {
    let mut store = GraphicsStore::new();
    // Transmit once; subsequent coexisting placements use a=p (no retransmit).
    transmit_and_add(&mut store, 5, None, (0, 0));
    assert_eq!(store.placements.len(), 1);
    place_only(&mut store, 5, 0, (1, 0));
    assert_eq!(store.placements.len(), 2);
    place_only(&mut store, 5, 3, (3, 0));
    place_only(&mut store, 5, 4, (4, 0));
    assert_eq!(store.placements.len(), 4);
    // Re-sending (5, 4) replaces only that placement.
    place_only(&mut store, 5, 4, (9, 9));
    assert_eq!(store.placements.len(), 4);
    assert!(store
        .placements
        .iter()
        .any(|g| g.position == (9, 9) && g.kitty_placement_id == Some(4)));
}

#[test]
fn test_build_graphic_delete_all_clears_store() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, None, (0, 0));
    assert_eq!(store.placements.len(), 1);

    let mut del = KittyParser::new();
    let _ = del.parse_chunk("a=d,d=a;").unwrap();
    let result = del.build_graphic((0, 0), &mut store).unwrap();
    assert!(matches!(result, KittyGraphicResult::None));
    assert!(store.placements.is_empty());
}

#[test]
fn test_build_graphic_delete_at_cursor() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, None, (3, 4));
    assert_eq!(store.placements.len(), 1);

    // Delete at cursor (3,4) — should remove it.
    let mut del = KittyParser::new();
    let _ = del.parse_chunk("a=d,d=c;").unwrap();
    let _ = del.build_graphic((3, 4), &mut store).unwrap();
    assert!(store.placements.is_empty());

    // A different cursor position should leave other placements alone.
    transmit_and_add(&mut store, 2, None, (5, 6));
    assert_eq!(store.placements.len(), 1);

    let mut del2 = KittyParser::new();
    let _ = del2.parse_chunk("a=d,d=c;").unwrap();
    let _ = del2.build_graphic((0, 0), &mut store).unwrap(); // cursor elsewhere
    assert_eq!(store.placements.len(), 1); // still there
}

#[test]
fn test_build_graphic_delete_on_screen() {
    let mut store = GraphicsStore::new();
    for i in 1..=3 {
        transmit_and_add(&mut store, i, None, (i as usize, 0));
    }
    assert_eq!(store.placements.len(), 3);

    // Bare `a=d` (the spec's "specified without any other keys") clears
    // every placement on screen.
    let mut del = KittyParser::new();
    let _ = del.parse_chunk("a=d;").unwrap();
    let _ = del.build_graphic((0, 0), &mut store).unwrap();
    assert!(store.placements.is_empty());
}

#[test]
fn test_build_graphic_delete_by_id() {
    // parse_delete_target cannot produce ById, so we set it directly
    // to cover the ById branch.
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, None, (0, 0));
    transmit_and_add(&mut store, 2, None, (1, 0));
    assert_eq!(store.placements.len(), 2);

    // Delete only image id=1
    let mut del = KittyParser::new();
    del.action = KittyAction::Delete;
    del.delete_target = Some(KittyDeleteTarget::ById(1, None));
    let _ = del.build_graphic((0, 0), &mut store).unwrap();
    // One placement should remain (image id=2).
    assert_eq!(store.placements.len(), 1);
    assert_eq!(store.placements[0].kitty_image_id, Some(2));
}

#[test]
fn test_build_graphic_delete_by_placement() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, Some(100), (0, 0));
    place_only(&mut store, 1, 200, (1, 0));
    assert_eq!(store.placements.len(), 2);

    // Delete only (image_id=1, placement_id=100)
    let mut del = KittyParser::new();
    del.action = KittyAction::Delete;
    del.delete_target = Some(KittyDeleteTarget::ById(1, Some(100)));
    let _ = del.build_graphic((0, 0), &mut store).unwrap();
    assert_eq!(store.placements.len(), 1);
    assert_eq!(store.placements[0].kitty_placement_id, Some(200));
}

#[test]
fn test_build_graphic_delete_by_column_and_row() {
    // These branches need cell_dimensions set; the retain math uses
    // div_ceil over cell width/height. We construct targets directly
    // (parse_delete_target cannot produce ByColumn/ByRow).
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, None, (0, 0));
    transmit_and_add(&mut store, 2, None, (5, 5));
    for g in store.placements.iter_mut() {
        g.set_cell_dimensions(1, 1); // 1x1 pixel cell, simplest case
    }
    assert_eq!(store.placements.len(), 2);

    // ByColumn(1): placement at col=0 spans col 0 -> removed.
    // Placement at col=5 stays.
    let mut del_col = KittyParser::new();
    del_col.action = KittyAction::Delete;
    del_col.delete_target = Some(KittyDeleteTarget::ByColumn(1));
    let _ = del_col.build_graphic((0, 0), &mut store).unwrap();
    assert_eq!(store.placements.len(), 1);
    assert_eq!(store.placements[0].position.0, 5);

    // ByRow(6): remaining placement is at row=5 -> removed.
    let mut del_row = KittyParser::new();
    del_row.action = KittyAction::Delete;
    del_row.delete_target = Some(KittyDeleteTarget::ByRow(6));
    let _ = del_row.build_graphic((0, 0), &mut store).unwrap();
    assert!(store.placements.is_empty());
}

// --- build_graphic: Query ---

#[test]
fn test_build_graphic_query_returns_none() {
    let mut parser = KittyParser::new();
    parser.action = KittyAction::Query;
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store).unwrap();
    assert!(matches!(result, KittyGraphicResult::None));
}

// --- build_graphic: Put ---

#[test]
fn test_build_graphic_put_missing_image_returns_error() {
    let mut parser = KittyParser::new();
    parser.action = KittyAction::Put;
    parser.image_id = Some(999); // never transmitted
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Image not found"));
}

#[test]
fn test_build_graphic_put_virtual_placement() {
    let mut parser = KittyParser::new();
    parser.action = KittyAction::Put;
    parser.image_id = Some(7);
    parser.placement_id = Some(11);
    parser.is_virtual = true;
    parser.columns = Some(3);
    parser.rows = Some(2);

    let mut store = GraphicsStore::new();
    store.store_kitty_image(7, 1, 1, vec![0; 4]);
    let result = parser.build_graphic((4, 5), &mut store).unwrap();
    match result {
        KittyGraphicResult::VirtualPlacement {
            image_id,
            placement_id,
            position,
            cols,
            rows,
        } => {
            assert_eq!(image_id, 7);
            assert_eq!(placement_id, 11);
            assert_eq!(position, (4, 5));
            assert_eq!(cols, 3);
            assert_eq!(rows, 2);
        }
        other => panic!("Expected VirtualPlacement, got {:?}", other),
    }
    // Should also register a virtual placement in the store.
    assert!(store.get_virtual_placement(7, 11).is_some());
}

#[test]
fn test_build_graphic_put_regular_uses_stored_pixels() {
    // Transmit then Put.
    let pixels: Vec<u8> = vec![10, 20, 30, 40];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixels);
    let mut store = GraphicsStore::new();

    let mut tx = KittyParser::new();
    tx.parse_chunk(&format!("a=t,f=32,s=1,v=1,i=5;{}", b64))
        .unwrap();
    let _ = tx.build_graphic((0, 0), &mut store).unwrap();

    let mut put = KittyParser::new();
    let _ = put.parse_chunk("a=p,i=5,z=7,X=1,Y=2;").unwrap();
    let result = put.build_graphic((9, 9), &mut store).unwrap();
    match result {
        KittyGraphicResult::Graphic(g) => {
            assert_eq!(g.kitty_image_id, Some(5));
            assert_eq!(g.position, (9, 9));
            assert_eq!(g.placement.z_index, 7);
            assert_eq!(g.placement.x_offset, 1);
            assert_eq!(g.placement.y_offset, 2);
        }
        other => panic!("Expected Graphic, got {:?}", other),
    }
}

#[test]
fn test_build_graphic_put_with_relative_positioning() {
    let pixels: Vec<u8> = vec![1, 2, 3, 4];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixels);
    let mut store = GraphicsStore::new();
    let mut parent = TerminalGraphic::new(900, GraphicProtocol::Kitty, (0, 0), 1, 1, vec![0; 4]);
    parent.kitty_image_id = Some(99);
    parent.kitty_placement_id = Some(88);
    store.add_graphic(parent);

    let mut tx = KittyParser::new();
    tx.parse_chunk(&format!("a=t,f=32,s=1,v=1,i=8;{}", b64))
        .unwrap();
    let _ = tx.build_graphic((0, 0), &mut store).unwrap();

    let mut put = KittyParser::new();
    // P= parent_image_id enables the relative-positioning branch.
    let _ = put.parse_chunk("a=p,i=8,P=99,Q=88,H=5;").unwrap();
    let result = put.build_graphic((1, 1), &mut store).unwrap();
    match result {
        KittyGraphicResult::Graphic(g) => {
            assert_eq!(g.parent_image_id, Some(99));
            assert_eq!(g.parent_placement_id, Some(88));
            assert_eq!(g.relative_x_offset, 5);
            assert_eq!(g.relative_y_offset, 0); // V= not parseable without parent (chicken/egg), defaults to 0
        }
        other => panic!("Expected Graphic, got {:?}", other),
    }
}

// --- build_graphic: Transmit / TransmitDisplay errors ---

#[test]
fn test_build_graphic_transmit_no_data_returns_error() {
    let mut parser = KittyParser::new();
    // TransmitDisplay with no data section.
    parser.action = KittyAction::TransmitDisplay;
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("No image data"));
}

#[test]
fn test_build_graphic_transmit_shared_memory_unsupported() {
    let mut parser = KittyParser::new();
    // Provide some data so we get past the empty check, then fail at SharedMem.
    parser.action = KittyAction::TransmitDisplay;
    parser.medium = KittyMedium::SharedMem;
    // Manually push a data chunk by parsing one (compression stays None).
    let _ = parser.parse_chunk("a=T,t=s;QUFB"); // sets medium=SharedMem
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Shared memory transmission not supported"));
}

#[test]
fn test_build_graphic_transmit_only_stores_but_no_placement() {
    // Action 't' (Transmit, not TransmitDisplay) with image_id stores
    // the image but returns KittyGraphicResult::None.
    let pixels: Vec<u8> = vec![255, 0, 0, 255];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixels);
    let mut parser = KittyParser::new();
    parser
        .parse_chunk(&format!("a=t,f=32,s=1,v=1,i=33;{}", b64))
        .unwrap();
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store).unwrap();
    assert!(matches!(result, KittyGraphicResult::None));
    assert!(store.get_kitty_image(33).is_some());
    // No placement should have been created.
    assert!(store.placements.is_empty());
}

#[test]
fn test_build_graphic_transmit_display_virtual() {
    let pixels: Vec<u8> = vec![255, 0, 0, 255];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixels);
    let mut parser = KittyParser::new();
    // U=1 makes TransmitDisplay produce a virtual placement.
    parser
        .parse_chunk(&format!("a=T,f=32,s=1,v=1,i=44,U=1,c=2,r=3;{}", b64))
        .unwrap();
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((1, 2), &mut store).unwrap();
    match result {
        KittyGraphicResult::VirtualPlacement {
            image_id,
            cols,
            rows,
            position,
            ..
        } => {
            assert_eq!(image_id, 44);
            assert_eq!(cols, 2);
            assert_eq!(rows, 3);
            assert_eq!(position, (1, 2));
        }
        other => panic!("Expected VirtualPlacement, got {:?}", other),
    }
}

#[test]
fn test_build_graphic_transmit_display_with_relative_positioning() {
    let pixels: Vec<u8> = vec![255, 0, 0, 255];
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixels);
    let mut parser = KittyParser::new();
    parser
        .parse_chunk(&format!("a=T,f=32,s=1,v=1,i=55,P=1,Q=2,H=3;{}", b64))
        .unwrap();
    let mut store = GraphicsStore::new();
    let mut parent = TerminalGraphic::new(900, GraphicProtocol::Kitty, (0, 0), 1, 1, vec![0; 4]);
    parent.kitty_image_id = Some(1);
    parent.kitty_placement_id = Some(2);
    store.add_graphic(parent);
    let result = parser.build_graphic((0, 0), &mut store).unwrap();
    match result {
        KittyGraphicResult::Graphic(g) => {
            assert_eq!(g.parent_image_id, Some(1));
            assert_eq!(g.parent_placement_id, Some(2));
            assert_eq!(g.relative_x_offset, 3);
            assert_eq!(g.relative_y_offset, 0);
        }
        other => panic!("Expected Graphic, got {:?}", other),
    }
}

// --- decode_pixels error paths ---

#[test]
fn test_decode_pixels_rgba_missing_width() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgba;
    parser.height = Some(2); // no width
    let result = parser.decode_pixels(&[0u8; 8], None);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Width required"));
}

#[test]
fn test_decode_pixels_rgba_missing_height() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgba;
    parser.width = Some(2); // no height
    let result = parser.decode_pixels(&[0u8; 8], None);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Height required"));
}

#[test]
fn test_decode_pixels_rgba_size_mismatch() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgba;
    parser.width = Some(2);
    parser.height = Some(2);
    // Expected 2*2*4 = 16 bytes, but we provide 8.
    let result = parser.decode_pixels(&[0u8; 8], None);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Data size mismatch"));
}

#[test]
fn test_decode_pixels_rgba_exact_match() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgba;
    parser.width = Some(1);
    parser.height = Some(1);
    let data = vec![1, 2, 3, 4];
    let (w, h, px) = parser.decode_pixels(&data, None).unwrap();
    assert_eq!(w, 1);
    assert_eq!(h, 1);
    assert_eq!(px, vec![1, 2, 3, 4]);
}

#[test]
fn test_decode_pixels_rgb_missing_width() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgb;
    parser.height = Some(2);
    let result = parser.decode_pixels(&[0u8; 6], None);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Width required"));
}

#[test]
fn test_decode_pixels_rgb_missing_height() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgb;
    parser.width = Some(2);
    let result = parser.decode_pixels(&[0u8; 6], None);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Height required"));
}

#[test]
fn test_decode_pixels_rgb_size_mismatch() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgb;
    parser.width = Some(2);
    parser.height = Some(2);
    // Expected 2*2*3 = 12 bytes, provide 6.
    let result = parser.decode_pixels(&[0u8; 6], None);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Data size mismatch"));
}

#[test]
fn test_decode_pixels_rgb_converts_to_rgba() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgb;
    parser.width = Some(1);
    parser.height = Some(2);
    // 2 pixels RGB = 6 bytes
    let data = vec![10, 20, 30, 40, 50, 60];
    let (w, h, px) = parser.decode_pixels(&data, None).unwrap();
    assert_eq!(w, 1);
    assert_eq!(h, 2);
    // Each RGB triple becomes RGBA with alpha=255.
    assert_eq!(px, vec![10, 20, 30, 255, 40, 50, 60, 255]);
}

#[test]
fn test_decode_pixels_png_invalid() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Png;
    let result = parser.decode_pixels(b"not a png", None);
    assert!(result.is_err());
    // ImageError carries "Image decode failed" in its Display.
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("Image decode failed") || msg.contains("decode"));
}

#[test]
fn test_decode_pixels_png_valid() {
    // Encode a real PNG and round-trip through decode_pixels.
    let img = image::RgbaImage::from_pixel(2, 1, image::Rgba([1, 2, 3, 4]));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Png;
    let (w, h, px) = parser.decode_pixels(&png, None).unwrap();
    assert_eq!(w, 2);
    assert_eq!(h, 1);
    assert_eq!(px, vec![1, 2, 3, 4, 1, 2, 3, 4]);
}

#[test]
fn test_decode_pixels_png_rejects_oversized_dimensions() {
    // Encode a tiny valid PNG, then patch its IHDR width/height so the
    // implied RGBA buffer would exceed MAX_IMAGE_DIMENSION and the image
    // crate's default max_alloc (512 MiB). This exercises the
    // `ImageReader::limits()` guard (SEC-001) without needing to
    // actually construct a real oversized image.
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();

    // PNG layout: 8-byte signature, 4-byte length, 4-byte "IHDR" type,
    // 13-byte IHDR data (width, height, ...), 4-byte CRC32 of type+data.
    let oversized: u32 = 100_000; // exceeds MAX_IMAGE_DIMENSION (16384)
    png[16..20].copy_from_slice(&oversized.to_be_bytes()); // width
    png[20..24].copy_from_slice(&oversized.to_be_bytes()); // height

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
    let crc = crc32(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());

    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Png;
    let result = parser.decode_pixels(&png, None);
    assert!(result.is_err(), "oversized PNG dimensions must be rejected");
}

/// SEC-002: a tiny PNG whose header declares a pixel product above
/// MAX_IMAGE_PIXELS (each axis within MAX_IMAGE_DIMENSION) is refused by
/// the header probe with the pixel-product error, before any decode.
#[test]
fn png_pixel_bomb_is_rejected_from_header() {
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let (w, h): (u32, u32) = (16_384, 8_192);
    png[16..20].copy_from_slice(&w.to_be_bytes());
    png[20..24].copy_from_slice(&h.to_be_bytes());
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
    let crc = crc32(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());

    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Png;
    match parser.decode_pixels(&png, None) {
        Err(GraphicsError::ImageTooLarge(pixels, max)) => {
            assert_eq!(pixels, 16_384 * 8_192);
            assert_eq!(max, crate::graphics::MAX_IMAGE_PIXELS);
        }
        other => panic!("expected header-probe ImageTooLarge, got {other:?}"),
    }
}

/// SEC-002 consistency (card 01a1c2fd): a raw-RGB payload whose declared
/// dimensions pass MAX_IMAGE_DIMENSION on each axis but multiply past
/// MAX_IMAGE_PIXELS is refused with the same pixel-product error as the PNG
/// branch, before the size check and any RGBA conversion allocation.
#[test]
fn rgb_pixel_bomb_is_rejected_like_the_png_branch() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgb;
    // 16384 * 8192 = 134,217,728 px, above MAX_IMAGE_PIXELS (67,108,864),
    // each axis within MAX_IMAGE_DIMENSION (16384).
    parser.width = Some(16_384);
    parser.height = Some(8_192);
    // A stub payload: the pixel cap fires before the payload-length check.
    let data = [0u8; 3];
    match parser.decode_pixels(&data, None) {
        Err(GraphicsError::ImageTooLarge(pixels, max)) => {
            assert_eq!(pixels, 16_384 * 8_192);
            assert_eq!(max, crate::graphics::MAX_IMAGE_PIXELS);
        }
        other => panic!("expected raw-branch ImageTooLarge, got {other:?}"),
    }
}

/// SEC-002 consistency (RGBA half): a raw-RGBA payload whose declared
/// dimensions pass MAX_IMAGE_DIMENSION on each axis but multiply past
/// MAX_IMAGE_PIXELS is refused with the same pixel-product error as the PNG
/// and RGB branches, before the payload-length check and the payload copy.
#[test]
fn rgba_pixel_bomb_is_rejected_like_the_png_branch() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgba;
    // 16384 * 8192 = 134,217,728 px, above MAX_IMAGE_PIXELS (67,108,864),
    // each axis within MAX_IMAGE_DIMENSION (16384).
    parser.width = Some(16_384);
    parser.height = Some(8_192);
    // A stub payload: the pixel cap fires before the payload-length check.
    let data = [0u8; 4];
    match parser.decode_pixels(&data, None) {
        Err(GraphicsError::ImageTooLarge(pixels, max)) => {
            assert_eq!(pixels, 16_384 * 8_192);
            assert_eq!(max, crate::graphics::MAX_IMAGE_PIXELS);
        }
        other => panic!("expected raw-branch ImageTooLarge, got {other:?}"),
    }
}

/// The cap is exclusive (`pixels > MAX_IMAGE_PIXELS`), so a raw-RGBA payload
/// just under it decodes normally. Uses a real full-length payload so the
/// size check and the copy run end to end.
#[test]
fn rgba_just_under_pixel_cap_is_accepted() {
    let mut parser = KittyParser::new();
    parser.format = KittyFormat::Rgba;
    // 8192 * 8191 = 67,100,672 px, below MAX_IMAGE_PIXELS (67,108,864),
    // each axis within MAX_IMAGE_DIMENSION (16384).
    let width = 8_192usize;
    let height = 8_191usize;
    parser.width = Some(width as u32);
    parser.height = Some(height as u32);
    let data = vec![0u8; width * height * 4];
    let (w, h, rgba) = parser
        .decode_pixels(&data, None)
        .expect("under-cap RGBA decodes");
    assert_eq!((w, h), (width, height));
    assert_eq!(rgba.len(), width * height * 4);
}

// --- build_graphic: Frame action ---

#[test]
fn test_build_graphic_frame_missing_image_id_returns_error() {
    let mut parser = KittyParser::new();
    // Provide data so we get past the empty check.
    let _ = parser.parse_chunk("a=f,f=32,s=1,v=1;QUFB"); // no i=
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Frame requires image ID"));
}

#[test]
fn test_build_graphic_frame_no_data_returns_error() {
    let mut parser = KittyParser::new();
    parser.action = KittyAction::Frame;
    parser.image_id = Some(1);
    // No data parsed -> get_data() is empty.
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("No frame data"));
}

#[test]
fn test_build_graphic_frame_shared_memory_unsupported() {
    let mut parser = KittyParser::new();
    // f=action, with data, medium=SharedMem.
    let _ = parser.parse_chunk("a=f,f=32,s=1,v=1,t=s,i=1;QUFB");
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Shared memory not supported for frames"));
}

/// Run one complete kitty command against `store`, committing a placement it builds.
fn kitty_command(store: &mut GraphicsStore, command: &str) -> Result<(), GraphicsError> {
    let mut parser = KittyParser::new();
    parser.parse_chunk(command)?;
    if let KittyGraphicResult::Graphic(graphic) = parser.build_graphic((0, 0), store)? {
        store.add_graphic(graphic);
    }
    Ok(())
}

fn rgba_b64(pixels: &[[u8; 4]]) -> String {
    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, pixels.concat())
}

/// Transmit a 1×1 image under `id` and append a second frame, so it has an animation.
fn seed_animation(store: &mut GraphicsStore, id: u32) {
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    kitty_command(store, &format!("a=t,f=32,s=1,v=1,i={id};{b64}")).unwrap();
    kitty_command(store, &format!("a=f,f=32,s=1,v=1,i={id};{b64}")).unwrap();
}

#[test]
fn test_build_graphic_frame_of_an_unknown_image_is_an_error() {
    // As kitty: a frame belongs to an image transmitted before it.
    let mut store = GraphicsStore::new();
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    let result = kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=77,r=1;{b64}"));
    assert!(result.unwrap_err().to_string().contains("Image not found"));
    assert!(store.get_kitty_image(77).is_none());
    assert!(store.all_graphics().is_empty());
}

#[test]
fn test_build_graphic_frame_one_edits_the_image_in_place() {
    // As kitty: r=1 edits the root frame. The placement keeps its id and its
    // cell size and shows the new pixels; no placement is added.
    let red = [255, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    let mut store = GraphicsStore::new();
    let b64 = rgba_b64(&[red, red, red, red]);
    kitty_command(
        &mut store,
        &format!("a=T,f=32,s=2,v=2,i=7,c=10,r=5,C=1;{b64}"),
    )
    .unwrap();
    let placed = store.all_graphics()[0].id;

    let mut parser = KittyParser::new();
    parser
        .parse_chunk(&format!(
            "a=f,f=32,r=1,i=7,x=1,y=1,s=1,v=1;{}",
            rgba_b64(&[blue])
        ))
        .unwrap();
    let result = parser.build_graphic((3, 4), &mut store).unwrap();
    assert!(matches!(result, KittyGraphicResult::None));

    let graphics = store.all_graphics();
    assert_eq!(graphics.len(), 1);
    assert_eq!(graphics[0].id, placed);
    assert_eq!(graphics[0].position, (0, 0));
    assert_eq!(
        (graphics[0].placement.columns, graphics[0].placement.rows),
        (Some(10), Some(5))
    );
    assert_eq!(
        graphics[0].pixels.as_slice(),
        [red, red, red, blue].concat()
    );
    let (_, _, stored) = store.get_kitty_image(7).unwrap();
    assert!(Arc::ptr_eq(&stored, &graphics[0].pixels));
    assert!(
        store.get_animation(7).is_none(),
        "an edit of the root adds no frames"
    );
}

#[test]
fn test_build_graphic_frame_without_r_appends_a_frame() {
    let red = [255, 0, 0, 255];
    let mut store = GraphicsStore::new();
    kitty_command(
        &mut store,
        &format!("a=T,f=32,s=1,v=1,i=9;{}", rgba_b64(&[red])),
    )
    .unwrap();
    let b64 = rgba_b64(&[[0, 255, 0, 255]]);
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=9,z=40;{b64}")).unwrap();
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=9;{b64}")).unwrap();

    let anim = store.get_animation(9).unwrap();
    assert_eq!(
        anim.frame_count(),
        3,
        "the root frame and two appended frames"
    );
    assert_eq!(anim.get_frame(2).unwrap().delay_ms, 40);
    let (_, _, root) = store.get_kitty_image(9).unwrap();
    assert!(Arc::ptr_eq(&anim.get_frame(1).unwrap().pixels, &root));
    assert_eq!(root.as_slice(), red, "appending leaves the root frame");
    assert_eq!(store.all_graphics().len(), 1, "a frame adds no placement");
    assert_eq!(store.all_graphics()[0].pixels.as_slice(), red);
}

#[test]
fn test_build_graphic_new_frame_starts_from_its_base_or_its_background() {
    let (red, green, blue) = ([255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]);
    let mut store = GraphicsStore::new();
    kitty_command(
        &mut store,
        &format!("a=t,f=32,s=2,v=1,i=3;{}", rgba_b64(&[red, green])),
    )
    .unwrap();
    let b64 = rgba_b64(&[blue]);
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,x=1,i=3,c=1;{b64}")).unwrap();
    // Opaque black (0x000000FF) where the data does not reach.
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,x=1,i=3,Y=255;{b64}")).unwrap();

    let anim = store.get_animation(3).unwrap();
    assert_eq!(
        anim.get_frame(2).unwrap().pixels.as_slice(),
        [red, blue].concat()
    );
    assert_eq!(
        anim.get_frame(3).unwrap().pixels.as_slice(),
        [[0, 0, 0, 255], blue].concat()
    );
}

#[test]
fn test_animation_control_root_gap_before_the_first_append_is_kept() {
    let red = [255, 0, 0, 255];
    let mut store = GraphicsStore::new();
    kitty_command(
        &mut store,
        &format!("a=t,f=32,s=1,v=1,i=5;{}", rgba_b64(&[red])),
    )
    .unwrap();

    // The spec-mandated flow: set the root frame's gap right after
    // transmission, before any a=f append. The entry is created here with the
    // root frame sharing the image buffer.
    kitty_command(&mut store, "a=a,i=5,r=1,z=1000;").unwrap();
    let anim = store
        .get_animation(5)
        .expect("entry created for the root gap");
    assert_eq!(anim.get_frame(1).unwrap().delay_ms, 1000);
    let (_, _, root) = store.get_kitty_image(5).unwrap();
    assert!(Arc::ptr_eq(&anim.get_frame(1).unwrap().pixels, &root));

    // The append keeps the root gap and adds frame 2.
    let b64 = rgba_b64(&[[0, 255, 0, 255]]);
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=5;{b64}")).unwrap();
    let anim = store.get_animation(5).unwrap();
    assert_eq!(anim.frame_count(), 2);
    assert_eq!(anim.get_frame(1).unwrap().delay_ms, 1000);
}

#[test]
fn test_build_graphic_compose_is_rejected_not_treated_as_transmit() {
    // a=c (kitty 0.22 compose) parsed as a transmission would REPLACE the
    // image under the id and drop its placements; it is rejected cleanly.
    let mut store = GraphicsStore::new();
    let b64 = rgba_b64(&[[1, 2, 3, 255]]);
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=9;{b64}")).unwrap();
    let result = kitty_command(&mut store, &format!("a=c,i=9,f=32,s=1,v=1;{b64}"));
    assert!(result.unwrap_err().to_string().contains("not supported"));
    // The original image survives.
    assert!(store.get_kitty_image(9).is_some());
}

#[test]
fn test_build_graphic_base_frame_out_of_range_is_an_error() {
    let mut store = GraphicsStore::new();
    let b64 = rgba_b64(&[[1, 2, 3, 255]]);
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=6;{b64}")).unwrap();
    // c= referencing a nonexistent frame errors (kitty replies EINVAL —
    // its ENOENTs are reserved for missing image ids and a=c compose
    // frames) instead of silently filling from the background color.
    let result = kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,x=1,i=6,c=5;{b64}"));
    let err = result.unwrap_err();
    assert!(err.to_string().contains("does not exist"));
    assert_eq!(err.kitty_code(), "EINVAL");
    assert!(store.get_animation(6).is_none());
}

#[test]
fn test_build_graphic_r_zero_appends_a_new_frame() {
    let mut store = GraphicsStore::new();
    let b64 = rgba_b64(&[[1, 2, 3, 255]]);
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=8;{b64}")).unwrap();
    // The control-data default r=0 means "create a new frame".
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=8,r=0;{b64}")).unwrap();
    assert_eq!(store.get_animation(8).unwrap().frame_count(), 2);
}

#[test]
fn test_build_graphic_frame_edit_of_a_missing_frame_is_an_error() {
    let mut store = GraphicsStore::new();
    let b64 = rgba_b64(&[[1, 2, 3, 255]]);
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=4;{b64}")).unwrap();
    let result = kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=4,r=2;{b64}"));
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Frame 2 does not exist"));
    assert!(store.get_animation(4).is_none());
}

#[test]
fn test_animation_control_c_shows_a_frame_and_edits_reach_the_shown_frame() {
    let (red, green, blue) = ([255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]);
    let mut store = GraphicsStore::new();
    kitty_command(
        &mut store,
        &format!("a=T,f=32,s=1,v=1,i=6;{}", rgba_b64(&[red])),
    )
    .unwrap();
    kitty_command(
        &mut store,
        &format!("a=f,f=32,s=1,v=1,i=6;{}", rgba_b64(&[green])),
    )
    .unwrap();
    assert_eq!(store.all_graphics()[0].pixels.as_slice(), red);

    kitty_command(&mut store, "a=a,i=6,c=2;").unwrap();
    assert_eq!(store.all_graphics()[0].pixels.as_slice(), green);
    assert_eq!(store.get_animation(6).unwrap().current_frame, 2);

    // An edit of the shown frame shows; an edit of another frame does not.
    kitty_command(
        &mut store,
        &format!("a=f,f=32,s=1,v=1,i=6,r=2;{}", rgba_b64(&[blue])),
    )
    .unwrap();
    assert_eq!(store.all_graphics()[0].pixels.as_slice(), blue);
    kitty_command(
        &mut store,
        &format!("a=f,f=32,s=1,v=1,i=6,r=1;{}", rgba_b64(&[green])),
    )
    .unwrap();
    assert_eq!(store.all_graphics()[0].pixels.as_slice(), blue);

    kitty_command(&mut store, "a=a,i=6,c=1;").unwrap();
    assert_eq!(store.all_graphics()[0].pixels.as_slice(), green);
    // A frame that does not exist is not shown.
    kitty_command(&mut store, "a=a,i=6,c=9;").unwrap();
    assert_eq!(store.get_animation(6).unwrap().current_frame, 1);
}

#[test]
fn test_animation_control_r_and_z_set_a_frame_gap() {
    let mut store = GraphicsStore::new();
    seed_animation(&mut store, 2);
    kitty_command(&mut store, "a=a,i=2,r=2,z=125;").unwrap();
    assert_eq!(
        store
            .get_animation(2)
            .unwrap()
            .get_frame(2)
            .unwrap()
            .delay_ms,
        125
    );
}

// --- build_graphic: AnimationControl ---

#[test]
fn test_build_graphic_animation_control_missing_image_id() {
    let mut parser = KittyParser::new();
    parser.action = KittyAction::AnimationControl;
    // No i=
    let mut store = GraphicsStore::new();
    let result = parser.build_graphic((0, 0), &mut store);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Animation control requires image ID"));
}

#[test]
fn test_build_graphic_animation_control_with_state() {
    // Seed an animation so control_animation has something to act on.
    let mut store = GraphicsStore::new();
    seed_animation(&mut store, 5);

    // Now send animation control: s=1 (stop), v=2 (num_plays=2).
    let mut ctrl = KittyParser::new();
    let _ = ctrl.parse_chunk("a=a,i=5,s=1,v=2;").unwrap();
    let result = ctrl.build_graphic((0, 0), &mut store).unwrap();
    assert!(matches!(result, KittyGraphicResult::None));

    // num_plays=2 -> loop_count = N-1 = 1.
    let anim = store.get_animation(5).unwrap();
    assert_eq!(anim.loop_count, 1);
}

#[test]
fn test_build_graphic_animation_control_num_plays_zero_ignored() {
    // Per spec, v=0 is ignored.
    let mut store = GraphicsStore::new();
    seed_animation(&mut store, 6);

    let anim_before = store.get_animation(6).unwrap().loop_count;
    let mut ctrl = KittyParser::new();
    let _ = ctrl.parse_chunk("a=a,i=6,v=0;").unwrap();
    let _ = ctrl.build_graphic((0, 0), &mut store).unwrap();
    let anim_after = store.get_animation(6).unwrap().loop_count;
    assert_eq!(anim_before, anim_after, "v=0 must be ignored");
}

#[test]
fn test_build_graphic_animation_control_num_plays_one_is_infinite() {
    // v=1 means infinite -> loop_count = 0.
    let mut store = GraphicsStore::new();
    seed_animation(&mut store, 7);

    let mut ctrl = KittyParser::new();
    let _ = ctrl.parse_chunk("a=a,i=7,v=1;").unwrap();
    let _ = ctrl.build_graphic((0, 0), &mut store).unwrap();
    let anim = store.get_animation(7).unwrap();
    assert_eq!(anim.loop_count, 0, "v=1 must mean infinite (loop_count=0)");
}

#[test]
fn test_build_graphic_animation_control_no_state_only_loops() {
    // Animation control with only v= (no s=) should still set loop_count.
    let mut store = GraphicsStore::new();
    seed_animation(&mut store, 8);

    let mut ctrl = KittyParser::new();
    ctrl.parse_chunk("a=a,i=8,v=3;").unwrap(); // no s=
    let result = ctrl.build_graphic((0, 0), &mut store).unwrap();
    assert!(matches!(result, KittyGraphicResult::None));
    // v=3 -> loop_count = 2
    let anim = store.get_animation(8).unwrap();
    assert_eq!(anim.loop_count, 2);
}

// --- load_file_data additional security/edge paths ---

#[test]
fn test_load_file_data_invalid_utf8_returns_error() {
    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::File;
    // 0xFF is invalid as leading byte in UTF-8.
    let result = parser.load_file_data(&[0xFF, 0xFE, 0xFD]);
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("Invalid UTF-8") || msg.contains("file path"));
}

#[test]
fn test_load_file_data_path_is_directory_returns_error() {
    // A directory exists and is not a regular file.
    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::File;
    parser.allow_file_media = FileMediaMode::All;
    let dir = std::env::temp_dir(); // guaranteed to exist and be a dir
    let result = parser.load_file_data(dir.to_string_lossy().as_bytes());
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not a file"));
}

#[test]
fn test_load_file_data_directory_traversal_in_middle_of_path() {
    // ".." anywhere in the path must be rejected.
    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::File;
    let result = parser.load_file_data(b"/tmp/foo/../bar.png");
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Directory traversal"));
}

#[test]
fn test_load_file_data_parent_dir_component_is_rejected() {
    // A real `..` component is rejected even when the path also
    // contains a benign ".."-inside-filename segment.
    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::File;
    let result = parser.load_file_data(b"a/../b.png");
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Directory traversal"));
}

#[test]
fn test_load_file_data_double_dot_inside_filename_is_accepted() {
    // "my..notes.png" contains ".." as a substring but has no
    // parent-dir component — it must remain loadable.
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 4]));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("my..notes.png");
    std::fs::write(&path, &png).unwrap();

    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::File;
    parser.allow_file_media = FileMediaMode::All;
    let (data, _) = parser
        .load_file_data(path.to_string_lossy().as_bytes())
        .expect("a '..' substring inside a filename must be readable");
    assert_eq!(data, png);
}

#[test]
fn test_load_file_data_temp_file_is_deleted_after_decode() {
    use std::io::Write;

    // Write a real PNG to a spec-named temp file, then close the handle.
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([9, 8, 7, 6]));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();

    let mut tf = tempfile::Builder::new()
        .prefix("tty-graphics-protocol-")
        .tempfile()
        .unwrap();
    tf.write_all(&png).unwrap();
    let (file, path) = tf.keep().expect("keep temp file");
    drop(file); // close OS handle so removal can succeed

    let path_str = path.to_string_lossy().into_owned();
    assert!(path.exists());

    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let (data, pending) = parser.load_file_data(path_str.as_bytes()).unwrap();
    assert_eq!(data, png);
    // Deletion is deferred to decode: the bare read keeps the file.
    assert!(path.exists(), "bare read must not delete the t=t file");
    let pending = pending.expect("t=t read returns a pending delete path");
    parser
        .decode_payload(
            pending.path.to_string_lossy().as_bytes().to_vec(),
            "shm",
            None,
        )
        .expect("valid PNG decodes");
    assert!(!path.exists(), "temp file should be deleted after decode");
}

#[test]
fn test_load_file_data_valid_file_round_trip() {
    use std::io::Write;
    use tempfile::NamedTempFile;

    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 1, 1, 1]));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();

    let mut tf = NamedTempFile::new().unwrap();
    tf.write_all(&png).unwrap();
    let path = tf.path().to_string_lossy().into_owned();
    // Keep tf alive so the file persists through the read.

    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::File; // NOT temp file -> should remain
    parser.allow_file_media = FileMediaMode::All;
    let (data, pending) = parser.load_file_data(path.as_bytes()).unwrap();
    assert_eq!(data, png);
    assert!(pending.is_none(), "t=f never returns a delete path");
    assert!(tf.path().exists(), "non-temp file should NOT be deleted");
}

// --- SEC-101 regression suite: the t=t file-media gate ---

/// Helper: write bytes to a spec-named file inside the real temp dir.
fn write_gated_temp_file(bytes: &[u8]) -> std::path::PathBuf {
    use std::io::Write;
    let mut f = tempfile::Builder::new()
        .prefix("tty-graphics-protocol-")
        .tempfile()
        .expect("create gated temp file");
    f.write_all(bytes).expect("write gated temp file");
    let (_, path) = f.keep().expect("keep gated temp file");
    path
}

fn tiny_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([7, 7, 7, 7]));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    png
}

/// SEC-101 criterion 1: a `t=t` payload naming an absolute path
/// outside the allowed temp roots is refused AND the file survives.
#[test]
fn tt_absolute_path_outside_temp_roots_refused_and_kept() {
    // A directory outside every temp root: the crate's target/ dir
    // (cwd for cargo test is the crate root).
    let dir = std::env::current_dir()
        .expect("cwd")
        .join("target")
        .join("sec101-fixtures");
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    let path = dir.join("tty-graphics-protocol-innocent.png");
    std::fs::write(&path, tiny_png()).expect("write fixture");
    // The fixture must genuinely live outside every allowed root for
    // this test to mean anything; if the whole checkout is inside a
    // temp dir, say so loudly instead of passing vacuously.
    let canonical = path.canonicalize().unwrap();
    assert!(
        !super::is_under_allowed_temp_root(&canonical),
        "test setup broken: fixture {:?} is inside a temp root",
        canonical
    );

    let mut parser = KittyParser::new(); // default TempOnly
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let result = parser.decode_payload(path.to_string_lossy().as_bytes().to_vec(), "shm", None);
    let msg = result
        .expect_err("path outside temp roots must be refused")
        .to_string();
    assert!(
        msg.contains("outside the allowed temp"),
        "unexpected error: {}",
        msg
    );
    assert!(path.exists(), "refused payload must NOT delete the file");

    let _ = std::fs::remove_file(&path); // clean up
    let _ = std::fs::remove_dir(&dir);
}

/// SEC-101 criterion 2: a gated temp file whose bytes are not a
/// decodable image is refused and never deleted — deletion happens
/// only after a successful decode.
#[test]
fn tt_non_image_gated_file_survives_decode() {
    let path = write_gated_temp_file(b"definitely not an image");

    let mut parser = KittyParser::new(); // default TempOnly
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let result = parser.decode_payload(path.to_string_lossy().as_bytes().to_vec(), "shm", None);
    assert!(result.is_err(), "garbage bytes must not decode");
    assert!(path.exists(), "undecodable t=t payload must NOT be deleted");

    let _ = std::fs::remove_file(&path);
}

/// The gated happy path still works: a valid PNG in a spec-named temp
/// file loads under the default mode and deletes after decoding.
#[test]
fn tt_valid_gated_png_loads_and_deletes_under_default_mode() {
    let path = write_gated_temp_file(&tiny_png());

    let mut parser = KittyParser::new(); // default TempOnly
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let (w, h, px) = parser
        .decode_payload(path.to_string_lossy().as_bytes().to_vec(), "shm", None)
        .expect("gated temp PNG must load under TempOnly");
    assert_eq!((w, h), (1, 1));
    assert_eq!(px.len(), 4);
    assert!(!path.exists(), "decoded gated file is deleted");
}

/// `Off` refuses both file media outright; `All` opens `t=f` back up.
#[test]
fn file_media_mode_off_refuses_both_media() {
    let path = write_gated_temp_file(&tiny_png());

    let mut parser = KittyParser::new();
    parser.allow_file_media = FileMediaMode::Off;
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let err = parser
        .decode_payload(path.to_string_lossy().as_bytes().to_vec(), "shm", None)
        .expect_err("Off must refuse t=t");
    assert!(err.to_string().contains("disabled"));
    assert!(path.exists(), "Off must not delete");

    let mut parser = KittyParser::new();
    parser.allow_file_media = FileMediaMode::Off;
    parser.medium = KittyMedium::File;
    let err = parser
        .load_file_data(path.to_string_lossy().as_bytes())
        .expect_err("Off must refuse t=f");
    assert!(err.to_string().contains("t=f"));

    let _ = std::fs::remove_file(&path);
}

/// The gate is reachable from processed PTY bytes through
/// `Terminal::process` — the path the audit reproduced the
/// vulnerability on. A gated temp file loads and deletes by default;
/// with the mode switched off on the terminal the same APC is refused
/// and the file survives.
#[test]
fn terminal_applies_the_file_media_gate_over_apc() {
    use crate::terminal::Terminal;
    use crate::terminal::TerminalEvent;
    use base64::Engine;

    let path = write_gated_temp_file(&tiny_png());
    let path_b64 =
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(path.to_string_lossy().as_bytes());
    let apc = format!("\x1b_Ga=T,f=100,t=t;{}\x1b\\", path_b64);

    // Default (TempOnly): the graphic lands and the file is deleted.
    let mut term = Terminal::new(10, 5);
    term.process(apc.as_bytes());
    let events = term.poll_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TerminalEvent::GraphicsAdded { .. })),
        "gated t=t must produce a graphic by default"
    );
    assert!(!path.exists(), "rendering terminal deletes the temp file");

    // Off: refused, no event, file survives.
    let path = write_gated_temp_file(&tiny_png());
    let path_b64 =
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(path.to_string_lossy().as_bytes());
    let apc = format!("\x1b_Ga=T,f=100,t=t;{}\x1b\\", path_b64);
    let mut term = Terminal::new(10, 5);
    term.set_allow_file_media(crate::graphics::kitty::FileMediaMode::Off);
    term.process(apc.as_bytes());
    let events = term.poll_events();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TerminalEvent::GraphicsAdded { .. })),
        "Off must refuse the t=t APC"
    );
    assert!(path.exists(), "refused APC must leave the file alone");

    let _ = std::fs::remove_file(&path);
}

// --- SEC-130 regression suite: t=t check-to-use identity ---

/// Read a gated `t=t` file named `name` inside a fresh temp-root dir
/// and return the dir guard, the file's path and its pending delete.
#[cfg(unix)]
fn read_gated_file_in_dir(name: &str) -> (tempfile::TempDir, std::path::PathBuf, PendingDelete) {
    let dir = tempfile::Builder::new()
        .prefix("sec130-")
        .tempdir()
        .expect("create temp dir");
    let path = dir.path().join(name);
    std::fs::write(&path, tiny_png()).expect("write gated file");
    let mut parser = KittyParser::new();
    parser.medium = KittyMedium::TempFile;
    parser.format = KittyFormat::Png;
    let (_, pending) = parser
        .load_file_data(path.to_string_lossy().as_bytes())
        .expect("gated temp file loads");
    let pending = pending.expect("non-retained t=t read returns a pending delete");
    (dir, path, pending)
}

/// A file swapped in at the same path after the read is not the file
/// that was read, so the delete leaves it alone.
#[cfg(unix)]
#[test]
fn temp_file_delete_skips_a_swapped_file() {
    let (dir, path, pending) = read_gated_file_in_dir("tty-graphics-protocol-swap.png");
    std::fs::rename(&path, dir.path().join("moved-away.png")).expect("move original");
    std::fs::write(&path, b"a different file").expect("write replacement");

    assert!(
        !delete_if_same_file(&pending),
        "swapped file must not be deleted"
    );
    assert!(path.exists(), "the replacement survives");
    assert_eq!(std::fs::read(&path).unwrap(), b"a different file");
}

/// The pending delete removes the file that was read, addressed by
/// its canonical path (macOS `/var` → `/private/var` included).
#[cfg(unix)]
#[test]
fn temp_file_delete_removes_the_file_that_was_read() {
    let (_dir, path, pending) = read_gated_file_in_dir("tty-graphics-protocol-same.png");
    assert_eq!(
        pending.path,
        path.canonicalize().unwrap(),
        "delete targets the canonical path"
    );

    assert!(
        delete_if_same_file(&pending),
        "the file that was read is deleted"
    );
    assert!(!pending.path.exists());
    assert!(!path.exists());
}

/// A symlinked parent directory escapes `O_NOFOLLOW`, which guards
/// only the final component. The handle's kernel path exposes where
/// the open really landed, and the gate refuses it: this is the check
/// that catches a parent swapped between canonicalize and open.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
#[test]
fn opened_path_exposes_a_symlinked_parent_outside_temp_roots() {
    let outside = std::env::current_dir()
        .expect("cwd")
        .join("target")
        .join("sec130-fixtures");
    std::fs::create_dir_all(&outside).expect("create fixture dir");
    let target = outside.join("tty-graphics-protocol-outside.png");
    std::fs::write(&target, tiny_png()).expect("write fixture");
    let canonical_target = target.canonicalize().unwrap();
    assert!(
        !super::is_under_allowed_temp_root(&canonical_target),
        "test setup broken: fixture {:?} is inside a temp root",
        canonical_target
    );

    let dir = tempfile::Builder::new()
        .prefix("sec130-link-")
        .tempdir()
        .expect("create temp dir");
    let link = dir.path().join("swapped-parent");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink parent dir");
    let via_link = link.join("tty-graphics-protocol-outside.png");

    let file = open_no_follow(&via_link).expect("O_NOFOLLOW follows a parent symlink");
    let resolved = opened_path(&file)
        .expect("platform has an fd path lookup")
        .expect("fd path lookup succeeds");
    assert_eq!(resolved, canonical_target, "kernel reports the real file");
    let err = check_temp_file_gate(&resolved).expect_err("gate refuses the real path");
    assert!(
        err.to_string().contains("outside the allowed temp"),
        "{}",
        err
    );

    let _ = std::fs::remove_file(&target);
    let _ = std::fs::remove_dir(&outside);
}

// --- KittyGraphicResult Debug round-trip (cheap enum coverage) ---

#[test]
fn test_kitty_graphic_result_debug_repr() {
    // Each variant's Debug impl should not panic; format! exercises it.
    let none = KittyGraphicResult::None;
    let s = format!("{:?}", none);
    assert!(s.contains("None"));

    let virt = KittyGraphicResult::VirtualPlacement {
        image_id: 1,
        placement_id: 2,
        position: (0, 0),
        cols: 1,
        rows: 1,
    };
    let s = format!("{:?}", virt);
    assert!(s.contains("VirtualPlacement"));
    assert!(s.contains("image_id"));
}

// --- decompress_zlib: empty input ---

#[test]
fn test_decompress_zlib_empty_input_succeeds_with_empty_output() {
    // ZlibDecoder treats empty input as a valid empty stream.
    let result = KittyParser::decompress_zlib(&[], MAX_KITTY_DECOMPRESSED_BYTES);
    assert!(result.is_ok());
    assert!(result.unwrap().is_empty());
}

#[test]
fn test_decompress_zlib_empty_valid_stream() {
    // A valid zlib stream that decompresses to zero bytes.
    // RFC 1950 wrapper around deflate of empty stored block.
    let empty_zlib: [u8; 8] = [0x78, 0x01, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01];
    let result = KittyParser::decompress_zlib(&empty_zlib, MAX_KITTY_DECOMPRESSED_BYTES);
    assert!(result.is_ok());
    assert!(result.unwrap().is_empty());
}

// --- is_compressed() reflects compression flag ---

#[test]
fn test_is_compressed_reflects_compression_field() {
    let mut parser = KittyParser::new();
    assert!(!parser.is_compressed());
    parser.compression = KittyCompression::Zlib;
    assert!(parser.is_compressed());
}

// --- build_placement: z_index populated when set ---

#[test]
fn test_build_placement_negative_z_index() {
    let mut parser = KittyParser::new();
    parser.z_index = Some(-100);
    let placement = parser.build_placement();
    assert_eq!(placement.z_index, -100);
}

#[test]
fn test_build_placement_all_fields_set() {
    let mut parser = KittyParser::new();
    parser.columns = Some(6);
    parser.rows = Some(4);
    parser.z_index = Some(2);
    parser.x_offset = Some(7);
    parser.y_offset = Some(9);
    let placement = parser.build_placement();
    assert_eq!(placement.columns, Some(6));
    assert_eq!(placement.rows, Some(4));
    assert_eq!(placement.z_index, 2);
    assert_eq!(placement.x_offset, 7);
    assert_eq!(placement.y_offset, 9);
}

// --- KittyAction/KittyFormat/KittyMedium/KittyCompression defaults & Debug ---

#[test]
fn test_kitty_action_default_is_transmit() {
    assert_eq!(KittyAction::default(), KittyAction::Transmit);
}

#[test]
fn test_kitty_format_default_is_rgba() {
    assert_eq!(KittyFormat::default(), KittyFormat::Rgba);
}

#[test]
fn test_kitty_medium_default_is_direct() {
    assert_eq!(KittyMedium::default(), KittyMedium::Direct);
}

#[test]
fn test_kitty_compression_default_is_none() {
    assert_eq!(KittyCompression::default(), KittyCompression::None);
}

#[test]
fn test_kitty_action_all_chars_covered() {
    // Complete coverage of from_char for every documented action.
    assert_eq!(KittyAction::from_char('f'), Some(KittyAction::Frame));
    assert_eq!(
        KittyAction::from_char('a'),
        Some(KittyAction::AnimationControl)
    );
    // Empty string -> next() is None -> action is left unchanged.
    let mut parser = KittyParser::new();
    parser.action = KittyAction::Query;
    let _ = parser.parse_chunk("a=;");
    assert_eq!(parser.action, KittyAction::Query);
}

#[test]
fn test_kitty_format_from_code_uncovered_codes() {
    // Confirm a couple of additional edge cases.
    assert_eq!(KittyFormat::from_code(1), None);
    assert_eq!(KittyFormat::from_code(u32::MAX), None);
}

#[test]
fn test_kitty_compression_from_char_only_z() {
    // Every non-'z' char returns None.
    for c in ['a', 'Z', '0', ' ', '\0'] {
        assert_eq!(KittyCompression::from_char(c), None);
    }
}

#[test]
fn test_kitty_medium_from_char_invalid_chars() {
    assert_eq!(KittyMedium::from_char('D'), None); // uppercase not valid
    assert_eq!(KittyMedium::from_char('F'), None);
    assert_eq!(KittyMedium::from_char(' '), None);
}

// --- spec delete grammar: placement-vs-data semantics ---

#[test]
fn delete_lowercase_keeps_stored_data_and_uppercase_frees_it() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, None, (0, 0));

    // Lowercase `a` deletes placements only; the data stays so the image
    // can be re-displayed with a=p without retransmitting.
    kitty_command(&mut store, "a=d,d=a;").unwrap();
    assert!(store.all_graphics().is_empty());
    assert!(
        store.get_kitty_image(1).is_some(),
        "lowercase d=a keeps stored data"
    );
    place_only(&mut store, 1, 2, (2, 0));
    assert_eq!(store.all_graphics().len(), 1);

    // Uppercase `A` frees the stored data as well.
    kitty_command(&mut store, "a=d,d=A;").unwrap();
    assert!(store.all_graphics().is_empty());
    assert!(
        store.get_kitty_image(1).is_none(),
        "uppercase d=A frees stored data"
    );
    assert!(store.all_animations().is_empty());
}

#[test]
fn delete_at_cursor_is_kitty_scoped_and_uppercase_frees_orphaned_data() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, None, (3, 4));
    transmit_and_add(&mut store, 2, None, (5, 6));

    // Lowercase `c` at the cursor deletes only the kitty placement there.
    let mut del = KittyParser::new();
    let _ = del.parse_chunk("a=d,d=c;");
    del.build_graphic((3, 4), &mut store).unwrap();
    assert_eq!(store.all_graphics().len(), 1);
    assert_eq!(store.all_graphics()[0].kitty_image_id, Some(2));
    assert!(
        store.get_kitty_image(1).is_some(),
        "lowercase keeps stored data"
    );

    // Uppercase `C` frees the orphaned image's data; other images keep it.
    let mut del = KittyParser::new();
    let _ = del.parse_chunk("a=d,d=C;");
    del.build_graphic((5, 6), &mut store).unwrap();
    assert!(store.all_graphics().is_empty());
    assert!(store.get_kitty_image(2).is_none());
    assert!(
        store.get_kitty_image(1).is_some(),
        "untouched image keeps its data"
    );
}

#[test]
fn delete_frames_forms_drop_the_animation_and_uppercase_frees_the_image() {
    let mut store = GraphicsStore::new();
    seed_animation(&mut store, 5);
    assert!(store.get_animation(5).is_some());

    // Lowercase `f`: the animation frames go, the static image stays.
    kitty_command(&mut store, "a=d,d=f,i=5;").unwrap();
    assert!(store.get_animation(5).is_none());
    assert!(
        store.get_kitty_image(5).is_some(),
        "lowercase d=f keeps the image itself"
    );

    // Uppercase `F`: the image data goes too.
    kitty_command(&mut store, "a=d,d=F,i=5;").unwrap();
    assert!(store.get_kitty_image(5).is_none());
}

#[test]
fn delete_by_cell_column_and_row_hit_only_the_targeted_placements() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, Some(1), (0, 0));
    place_only(&mut store, 1, 2, (5, 3));

    // Cells are 1-based: x=0 names none.
    kitty_command(&mut store, "a=d,d=p,x=0,y=0;").unwrap();
    kitty_command(&mut store, "a=d,d=x,x=0;").unwrap();
    kitty_command(&mut store, "a=d,d=y,y=0;").unwrap();
    assert_eq!(store.all_graphics().len(), 2);

    // d=p at the cell holding (0,0)
    kitty_command(&mut store, "a=d,d=p,x=1,y=1;").unwrap();
    assert_eq!(store.all_graphics().len(), 1);
    assert_eq!(store.all_graphics()[0].position, (5, 3));

    // d=x column index 5
    kitty_command(&mut store, "a=d,d=x,x=6;").unwrap();
    assert!(store.all_graphics().is_empty());

    // d=y row index 0
    transmit_and_add(&mut store, 2, Some(1), (7, 0));
    kitty_command(&mut store, "a=d,d=y,y=1;").unwrap();
    assert!(store.all_graphics().is_empty());
}

#[test]
fn delete_by_zindex_and_by_cell_z_select_on_z() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, Some(1), (0, 0));
    // A z=5 placement of the same image, elsewhere on screen.
    let mut put = KittyParser::new();
    let _ = put.parse_chunk("a=p,i=1,p=2,z=5;");
    match put.build_graphic((7, 7), &mut store).unwrap() {
        KittyGraphicResult::Graphic(g) => store.add_graphic(g),
        _ => panic!("expected a graphic"),
    }

    // d=z deletes only the z=5 placement.
    kitty_command(&mut store, "a=d,d=z,z=5;").unwrap();
    assert_eq!(store.all_graphics().len(), 1);
    assert_eq!(store.all_graphics()[0].position, (0, 0));

    // d=q at cell (0,0) with a z that does not match deletes nothing.
    kitty_command(&mut store, "a=d,d=q,x=1,y=1,z=3;").unwrap();
    assert_eq!(store.all_graphics().len(), 1);
    // d=q with the matching z deletes it.
    kitty_command(&mut store, "a=d,d=q,x=1,y=1,z=0;").unwrap();
    assert!(store.all_graphics().is_empty());
}

#[test]
fn delete_by_id_range_covers_data_only_images_and_uppercase_frees() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 3, Some(1), (0, 0));
    // A transmitted-but-never-placed image inside the range.
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=4;{b64}")).unwrap();
    transmit_and_add(&mut store, 9, Some(1), (4, 4));

    // Lowercase r: placements in 2..=5 go; stored data stays.
    kitty_command(&mut store, "a=d,d=r,x=2,y=5;").unwrap();
    assert_eq!(store.all_graphics().len(), 1);
    assert_eq!(store.all_graphics()[0].kitty_image_id, Some(9));
    assert!(store.get_kitty_image(3).is_some());
    assert!(
        store.get_kitty_image(4).is_some(),
        "data-only image in range keeps its data in the lowercase form"
    );

    // Uppercase R over the same range frees the stored data too.
    kitty_command(&mut store, "a=d,d=R,x=2,y=5;").unwrap();
    assert!(store.get_kitty_image(3).is_none());
    assert!(
        store.get_kitty_image(4).is_none(),
        "uppercase frees data-only images in range"
    );
    assert!(
        store.get_kitty_image(9).is_some(),
        "out-of-range image untouched"
    );
}

#[test]
fn bare_delete_without_d_clears_placements_and_keeps_data() {
    let mut store = GraphicsStore::new();
    transmit_and_add(&mut store, 1, None, (0, 0));
    kitty_command(&mut store, "a=d;").unwrap();
    assert!(store.all_graphics().is_empty());
    assert!(
        store.get_kitty_image(1).is_some(),
        "bare a=d keeps stored data"
    );
}

#[test]
fn unresolved_delete_target_is_einval_and_missing_ids_are_noops() {
    let mut store = GraphicsStore::new();
    // d=i with no i= is malformed (EINVAL in the reply).
    let mut del = KittyParser::new();
    let _ = del.parse_chunk("a=d,d=i;");
    let err = del.build_graphic((0, 0), &mut store).unwrap_err();
    assert_eq!(err.kitty_code(), "EINVAL");

    // Deleting ids that do not exist is an idempotent no-op, not an error.
    transmit_and_add(&mut store, 1, None, (0, 0));
    kitty_command(&mut store, "a=d,d=I,i=999;").unwrap();
    assert_eq!(store.all_graphics().len(), 1);
}

#[test]
fn put_missing_image_is_enoent() {
    let mut parser = KittyParser::new();
    let _ = parser.parse_chunk("a=p,i=31337;");
    let err = parser
        .build_graphic((0, 0), &mut GraphicsStore::new())
        .unwrap_err();
    assert_eq!(err.kitty_code(), "ENOENT");
}

// --- negative frame gap (gapless frames) ---

#[test]
fn negative_z_makes_a_frame_gapless_and_zero_is_ignored() {
    let mut store = GraphicsStore::new();
    seed_animation(&mut store, 2);
    // Negative z on a=a: the frame becomes gapless (0 ms).
    kitty_command(&mut store, "a=a,i=2,r=2,z=-1;").unwrap();
    assert_eq!(
        store
            .get_animation(2)
            .unwrap()
            .get_frame(2)
            .unwrap()
            .delay_ms,
        0,
        "negative z creates a gapless frame"
    );

    // z=0 is ignored (acts as though z was unspecified).
    store.set_kitty_frame_gap(2, 2, 40);
    kitty_command(&mut store, "a=a,i=2,r=2,z=0;").unwrap();
    assert_eq!(
        store
            .get_animation(2)
            .unwrap()
            .get_frame(2)
            .unwrap()
            .delay_ms,
        40,
        "z=0 must not change the gap"
    );

    // A frame number that has not been appended yet is silently ignored, like
    // kitty's animation-control handler — no ENOENT reply (its ENOENTs are
    // for missing image ids and a=c compose frames, not the a=a gap target).
    // The lazy animation materializes with the root frame only; the named
    // frame is neither created nor gapped.
    transmit_and_add(&mut store, 3, None, (0, 0));
    kitty_command(&mut store, "a=a,i=3,r=5,z=100;").unwrap();
    let animation = store.get_animation(3).unwrap();
    assert!(
        animation.get_frame(5).is_none(),
        "the gap must not create frame 5"
    );
    assert_eq!(animation.frame_count(), 1, "only the root frame exists");

    // Negative z on a=f rides along with frame data: the appended frame 3
    // is gapless. Positive z sets the gap.
    let b64 = rgba_b64(&[[0, 255, 0, 255]]);
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=2,z=-1;{b64}")).unwrap();
    assert_eq!(
        store
            .get_animation(2)
            .unwrap()
            .get_frame(3)
            .unwrap()
            .delay_ms,
        0,
        "the appended frame is gapless"
    );
    kitty_command(&mut store, "a=a,i=2,r=3,z=88;").unwrap();
    assert_eq!(
        store
            .get_animation(2)
            .unwrap()
            .get_frame(3)
            .unwrap()
            .delay_ms,
        88
    );
}

/// g-11: every delete by cell, cursor, column or row takes each placement
/// that covers the cell, however its size was given.
#[test]
fn test_delete_by_position_takes_every_placement_that_covers_it() {
    // Cell 10x20, so 40x60 px and c=4,r=3 are both 4x3 cells at (2, 1).
    let place = |by_cells: bool, scrolled: usize| {
        let mut store = GraphicsStore::new();
        let mut g = TerminalGraphic::new(
            1,
            GraphicProtocol::Kitty,
            (2, 1),
            if by_cells { 1 } else { 40 },
            if by_cells { 1 } else { 60 },
            vec![0; if by_cells { 4 } else { 40 * 60 * 4 }],
        );
        g.set_cell_dimensions(10, 20);
        if by_cells {
            g.placement.columns = Some(4);
            g.placement.rows = Some(3);
        }
        g.kitty_image_id = Some(1);
        g.placement.z_index = 0;
        g.scroll_offset_rows = scrolled;
        store.add_graphic(g);
        store
    };
    for by_cells in [false, true] {
        // The covered range, then one past each side. Protocol keys count from 1.
        let removes = |scrolled, command: String, cursor| {
            let mut store = place(by_cells, scrolled);
            let mut parser = KittyParser::new();
            parser.parse_chunk(&format!("{command};")).unwrap();
            parser.build_graphic(cursor, &mut store).unwrap();
            store.placements.is_empty()
        };
        for scrolled in [0, 2] {
            let rows = 3 - scrolled;
            for row in 0..6 {
                let in_rows = (1..1 + rows).contains(&row);
                for col in 0..8 {
                    let inside = in_rows && (2..6).contains(&col);
                    let (x, y) = (col + 1, row + 1);
                    let what = format!("by_cells={by_cells} scrolled={scrolled} ({col},{row})");
                    let c = removes(scrolled, "a=d,d=c".into(), (col, row));
                    assert_eq!(c, inside, "d=c {what}");
                    let p = removes(scrolled, format!("a=d,d=p,x={x},y={y}"), (0, 0));
                    assert_eq!(p, inside, "d=p {what}");
                    let q = removes(scrolled, format!("a=d,d=q,x={x},y={y},z=0"), (0, 0));
                    assert_eq!(q, inside, "d=q {what}");
                    let other = removes(scrolled, format!("a=d,d=q,x={x},y={y},z=1"), (0, 0));
                    assert!(!other, "d=q z=1 {what}");
                }
                let y = removes(scrolled, format!("a=d,d=y,y={}", row + 1), (0, 0));
                assert_eq!(
                    y, in_rows,
                    "d=y by_cells={by_cells} scrolled={scrolled} {row}"
                );
            }
            for col in 0..8 {
                let x = removes(scrolled, format!("a=d,d=x,x={}", col + 1), (0, 0));
                assert_eq!(x, (2..6).contains(&col), "d=x by_cells={by_cells} {col}");
            }
        }
        // 0 names no cell (RC-120).
        for command in [
            "a=d,d=p,x=0,y=2",
            "a=d,d=p,x=3,y=0",
            "a=d,d=x,x=0",
            "a=d,d=y,y=0",
        ] {
            assert!(!removes(0, command.into(), (0, 0)), "{command}");
        }
    }
}

/// g-16: s=1 only stops. The shown and the recorded frame stay the same one,
/// and c= shows the frame it names.
#[test]
fn test_stop_keeps_the_current_frame() {
    let mut store = GraphicsStore::new();
    two_colors(&mut store, 2);
    let shown = |store: &GraphicsStore| store.all_graphics()[0].pixels.clone();
    let first = shown(&store);
    kitty_command(&mut store, "a=a,i=2,c=2;").unwrap();
    let second = shown(&store);
    assert_ne!(first, second);

    kitty_command(&mut store, "a=a,i=2,s=1;").unwrap();
    assert_eq!(store.get_animation(2).unwrap().current_frame, 2);
    assert_eq!(shown(&store), second);
    kitty_command(&mut store, "a=a,i=2,c=1;").unwrap();
    assert_eq!(shown(&store), first);

    // A finite run ends on its last frame, recorded and shown.
    kitty_command(&mut store, "a=a,i=2,v=2,s=3;").unwrap();
    for _ in 0..8 {
        expire_frame(&mut store, 2);
        store.update_animations();
    }
    let animation = store.get_animation(2).unwrap();
    assert_eq!(animation.state, crate::graphics::AnimationState::Stopped);
    assert_eq!(animation.current_frame, 2);
    assert_eq!(shown(&store), second);
}

/// Make the current frame's gap run out, without waiting for it.
fn expire_frame(store: &mut GraphicsStore, image_id: u32) {
    let animation = store.get_animation_mut(image_id).unwrap();
    if animation.frame_start_time.is_some() {
        // Not much further back: Windows cannot go before its boot.
        let past = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1));
        animation.frame_start_time = Some(past.expect("a second of uptime"));
    }
}

/// Image `id`, red, with a green second frame and one placement.
fn two_colors(store: &mut GraphicsStore, id: u32) {
    let red = rgba_b64(&[[255, 0, 0, 255]]);
    let green = rgba_b64(&[[0, 255, 0, 255]]);
    kitty_command(store, &format!("a=T,f=32,s=1,v=1,i={id};{red}")).unwrap();
    kitty_command(store, &format!("a=f,f=32,s=1,v=1,i={id};{green}")).unwrap();
}

/// g-17: an image has one current frame, so a new placement shows it too.
#[test]
fn test_a_new_placement_shows_the_current_frame() {
    let mut store = GraphicsStore::new();
    two_colors(&mut store, 4);
    kitty_command(&mut store, "a=a,i=4,c=2;").unwrap();
    kitty_command(&mut store, "a=p,i=4;").unwrap();
    let placed = store.all_graphics();
    assert_eq!(placed[1].pixels.as_slice(), [0, 255, 0, 255]);
    assert!(Arc::ptr_eq(&placed[0].pixels, &placed[1].pixels));

    kitty_command(&mut store, "a=a,i=4,c=1;").unwrap();
    for g in store.all_graphics() {
        assert_eq!(g.pixels.as_slice(), [255, 0, 0, 255]);
    }
}

/// g-18: a gapless frame (negative z) is never the one an update leaves
/// showing; a frame without z= still plays.
#[test]
fn test_playback_passes_over_gapless_frames() {
    let mut store = GraphicsStore::new();
    two_colors(&mut store, 5);
    let blue = rgba_b64(&[[0, 0, 255, 255]]);
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=5,z=-1;{blue}")).unwrap();
    // Gapless root, frame 2 without z=, frame 3 gapless.
    kitty_command(&mut store, "a=a,i=5,r=1,z=-1;").unwrap();
    kitty_command(&mut store, "a=a,i=5,s=3;").unwrap();
    for _ in 0..4 {
        expire_frame(&mut store, 5);
        store.update_animations();
        assert_eq!(store.get_animation(5).unwrap().current_frame, 2);
    }

    // The flag outlives a whole-frame edit, an export and an import.
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=5,r=3,X=1;{blue}")).unwrap();
    let json = store.export_json().unwrap();
    let mut restored = GraphicsStore::new();
    restored.import_json(&json).unwrap();
    for store in [&store, &restored] {
        let frames = &store.get_animation(5).unwrap().frames;
        let gapless: Vec<bool> = (1..=3).map(|n| frames[&n].gapless).collect();
        assert_eq!(gapless, [true, false, true]);
    }

    // A positive z= gives the gap back; all gapless stays where it is.
    kitty_command(&mut store, "a=a,i=5,r=3,z=20;").unwrap();
    expire_frame(&mut store, 5);
    store.update_animations();
    assert_eq!(store.get_animation(5).unwrap().current_frame, 3);
    for number in [2, 3] {
        kitty_command(&mut store, &format!("a=a,i=5,r={number},z=-1;")).unwrap();
    }
    expire_frame(&mut store, 5);
    assert!(store.update_animations().is_empty());
    assert_eq!(store.get_animation(5).unwrap().current_frame, 3);
}

/// g-18: a finite run that ends in gapless frames stops on the last one shown.
#[test]
fn test_a_finite_run_stops_before_trailing_gapless_frames() {
    let mut store = GraphicsStore::new();
    two_colors(&mut store, 6);
    let blue = rgba_b64(&[[0, 0, 255, 255]]);
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=6,z=-1;{blue}")).unwrap();
    kitty_command(&mut store, "a=a,i=6,v=2,s=3;").unwrap();
    for _ in 0..8 {
        expire_frame(&mut store, 6);
        store.update_animations();
    }
    let animation = store.get_animation(6).unwrap();
    assert_eq!(animation.state, crate::graphics::AnimationState::Stopped);
    assert_eq!(animation.current_frame, 2);
    assert_eq!(store.all_graphics()[0].pixels.as_slice(), [0, 255, 0, 255]);
}

/// Virtual placements are deleted only by the id, id-range and number forms,
/// and they hold their image's data against the uppercase forms.
#[test]
fn deletes_by_screen_position_keep_virtual_placements_and_their_data() {
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    for delete in ["a=d;", "a=d,d=a;", "a=d,d=A;", "a=d,d=C;", "a=d,d=Z,z=0;"] {
        let mut store = GraphicsStore::new();
        kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=7;{b64}")).unwrap();
        let mut put = KittyParser::new();
        let _ = put.parse_chunk("a=p,U=1,i=7,p=1,c=2,r=1;");
        put.build_graphic((0, 0), &mut store).unwrap();
        transmit_and_add(&mut store, 8, None, (0, 0));
        // A real placement of the same image, for the delete to take.
        place_only(&mut store, 7, 2, (0, 0));

        kitty_command(&mut store, delete).unwrap();

        assert!(store.all_graphics().is_empty(), "{delete}");
        assert!(store.get_virtual_placement(7, 1).is_some(), "{delete}");
        assert!(store.get_kitty_image(7).is_some(), "{delete}");
    }

    // The id forms still take them, and then the data is free to go.
    for delete in ["a=d,d=I,i=7;", "a=d,d=R,x=7,y=7;"] {
        let mut store = GraphicsStore::new();
        kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=7;{b64}")).unwrap();
        let mut put = KittyParser::new();
        let _ = put.parse_chunk("a=p,U=1,i=7,p=1,c=2,r=1;");
        put.build_graphic((0, 0), &mut store).unwrap();

        kitty_command(&mut store, delete).unwrap();

        assert!(store.get_virtual_placement(7, 1).is_none(), "{delete}");
        assert!(store.get_kitty_image(7).is_none(), "{delete}");
    }
}

#[test]
fn delete_all_with_many_virtual_placements_is_quick() {
    const FEW: u32 = 512;
    const MANY: u32 = 4096;
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    let filled = |images: u32| {
        let mut store = GraphicsStore::new();
        for i in 1..=images {
            kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i={i};{b64}")).unwrap();
            kitty_command(&mut store, &format!("a=p,i={i},p=1,U=1")).unwrap();
        }
        store
    };
    let delete_time = |store: &mut GraphicsStore| {
        let start = std::time::Instant::now();
        kitty_command(store, "a=d,d=A").unwrap();
        start.elapsed()
    };
    let (mut few, mut many) = (filled(FEW), filled(MANY));
    // The two sizes are sampled alternately so host load reaches both, and the
    // fastest sample of each is the one least disturbed by it.
    let (mut few_time, mut many_time) = (std::time::Duration::MAX, std::time::Duration::MAX);
    for _ in 0..15 {
        few_time = few_time.min(delete_time(&mut few));
        many_time = many_time.min(delete_time(&mut many));
    }
    // 8 times the images: about 8 times the time when the cost is linear,
    // about 64 times when it grows with the square.
    let ratio = many_time.as_secs_f64() / few_time.as_secs_f64();
    println!("delete ratio {ratio:.1} ({few_time:?} -> {many_time:?})");
    assert!(
        ratio < 24.0,
        "{MANY} images took {ratio:.1} times as long as {FEW} ({few_time:?} -> {many_time:?})"
    );
    assert!((1..=FEW).all(|i| few.get_kitty_image(i).is_some()));
    assert!((1..=MANY).all(|i| many.get_kitty_image(i).is_some()));
}

#[test]
fn a_virtual_put_of_an_unknown_image_is_not_found() {
    let mut store = GraphicsStore::new();
    let err = kitty_command(&mut store, "a=p,i=9,U=1").unwrap_err();
    assert_eq!(err.kitty_code(), "ENOENT");
    assert!(store.all_virtual_placements().is_empty());
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=9;{b64}")).unwrap();
    kitty_command(&mut store, "a=p,i=9,U=1").unwrap();
    assert_eq!(store.all_virtual_placements().len(), 1);
}

#[test]
fn a_virtual_placement_over_the_cap_is_refused() {
    let mut store = GraphicsStore::new();
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=1;{b64}")).unwrap();
    for p in 1..=crate::graphics::MAX_VIRTUAL_PLACEMENTS {
        kitty_command(&mut store, &format!("a=p,i=1,p={p},U=1")).unwrap();
    }
    for command in [
        "a=p,i=1,p=999999,U=1".to_string(),
        format!("a=T,f=32,s=1,v=1,i=2,p=1,U=1;{b64}"),
    ] {
        let err = kitty_command(&mut store, &command).unwrap_err();
        assert_eq!(err.kitty_code(), "ENOSPC", "{command}");
    }
    kitty_command(&mut store, "a=p,i=1,p=1,U=1").unwrap();
}

#[test]
fn a_frame_over_the_limits_is_refused() {
    let mut store = GraphicsStore::new();
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    let frame = format!("a=f,f=32,s=1,v=1,i=1;{b64}");
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=1;{b64}")).unwrap();
    for _ in 1..crate::graphics::MAX_ANIMATION_FRAMES {
        kitty_command(&mut store, &frame).unwrap();
    }
    let dropped = store.dropped_count();
    let err = kitty_command(&mut store, &frame).unwrap_err();
    assert_eq!(err.kitty_code(), "ENOSPC");
    assert_eq!(store.dropped_count(), dropped + 1);
    kitty_command(&mut store, &format!("a=f,f=32,s=1,v=1,i=1,r=1024;{b64}")).unwrap();

    let mut store = GraphicsStore::with_limits(crate::graphics::GraphicsLimits {
        max_total_memory: 4,
        ..Default::default()
    });
    kitty_command(&mut store, &format!("a=t,f=32,s=1,v=1,i=1;{b64}")).unwrap();
    let err = kitty_command(&mut store, &frame).unwrap_err();
    assert_eq!(err.kitty_code(), "ENOSPC");
}

/// Frame changes a playing animation makes before it stops.
fn frame_changes(store: &mut GraphicsStore, id: u32) -> usize {
    let mut changes = 0;
    let deadline = std::time::Instant::now() + crate::test_time::TEST_DEADLINE;
    while std::time::Instant::now() < deadline
        && store.get_animation(id).unwrap().state == crate::graphics::AnimationState::Playing
    {
        changes += store.update_animations().len();
        std::hint::spin_loop();
    }
    changes
}

#[test]
fn a_loop_count_and_state_sent_before_the_second_frame_are_kept() {
    let b64 = rgba_b64(&[[255, 0, 0, 255]]);
    let image = format!("a=t,f=32,s=1,v=1,i=1;{b64}");
    let frame = format!("a=f,f=32,s=1,v=1,i=1,z=1;{b64}");

    // kitten icat --loop 2: count and root gap, then the frames.
    let mut store = GraphicsStore::new();
    kitty_command(&mut store, &image).unwrap();
    kitty_command(&mut store, "a=a,i=1,r=1,z=1,v=2").unwrap();
    kitty_command(&mut store, &frame).unwrap();
    kitty_command(&mut store, "a=a,i=1,s=3").unwrap();
    assert_eq!(frame_changes(&mut store, 1), 3, "v= before a=f");

    // s=3 alone starts playback when the frame arrives.
    let mut store = GraphicsStore::new();
    kitty_command(&mut store, &image).unwrap();
    kitty_command(&mut store, "a=a,i=1,s=3").unwrap();
    kitty_command(&mut store, &frame).unwrap();
    let deadline = std::time::Instant::now() + crate::test_time::TEST_DEADLINE;
    while store.update_animations().is_empty() {
        assert!(std::time::Instant::now() < deadline, "s= before a=f");
        std::hint::spin_loop();
    }

    // A still image being played uses up no loops.
    let mut store = GraphicsStore::new();
    kitty_command(&mut store, &image).unwrap();
    kitty_command(&mut store, "a=a,i=1,r=1,z=1,v=2,s=3").unwrap();
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_millis(100) {
        assert!(store.update_animations().is_empty());
        std::hint::spin_loop();
    }
    assert_eq!(store.get_animation(1).unwrap().loops_completed, 0);
    kitty_command(&mut store, &frame).unwrap();
    assert_eq!(frame_changes(&mut store, 1), 3, "v= and s= before a=f");
}

#[test]
fn an_open_upload_keeps_only_what_it_uses() {
    let mut parser = KittyParser::new();
    let keys: Vec<String> = (0..100_000).map(|i| format!("k{i}=v")).collect();
    parser
        .parse_chunk(&format!("a=t,m=1,{};QQ==", keys.join(",")))
        .unwrap();
    for _ in 0..1000 {
        parser.parse_chunk("m=1;QQ==").unwrap();
    }
    assert!(format!("{parser:?}").len() < 8192, "upload keeps its input");
    assert_eq!(parser.get_data().unwrap().len(), 1001);
}

#[test]
fn test_loading_mode_survives_export_and_import() {
    let mut store = GraphicsStore::new();
    let mut anim = crate::graphics::Animation::new(1, 100);
    anim.apply_control(crate::graphics::AnimationControl::LoadingMode);
    anim.add_frame(crate::graphics::AnimationFrame::new(1, vec![0; 4], 1, 1));
    store.animations.insert(1, anim);
    let mut snapshot = store.export_snapshot();
    let json = serde_json::to_string(&snapshot).unwrap();
    let mut restored = GraphicsStore::new();
    restored
        .import_snapshot(&serde_json::from_str(&json).unwrap())
        .unwrap();
    assert!(restored.get_animation(1).unwrap().loading);
    // A snapshot from before the field loads as not loading.
    snapshot.animations[0].loading = false;
    let old = serde_json::to_string(&snapshot)
        .unwrap()
        .replace(",\"loading\":false", "");
    assert!(!old.contains("loading"), "{old}");
    restored
        .import_snapshot(&serde_json::from_str(&old).unwrap())
        .unwrap();
    assert!(!restored.get_animation(1).unwrap().loading);
}

#[test]
fn a_root_gap_set_first_is_not_the_default_gap() {
    for root_first in [true, false] {
        let mut store = GraphicsStore::new();
        let mut parser = KittyParser::new();
        let mut run = |payload: &str| {
            parser.reset();
            parser.parse_chunk(payload).unwrap();
            parser.build_graphic((0, 0), &mut store).unwrap();
        };
        run("a=t,f=32,s=1,v=1,i=1;/wAA/w==");
        if root_first {
            run("a=a,i=1,r=1,z=900");
        }
        run("a=f,i=1,s=1,v=1;/wAA/w==");
        if !root_first {
            run("a=a,i=1,r=1,z=900");
        }
        let animation = store.get_animation(1).unwrap();
        assert_eq!(animation.frames[&1].delay_ms, 900, "{root_first}");
        // Frame 2 names no gap, so it takes the default.
        assert_eq!(animation.frames[&2].delay_ms, 0, "{root_first}");
        assert_eq!(animation.default_delay_ms, 40, "{root_first}");
    }
}

/// The stored cells of the virtual placement that `keys` makes of a 25x45
/// image on 10x20 cells, through `a=p` and through `a=T`.
fn virtual_cells(keys: &str) -> [(usize, usize); 2] {
    ["a=p", "a=T"].map(|action| {
        let mut term = crate::terminal::Terminal::new(20, 8);
        term.set_cell_dimensions(10, 20);
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let data = STANDARD.encode(vec![255u8; 25 * 45 * 4]);
        let size = "f=32,s=25,v=45,i=1";
        if action == "a=p" {
            term.process(format!("\x1b_Ga=t,{size},q=2;{data}\x1b\\").as_bytes());
            term.process(format!("\x1b_Ga=p,i=1,U=1,q=2{keys}\x1b\\").as_bytes());
        } else {
            term.process(format!("\x1b_Ga=T,{size},U=1,q=2{keys};{data}\x1b\\").as_bytes());
        }
        let all = term.graphics_store().all_virtual_placements();
        assert_eq!(all.len(), 1, "{action} {keys}");
        let placement = all.values().next().unwrap();
        (placement.width, placement.height)
    })
}

#[test]
fn a_virtual_placement_takes_missing_cells_from_the_image() {
    for (keys, cols, rows) in [
        ("", 3, 3),
        (",c=0,r=0", 3, 3),
        (",r=2", 3, 2),
        (",c=7,r=1", 7, 1),
    ] {
        assert_eq!(virtual_cells(keys), [(cols, rows); 2], "{keys:?}");
    }
}

#[test]
fn a_virtual_placement_is_held_to_the_largest_image() {
    let max = crate::graphics::MAX_IMAGE_DIMENSION;
    assert_eq!(virtual_cells(",c=4294967295,r=4294967295"), [(max, max); 2]);
}

#[test]
fn a_graphics_export_with_the_largest_virtual_placement_imports() {
    let mut term = crate::terminal::Terminal::new(20, 8);
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,p=1,q=2;/wAA/w==\x1b\\");
    term.process(b"\x1b_Ga=p,i=1,p=2,U=1,c=4294967295,r=4294967295,q=2\x1b\\");
    let json = term.graphics_store().export_json().unwrap();
    let mut restored = crate::terminal::Terminal::new(20, 8);
    restored.graphics_store_mut().import_json(&json).unwrap();
    assert_eq!(restored.graphics_count(), 1);
    let sizes: Vec<_> = restored
        .graphics_store()
        .all_virtual_placements()
        .values()
        .map(|g| (g.width, g.height))
        .collect();
    let max = crate::graphics::MAX_IMAGE_DIMENSION;
    assert_eq!(sizes, [(max, max)]);
}

#[test]
fn a_frame_takes_base_0_as_no_base() {
    let mut term = crate::terminal::Terminal::new(20, 8);
    term.process(b"\x1b_Ga=t,f=32,s=1,v=1,i=1,q=2;/wAA/w==\x1b\\");
    for (base, reply) in [(0, "OK"), (9, "Base frame 9 does not exist")] {
        term.process(format!("\x1b_Ga=f,i=1,c={base},f=32,s=1,v=1;/wAA/w==\x1b\\").as_bytes());
        let got = String::from_utf8(term.drain_responses()).unwrap();
        assert!(got.contains(reply), "c={base}: {got:?}");
    }
}

/// r7-graphics-03: `p=0` names no placement, as an absent `p` does.
#[test]
fn delete_by_id_with_placement_zero_removes_every_placement() {
    for spec in ["i", "I"] {
        let mut store = GraphicsStore::new();
        transmit_and_add(&mut store, 1, Some(7), (0, 0));
        place_only(&mut store, 1, 8, (5, 0));
        transmit_and_add(&mut store, 2, Some(1), (9, 0));
        let mut put = KittyParser::new();
        let _ = put.parse_chunk("a=p,i=1,p=3,U=1;").unwrap();
        put.build_graphic((0, 0), &mut store).unwrap();
        assert!(store.get_virtual_placement(1, 3).is_some());

        let delete = |store: &mut GraphicsStore, p: u32| {
            let mut parser = KittyParser::new();
            let _ = parser
                .parse_chunk(&format!("a=d,d={spec},i=1,p={p};"))
                .unwrap();
            parser.build_graphic((0, 0), store).unwrap();
        };
        delete(&mut store, 9);
        assert_eq!(store.placements.len(), 3, "{spec} p=9");
        assert!(store.get_virtual_placement(1, 3).is_some(), "{spec} p=9");
        delete(&mut store, 0);
        let left: Vec<_> = store.placements.iter().map(|g| g.kitty_image_id).collect();
        assert_eq!(left, [Some(2)], "{spec} p=0");
        assert!(store.get_virtual_placement(1, 3).is_none(), "{spec} p=0");
    }
}
