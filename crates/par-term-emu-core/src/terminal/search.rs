//! Terminal search and pattern matching
//!
//! Provides types for search matches, hyperlink information, and regex search.

/// A URL found on screen.
struct UrlSpan {
    url: String,
    /// `(column, row)` to report.
    at: (usize, usize),
    /// `(row, column)` of the first cell and just past the last.
    start: (isize, usize),
    end: (isize, usize),
}

/// Hyperlink information with all its locations
#[derive(Debug, Clone)]
pub struct HyperlinkInfo {
    /// The URL of the hyperlink
    pub url: String,
    /// All (col, row) positions where this link appears
    pub positions: Vec<(usize, usize)>,
    /// Optional hyperlink ID from OSC 8
    pub id: Option<String>,
}

/// Search match result
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// Row index (negative values are scrollback, 0+ are visible screen)
    pub row: isize,
    /// Column where match starts (0-indexed)
    pub col: usize,
    /// Length of the match in characters
    pub length: usize,
    /// Matched text
    pub text: String,
}

/// Detected content item (URL, file path, etc.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectedItem {
    /// URL with position (url, col, row)
    Url(String, usize, usize),
    /// File path with position and optional line number (path, col, row, line_number)
    FilePath(String, usize, usize, Option<usize>),
    /// Git hash (40 hex digits) with position (hash, col, row)
    GitHash(String, usize, usize),
    /// IP address with position (ip, col, row)
    IpAddress(String, usize, usize),
    /// Email address with position (email, col, row)
    Email(String, usize, usize),
}

/// Regex match with position and captured groups
#[derive(Debug, Clone)]
pub struct RegexMatch {
    /// Row where match starts. A scrollback row is negative (-1 is directly
    /// above the screen), stored two's-complement: read it as `row as isize`.
    pub row: usize,
    /// Column where match starts
    pub col: usize,
    /// Row where match ends, stored like `row`. It is below `row` when the
    /// match crosses a soft wrap.
    pub end_row: usize,
    /// Column just past the match, in `end_row`
    pub end_col: usize,
    /// Length of match in characters
    pub length: usize,
    /// Matched text
    pub text: String,
    /// Capture groups (if any)
    pub captures: Vec<String>,
}

/// Options for regex search
#[derive(Debug, Clone)]
pub struct RegexSearchOptions {
    /// Case insensitive search
    pub case_insensitive: bool,
    /// Multiline mode (^ and $ match line boundaries). A soft-wrapped line
    /// is one line.
    pub multiline: bool,
    /// Include scrollback in search
    pub include_scrollback: bool,
    /// Maximum number of matches to return (0 = unlimited)
    pub max_matches: usize,
    /// Search backwards from end
    pub reverse: bool,
}

impl Default for RegexSearchOptions {
    fn default() -> Self {
        Self {
            case_insensitive: false,
            multiline: true,
            include_scrollback: true,
            max_matches: 0,
            reverse: false,
        }
    }
}

use crate::cell::Cell;
use crate::grid::Grid;
use crate::terminal::Terminal;
use crate::text_utils::{cols_text, fold_case, RowText};

/// History rows a detector follows a wrapped line back through. One logical
/// line can fill the scrollback, and detectors run on every pointer move.
const DETECT_LOOKBACK: usize = 256;

struct LineRow<'a> {
    /// Byte offset of this row's text in the logical line.
    start: usize,
    /// Screen row; negative in the scrollback.
    row: isize,
    cells: &'a [Cell],
    text: RowText,
}

/// The rows of one soft-wrapped line, joined.
struct LogicalLine<'a> {
    text: String,
    rows: Vec<LineRow<'a>>,
}

