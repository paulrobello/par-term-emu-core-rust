//! Interned store of border sets.
//!
//! A cell holds a `u32` id, 0 meaning no borders, and the terminal owns one
//! [`BorderStore`] that maps ids to [`BorderSet`] values. Interning makes
//! "the cell takes a copy of the pen" a `u32` copy and keeps every cell at
//! its existing size. Ids start at 1 and stay put until a
//! [`BorderStore::compact`] rewrites the table, which the terminal runs
//! when the table is full and an id nothing references any more can be
//! reclaimed; a compaction is followed by a full repaint, so no other
//! consumer ever sees an id change. The table is capped at
//! [`MAX_BORDER_SETS`] and costs nothing until the first border is painted.
//!
//! The id is 32 bits where the reference implementation uses 16, so a larger
//! table never changes a persisted format.

use std::collections::HashMap;
use std::fmt;

use super::{BorderChange, BorderSet, BorderStroke, MAX_BORDER_SETS};

/// Why a [`BorderStore`] refused a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BorderStoreError {
    /// The table already holds [`MAX_BORDER_SETS`] distinct sets and the
    /// value is a new one. Nothing changed: existing sets keep working.
    TableFull,
    /// A table read back from a snapshot is not a valid interned table: it
    /// holds the empty set (an id that reads as empty would make cells look
    /// bordered while drawing nothing) or more than [`MAX_BORDER_SETS`]
    /// sets. Nothing was installed.
    InvalidTable,
}

impl fmt::Display for BorderStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BorderStoreError::TableFull => write!(f, "border set table is full"),
            BorderStoreError::InvalidTable => {
                write!(f, "border set table read from a snapshot is invalid")
            }
        }
    }
}

impl std::error::Error for BorderStoreError {}

/// A table of distinct [`BorderSet`] values with stable ids.
///
/// Id 0 is always [`BorderSet::EMPTY`] and is never stored. An id that was
/// never handed out, or 0, reads as the empty set and never panics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BorderStore {
    /// `sets[id - 1]` is the set interned as `id`.
    sets: Vec<BorderSet>,
    /// The reverse index that deduplicates interning.
    ids: HashMap<BorderSet, u32>,
}

impl BorderStore {
    /// An empty store: no sets, every id reads as empty.
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of distinct sets interned, at most [`MAX_BORDER_SETS`].
    pub fn len(&self) -> usize {
        self.sets.len()
    }

    /// Whether no set is interned (every id reads as empty).
    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    /// The set interned as `id`; 0, an id never handed out and an id past
    /// the table all read as [`BorderSet::EMPTY`].
    pub fn get(&self, id: u32) -> BorderSet {
        if id == 0 {
            BorderSet::EMPTY
        } else {
            self.sets
                .get((id - 1) as usize)
                .copied()
                .unwrap_or(BorderSet::EMPTY)
        }
    }
    /// Intern `set` and return its stable id.
    ///
    /// The empty set is always id 0. A set interned before returns its
    /// existing id. Interning is faithful: the value is stored as given.
    pub fn intern(&mut self, set: BorderSet) -> Result<u32, BorderStoreError> {
        if set == BorderSet::EMPTY {
            return Ok(0);
        }
        if let Some(&id) = self.ids.get(&set) {
            return Ok(id);
        }
        if self.sets.len() >= MAX_BORDER_SETS as usize {
            return Err(BorderStoreError::TableFull);
        }
        let id = self.sets.len() as u32 + 1;
        self.sets.push(set);
        self.ids.insert(set, id);
        Ok(id)
    }

    /// Apply `change` to the set interned as `id` and intern the result.
    ///
    /// The original set is never modified; the caller stores the returned id
    /// wherever it held `id`. An out-of-range `id` reads as the empty set,
    /// so the change applies to a fresh set. An absent stroke (width 0) is
    /// stored canonically as [`BorderStroke::EMPTY`], so a cleared segment
    /// is always one value.
    pub fn apply(&mut self, id: u32, change: BorderChange) -> Result<u32, BorderStoreError> {
        self.intern(self.derive(id, change))
    }

