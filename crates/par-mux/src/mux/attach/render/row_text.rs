//! A terminal row as glyphs placed on cells: the one text model that copy
//! mode, its search and the mouse copy read, for scrollback and screen rows
//! alike. A column is always a cell column, never a char or byte index.

use par_term_emu_core::cell::Cell;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RowText {
    glyphs: Vec<Glyph>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Glyph {
    col: usize,
    width: usize,
    /// The base character plus its combining marks.
    text: String,
}

impl RowText {
    /// The row's glyphs; a wide character's spacer cell is part of it.
    pub(crate) fn from_cells(cells: &[Cell]) -> Self {
        let glyphs = cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| !cell.flags().wide_char_spacer())
            .map(|(col, cell)| Glyph {
                col,
                width: if cell.flags().wide_char() { 2 } else { 1 },
                text: cell.get_grapheme(),
            })
            .collect();
        Self { glyphs }
    }

    #[cfg(test)]
    pub(crate) fn plain(text: &str) -> Self {
        let glyphs = text
            .chars()
            .enumerate()
            .map(|(col, c)| Glyph {
                col,
                width: 1,
                text: c.to_string(),
            })
            .collect();
        Self { glyphs }
    }

    #[cfg(test)]
    pub(crate) fn text(&self) -> String {
        self.glyphs.iter().map(|g| g.text.as_str()).collect()
    }

    /// One char per cell (a wide glyph repeats its base), so an index into
    /// the string's chars is a column: what the line motions scan.
    pub(crate) fn cell_string(&self) -> String {
        self.glyphs
            .iter()
            .flat_map(|g| g.text.chars().next().into_iter().cycle().take(g.width))
            .collect()
    }

    /// The glyphs touching the inclusive column range `left..=right`.
    pub(crate) fn slice(&self, left: usize, right: usize) -> String {
        self.glyphs
            .iter()
            .filter(|g| g.col <= right && g.col + g.width > left)
            .map(|g| g.text.as_str())
            .collect()
    }

    /// The columns where `query` starts, case-insensitively, without
    /// overlap. Both sides lowercase char by char: lowercasing can change
    /// the length, so each lowered char keeps its source column.
    pub(crate) fn find_all(&self, query: &str) -> Vec<usize> {
        let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
        let (hay, cols): (Vec<char>, Vec<usize>) = self
            .glyphs
            .iter()
            .flat_map(|g| {
                g.text
                    .chars()
                    .flat_map(char::to_lowercase)
                    .map(move |c| (c, g.col))
            })
            .unzip();
        let mut found = Vec::new();
        let mut from = 0;
        while !needle.is_empty() && from + needle.len() <= hay.len() {
            if hay[from..from + needle.len()] == needle[..] {
                found.push(cols[from]);
                from += needle.len();
            } else {
                from += 1;
            }
        }
        found
    }
}