impl LogicalLine<'_> {
    /// The cells' text at bytes `start..end`, unfolded and without pads.
    fn cells_text(&self, start: usize, end: usize) -> String {
        let (first_row, first_col) = self.start_of(start);
        let (last_row, last_col) = self.end_of(end);
        // Only the matched rows: one line can hold thousands of rows and matches.
        self.rows[self.index_of(start)..=self.index_of(end.saturating_sub(1))]
            .iter()
            .map(|r| {
                let from = if r.row == first_row { first_col } else { 0 };
                let to = if r.row == last_row {
                    last_col
                } else {
                    r.cells.len()
                };
                cols_text(r.cells, from, to)
            })
            .collect()
    }

    /// The bytes of `text` up to the end of the cells in use. Only the last
    /// row can end early. A scrollback line keeps no used length, so its
    /// trailing default cells count as unused.
    fn used_len(&self, grid: &Grid) -> usize {
        let Some(last) = self.rows.last() else {
            return 0;
        };
        let used = match usize::try_from(last.row) {
            Ok(row) => grid.row_used(row).min(last.cells.len()),
            Err(_) => {
                let blank = Cell::default();
                last.cells
                    .iter()
                    .rposition(|c| *c != blank)
                    .map_or(0, |i| i + 1)
            }
        };
        last.start + RowText::new(&last.cells[..used]).text.len()
    }

    fn index_of(&self, byte: usize) -> usize {
        let after = self.rows.partition_point(|r| r.start <= byte);
        after.saturating_sub(1)
    }

    fn row_of(&self, byte: usize) -> &LineRow<'_> {
        &self.rows[self.index_of(byte)]
    }

    /// `(row, column)` of the cell that holds the byte at `byte`.
    fn start_of(&self, byte: usize) -> (isize, usize) {
        let row = self.row_of(byte);
        (row.row, row.text.col_at(byte - row.start))
    }

    /// `(row, column)` just past the text that ends (exclusive) at byte `end`.
    fn end_of(&self, end: usize) -> (isize, usize) {
        let row = self.row_of(end.saturating_sub(1));
        (row.row, row.text.end_col_at(end - row.start))
    }

    /// `(column, row)` to report for an item at bytes `start..end`: `None` if
    /// it ends above the screen, the top left if it only begins there.
    fn on_screen(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        if self.end_of(end).0 < 0 {
            return None;
        }
        let (row, col) = self.start_of(start);
        Some(usize::try_from(row).map_or((0, 0), |row| (col, row)))
    }
}

/// The logical lines of `grid` in reading order, from the one that holds row
/// `from` (negative: scrollback), followed back at most `lookback` rows. The
/// alternate grid has no scrollback, so it never joins the primary's.
fn logical_lines(
    grid: &Grid,
    from: isize,
    lookback: usize,
    fold: bool,
) -> impl Iterator<Item = LogicalLine<'_>> {
    let history = grid.scrollback_len() as isize;
    let end = grid.rows() as isize;
    let wraps = move |row: isize| match usize::try_from(row) {
        Ok(row) => grid.is_line_wrapped(row),
        Err(_) => grid.is_scrollback_wrapped((history + row) as usize),
    };

    let mut next = from;
    let mut back = 0;
    while next > -history && back < lookback && wraps(next - 1) {
        next -= 1;
        back += 1;
    }

    std::iter::from_fn(move || {
        if next >= end {
            return None;
        }
        let mut line = LogicalLine {
            text: String::new(),
            rows: Vec::new(),
        };
        loop {
            let row = next;
            next += 1;
            let cells = match usize::try_from(row) {
                Ok(row) => grid.row_without_pad(row),
                Err(_) => grid.scrollback_line_without_pad((history + row) as usize),
            }
            .unwrap_or(&[]);
            let text = if fold {
                RowText::folded(cells)
            } else {
                RowText::new(cells)
            };
            let start = line.text.len();
            line.text.push_str(&text.text);
            line.rows.push(LineRow {
                start,
                row,
                cells,
                text,
            });
            if !wraps(row) || next >= end {
                break;
            }
        }
        Some(line)
    })
}

/// The schemes a URL is detected by.
const URL_PREFIXES: [&str; 4] = ["http://", "https://", "ftp://", "ftps://"];