    /// The set `change` makes from the set interned as `id`, without
    /// interning it: the value [`Self::apply`] would intern. An out-of-range
    /// `id` reads as the empty set, so the change applies to a fresh set.
    /// An absent stroke (width 0) is produced canonically as
    /// [`BorderStroke::EMPTY`], so a cleared segment is always one value.
    pub fn derive(&self, id: u32, change: BorderChange) -> BorderSet {
        let mut value = self.get(id);
        match change {
            BorderChange::Segments { mask, stroke } => {
                let stroke = if stroke.is_absent() {
                    BorderStroke::EMPTY
                } else {
                    stroke
                };
                value.set_stroke(mask, stroke);
            }
            BorderChange::Joints {
                mask,
                round,
                outside,
                radius,
            } => {
                value.joints = if round {
                    value.joints | mask
                } else {
                    value.joints & !mask
                };
                if let Some(outside) = outside {
                    value.outside = outside;
                }
                if let Some(radius) = radius {
                    value.radius = radius;
                }
            }
        }
        value
    }

    /// Intern every set in `sets` as one unit, returning their ids aligned
    /// with `sets`.
    ///
    /// Either every set is interned or none is: a batch that needs more
    /// room than the table has left is refused whole
    /// ([`BorderStoreError::TableFull`]) and nothing changes. A caller that
    /// commits several sets together (a pen and its two wide-character
    /// variants) therefore never leaves an orphan behind. The empty set is
    /// id 0 and a set interned before, or listed twice in the batch, keeps
    /// its id.
    pub fn intern_all(&mut self, sets: &[BorderSet]) -> Result<Vec<u32>, BorderStoreError> {
        // The sets this call adds, with the id each will take.
        let mut fresh: Vec<(BorderSet, u32)> = Vec::new();
        let mut ids = Vec::with_capacity(sets.len());
        for &set in sets {
            let id = if set == BorderSet::EMPTY {
                0
            } else if let Some(&id) = self.ids.get(&set) {
                id
            } else if let Some(&(_, id)) = fresh.iter().find(|(added, _)| *added == set) {
                id
            } else {
                if self.sets.len() + fresh.len() >= MAX_BORDER_SETS as usize {
                    return Err(BorderStoreError::TableFull);
                }
                let id = (self.sets.len() + fresh.len()) as u32 + 1;
                fresh.push((set, id));
                id
            };
            ids.push(id);
        }
        for (set, id) in fresh {
            self.sets.push(set);
            self.ids.insert(set, id);
        }
        Ok(ids)
    }

    /// Rewrite the table keeping only the sets `is_live` accepts, in their
    /// relative order under ids `1..=n`, and rebuild the reverse index.
    ///
    /// Returns the old-to-new id map: `remap[id]` is the id `id` reads as
    /// now, 0 for a set that was dropped and for id 0, and `remap.len()`
    /// is the old table length plus one. The caller rewrites every id it
    /// holds through the map. A dropped set is gone for good: interning
    /// the same value again hands out a new id, so ids change only here,
    /// and a compaction is followed by a full repaint.
    pub fn compact(&mut self, mut is_live: impl FnMut(u32) -> bool) -> Vec<u32> {
        let mut remap = Vec::with_capacity(self.sets.len() + 1);
        let mut kept = 0u32;
        remap.push(0);
        for index in 0..self.sets.len() {
            if is_live(index as u32 + 1) {
                kept += 1;
                remap.push(kept);
            } else {
                remap.push(0);
            }
        }
        // In place: every kept set moves down to the next live slot, which
        // swaps a dropped set (already passed) up into its old position.
        let mut next = 0;
        for index in 0..self.sets.len() {
            if remap[index + 1] != 0 {
                self.sets.swap(index, next);
                next += 1;
            }
        }
        self.sets.truncate(next);
        self.ids.clear();
        self.ids.extend(
            self.sets
                .iter()
                .enumerate()
                .map(|(index, set)| (*set, index as u32 + 1)),
        );
        remap
    }

