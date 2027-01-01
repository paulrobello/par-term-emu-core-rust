//! Relative Kitty placements (`P=`, `Q=`, `H=`, `V=`): a child sits at a cell
//! offset from its parent, moves with it and is deleted with it.

use std::collections::{HashMap, HashSet};

use super::{GraphicsError, GraphicsStore, PlacementBuffer, TerminalGraphic};

/// `(position, scroll_offset_rows)` of a placement.
type Spot = ((usize, usize), usize);

/// How many ancestors a placement may have (kitty's `ETOODEEP`).
const MAX_PARENT_DEPTH: usize = 8;

/// Whether `g` is a placement the `P=`/`Q=` pair names; `Q=0` names any
/// placement of the image.
fn named(g: &TerminalGraphic, image: u32, placement: Option<u32>) -> bool {
    g.kitty_image_id == Some(image)
        && placement.is_none_or(|p| p == 0 || g.kitty_placement_id == Some(p))
}

impl GraphicsStore {
    /// The parent of `child` among the placements of the screen in use, the
    /// scrollback and the virtual placements.
    fn parent_of(&self, image: u32, placement: Option<u32>) -> Option<&TerminalGraphic> {
        self.all_graphics()
            .iter()
            .chain(self.scrollback.iter())
            .chain(self.virtual_placements.values())
            .find(|g| named(g, image, placement))
    }

    /// Check the parent a new placement names and put the child at its offset
    /// from it. A child of a virtual or scrolled-off parent has no cell to
    /// follow and stays at the cursor.
    pub(super) fn attach_to_parent(
        &self,
        child: &mut TerminalGraphic,
    ) -> Result<(), GraphicsError> {
        let Some(image) = child.parent_image_id else {
            return Ok(());
        };
        let own_image = child.kitty_image_id.unwrap_or(0);
        let own_placement = child.kitty_placement_id.unwrap_or(0);
        let is_child = |image: u32, placement: Option<u32>| {
            own_image != 0
                && image == own_image
                && placement.is_none_or(|p| p == 0 || p == own_placement)
        };
        let cycle = || GraphicsError::KittyParent("ECYCLE", "placement is its own ancestor".into());

        let mut link = (image, child.parent_placement_id);
        if is_child(link.0, link.1) {
            return Err(cycle());
        }
        let parent = self.parent_of(link.0, link.1).ok_or_else(|| {
            GraphicsError::KittyParent("ENOPARENT", "parent placement not found".into())
        })?;
        let mut ancestor = parent;
        let mut depth = 1;
        while let Some(next) = ancestor.parent_image_id {
            link = (next, ancestor.parent_placement_id);
            if is_child(link.0, link.1) {
                return Err(cycle());
            }
            depth += 1;
            if depth > MAX_PARENT_DEPTH {
                return Err(GraphicsError::KittyParent(
                    "ETOODEEP",
                    "parent chain is too long".into(),
                ));
            }
            match self.parent_of(link.0, link.1) {
                Some(found) => ancestor = found,
                None => break,
            }
        }

        // Settling stops after as many levels, so what already hangs from
        // this placement counts too.
        if depth + self.family_height(own_image, own_placement) > MAX_PARENT_DEPTH {
            return Err(GraphicsError::KittyParent(
                "ETOODEEP",
                "parent chain is too long".into(),
            ));
        }
        // The parent found now is the one to follow: by image alone, a later
        // lookup could find another placement, even one of this child's own.
        if child.parent_placement_id.unwrap_or(0) == 0 {
            if let Some(id) = parent.kitty_placement_id.filter(|&p| p != 0) {
                child.parent_placement_id = Some(id);
            }
        }

        let on_screen = self
            .all_graphics()
            .iter()
            .find(|g| named(g, image, child.parent_placement_id));
        if let Some(parent) = on_screen {
            (child.position, child.scroll_offset_rows) = offset_from(parent, child);
        }
        Ok(())
    }