/// Where the URL that starts at byte `start` of `text` ends. It stops at
/// white space, `<`, `>`, `"`, a backtick, the quote it opened behind, or a
/// bracket it did not open, and leaves sentence punctuation behind it.
fn url_end(text: &str, start: usize) -> usize {
    let quoted = text[..start].ends_with('\'');
    let url = &text[start..];
    // Open `(`, `[` and `{` inside the URL.
    let mut open = [0usize; 3];
    let stop = url.find(|c: char| {
        let (kind, opens) = match c {
            '(' => (0, true),
            ')' => (0, false),
            '[' => (1, true),
            ']' => (1, false),
            '{' => (2, true),
            '}' => (2, false),
            '<' | '>' | '"' | '`' => return true,
            '\'' => return quoted,
            _ => return c.is_whitespace(),
        };
        if opens {
            open[kind] += 1;
        } else if open[kind] == 0 {
            return true;
        } else {
            open[kind] -= 1;
        }
        false
    });
    let url = &url[..stop.unwrap_or(url.len())];
    start
        + url
            .trim_end_matches(['.', ',', ';', ':', '!', '?', '\''])
            .len()
}

/// The URLs of `text` as byte ranges, in order. One scan from the left that
/// goes on behind each, so an address inside a URL is part of it.
fn url_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    // ASCII folding keeps every byte offset of the original.
    let lower = text.to_ascii_lowercase();
    let mut urls = Vec::new();
    let mut from = 0;
    for (colon, _) in lower.match_indices("://") {
        let head = &lower[..colon + 3];
        let Some(prefix) = URL_PREFIXES.iter().find(|p| head.ends_with(*p)) else {
            continue;
        };
        let start = head.len() - prefix.len();
        // `sftp://` is another scheme. Text without spaces may touch http.
        let inside_word = prefix.starts_with("ftp")
            && lower[..start].ends_with(|c: char| c.is_ascii_alphanumeric());
        if start >= from && !inside_word {
            from = url_end(text, start);
            urls.push(start..from);
        }
    }
    urls
}

/// Whether a file path may start at byte `col` of `text`: at the start of a
/// word, and not at the `//` behind a scheme.
fn starts_path(text: &str, col: usize) -> bool {
    match text[..col].chars().next_back() {
        None => true,
        Some(':') => !text[col..].starts_with("//"),
        Some(c) => c.is_whitespace() || "([{<>\"'`=,;|&".contains(c),
    }
}

/// Where the path that starts at byte `start` of `text` stops, before its
/// trailing punctuation is trimmed: white space, `: , ; " ' \` < >` or a
/// bracket it did not open.
fn path_stop(text: &str, start: usize) -> usize {
    // Open `(`, `[` and `{` inside the path.
    let mut open = [0usize; 3];
    let stop = text[start..].find(|c: char| {
        let (kind, opens) = match c {
            '(' => (0, true),
            ')' => (0, false),
            '[' => (1, true),
            ']' => (1, false),
            '{' => (2, true),
            '}' => (2, false),
            _ => return c.is_whitespace() || ":,;\"'`<>".contains(c),
        };
        if opens {
            open[kind] += 1;
        } else if open[kind] == 0 {
            return true;
        } else {
            open[kind] -= 1;
        }
        false
    });
    stop.map_or(text.len(), |p| start + p)
}

/// `path` without the sentence punctuation behind it. Dots that name a
/// directory, as in `../..`, stay.
fn trim_path(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['.', '!', '?']);
    if trimmed.is_empty() || trimmed.ends_with('/') {
        path
    } else {
        trimmed
    }
}

/// The marks that surround an e-mail address in text.
const AROUND_EMAIL: [char; 14] = [
    '<', '>', '(', ')', '[', ']', '{', '}', '"', '\'', '`', ',', ';', '.',
];

impl Terminal {
    // === Feature 15: Regex Search in Scrollback ===

