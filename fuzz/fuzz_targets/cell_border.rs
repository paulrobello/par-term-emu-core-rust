#![no_main]

//! Cell border protocol parser and interned store. Drives
//! `parse_cell_border` and `BorderStore` directly — they are pure data with
//! no `Terminal` dependency — over raw payload bytes and a bounded sample of
//! the input's suffixes, so the corpus reaches each grammar branch without
//! first learning the `cell-border;` prefix.
//!
//! The oracle: every parsed command is well-formed by construction (a stroke
//! is present with width 1..=64 and priority 0..=15, or exactly `EMPTY`;
//! masks are non-empty; every optional radius is 1..=256; rectangles are
//! non-empty), parsing is deterministic, a payload past the cap is always
//! rejected, the store never exceeds `MAX_BORDER_SETS`, an id that was handed
//! out keeps resolving to the same set no matter what is interned afterwards,
//! and every out-of-range id reads as the empty set. A violation means a
//! fuzzed payload produced state the data model claims is impossible.

use libfuzzer_sys::fuzz_target;
use par_term_emu_core_rust::cell_borders::{
    parse_cell_border, BorderChange, BorderJoints, BorderOutside, BorderSegments, BorderSet,
    BorderStore, BorderStroke, CellBorderCommand, MAX_BORDER_SETS, MAX_CELL_BORDER_PAYLOAD_BYTES,
};

/// Payload suffixes examined per input, as a stride over the input length.
const MAX_SUFFIXES: usize = 16;
/// Store operations driven per parsed payload.
const STEPS: usize = 24;

fn check_stroke(stroke: BorderStroke) {
    if stroke.width == 0 {
        assert_eq!(
            stroke,
            BorderStroke::EMPTY,
            "absent stroke is not canonical"
        );
    } else {
        assert!(
            (1..=64).contains(&stroke.width),
            "width out of range: {stroke:?}"
        );
        assert!(stroke.priority <= 15, "priority out of range: {stroke:?}");
    }
}

fn check_change(change: &BorderChange) {
    match change {
        BorderChange::Segments { mask, stroke } => {
            assert!(!mask.is_empty(), "empty segment mask");
            check_stroke(*stroke);
        }
        BorderChange::Joints {
            mask,
            radius,
            outside,
            ..
        } => {
            assert!(!mask.is_empty(), "empty joint mask");
            if let Some(radius) = radius {
                assert!((1..=256).contains(radius), "radius out of range");
            }
            assert_ne!(
                *outside,
                Some(BorderOutside::None),
                "the parser never yields Some(None-variant)"
            );
        }
    }
}

fn check_command(command: &CellBorderCommand, payload: &[u8]) {
    match command {
        CellBorderCommand::Query => {}
        CellBorderCommand::Pen(change) => check_change(change),
        CellBorderCommand::Paint { change, rows, cols } => {
            check_change(change);
            assert!(*rows >= 1 && *cols >= 1, "empty rectangle: {rows}x{cols}");
        }
    }
    assert_eq!(
        parse_cell_border(payload),
        Some(*command),
        "parse is not deterministic"
    );
}

fn check_stored_set(set: &BorderSet) {
    for bit in 0..12u32 {
        check_stroke(set.stroke(BorderSegments::from_bits_truncate(1 << bit)));
    }
    assert!(
        set.radius <= 256,
        "stored radius out of range: {}",
        set.radius
    );
}

fn check_store(store: &mut BorderStore, handed_out: &[(u32, BorderSet)]) {
    assert!(store.len() <= MAX_BORDER_SETS as usize, "table over cap");
    assert_eq!(store.get(0), BorderSet::EMPTY, "id 0 is not empty");
    assert_eq!(
        store.get(u32::MAX),
        BorderSet::EMPTY,
        "u32::MAX is not empty"
    );
    assert_eq!(
        store.get(store.len() as u32 + 1),
        BorderSet::EMPTY,
        "first id past the table is not empty"
    );
    for (id, set) in handed_out {
        assert_eq!(store.get(*id), *set, "id {id} is not stable");
        assert_eq!(store.intern(*set), Ok(*id), "id {id} does not re-intern");
    }
}

/// Apply `command` to the set `id` and return the id the caller holds next.
fn step(store: &mut BorderStore, id: u32, command: &CellBorderCommand) -> u32 {
    let change = match command {
        CellBorderCommand::Query => return id,
        CellBorderCommand::Pen(change) | CellBorderCommand::Paint { change, .. } => *change,
    };
    // A refused change leaves the source set untouched; the caller keeps `id`.
    store.apply(id, change).unwrap_or(id)
}

/// A second change derived from payload bytes, so the table grows past one
/// set and segment and joint changes interleave.
fn derived(round: usize, chunk: &[u8]) -> BorderChange {
    let (a, b) = (chunk[0], chunk[1]);
    match a % 3 {
        0 => BorderChange::Segments {
            mask: BorderSegments::from_bits_truncate(u16::from_be_bytes([a, b]) | 1),
            stroke: BorderStroke {
                width: b % 65,
                centered: round % 2 == 0,
                priority: a % 16,
                ..BorderStroke::EMPTY
            },
        },
        1 => BorderChange::Joints {
            mask: BorderJoints::from_bits_truncate(b | 1),
            round: round % 2 == 0,
            outside: None,
            radius: (b != 0).then_some(u16::from(b)),
        },
        _ => BorderChange::Segments {
            mask: BorderSegments::from_bits_truncate(u16::from(b) | 1),
            stroke: BorderStroke::EMPTY,
        },
    }
}

fn fuzz(data: &[u8]) {
    // Seed files are newline-terminated (the pre-commit end-of-file hook
    // requires it) and a newline is never valid inside a payload, so one
    // trailing newline is treated as the corpus terminator.
    let data = data.strip_suffix(b"\n").unwrap_or(data);
    let data = &data[..data.len().min(4096)];
    let stride = (data.len() / MAX_SUFFIXES).max(1);
    let offsets = (0..=data.len()).step_by(stride).take(MAX_SUFFIXES + 1);

    for start in offsets {
        let payload = &data[start..];
        let Some(command) = parse_cell_border(payload) else {
            continue;
        };
        assert!(
            payload.len() <= MAX_CELL_BORDER_PAYLOAD_BYTES,
            "accepted a payload past the cap"
        );
        check_command(&command, payload);

        let mut store = BorderStore::new();
        let mut id = 0u32;
        let mut handed_out: Vec<(u32, BorderSet)> = Vec::new();
        let chunks: Vec<&[u8]> = payload.chunks(2).filter(|chunk| chunk.len() == 2).collect();
        for round in 0..STEPS {
            id = step(&mut store, id, &command);
            check_store(&mut store, &handed_out);
            if let Some(chunk) = chunks.get(round % chunks.len().max(1)) {
                id = store.apply(id, derived(round, chunk)).unwrap_or(id);
            }
            if id != 0 {
                let set = store.get(id);
                check_stored_set(&set);
                match handed_out.iter_mut().find(|(known, _)| *known == id) {
                    Some((_, known)) => assert_eq!(*known, set, "id {id} changed"),
                    None => handed_out.push((id, set)),
                }
            }
            check_store(&mut store, &handed_out);
        }
    }
}

fuzz_target!(|data: &[u8]| {
    fuzz(data);
});