    /// Cut the alternate screen's children loose from a parent that is only in
    /// the history, so that clearing the history leaves them where they are.
    pub(crate) fn detach_alternate_children_of_history(&mut self) {
        let loose: HashSet<u64> = self
            .placements
            .iter()
            .filter(|child| child.placement.buffer == PlacementBuffer::Alternate)
            .filter(|child| {
                parent_key(child).is_some_and(|(image, placement)| {
                    let is_parent = |g: &TerminalGraphic| named(g, image, Some(placement));
                    self.scrollback.iter().any(is_parent)
                        && !self
                            .placements
                            .iter()
                            .filter(|g| g.placement.buffer == PlacementBuffer::Alternate)
                            .chain(self.virtual_placements.values())
                            .any(is_parent)
                })
            })
            .map(|child| child.id)
            .collect();
        if loose.is_empty() {
            return;
        }
        for graphic in self.placements.recorded() {
            if loose.contains(&graphic.id) {
                graphic.parent_image_id = None;
                graphic.parent_placement_id = None;
            }
        }
    }

    /// Whether a placement of either screen names `parent`.
    pub(super) fn has_child(&self, parent: &TerminalGraphic) -> bool {
        self.placements.iter().any(|child| {
            child
                .parent_image_id
                .is_some_and(|image| named(parent, image, child.parent_placement_id))
        })
    }

    /// Levels of children on screen that a placement put under these ids
    /// would have, counted up to one past the limit.
    fn family_height(&self, image: u32, placement: u32) -> usize {
        if image == 0 {
            return 0;
        }
        let placements = self.all_graphics();
        // By image alone a child takes the first placement of it.
        let first = placements
            .iter()
            .find(|g| g.kitty_image_id == Some(image))
            .is_none_or(|g| g.kitty_placement_id.unwrap_or(0) == placement);
        let takes_new = |g: &TerminalGraphic| {
            parent_key(g).is_some_and(|(parent, pid)| {
                parent == image && if pid == 0 { first } else { pid == placement }
            })
        };
        let mut level: HashSet<u64> = placements
            .iter()
            .filter(|g| takes_new(g))
            .map(|g| g.id)
            .collect();
        if level.is_empty() {
            return 0;
        }
        let parents = index(placements.iter(), &names(placements));
        let mut height = 0;
        while !level.is_empty() && height <= MAX_PARENT_DEPTH {
            height += 1;
            level = placements
                .iter()
                .filter(|g| {
                    parent_key(g).is_some_and(|key| {
                        parents
                            .get(&(g.placement.buffer, key.0, key.1))
                            .is_some_and(|(_, parent)| level.contains(&parent.id))
                    })
                })
                .map(|g| g.id)
                .collect();
        }
        height
    }

    /// Settle after placement `id` was added, when a child on its screen now
    /// takes it for its parent. Not part of [`Self::add_graphic`]: an import
    /// adds a child before its parent.
    pub(crate) fn settle_children_of(&mut self, id: u64) {
        let Some(new) = self.placements.iter().find(|g| g.id == id) else {
            return;
        };
        let Some(image) = new.kitty_image_id else {
            return;
        };
        let buffer = new.placement.buffer;
        let placement = new.kitty_placement_id.filter(|&p| p != 0);
        // Whether `id` is the first of its screen under a name a child gives.
        let answers = |placement: Option<u32>| {
            self.placements
                .iter()
                .find(|g| g.placement.buffer == buffer && named(g, image, placement))
                .is_some_and(|first| first.id == id)
        };
        let any = answers(None);
        let exact = placement.filter(|&p| answers(Some(p)));
        let wanted = self.placements.iter().any(|child| {
            child.placement.buffer == buffer
                && parent_key(child).is_some_and(|(parent, pid)| {
                    parent == image && ((pid == 0 && any) || Some(pid) == exact)
                })
        });
        if wanted {
            self.settle_relatives();
        }
    }

    #[cfg(test)]
    pub(crate) fn link_builds(&self) -> usize {
        self.link_builds
    }

    #[cfg(test)]
    pub(crate) fn full_settle(&mut self) {
        self.settle_relatives();
    }

    #[cfg(test)]
    pub(crate) fn relative_passes(&self) -> usize {
        self.relative_passes
    }