    /// The interned sets in id order: `sets()[id - 1]` is the set interned
    /// as `id`. This is the table to persist, in a stable order; the
    /// reverse index is a cache and is rebuilt by [`Self::from_sets`].
    pub fn sets(&self) -> &[BorderSet] {
        &self.sets
    }

    /// Install a table read back from a snapshot, in id order, and rebuild
    /// the reverse index.
    ///
    /// The file is not trusted. A table holding the empty set, or more than
    /// [`MAX_BORDER_SETS`] sets, is rejected whole. A set the file lists
    /// more than once is kept once, at its first id, and the later copies
    /// are remapped to it, so every cell keeps reading the set it referred
    /// to. The returned table maps every id the file used (`remap[id]`, with
    /// `remap[0] == 0`) to the id it reads as now; an id the file never
    /// used has no entry, which callers read as "no borders".
    pub fn from_sets(sets: Vec<BorderSet>) -> Result<(Self, Vec<u32>), BorderStoreError> {
        if sets.len() > MAX_BORDER_SETS as usize {
            return Err(BorderStoreError::InvalidTable);
        }
        let mut store = Self::new();
        let mut remap = Vec::with_capacity(sets.len() + 1);
        remap.push(0);
        for set in sets {
            if set == BorderSet::EMPTY {
                return Err(BorderStoreError::InvalidTable);
            }
            // The two refusals `intern` can make were ruled out above.
            let id = store
                .intern(set)
                .expect("capacity checked and the empty set rejected");
            remap.push(id);
        }
        Ok((store, remap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_borders::{
        BorderColor, BorderJoints, BorderOutside, BorderSegments, BorderStyle,
    };

    fn stroke(width: u8) -> BorderStroke {
        BorderStroke {
            width,
            ..BorderStroke::EMPTY
        }
    }

    fn segments(mask: BorderSegments, stroke: BorderStroke) -> BorderChange {
        BorderChange::Segments { mask, stroke }
    }

    fn joints(
        mask: BorderJoints,
        round: bool,
        outside: Option<BorderOutside>,
        radius: Option<u16>,
    ) -> BorderChange {
        BorderChange::Joints {
            mask,
            round,
            outside,
            radius,
        }
    }

    fn colored(index: u32) -> BorderSet {
        let mut set = BorderSet::EMPTY;
        set.set_stroke(
            BorderSegments::TOP_LEFT,
            BorderStroke {
                color: BorderColor::Rgb(index),
                ..stroke(16)
            },
        );
        set
    }

    #[test]
    fn intern_deduplicates_and_empty_maps_to_zero() {
        let mut store = BorderStore::new();
        assert!(store.is_empty());
        assert_eq!(store.intern(BorderSet::EMPTY), Ok(0));
        assert!(store.is_empty());
        assert_eq!(store.get(0), BorderSet::EMPTY);
        assert_eq!(store.get(1), BorderSet::EMPTY);

        let a = colored(1);
        let b = colored(2);
        assert_eq!(store.intern(a), Ok(1));
        assert_eq!(store.intern(a), Ok(1));
        assert_eq!(store.intern(b), Ok(2));
        assert_eq!(store.intern(a), Ok(1));
        assert_eq!(store.len(), 2);
        assert_eq!(store.get(1), a);
        assert_eq!(store.get(2), b);
        assert_eq!(store.get(3), BorderSet::EMPTY);
        assert_eq!(store.intern(BorderSet::EMPTY), Ok(0));
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn ids_are_stable_across_later_interning() {
        let mut store = BorderStore::new();
        let first = store.intern(colored(10)).unwrap();
        let snapshot: Vec<(u32, BorderSet)> = (1..=40)
            .map(|i| {
                let id = store.intern(colored(i)).unwrap();
                (id, store.get(id))
            })
            .collect();
        for i in 0..1_000 {
            store.intern(colored(i)).unwrap();
        }
        assert_eq!(store.intern(colored(10)), Ok(first));
        for (id, set) in snapshot {
            assert_eq!(store.get(id), set);
            assert_eq!(store.intern(set), Ok(id));
        }
    }

    #[test]
    fn joints_survive_segment_changes() {
        let mut store = BorderStore::new();
        let rounded = store
            .apply(
                0,
                joints(BorderJoints::from_bits_truncate(5), true, None, None),
            )
            .unwrap();
        assert_ne!(rounded, 0);
        assert_eq!(store.get(rounded).joints.bits(), 5);
        assert!(store
            .get(rounded)
            .stroke(BorderSegments::TOP_LEFT)
            .is_absent());
        let lined = store
            .apply(rounded, segments(BorderSegments::TOP, stroke(16)))
            .unwrap();
        assert_eq!(store.get(lined).joints.bits(), 5);
        assert_eq!(
            store.get(lined).stroke(BorderSegments::TOP_LEFT),
            stroke(16)
        );
        assert_eq!(store.get(rounded).joints.bits(), 5);
        assert!(store
            .get(rounded)
            .stroke(BorderSegments::TOP_LEFT)
            .is_absent());
        let squared = store
            .apply(
                rounded,
                joints(BorderJoints::CORNER_TOP_LEFT, false, None, None),
            )
            .unwrap();
        assert_eq!(store.get(squared).joints.bits(), 4);
        assert_eq!(
            store.apply(
                squared,
                joints(BorderJoints::CORNER_BOTTOM_RIGHT, false, None, None)
            ),
            Ok(0)
        );
        assert_eq!(
            store.apply(
                rounded,
                joints(BorderJoints::from_bits_truncate(5), true, None, None)
            ),
            Ok(rounded)
        );
    }

    #[test]
    fn squaring_every_joint_returns_to_id_zero() {
        let mut store = BorderStore::new();
        let all = joints(BorderJoints::from_bits_truncate(255), true, None, None);
        let rounded = store.apply(0, all).unwrap();
        assert_eq!(store.get(rounded).joints.bits(), 255);
        assert_eq!(
            store.apply(
                rounded,
                joints(BorderJoints::from_bits_truncate(255), false, None, None)
            ),
            Ok(0)
        );
        assert_eq!(store.len(), 1);
        // The other way round: every segment cleared.
        let lined = store
            .apply(0, segments(BorderSegments::ALL, stroke(16)))
            .unwrap();
        assert_eq!(
            store.apply(lined, segments(BorderSegments::ALL, BorderStroke::EMPTY)),
            Ok(0)
        );
    }

    #[test]
    fn outside_colour_survives_squaring() {
        let mut store = BorderStore::new();
        let blue = BorderOutside::Rgb(0x0000ff);
        let rounded = store
            .apply(
                0,
                joints(BorderJoints::CORNER_TOP_LEFT, true, Some(blue), None),
            )
            .unwrap();
        assert_eq!(store.get(rounded).outside, blue);
        let more = store
            .apply(
                rounded,
                joints(BorderJoints::CORNER_TOP_RIGHT, true, None, None),
            )
            .unwrap();
        assert_eq!(store.get(more).outside, blue);
        assert_eq!(store.get(more).joints.bits(), 3);
        // A joint operation without `outside` leaves the colour; squaring
        // keeps it stored but unused, so the set is not empty.
        let squared = store
            .apply(
                more,
                joints(BorderJoints::from_bits_truncate(255), false, None, None),
            )
            .unwrap();
        assert_eq!(store.get(squared).joints.bits(), 0);
        assert_eq!(store.get(squared).outside, blue);
        assert_ne!(squared, 0);
        let cleared = store
            .apply(
                squared,
                joints(
                    BorderJoints::CORNER_TOP_LEFT,
                    true,
                    Some(BorderOutside::None),
                    None,
                ),
            )
            .unwrap();
        assert_eq!(store.get(cleared).outside, BorderOutside::None);
        assert_eq!(
            store.apply(
                cleared,
                joints(BorderJoints::CORNER_TOP_LEFT, false, None, None)
            ),
            Ok(0)
        );
        assert_eq!(
            store.apply(
                0,
                joints(
                    BorderJoints::CORNER_TOP_LEFT,
                    true,
                    Some(BorderOutside::Palette(3)),
                    None
                )
            ),
            store.apply(
                0,
                joints(
                    BorderJoints::CORNER_TOP_LEFT,
                    true,
                    Some(BorderOutside::Palette(3)),
                    None
                )
            )
        );
    }

    #[test]
    fn radius_survives_joint_changes() {
        let mut store = BorderStore::new();
        let rounded = store
            .apply(
                0,
                joints(BorderJoints::CORNER_TOP_LEFT, true, None, Some(96)),
            )
            .unwrap();
        assert_eq!(store.get(rounded).radius, 96);
        let more = store
            .apply(
                rounded,
                joints(BorderJoints::CORNER_TOP_RIGHT, true, None, None),
            )
            .unwrap();
        assert_eq!(store.get(more).radius, 96);
        assert_ne!(
            store.apply(
                more,
                joints(BorderJoints::CORNER_TOP_RIGHT, true, None, Some(128))
            ),
            Ok(more)
        );
        assert_eq!(store.get(rounded).radius, 96);
        assert_eq!(store.get(more).joints.bits(), 3);
    }

    #[test]
    fn absent_strokes_are_stored_canonically() {
        let mut store = BorderStore::new();
        let odd = BorderStroke {
            width: 0,
            priority: 3,
            style: BorderStyle::Dotted,
            ..BorderStroke::EMPTY
        };
        let mut set = BorderSet::EMPTY;
        set.set_stroke(BorderSegments::LEFT, stroke(16));
        let lined = store.intern(set).unwrap();
        let cleared = store
            .apply(lined, segments(BorderSegments::LEFT, odd))
            .unwrap();
        assert_eq!(cleared, 0);
        assert_eq!(store.get(cleared), BorderSet::EMPTY);
        // Interning itself is faithful.
        let mut odd_set = BorderSet::EMPTY;
        odd_set.set_stroke(BorderSegments::LEFT, odd);
        let odd_id = store.intern(odd_set).unwrap();
        assert_eq!(store.get(odd_id), odd_set);
    }

    #[test]
    fn out_of_range_ids_read_as_empty() {
        let mut store = BorderStore::new();
        assert_eq!(store.get(u32::MAX), BorderSet::EMPTY);
        let id = store
            .apply(u32::MAX, segments(BorderSegments::TOP, stroke(16)))
            .unwrap();
        assert_eq!(id, 1);
        assert_eq!(store.get(id).stroke(BorderSegments::TOP_LEFT), stroke(16));
        assert_eq!(store.get(id + 1), BorderSet::EMPTY);
        assert_eq!(store.get(65_536), BorderSet::EMPTY);
        // A joints-only change on an out-of-range id starts from empty.
        let rounded = store
            .apply(id + 1, joints(BorderJoints::CORNERS, true, None, None))
            .unwrap();
        assert_eq!(store.get(rounded).joints, BorderJoints::CORNERS);
        assert!(store
            .get(rounded)
            .stroke(BorderSegments::TOP_LEFT)
            .is_absent());
    }

    #[test]
    fn full_table_refuses_and_keeps_its_contents() {
        let mut store = BorderStore::new();
        for index in 0..MAX_BORDER_SETS {
            let id = store.intern(colored(index)).unwrap();
            assert_eq!(id, index + 1);
        }
        assert_eq!(store.len(), MAX_BORDER_SETS as usize);
        let last = colored(MAX_BORDER_SETS - 1);

        // A new set is refused and nothing changes.
        assert_eq!(
            store.intern(colored(0xff_ffff)),
            Err(BorderStoreError::TableFull)
        );
        assert_eq!(store.len(), MAX_BORDER_SETS as usize);
        assert_eq!(store.get(MAX_BORDER_SETS), last);
        assert_eq!(store.get(MAX_BORDER_SETS + 1), BorderSet::EMPTY);
        assert_eq!(store.get(0), BorderSet::EMPTY);

        // Existing sets still intern, and the empty set is always 0.
        assert_eq!(store.intern(last), Ok(MAX_BORDER_SETS));
        assert_eq!(store.intern(BorderSet::EMPTY), Ok(0));
        assert_eq!(store.intern(store.get(1)), Ok(1));

        // A change that lands on an existing set is fine.
        let first = store.get(1);
        assert_eq!(
            store.apply(
                0,
                segments(
                    BorderSegments::TOP_LEFT,
                    first.stroke(BorderSegments::TOP_LEFT)
                )
            ),
            Ok(1)
        );
        assert_eq!(
            store.apply(2, segments(BorderSegments::ALL, BorderStroke::EMPTY)),
            Ok(0)
        );
        // One that needs a new set is refused and leaves the source set intact.
        assert_eq!(
            store.apply(1, segments(BorderSegments::TOP_RIGHT, stroke(16))),
            Err(BorderStoreError::TableFull)
        );
        assert_eq!(store.get(1), first);
        assert_eq!(
            store.apply(1, joints(BorderJoints::CORNERS, true, None, None)),
            Err(BorderStoreError::TableFull)
        );
        assert_eq!(store.get(1), first);
        assert_eq!(store.len(), MAX_BORDER_SETS as usize);
        // The full set of ids still round-trips.
        for id in 1..=MAX_BORDER_SETS {
            assert_eq!(store.intern(store.get(id)), Ok(id));
        }
        assert_eq!(
            BorderStoreError::TableFull.to_string(),
            "border set table is full"
        );
    }

    /// `sets()` is the table in id order and nothing else: the reverse
    /// index never leaks into what gets persisted.
    #[test]
    fn sets_lists_the_table_in_id_order() {
        let mut store = BorderStore::new();
        assert!(store.sets().is_empty());
        let a = colored(1);
        let b = colored(2);
        store.intern(a).unwrap();
        store.intern(b).unwrap();
        store.intern(a).unwrap();
        assert_eq!(store.sets(), &[a, b]);
        assert_eq!(store.sets()[0], store.get(1));
        assert_eq!(store.sets()[1], store.get(2));
    }

    /// A table read back installs verbatim, index included: the ids are the
    /// file's and later interning finds the sets where they were.
    #[test]
    fn from_sets_rebuilds_the_index_and_maps_ids_verbatim() {
        let (a, b, c) = (colored(1), colored(2), colored(3));
        let (mut store, remap) = BorderStore::from_sets(vec![a, b, c]).unwrap();
        assert_eq!(remap, vec![0, 1, 2, 3]);
        assert_eq!(store.len(), 3);
        assert_eq!(store.sets(), &[a, b, c]);
        assert_eq!(store.get(2), b);
        assert_eq!(store.get(4), BorderSet::EMPTY);
        assert_eq!(store.intern(b), Ok(2), "the index was rebuilt");
        assert_eq!(
            store.intern(colored(4)),
            Ok(4),
            "new sets continue the table"
        );
        assert_eq!(
            store.apply(3, segments(BorderSegments::LEFT, stroke(8))),
            Ok(5)
        );
        let (empty, remap) = BorderStore::from_sets(Vec::new()).unwrap();
        assert!(empty.is_empty());
        assert_eq!(remap, vec![0]);
    }

    /// A set the file lists twice keeps its first id; the later copy reads
    /// as it, so a cell either id pointed at still shows the same set.
    #[test]
    fn from_sets_remaps_duplicates_to_the_first_id() {
        let (a, b) = (colored(1), colored(2));
        let (mut store, remap) = BorderStore::from_sets(vec![a, b, a, b]).unwrap();
        assert_eq!(remap, vec![0, 1, 2, 1, 2]);
        assert_eq!(store.len(), 2);
        assert_eq!(store.sets(), &[a, b]);
        for id in [1usize, 3] {
            assert_eq!(store.get(remap[id]), a);
        }
        for id in [2usize, 4] {
            assert_eq!(store.get(remap[id]), b);
        }
        // The table is shorter than the file's id range: the unused ids read
        // as empty, and new sets do not collide with a remapped id.
        assert_eq!(store.get(3), BorderSet::EMPTY);
        assert_eq!(store.intern(colored(7)), Ok(3));
    }

    /// The empty set at a nonzero id and an oversized table are refused
    /// whole; a table at exactly the cap is taken.
    #[test]
    fn from_sets_rejects_an_empty_set_and_an_oversized_table() {
        let a = colored(1);
        assert_eq!(
            BorderStore::from_sets(vec![a, BorderSet::EMPTY]),
            Err(BorderStoreError::InvalidTable)
        );
        assert_eq!(
            BorderStore::from_sets(vec![BorderSet::EMPTY]),
            Err(BorderStoreError::InvalidTable)
        );
        // Checked before any deduplication, so even all-identical rows count.
        let oversized = vec![a; MAX_BORDER_SETS as usize + 1];
        assert_eq!(
            BorderStore::from_sets(oversized),
            Err(BorderStoreError::InvalidTable)
        );
        let full: Vec<BorderSet> = (0..MAX_BORDER_SETS).map(colored).collect();
        let (store, remap) = BorderStore::from_sets(full).unwrap();
        assert_eq!(store.len(), MAX_BORDER_SETS as usize);
        assert_eq!(remap.len(), MAX_BORDER_SETS as usize + 1);
        assert_eq!(remap[MAX_BORDER_SETS as usize], MAX_BORDER_SETS);
        assert_eq!(
            BorderStoreError::InvalidTable.to_string(),
            "border set table read from a snapshot is invalid"
        );
    }

    /// `derive` is `apply` without the interning: the same value, nothing
    /// stored, with the same canonical absent stroke and out-of-range read.
    #[test]
    fn derive_is_apply_without_interning() {
        let mut store = BorderStore::new();
        let lined = store
            .apply(0, segments(BorderSegments::LEFT, stroke(16)))
            .unwrap();
        let derived = store.derive(lined, segments(BorderSegments::TOP, stroke(8)));
        assert_eq!(store.len(), 1, "derive interns nothing");
        assert_eq!(derived.stroke(BorderSegments::TOP_LEFT), stroke(8));
        assert_eq!(derived.stroke(BorderSegments::LEFT_TOP), stroke(16));
        assert_eq!(
            store.apply(lined, segments(BorderSegments::TOP, stroke(8))),
            Ok(store.intern(derived).unwrap())
        );
        assert_eq!(store.len(), 2);
        let odd = BorderStroke {
            width: 0,
            priority: 3,
            ..BorderStroke::EMPTY
        };
        assert_eq!(
            store.derive(lined, segments(BorderSegments::LEFT, odd)),
            BorderSet::EMPTY
        );
        let rounded = joints(BorderJoints::CORNERS, true, None, None);
        let from_empty = store.derive(u32::MAX, rounded);
        assert_eq!(from_empty.joints, BorderJoints::CORNERS);
        assert_eq!(store.len(), 2);
        assert_eq!(
            store.apply(u32::MAX, rounded),
            Ok(store.intern(from_empty).unwrap())
        );
    }

    /// `intern_all` lands a batch whole or not at all. A set interned
    /// before, or listed twice in the batch, keeps one id and costs one
    /// slot; the empty set is 0.
    #[test]
    fn intern_all_interns_a_batch_whole_or_not_at_all() {
        let mut store = BorderStore::new();
        let (a, b, c) = (colored(1), colored(2), colored(3));
        assert_eq!(store.intern_all(&[]), Ok(vec![]));
        assert_eq!(
            store.intern_all(&[BorderSet::EMPTY, a, a, BorderSet::EMPTY]),
            Ok(vec![0, 1, 1, 0])
        );
        assert_eq!(store.len(), 1);
        assert_eq!(store.intern_all(&[b, a, c]), Ok(vec![2, 1, 3]));
        assert_eq!(store.sets(), &[a, b, c]);
        assert_eq!(store.get(2), b, "the reverse index was kept");

        // One slot left: a batch needing two is refused whole.
        let mut store = BorderStore::new();
        for index in 0..MAX_BORDER_SETS - 1 {
            store.intern(colored(index)).unwrap();
        }
        assert_eq!(
            store.intern_all(&[colored(MAX_BORDER_SETS), colored(MAX_BORDER_SETS + 1)]),
            Err(BorderStoreError::TableFull)
        );
        assert_eq!(store.len(), MAX_BORDER_SETS as usize - 1, "nothing landed");
        assert_eq!(store.get(MAX_BORDER_SETS), BorderSet::EMPTY);
        // The same new set twice fits one slot, and an interned set is free.
        let last = colored(MAX_BORDER_SETS);
        assert_eq!(
            store.intern_all(&[last, last]),
            Ok(vec![MAX_BORDER_SETS, MAX_BORDER_SETS])
        );
        assert_eq!(store.len(), MAX_BORDER_SETS as usize);
        assert_eq!(
            store.intern_all(&[colored(5), colored(0xff_ffff)]),
            Err(BorderStoreError::TableFull)
        );
        assert_eq!(store.intern_all(&[colored(5), colored(5)]), Ok(vec![6, 6]));
    }

    /// `compact` keeps the live sets in their relative order under
    /// `1..=n`, maps every dropped id to 0, and rebuilds the index: a kept
    /// set interns to its new id and a dropped one starts over.
    #[test]
    fn compact_keeps_live_sets_in_order_and_maps_dropped_ids_to_zero() {
        let mut store = BorderStore::new();
        for index in 1..=6 {
            store.intern(colored(index)).unwrap();
        }
        let remap = store.compact(|id| id % 2 == 1);
        assert_eq!(remap, vec![0, 1, 0, 2, 0, 3, 0]);
        assert_eq!(store.len(), 3);
        assert_eq!(store.sets(), &[colored(1), colored(3), colored(5)]);
        assert_eq!(store.get(2), colored(3));
        assert_eq!(store.get(4), BorderSet::EMPTY);
        assert_eq!(store.intern(colored(5)), Ok(3), "the index was rebuilt");
        assert_eq!(store.intern(colored(2)), Ok(4), "a dropped set starts over");
        assert_eq!(
            store.intern(colored(7)),
            Ok(5),
            "new sets continue the table"
        );
        assert_eq!(
            store.apply(1, segments(BorderSegments::LEFT, stroke(16))),
            Ok(6)
        );

        // Nothing live empties the table; the next set is id 1 again.
        let remap = store.compact(|_| false);
        assert_eq!(remap, vec![0; 7]);
        assert!(store.is_empty());
        assert_eq!(store.get(1), BorderSet::EMPTY);
        assert_eq!(store.intern(colored(9)), Ok(1));

        // A full table compacts to its two live sets, first and last.
        let mut store = BorderStore::new();
        for index in 0..MAX_BORDER_SETS {
            store.intern(colored(index)).unwrap();
        }
        let remap = store.compact(|id| id == 1 || id == MAX_BORDER_SETS);
        assert_eq!(remap.len(), MAX_BORDER_SETS as usize + 1);
        assert_eq!(&remap[..3], &[0, 1, 0]);
        assert_eq!(remap[MAX_BORDER_SETS as usize], 2);
        assert_eq!(
            remap[2..MAX_BORDER_SETS as usize],
            vec![0u32; MAX_BORDER_SETS as usize - 2]
        );
        assert_eq!(store.len(), 2);
        assert_eq!(store.get(2), colored(MAX_BORDER_SETS - 1));
        assert_eq!(store.sets(), &[colored(0), colored(MAX_BORDER_SETS - 1)]);
        assert_eq!(store.intern(colored(MAX_BORDER_SETS - 1)), Ok(2));
    }
}
