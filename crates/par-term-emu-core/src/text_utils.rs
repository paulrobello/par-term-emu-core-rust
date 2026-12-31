//! Text extraction and manipulation utilities

use crate::cell::Cell;
use crate::grid::Grid;

/// Default word characters for word boundary detection (iTerm2-compatible)
/// Matches iTerm2's default: slash, hyphen, plus, backslash, tilde, underscore, dot
pub const DEFAULT_WORD_CHARS: &str = "/-+\\~_.";

/// Check if a character is a word character
pub fn is_word_char(c: char, word_chars: Option<&str>) -> bool {
    c.is_alphanumeric() || word_chars.unwrap_or(DEFAULT_WORD_CHARS).contains(c)
}

/// Classify a grid cell for word membership.
///
/// A multi-char cell holds one grapheme cluster (base char + combining
/// marks), so the base character decides for the whole cluster.
fn cell_is_word(cell: &Cell, word_chars: Option<&str>) -> bool {
    is_word_char(cell.c(), word_chars)
}

/// Display columns a cell occupies (spacer cells occupy none of their own).
fn cell_display_width(cell: &Cell) -> usize {
    if cell.flags().wide_char_spacer() {
        0
    } else {
        cell.width().max(1)
    }
}

/// Resolve a display column to the index of the cell whose columns contain it.
///
/// A wide character's trailing spacer column resolves to the wide character.
/// Columns past the row's cells resolve to `None`.
fn cell_index_at_col(cells: &[Cell], col: usize) -> Option<usize> {
    let mut display_col = 0usize;
    for (i, cell) in cells.iter().enumerate() {
        let w = cell_display_width(cell);
        if col < display_col + w {
            return Some(i);
        }
        display_col += w;
    }
    None
}

/// Display column at which the cell at `idx` starts.
fn display_col_of(cells: &[Cell], idx: usize) -> usize {
    cells[..idx].iter().map(cell_display_width).sum()
}

/// Inclusive cell-index span `[start, end]` of the word containing cell `idx`.
///
/// Returns `None` when the cell at `idx` is not a word cell. Spacers belong
/// to the wide character that precedes them and never bound a word.
fn word_cell_span(cells: &[Cell], idx: usize, word_chars: Option<&str>) -> Option<(usize, usize)> {
    if !cell_is_word(&cells[idx], word_chars) {
        return None;
    }

    let mut start = idx;
    while start > 0 {
        let prev = start - 1;
        let prev = if cells[prev].flags().wide_char_spacer() {
            prev.checked_sub(1)?
        } else {
            prev
        };
        if !cell_is_word(&cells[prev], word_chars) {
            break;
        }
        start = prev;
    }

    let mut end = idx;
    loop {
        let mut next = end + 1;
        if next < cells.len() && cells[next].flags().wide_char_spacer() {
            next += 1;
        }
        if next >= cells.len() || !cell_is_word(&cells[next], word_chars) {
            break;
        }
        end = next;
    }

    Some((start, end))
}

/// Extract word at the given position
///
/// `col` is a display column; cells are walked directly so wide characters
/// and multi-char grapheme clusters (emoji + ZWJ, combining marks) map
/// columns correctly.
pub fn get_word_at(
    grid: &Grid,
    col: usize,
    row: usize,
    word_chars: Option<&str>,
) -> Option<String> {
    if row >= grid.rows() || col >= grid.cols() {
        return None;
    }
    let cells = grid.row(row)?;

    let idx = cell_index_at_col(cells, col)?;
    let (start, end) = word_cell_span(cells, idx, word_chars)?;

    let mut result = String::new();
    for cell in &cells[start..=end] {
        if !cell.flags().wide_char_spacer() {
            cell.push_grapheme(&mut result);
        }
    }
    Some(result)
}

/// Find word boundaries at position
///
/// `col` is a display column; the returned bounds are display columns
/// `(start_col, end_col)` where `end_col` is exclusive (the column just
/// past the last cell of the word).
pub fn select_word(
    grid: &Grid,
    col: usize,
    row: usize,
    word_chars: Option<&str>,
) -> Option<((usize, usize), (usize, usize))> {
    if row >= grid.rows() || col >= grid.cols() {
        return None;
    }
    let cells = grid.row(row)?;

    let idx = cell_index_at_col(cells, col)?;
    let (start, end) = word_cell_span(cells, idx, word_chars)?;

    let start_col = display_col_of(cells, start);
    let end_col = display_col_of(cells, end) + cell_display_width(&cells[end]);
    Some(((start_col, row), (end_col, row)))
}