    /// Drop the placements whose parent is gone or whose parents run in a
    /// circle, their children with them,
    /// and move the others to their offset from the parent. Costs one pass
    /// over the placements when none is relative.
    pub(super) fn settle_relatives(&mut self) {
        if !self.placements.iter().any(|g| g.parent_image_id.is_some()) {
            return;
        }
        #[cfg(test)]
        {
            self.relative_passes += 1;
        }
        self.settle_ledger();
        let names = names(&self.placements);
        loop {
            let orphans: HashSet<u64> = {
                let parents = index(self.placements.iter(), &names);
                let missing: HashSet<(u32, u32)> = self
                    .placements
                    .iter()
                    .filter_map(|child| {
                        let key = parent_key(child)?;
                        let name = (child.placement.buffer, key.0, key.1);
                        (!parents.contains_key(&name)).then_some(key)
                    })
                    .collect();
                let elsewhere = if missing.is_empty() {
                    Index::new()
                } else {
                    index(
                        self.scrollback
                            .iter()
                            .chain(self.virtual_placements.values()),
                        &missing,
                    )
                };
                self.placements
                    .iter()
                    .filter(|child| {
                        parent_key(child).is_some_and(|key| {
                            !parents.contains_key(&(child.placement.buffer, key.0, key.1))
                                && !elsewhere_holds(&elsewhere, key)
                        }) || own_ancestor(&parents, child)
                    })
                    .map(|child| child.id)
                    .collect()
            };
            if orphans.is_empty() {
                break;
            }
            let ledger = &mut self.ledger;
            self.placements.recorded().retain(|g| {
                let kept = !orphans.contains(&g.id);
                if !kept {
                    ledger.unplace(&g.pixels);
                }
                kept
            });
            self.sync_shared_budget();
        }
        // `(child, parent)` by their index.
        let pairs: Vec<(usize, usize)> = {
            let parents = index(self.placements.iter(), &names);
            self.placements
                .iter()
                .enumerate()
                .filter_map(|(at, child)| {
                    let key = parent_key(child)?;
                    let (parent, _) = parents.get(&(child.placement.buffer, key.0, key.1))?;
                    Some((at, *parent))
                })
                .collect()
        };
        // One pass per level: a child may come before its parent.
        for _ in 0..MAX_PARENT_DEPTH {
            let moves: Vec<(usize, Spot)> = pairs
                .iter()
                .filter_map(|&(at, parent)| {
                    let child = &self.placements[at];
                    let to = offset_from(&self.placements[parent], child);
                    (to != (child.position, child.scroll_offset_rows)).then_some((at, to))
                })
                .collect();
            if moves.is_empty() {
                break;
            }
            let placements = self.placements.moved();
            for (at, (position, scrolled)) in moves {
                placements[at].position = position;
                placements[at].scroll_offset_rows = scrolled;
            }
        }
    }

    /// How many single-line scrolls of the region until the next placement
    /// of the screen in use leaves it, by the rules of `scroll_up`. Scrolls up
    /// to there add up, so they can be applied as one.
    pub(crate) fn lines_to_next_departure(&mut self, top: usize, bottom: usize) -> Option<usize> {
        let screen = self.active_buffer;
        let roots = self.take_root_rows();
        let within = |row: usize| row >= top && row <= bottom;
        let next = self
            .placements
            .iter()
            .enumerate()
            .filter_map(|(at, g)| {
                let follows = roots.get(at).copied().flatten();
                let row = g.position.1;
                let height = g.height_in_rows(1, 2);
                let moves = g.placement.buffer == screen
                    && follows.map_or(row + height > top && within(row), within);
                if !moves {
                    return None;
                }
                // Rows go up to the top margin before the image is cut.
                let below_top = if follows.is_some() { row } else { row - top };
                Some(match height.saturating_sub(g.scroll_offset_rows) {
                    0 => 1,
                    shown => below_top.saturating_add(shown),
                })
            })
            .min();
        self.root_rows = roots;
        next
    }