    /// Search for a regex pattern in terminal content
    ///
    /// The pattern runs on whole logical lines, so a match can cross a soft
    /// wrap. The unused cells at the end of a line are no text, so `$` matches
    /// behind the last character printed. A match belongs to the row it starts in, which decides its place
    /// in the order and whether `include_scrollback` admits it.
    ///
    /// Returns a list of matches with their positions and captured groups.
    pub fn search(
        &mut self,
        pattern: &str,
        options: RegexSearchOptions,
    ) -> Result<Vec<RegexMatch>, String> {
        let mut builder = regex::RegexBuilder::new(pattern);
        builder.case_insensitive(options.case_insensitive);
        builder.multi_line(options.multiline);

        let re = builder.build().map_err(|e| e.to_string())?;
        self.search.current_regex_pattern = Some(pattern.to_string());

        let grid = self.active_grid();
        let max = options.max_matches;
        let first_row = if options.include_scrollback {
            -(grid.scrollback_len() as isize)
        } else {
            0
        };

        let mut matches = Vec::new();
        for line in logical_lines(grid, first_row, usize::MAX, false) {
            for caps in re.captures_iter(&line.text[..line.used_len(grid)]) {
                let Some(m) = caps.get(0) else { continue };
                let (row, col) = line.start_of(m.start());
                if row < first_row {
                    continue;
                }
                let (end_row, end_col) = if m.is_empty() {
                    (row, col)
                } else {
                    line.end_of(m.end())
                };
                let captures = (0..caps.len())
                    .map(|i| {
                        caps.get(i)
                            .map(|c| c.as_str().to_string())
                            .unwrap_or_default()
                    })
                    .collect();
                matches.push(RegexMatch {
                    row: row as usize,
                    col,
                    end_row: end_row as usize,
                    end_col,
                    length: m.as_str().chars().count(),
                    text: m.as_str().to_string(),
                    captures,
                });
            }
            if max > 0 && matches.len() >= max {
                if !options.reverse {
                    break;
                }
                // Only the newest `max` can still be returned.
                matches.drain(..matches.len() - max);
            }
        }
        if options.reverse {
            matches.reverse();
        }
        if max > 0 {
            matches.truncate(max);
        }

        self.search.regex_matches = matches.clone();
        Ok(matches)
    }

    /// Alias for search
    pub fn regex_search(
        &mut self,
        pattern: &str,
        options: RegexSearchOptions,
    ) -> Result<Vec<RegexMatch>, String> {
        self.search(pattern, options)
    }

    /// Get current search matches
    pub fn get_search_matches(&self) -> &[RegexMatch] {
        &self.search.regex_matches
    }

    /// Alias for get_search_matches
    pub fn get_regex_matches(&self) -> &[RegexMatch] {
        self.get_search_matches()
    }

    /// Get the current regex search pattern
    pub fn get_current_regex_pattern(&self) -> Option<String> {
        self.search.current_regex_pattern.clone()
    }

    /// Clear current search matches
    pub fn clear_search_matches(&mut self) {
        self.search.regex_matches.clear();
        self.search.current_regex_pattern = None;
    }

    /// Alias for clear_search_matches
    pub fn clear_regex_matches(&mut self) {
        self.clear_search_matches();
    }

    /// Find next regex match from position
    pub fn next_regex_match(&self, from_row: usize, from_col: usize) -> Option<RegexMatch> {
        self.search
            .regex_matches
            .iter()
            .filter(|m| (m.row as isize, m.col) > (from_row as isize, from_col))
            .min_by_key(|m| (m.row as isize, m.col))
            .cloned()
    }

    /// Find previous regex match from position
    pub fn prev_regex_match(&self, from_row: usize, from_col: usize) -> Option<RegexMatch> {
        self.search
            .regex_matches
            .iter()
            .filter(|m| (m.row as isize, m.col) < (from_row as isize, from_col))
            .max_by_key(|m| (m.row as isize, m.col))
            .cloned()
    }

    // === Search Methods ===

    /// Non-overlapping occurrences of `query` in the logical lines of `grid`
    /// that reach `rows`, keeping those that start in `rows`.
    fn matches_in_rows(
        grid: &Grid,
        rows: std::ops::Range<isize>,
        query: &str,
        case_sensitive: bool,
    ) -> Vec<SearchMatch> {
        let needle = if case_sensitive {
            query.to_string()
        } else {
            fold_case(query)
        };
        let length = query.chars().count();
        let mut matches = Vec::new();
        for line in logical_lines(grid, rows.start, usize::MAX, !case_sensitive) {
            if line.rows.first().is_some_and(|r| r.row >= rows.end) {
                break;
            }
            for (start, found) in line.text.match_indices(&needle) {
                let (row, col) = line.start_of(start);
                if rows.contains(&row) {
                    matches.push(SearchMatch {
                        row,
                        col,
                        length,
                        text: line.cells_text(start, start + found.len()),
                    });
                }
            }
        }
        matches
    }

