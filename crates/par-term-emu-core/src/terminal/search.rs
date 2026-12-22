//! Terminal search and pattern matching
//!
//! Provides types for search matches, hyperlink information, and regex search.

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
    /// Git hash (7-40 chars) with position (hash, col, row)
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
    /// Row where match ends
    pub end_row: usize,
    /// Column where match ends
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
    /// Multiline mode (^ and $ match line boundaries)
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

use crate::terminal::Terminal;
use crate::text_utils::{cols_text, fold_case, RowText};

impl Terminal {
    // === Feature 15: Regex Search in Scrollback ===

    /// Search for a regex pattern in terminal content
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

        let start_row = if options.include_scrollback {
            -(grid.scrollback_len() as isize)
        } else {
            0
        };
        // Walk in result order so `max_matches` keeps the right end.
        let mut rows: Vec<isize> = (start_row..grid.rows() as isize).collect();
        if options.reverse {
            rows.reverse();
        }

        let mut matches = Vec::new();
        for row in rows {
            let cells = match usize::try_from(row) {
                Ok(screen_row) => grid.row(screen_row),
                // Row -1 is the newest scrollback line.
                Err(_) => grid.scrollback_line(grid.scrollback_len() - row.unsigned_abs()),
            };
            let line = RowText::new(cells.unwrap_or(&[]));
            let mut row_matches = Vec::new();
            for caps in re.captures_iter(&line.text) {
                if let Some(m) = caps.get(0) {
                    let captures = (0..caps.len())
                        .map(|i| {
                            caps.get(i)
                                .map(|c| c.as_str().to_string())
                                .unwrap_or_default()
                        })
                        .collect();
                    let col = line.col_at(m.start());
                    row_matches.push(RegexMatch {
                        row: row as usize,
                        col,
                        end_row: row as usize,
                        end_col: if m.is_empty() {
                            col
                        } else {
                            line.end_col_at(m.end())
                        },
                        length: m.as_str().chars().count(),
                        text: m.as_str().to_string(),
                        captures,
                    });
                }
            }
            if options.reverse {
                row_matches.reverse();
            }
            matches.append(&mut row_matches);
            if options.max_matches > 0 && matches.len() >= options.max_matches {
                matches.truncate(options.max_matches);
                break;
            }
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

    /// Non-overlapping occurrences of `query` in one row. `col` is the
    /// screen column of the match and `length` its length in characters.
    fn matches_in_row(
        line: &[crate::cell::Cell],
        row: isize,
        query: &str,
        case_sensitive: bool,
        out: &mut Vec<SearchMatch>,
    ) {
        let (haystack, needle) = if case_sensitive {
            (RowText::new(line), query.to_string())
        } else {
            (RowText::folded(line), fold_case(query))
        };
        let length = query.chars().count();
        for (start, found) in haystack.text.match_indices(&needle) {
            let col = haystack.col_at(start);
            let end_col = haystack.end_col_at(start + found.len());
            out.push(SearchMatch {
                row,
                col,
                length,
                text: cols_text(line, col, end_col),
            });
        }
    }

    /// Search for text in the visible screen area
    ///
    /// Returns a vector of SearchMatch results containing position and matched text.
    /// Row indices are 0-based, with 0 being the top row of the visible screen.
    ///
    /// # Arguments
    /// * `query` - The text to search for
    /// * `case_sensitive` - Whether the search should be case-sensitive
    pub fn search_text(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        let mut matches = Vec::new();
        if query.is_empty() {
            return matches;
        }

        let grid = self.active_grid();
        for row in 0..grid.rows() {
            if let Some(line) = grid.row(row) {
                Self::matches_in_row(line, row as isize, query, case_sensitive, &mut matches);
            }
        }

        matches
    }

    /// Search for text in the scrollback buffer
    ///
    /// Returns matches with negative row indices (e.g., -1 is the most recent scrollback line).
    /// Row -1 is the line just above the visible screen.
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
        let mut matches = Vec::new();
        if query.is_empty() {
            return matches;
        }

        let scrollback_len = self.grid().scrollback_len();
        let lines_to_search = max_lines.unwrap_or(scrollback_len).min(scrollback_len);

        // Newest first: scrollback index `len - 1` is row -1.
        for i in 0..lines_to_search {
            if let Some(line) = self.grid().scrollback_line(scrollback_len - 1 - i) {
                let row = -((i + 1) as isize);
                Self::matches_in_row(line, row, query, case_sensitive, &mut matches);
            }
        }

        matches
    }

    // === Content Detection Methods ===

    /// Detect URLs in the visible screen
    ///
    /// Returns a vector of detected URLs with their positions.
    pub fn detect_urls(&self) -> Vec<DetectedItem> {
        self.url_spans()
            .into_iter()
            .map(|(url, col, _, row)| DetectedItem::Url(url, col, row))
            .collect()
    }