/// Select text within semantic delimiters (quotes, brackets, etc.)
///
/// Finds and returns text between matching delimiters around the cursor position.
/// Supports: (), [], {}, <>, "", '', ``
///
/// Returns None if:
/// - Position is invalid
/// - Not inside delimiters
/// - Delimiters not found
pub fn select_semantic_region(
    grid: &Grid,
    col: usize,
    row: usize,
    delimiters: &str,
) -> Option<String> {
    if row >= grid.rows() || col >= grid.cols() {
        return None;
    }

    let line = RowText::new(grid.row(row)?);
    let chars: Vec<char> = line.text.chars().collect();
    let char_idx = line.text[..line.byte_at_col(col)?].chars().count();
    if char_idx >= chars.len() {
        return None;
    }

    // Define delimiter pairs
    let pairs = [
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('<', '>'),
        ('"', '"'),
        ('\'', '\''),
        ('`', '`'),
    ];

    // Filter pairs based on provided delimiters
    let active_pairs: Vec<(char, char)> = pairs
        .iter()
        .filter(|(open, close)| delimiters.contains(*open) || delimiters.contains(*close))
        .copied()
        .collect();

    if active_pairs.is_empty() {
        return None;
    }

    // Try each delimiter pair
    for (open_delim, close_delim) in active_pairs {
        if open_delim == close_delim {
            match quoted_text(&chars, char_idx, open_delim) {
                Some(content) => return Some(content),
                None => continue,
            }
        }

        // Search backward for opening delimiter
        let mut start_idx = None;
        let mut depth = 0;

        for idx in (0..char_idx).rev() {
            let c = chars[idx];
            // Track nesting depth
            if c == close_delim {
                depth += 1;
            } else if c == open_delim {
                if depth == 0 {
                    start_idx = Some(idx);
                    break;
                }
                depth -= 1;
            }
        }

        if let Some(start) = start_idx {
            // Search forward for closing delimiter
            depth = 0;
            for (idx, &c) in chars.iter().enumerate().skip(char_idx + 1) {
                if c == open_delim {
                    depth += 1;
                } else if c == close_delim {
                    if depth == 0 {
                        // Found closing delimiter - extract content
                        let content: String = chars[(start + 1)..idx].iter().collect();
                        return Some(content);
                    }
                    depth -= 1;
                }
            }
        }
    }

    None
}

/// Text of the quoted string that strictly encloses `at`.
///
/// Quotes are paired from the left of the row. An apostrophe between two
/// letters or digits belongs to its word and is no quote.
fn quoted_text(chars: &[char], at: usize, quote: char) -> Option<String> {
    let in_word = |i: usize| chars.get(i).is_some_and(|c| c.is_alphanumeric());
    let quotes: Vec<usize> = (0..chars.len())
        .filter(|&i| chars[i] == quote)
        .filter(|&i| !(quote == '\'' && i > 0 && in_word(i - 1) && in_word(i + 1)))
        .collect();
    let (pairs, _unpaired) = quotes.as_chunks::<2>();
    pairs
        .iter()
        .find(|pair| pair[0] < at && at < pair[1])
        .map(|pair| chars[pair[0] + 1..pair[1]].iter().collect())
}

/// Current Unix timestamp in milliseconds since the epoch.
#[inline]
pub fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Convert a row of cells to text; wide-char spacer cells become a space.
pub fn cells_to_text(cells: &[Cell]) -> String {
    // Write directly into one String instead of allocating a Vec<String> per
    // row (QA-006).
    let mut result = String::with_capacity(cells.len());
    for c in cells {
        if c.flags.wide_char_spacer() {
            result.push(' ');
        } else {
            c.push_grapheme(&mut result);
        }
    }
    result
}

/// Convert a row of cells to the text the program wrote: a wide character's
/// spacer cell contributes nothing. Slice the cells by column first: offsets
/// into this text are not columns.
pub fn cells_to_plain_text(cells: &[Cell]) -> String {
    let mut result = String::with_capacity(cells.len());
    for c in cells {
        if !c.flags.wide_char_spacer() {
            c.push_grapheme(&mut result);
        }
    }
    result
}

/// A row's text with a byte-to-screen-column map. A grid row holds one cell
/// per column, so a column is a cell index; byte offsets into the text are
/// not columns once wide or multi-byte characters appear.
pub(crate) struct RowText {
    pub(crate) text: String,
    /// `(first byte, column, width)` of each non-spacer cell, ascending.
    cells: Vec<(usize, usize, usize)>,
}

impl RowText {
    pub(crate) fn new(cells: &[Cell]) -> Self {
        Self::build(cells, false)
    }

    /// Lower-cased text for case-insensitive search. The map is built on the
    /// folded bytes, so letters whose lower case differs in length stay
    /// aligned with their columns.
    pub(crate) fn folded(cells: &[Cell]) -> Self {
        Self::build(cells, true)
    }