    /// The row of the ancestor each placement hangs from, `None` for one
    /// that follows no placement of its screen; empty when none follows one.
    /// A scroll moves a child by what happens to that row, not to its own,
    /// so root and children move by the same count. Give the buffer back in
    /// `root_rows` afterwards.
    pub(super) fn take_root_rows(&mut self) -> Vec<Option<usize>> {
        if self.placements.reshaped {
            self.link_families();
            self.placements.reshaped = false;
        }
        let mut rows = std::mem::take(&mut self.root_rows);
        rows.clear();
        rows.extend(
            self.roots
                .iter()
                .map(|root| root.map(|at| self.placements[at].position.1)),
        );
        rows
    }

    /// Fill `roots`: the index of each placement's topmost ancestor.
    fn link_families(&mut self) {
        self.roots.clear();
        if !self.placements.iter().any(|g| g.parent_image_id.is_some()) {
            return;
        }
        #[cfg(test)]
        {
            self.link_builds += 1;
        }
        let parents = index(self.placements.iter(), &names(&self.placements));
        let parent_of = |g: &TerminalGraphic| {
            let (image, placement) = parent_key(g)?;
            parents
                .get(&(g.placement.buffer, image, placement))
                .copied()
        };
        let roots = self.placements.iter().map(|child| {
            let mut root = parent_of(child)?;
            for _ in 1..MAX_PARENT_DEPTH {
                match parent_of(root.1) {
                    Some(above) => root = above,
                    None => break,
                }
            }
            Some(root.0)
        });
        self.roots.extend(roots);
    }
}

/// The names the children among `placements` give their parents.
fn names(placements: &[TerminalGraphic]) -> HashSet<(u32, u32)> {
    placements.iter().filter_map(parent_key).collect()
}

/// Placements by the names a `P=`/`Q=` pair can give them, the first of
/// each, with its index in the iteration.
type Index<'a> = HashMap<(PlacementBuffer, u32, u32), (usize, &'a TerminalGraphic)>;

/// Only the names in `wanted`: most placements are nobody's parent.
fn index<'a>(
    placements: impl Iterator<Item = &'a TerminalGraphic>,
    wanted: &HashSet<(u32, u32)>,
) -> Index<'a> {
    let mut index = Index::new();
    for (at, g) in placements.enumerate() {
        let Some(image) = g.kitty_image_id else {
            continue;
        };
        let buffer = g.placement.buffer;
        if wanted.contains(&(image, 0)) {
            index.entry((buffer, image, 0)).or_insert((at, g));
        }
        let placement = g.kitty_placement_id.filter(|&p| p != 0);
        if let Some(placement) = placement.filter(|&p| wanted.contains(&(image, p))) {
            index.entry((buffer, image, placement)).or_insert((at, g));
        }
    }
    index
}

/// The `(image, placement)` a child names, 0 for any placement.
pub(super) fn parent_key(child: &TerminalGraphic) -> Option<(u32, u32)> {
    Some((
        child.parent_image_id?,
        child.parent_placement_id.unwrap_or(0),
    ))
}

/// Whether going up from `child` leads back to it. A parent named by image
/// alone can turn out to be a descendant once the one it was is gone.
fn own_ancestor(parents: &Index<'_>, child: &TerminalGraphic) -> bool {
    let parent_of = |g: &TerminalGraphic| {
        let (image, placement) = parent_key(g)?;
        let found = parents.get(&(g.placement.buffer, image, placement))?;
        Some(found.1)
    };
    std::iter::successors(parent_of(child), |g| parent_of(g))
        .take(MAX_PARENT_DEPTH + 1)
        .any(|g| g.id == child.id)
}

/// Scrollback and virtual placements hold their children on either screen.
fn elsewhere_holds(index: &Index<'_>, (image, placement): (u32, u32)) -> bool {
    [PlacementBuffer::Primary, PlacementBuffer::Alternate]
        .into_iter()
        .any(|buffer| index.contains_key(&(buffer, image, placement)))
}

/// Where `child` goes beside `parent`. A column left
/// of the screen is held at the first one.
fn offset_from(parent: &TerminalGraphic, child: &TerminalGraphic) -> Spot {
    let col = (parent.position.0 as i64 + i64::from(child.relative_x_offset)).max(0) as usize;
    let row = parent.position.1 as i64 - parent.scroll_offset_rows as i64
        + i64::from(child.relative_y_offset);
    ((col, row.max(0) as usize), (-row).max(0) as usize)
}