    /// `(url, start column, end column, row)` of each URL on screen.
    fn url_spans(&self) -> Vec<(String, usize, usize, usize)> {
        let mut spans = Vec::new();
        let grid = self.active_grid();

        // Simple URL pattern: looks for http://, https://, ftp://, etc.
        let url_prefixes = ["http://", "https://", "ftp://", "ftps://"];

        for row in 0..grid.rows() {
            if let Some(line) = grid.row(row) {
                let line = RowText::new(line);
                // ASCII folding keeps every byte offset of the original.
                let lower = line.text.to_ascii_lowercase();

                for prefix in &url_prefixes {
                    let mut from = 0;
                    while let Some(pos) = lower[from..].find(prefix) {
                        let start = from + pos;
                        // Find end of URL (space, newline, or end of line)
                        let end = line.text[start..]
                            .find(|c: char| c.is_whitespace())
                            .map_or(line.text.len(), |p| start + p);

                        spans.push((
                            line.text[start..end].to_string(),
                            line.col_at(start),
                            line.end_col_at(end),
                            row,
                        ));
                        from = end;
                    }
                }
            }
        }

        spans
    }

    /// Detect file paths in the visible screen
    ///
    /// Returns a vector of detected file paths with their positions.
    /// Optionally includes line numbers if detected (e.g., "file.txt:123").
    pub fn detect_file_paths(&self) -> Vec<DetectedItem> {
        let mut items = Vec::new();
        let grid = self.active_grid();

        for row in 0..grid.rows() {
            if let Some(line) = grid.row(row) {
                let line = RowText::new(line);
                let line_text = &line.text;

                // Simple detection: paths starting with / or ./ or ../
                let path_patterns = ["/", "./", "../"];

                for pattern in &path_patterns {
                    let mut start_col = 0;
                    while let Some(pos) = line_text[start_col..].find(pattern) {
                        let col = start_col + pos;
                        // Find end of path (whitespace or common delimiters)
                        let end = line_text[col..]
                            .find(|c: char| c.is_whitespace() || c == ':' || c == ',' || c == ')')
                            .map(|p| col + p)
                            .unwrap_or(line_text.len());

                        if end > col {
                            let path_str = line_text[col..end].to_string();

                            // Check for line number suffix (e.g., ":123")
                            let line_num = if line_text[end..].starts_with(':') {
                                let num_start = end + 1;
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

                            items.push(DetectedItem::FilePath(
                                path_str,
                                line.col_at(col),
                                row,
                                line_num,
                            ));
                        }
                        start_col = end.max(col + 1);
                    }
                }
            }
        }

        items
    }

    /// Detect semantic items (URLs, file paths, git hashes, IPs, emails)
    ///
    /// Returns all detected items in the visible screen.
    pub fn detect_semantic_items(&self) -> Vec<DetectedItem> {
        let mut items = Vec::new();
        let grid = self.active_grid();

        for row in 0..grid.rows() {
            if let Some(line) = grid.row(row) {
                let line = RowText::new(line);
                let line_text = &line.text;

                // Git hash pattern (40 hex chars)
                for (i, window) in line_text.as_bytes().windows(40).enumerate() {
                    if window.iter().all(|&b| b.is_ascii_hexdigit()) {
                        let hash = String::from_utf8_lossy(window).to_string();
                        items.push(DetectedItem::GitHash(hash, line.col_at(i), row));
                    }
                }

                // IP address pattern (simple v4)
                let ip_parts: Vec<&str> = line_text
                    .split(|c: char| !c.is_numeric() && c != '.')
                    .collect();
                for part in ip_parts.iter() {
                    let nums: Vec<&str> = part.split('.').collect();
                    if nums.len() == 4 && nums.iter().all(|n| n.parse::<u8>().is_ok()) {
                        if let Some(col) = line_text.find(part) {
                            let col = line.col_at(col);
                            items.push(DetectedItem::IpAddress(part.to_string(), col, row));
                        }
                    }
                }

                // Email pattern (simple)
                if let Some(at_pos) = line_text.find('@') {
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

                    if end > start && line_text[start..end].contains('@') {
                        items.push(DetectedItem::Email(
                            line_text[start..end].to_string(),
                            line.col_at(start),
                            row,
                        ));
                    }
                }
            }
        }

        // Also add URLs and file paths
        items.extend(self.detect_urls());
        items.extend(self.detect_file_paths());

        items
    }

    /// Get the URL at the given position
    pub fn get_url_at(&self, col: usize, row: usize) -> Option<String> {
        self.url_spans()
            .into_iter()
            .find(|(_, start, end, r)| *r == row && col >= *start && col < *end)
            .map(|(url, ..)| url)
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