    fn build(cells: &[Cell], fold: bool) -> Self {
        let mut text = String::with_capacity(cells.len());
        let mut map = Vec::with_capacity(cells.len());
        let mut grapheme = String::new();
        for (col, cell) in cells.iter().enumerate() {
            if cell.flags.wide_char_spacer() {
                continue;
            }
            let wide = cells
                .get(col + 1)
                .is_some_and(|next| next.flags.wide_char_spacer());
            map.push((text.len(), col, if wide { 2 } else { 1 }));
            if fold {
                grapheme.clear();
                cell.push_grapheme(&mut grapheme);
                text.push_str(&fold_case(&grapheme));
            } else {
                cell.push_grapheme(&mut text);
            }
        }
        Self { text, cells: map }
    }

    fn entry(&self, byte: usize) -> Option<&(usize, usize, usize)> {
        let after = self.cells.partition_point(|c| c.0 <= byte);
        self.cells.get(after.checked_sub(1)?)
    }

    /// Column of the cell that holds the byte at `byte`.
    pub(crate) fn col_at(&self, byte: usize) -> usize {
        self.entry(byte).map_or(0, |c| c.1)
    }

    /// Column just past the text that ends (exclusive) at byte `end`.
    pub(crate) fn end_col_at(&self, end: usize) -> usize {
        end.checked_sub(1)
            .and_then(|last| self.entry(last))
            .map_or(0, |c| c.1 + c.2)
    }

    /// Byte offset of the text of the cell covering column `col`.
    fn byte_at_col(&self, col: usize) -> Option<usize> {
        self.cells.iter().find(|c| col < c.1 + c.2).map(|c| c.0)
    }
}