    /// Search for text in the visible screen area
    ///
    /// Returns a vector of SearchMatch results containing position and matched text.
    /// Row indices are 0-based, with 0 being the top row of the visible screen.
    /// A match can cross a soft wrap; `row` and `col` are where it starts, so
    /// `col + length` can pass the end of the row.
    ///
    /// # Arguments
    /// * `query` - The text to search for
    /// * `case_sensitive` - Whether the search should be case-sensitive
    pub fn search_text(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }

        let grid = self.active_grid();
        Self::matches_in_rows(grid, 0..grid.rows() as isize, query, case_sensitive)
    }

    /// Search for text in the scrollback buffer
    ///
    /// Returns matches with negative row indices (e.g., -1 is the most recent scrollback line).
    /// Row -1 is the line just above the visible screen.
    /// A match that starts in the scrollback and wraps onto the screen is
    /// returned here and not by [`Terminal::search_text`].
    ///
    /// # Arguments
    /// * `query` - The text to search for
    /// * `case_sensitive` - Whether the search should be case-sensitive
    /// * `max_lines` - Maximum number of scrollback lines to search (None = search all)
    pub fn search_scrollback(
        &self,
        query: &str,
        case_sensitive: bool,
        max_lines: Option<usize>,
    ) -> Vec<SearchMatch> {
        let grid = self.grid();
        let scrollback_len = grid.scrollback_len();
        let lines = max_lines.unwrap_or(scrollback_len).min(scrollback_len);
        if query.is_empty() || lines == 0 {
            return Vec::new();
        }

        let mut matches = Self::matches_in_rows(grid, -(lines as isize)..0, query, case_sensitive);
        // Newest row first; the stable sort keeps the columns ascending.
        matches.sort_by_key(|m| std::cmp::Reverse(m.row));
        matches
    }

    // === Content Detection Methods ===

    /// Detect URLs in the visible screen
    ///
    /// A URL that wraps over several rows is returned whole, at the position
    /// where it starts. One that starts in the scrollback is reported at
    /// column 0 of row 0.
    pub fn detect_urls(&self) -> Vec<DetectedItem> {
        self.url_spans()
            .into_iter()
            .map(|span| DetectedItem::Url(span.url, span.at.0, span.at.1))
            .collect()
    }

    /// Each URL that reaches the screen.
    fn url_spans(&self) -> Vec<UrlSpan> {
        let mut spans = Vec::new();

        for line in logical_lines(self.active_grid(), 0, DETECT_LOOKBACK, false) {
            for url in url_ranges(&line.text) {
                if let Some(at) = line.on_screen(url.start, url.end) {
                    spans.push(UrlSpan {
                        url: line.text[url.clone()].to_string(),
                        at,
                        start: line.start_of(url.start),
                        end: line.end_of(url.end),
                    });
                }
            }
        }

        spans
    }

    /// Detect file paths in the visible screen
    ///
    /// A path starts with `/`, `./` or `../` at the start of a word, outside
    /// any URL. It ends at white space, `: , ; " ' \` < >` or a bracket it
    /// did not open, without trailing `. ! ?`.
    /// Returns a vector of detected file paths with their positions.
    /// Optionally includes line numbers if detected (e.g., "file.txt:123").
    pub fn detect_file_paths(&self) -> Vec<DetectedItem> {
        let mut items = Vec::new();

        for line in logical_lines(self.active_grid(), 0, DETECT_LOOKBACK, false) {
            let line_text = &line.text;

            let urls = url_ranges(line_text);

            // Simple detection: paths starting with / or ./ or ../
            let path_patterns = ["/", "./", "../"];

            for pattern in &path_patterns {
                let mut start_col = 0;
                while let Some(pos) = line_text[start_col..].find(pattern) {
                    let col = start_col + pos;
                    // The URL that starts last at or before `col`.
                    let before = urls.partition_point(|u| u.start <= col);
                    let in_url = urls[..before].last().is_some_and(|u| u.contains(&col));
                    if !starts_path(line_text, col) || in_url {
                        start_col = col + 1;
                        continue;
                    }
                    let stop = path_stop(line_text, col);
                    let end = col + trim_path(&line_text[col..stop]).len();

                    if end > col {
                        let path_str = line_text[col..end].to_string();

                        // Check for line number suffix (e.g., ":123")
                        let line_num = if line_text[stop..].starts_with(':') {
                            let num_start = stop + 1;
                            let num_end = line_text[num_start..]
                                .find(|c: char| !c.is_numeric())
                                .map(|p| num_start + p)
                                .unwrap_or(line_text.len());

                            if num_end > num_start {
                                line_text[num_start..num_end].parse().ok()
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        if let Some((col, row)) = line.on_screen(col, end) {
                            items.push(DetectedItem::FilePath(path_str, col, row, line_num));
                        }
                    }
                    start_col = stop.max(col + 1);
                }
            }
        }

        items
    }

    /// Detect semantic items (URLs, file paths, git hashes, IPs, emails)
    ///
    /// Returns all detected items in the visible screen, placed like those of
    /// [`Terminal::detect_urls`]. At most one e-mail address is reported for
    /// each row: the one at the first `@` with a name and a host.
    pub fn detect_semantic_items(&self) -> Vec<DetectedItem> {
        let mut items = Vec::new();

        for line in logical_lines(self.active_grid(), 0, DETECT_LOOKBACK, false) {
            let line_text = &line.text;

            // Git hash: exactly 40 hex digits, not a piece of a longer value.
            for word in line_text.split(|c: char| !c.is_ascii_hexdigit()) {
                if word.len() == 40 {
                    let start = word.as_ptr() as usize - line_text.as_ptr() as usize;
                    if let Some((col, row)) = line.on_screen(start, start + 40) {
                        items.push(DetectedItem::GitHash(word.to_string(), col, row));
                    }
                }
            }

            // IP address pattern (simple v4)
            for part in line_text.split(|c: char| !c.is_numeric() && c != '.') {
                // A full stop behind an address is not part of it.
                let part = part.trim_matches('.');
                let nums: Vec<&str> = part.split('.').collect();
                if nums.len() == 4 && nums.iter().all(|n| n.parse::<u8>().is_ok()) {
                    let start = part.as_ptr() as usize - line_text.as_ptr() as usize;
                    if let Some((col, row)) = line.on_screen(start, start + part.len()) {
                        items.push(DetectedItem::IpAddress(part.to_string(), col, row));
                    }
                }
            }

            // Email pattern (simple)
            let mut last_end = 0;
            for (index, row) in line.rows.iter().enumerate() {
                let next = line.rows.get(index + 1);
                let row_end = next.map_or(line_text.len(), |r| r.start);
                let mut from = row.start.max(last_end);
                while from < row_end {
                    let Some(at_pos) = line_text[from..row_end].find('@').map(|p| from + p) else {
                        break;
                    };

                    // Find start of email
                    let start = line_text[..at_pos]
                        .char_indices()
                        .rfind(|(_, c)| c.is_whitespace())
                        .map_or(0, |(p, c)| p + c.len_utf8());

                    // Find end of email
                    let end = line_text[at_pos..]
                        .find(|c: char| c.is_whitespace())
                        .map(|p| at_pos + p)
                        .unwrap_or(line_text.len());

                    last_end = end;
                    from = end;
                    let word = &line_text[start..end];
                    let start = end - word.trim_start_matches(AROUND_EMAIL).len();
                    let end = start + line_text[start..end].trim_end_matches(AROUND_EMAIL).len();
                    // A name and a host, or this word is no address.
                    if start >= at_pos || at_pos + 1 >= end {
                        continue;
                    }
                    if let Some((col, row)) = line.on_screen(start, end) {
                        items.push(DetectedItem::Email(
                            line_text[start..end].to_string(),
                            col,
                            row,
                        ));
                    }
                    break;
                }
            }
        }

        // Also add URLs and file paths
        items.extend(self.detect_urls());
        items.extend(self.detect_file_paths());

        items
    }

    /// Get the URL at the given position, from any of the rows it wraps over
    pub fn get_url_at(&self, col: usize, row: usize) -> Option<String> {
        if col >= self.active_grid().cols() {
            return None;
        }
        let at = (isize::try_from(row).ok()?, col);
        self.url_spans()
            .into_iter()
            .find(|span| span.start <= at && at < span.end)
            .map(|span| span.url)
    }

    /// Find text in the visible buffer
    pub fn find_text(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        self.search_text(query, case_sensitive)
    }

    /// Find next occurrence of text from a starting position
    pub fn find_next(
        &self,
        query: &str,
        from_col: usize,
        from_row: usize,
        case_sensitive: bool,
    ) -> Option<SearchMatch> {
        let matches = self.search_text(query, case_sensitive);
        matches.into_iter().find(|m| {
            if m.row as usize > from_row {
                true
            } else if m.row as usize == from_row {
                m.col > from_col
            } else {
                false
            }
        })
    }

    /// Find the matching bracket for the bracket at (col, row)
    pub fn find_matching_bracket(&self, col: usize, row: usize) -> Option<(usize, usize)> {
        let grid = self.active_grid();
        let cell = grid.get(col, row)?;
        let c = cell.c;

        let pairs = [('(', ')'), ('[', ']'), ('{', '}'), ('<', '>')];
        let (open, close, forward) = if let Some(pair) = pairs.iter().find(|p| p.0 == c) {
            (pair.0, pair.1, true)
        } else {
            let pair = pairs.iter().find(|p| p.1 == c)?;
            (pair.1, pair.0, false)
        };

        let mut depth = 0;
        if forward {
            for r in row..grid.rows() {
                let start_c = if r == row { col } else { 0 };
                if let Some(line) = grid.row(r) {
                    for (c_idx, ch) in line.iter().map(|cell| cell.c).enumerate().skip(start_c) {
                        if ch == open {
                            depth += 1;
                        } else if ch == close {
                            depth -= 1;
                            if depth == 0 {
                                return Some((c_idx, r));
                            }
                        }
                    }
                }
            }
        } else {
            for r in (0..=row).rev() {
                let start_c = if r == row { col } else { grid.cols() - 1 };
                if let Some(line) = grid.row(r) {
                    for c_idx in (0..=start_c).rev() {
                        if let Some(ch) = line.get(c_idx).map(|cell| cell.c) {
                            if ch == open {
                                depth += 1;
                            } else if ch == close {
                                depth -= 1;
                                if depth == 0 {
                                    return Some((c_idx, r));
                                }
                            }
                        }
                    }
                }
            }
        }

        None
    }

    /// Get all hyperlinks in the current buffer
    pub fn get_all_hyperlinks(&self) -> Vec<HyperlinkInfo> {
        let mut links: std::collections::HashMap<u32, HyperlinkInfo> =
            std::collections::HashMap::new();
        let (_cols, rows) = self.size();
        let grid = self.active_grid();

        for row in 0..rows {
            if let Some(line) = grid.row(row) {
                for (col, cell) in line.iter().enumerate() {
                    if let Some(id) = cell.flags.hyperlink_id {
                        let id = id.get();
                        if let Some(url) = self.hyperlink_state.hyperlinks.get(&id) {
                            let entry = links.entry(id).or_insert_with(|| HyperlinkInfo {
                                url: url.clone(),
                                positions: Vec::new(),
                                id: Some(id.to_string()),
                            });
                            entry.positions.push((col, row));
                        }
                    }
                }
            }
        }

        links.into_values().collect()
    }
}

#[cfg(test)]
#[path = "query_fix_tests.rs"]
mod query_fix_tests;