/// Per-character lower case, applied to queries and rows alike.
pub(crate) fn fold_case(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// The text written in columns `start..end`. A range that begins on a wide
/// character's spacer column includes that character.
pub(crate) fn cols_text(cells: &[Cell], start: usize, end: usize) -> String {
    let mut start = start.min(cells.len());
    if start < end && cells.get(start).is_some_and(|c| c.flags.wide_char_spacer()) {
        start = start.saturating_sub(1);
    }
    let end = end.min(cells.len()).max(start);
    cells_to_plain_text(&cells[start..end])
}

/// Escape HTML special characters (`<`, `>`, `&`, `"`, `'`).
pub fn html_escape(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '&' => result.push_str("&amp;"),
            '"' => result.push_str("&quot;"),
            '\'' => result.push_str("&#39;"),
            _ => result.push(c),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::Grid;

    #[test]
    fn test_get_word_at() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);
        grid.set(0, 0, Cell::new('h'));
        grid.set(1, 0, Cell::new('e'));
        grid.set(2, 0, Cell::new('l'));
        grid.set(3, 0, Cell::new('l'));
        grid.set(4, 0, Cell::new('o'));
        grid.set(5, 0, Cell::new(' '));
        grid.set(6, 0, Cell::new('w'));
        grid.set(7, 0, Cell::new('o'));
        grid.set(8, 0, Cell::new('r'));
        grid.set(9, 0, Cell::new('l'));
        grid.set(10, 0, Cell::new('d'));

        assert_eq!(get_word_at(&grid, 2, 0, None), Some("hello".to_string()));
        assert_eq!(get_word_at(&grid, 8, 0, None), Some("world".to_string()));
        assert_eq!(get_word_at(&grid, 5, 0, None), None); // Space
    }

    #[test]
    fn test_is_word_char_defaults() {
        assert!(is_word_char('a', None));
        assert!(is_word_char('Z', None));
        assert!(is_word_char('0', None));
        assert!(is_word_char('_', None));
        assert!(is_word_char('.', None));
        assert!(is_word_char('-', None));
        assert!(!is_word_char(' ', None));
        assert!(!is_word_char('(', None));
    }

    #[test]
    fn test_is_word_char_custom() {
        let custom = "@#";
        assert!(is_word_char('@', Some(custom)));
        assert!(is_word_char('#', Some(custom)));
        assert!(!is_word_char('.', Some(custom)));
    }

    #[test]
    fn test_select_word_boundaries() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);

        for (i, c) in "hello world".chars().enumerate() {
            grid.set(i, 0, Cell::new(c));
        }

        let result = select_word(&grid, 2, 0, None);
        assert!(result.is_some());
        let ((start_col, start_row), (end_col, end_row)) = result.unwrap();
        assert_eq!(start_col, 0);
        assert_eq!(end_col, 5);
        assert_eq!(start_row, 0);
        assert_eq!(end_row, 0);
    }

    #[test]
    fn test_select_word_on_space() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);

        for (i, c) in "hello world".chars().enumerate() {
            grid.set(i, 0, Cell::new(c));
        }

        // Click on space
        let result = select_word(&grid, 5, 0, None);
        assert!(result.is_none());
    }

    #[test]
    fn test_select_semantic_region_quotes() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);

        for (i, c) in "\"hello world\"".chars().enumerate() {
            grid.set(i, 0, Cell::new(c));
        }

        let result = select_semantic_region(&grid, 5, 0, "\"");
        assert_eq!(result, Some("hello world".to_string()));
    }

    #[test]
    fn test_select_semantic_region_parentheses() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);

        for (i, c) in "(test)".chars().enumerate() {
            grid.set(i, 0, Cell::new(c));
        }

        let result = select_semantic_region(&grid, 2, 0, "()");
        assert_eq!(result, Some("test".to_string()));
    }

    #[test]
    fn test_select_semantic_region_brackets() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);

        for (i, c) in "[array]".chars().enumerate() {
            grid.set(i, 0, Cell::new(c));
        }

        let result = select_semantic_region(&grid, 3, 0, "[]");
        assert_eq!(result, Some("array".to_string()));
    }

    #[test]
    fn test_select_semantic_region_curly() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);

        for (i, c) in "{data}".chars().enumerate() {
            grid.set(i, 0, Cell::new(c));
        }

        let result = select_semantic_region(&grid, 2, 0, "{}");
        assert_eq!(result, Some("data".to_string()));
    }

    #[test]
    fn test_select_semantic_region_nested() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);

        for (i, c) in "((inner))".chars().enumerate() {
            grid.set(i, 0, Cell::new(c));
        }

        let result = select_semantic_region(&grid, 4, 0, "()");
        assert_eq!(result, Some("inner".to_string()));
    }

    #[test]
    fn test_select_semantic_region_not_found() {
        use crate::cell::Cell;
        let mut grid = Grid::new(80, 24, 0);

        for (i, c) in "hello".chars().enumerate() {
            grid.set(i, 0, Cell::new(c));
        }

        let result = select_semantic_region(&grid, 2, 0, "\"");
        assert!(result.is_none());
    }

    #[test]
    fn test_get_word_at_invalid_position() {
        let grid = Grid::new(80, 24, 0);
        assert!(get_word_at(&grid, 100, 0, None).is_none());
        assert!(get_word_at(&grid, 0, 100, None).is_none());
    }

    #[test]
    fn test_select_word_invalid_position() {
        let grid = Grid::new(80, 24, 0);
        assert!(select_word(&grid, 100, 0, None).is_none());
        assert!(select_word(&grid, 0, 100, None).is_none());
    }

    #[test]
    fn test_select_semantic_region_invalid_position() {
        let grid = Grid::new(80, 24, 0);
        assert!(select_semantic_region(&grid, 100, 0, "\"").is_none());
        assert!(select_semantic_region(&grid, 0, 100, "\"").is_none());
    }

    fn quoted_at(line: &str, col: usize, delimiter: &str) -> Option<String> {
        let mut grid = Grid::new(80, 1, 0);
        for (i, c) in line.chars().enumerate() {
            grid.set(i, 0, crate::cell::Cell::new(c));
        }
        select_semantic_region(&grid, col, 0, delimiter)
    }

    #[test]
    fn test_select_semantic_region_between_two_quoted_strings() {
        let line = "say \"one\" mid \"two\" end";
        for col in [4, 8, 9, 11, 14, 18] {
            assert_eq!(quoted_at(line, col, "\""), None, "column {col}");
        }
        assert_eq!(quoted_at(line, 6, "\"").as_deref(), Some("one"));
        assert_eq!(quoted_at(line, 16, "\"").as_deref(), Some("two"));
        assert_eq!(quoted_at("'x' and 'y'", 5, "'"), None);
        assert_eq!(quoted_at("`a` or `b`", 5, "`"), None);
        assert_eq!(quoted_at("\"a\" \"b", 5, "\""), None);
    }

    #[test]
    fn test_select_semantic_region_ignores_apostrophes_inside_words() {
        let line = "don't say 'x'";
        assert_eq!(quoted_at(line, 11, "'").as_deref(), Some("x"));
        assert_eq!(quoted_at(line, 7, "'"), None);
        assert_eq!(quoted_at("'it's'", 4, "'").as_deref(), Some("it's"));
        assert_eq!(quoted_at("'it's'", 3, "'").as_deref(), Some("it's"));
    }

    #[test]
    fn test_select_semantic_region_falls_through_to_the_next_delimiter() {
        let line = "'a \"b\" c'";
        assert_eq!(quoted_at(line, 3, "\"'").as_deref(), Some("a \"b\" c"));
        assert_eq!(quoted_at(line, 4, "\"'").as_deref(), Some("b"));
    }
}
