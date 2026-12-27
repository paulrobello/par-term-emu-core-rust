//! Search, selection, and detected-item types.
//!
//! Split from the former monolithic `types.rs`.

use pyo3::prelude::*;

impl From<crate::terminal::search::RegexMatch> for PySearchMatch {
    fn from(m: crate::terminal::search::RegexMatch) -> Self {
        PySearchMatch {
            row: m.row as isize,
            col: m.col,
            length: m.length,
            text: m.text,
        }
    }
}

/// Search match result
#[par_term_emu_derive::pyo3_get_all]
#[pyclass(name = "SearchMatch", from_py_object)]
#[derive(Clone)]
pub struct PySearchMatch {
    /// Row index (negative for scrollback, 0+ for visible screen)
    pub row: isize,
    /// Column index
    pub col: usize,
    /// Length of the match
    pub length: usize,
    /// Matched text
    pub text: String,
}

#[pymethods]
impl PySearchMatch {
    fn __repr__(&self) -> String {
        format!(
            "SearchMatch(row={}, col={}, length={}, text={:?})",
            self.row, self.col, self.length, self.text
        )
    }
}

/// Detected semantic item
#[par_term_emu_derive::pyo3_get_all]
#[pyclass(name = "DetectedItem", from_py_object)]
#[derive(Clone)]
pub struct PyDetectedItem {
    /// Item type: "url", "filepath", "git_hash", "ip", or "email"
    pub item_type: String,
    /// The detected text
    pub text: String,
    /// Row index
    pub row: usize,
    /// Column index
    pub col: usize,
    /// Optional line number (for file paths like "file.txt:123")
    pub line_number: Option<usize>,
}

#[pymethods]
impl PyDetectedItem {
    fn __repr__(&self) -> String {
        format!(
            "DetectedItem(type={}, text={:?}, row={}, col={})",
            self.item_type, self.text, self.row, self.col
        )
    }
}

/// Selection mode
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "SelectionMode",
    frozen,
    eq,
    hash,
    from_py_object
)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PySelectionMode {
    /// Character-wise selection.
    Character,
    /// Whole-line selection.
    Line,
    /// Rectangular block selection.
    Block,
}

/// Selection state
#[par_term_emu_derive::pyo3_get_all]
#[pyclass(name = "Selection", from_py_object)]
#[derive(Clone)]
pub struct PySelection {
    /// Start position (col, row)
    pub start: (usize, usize),
    /// End position (col, row)
    pub end: (usize, usize),
    /// Selection mode
    pub mode: String,
}

#[pymethods]
impl PySelection {
    fn __repr__(&self) -> String {
        format!(
            "Selection(start={:?}, end={:?}, mode={})",
            self.start, self.end, self.mode
        )
    }
}

/// Regex match
#[par_term_emu_derive::pyo3_get_all]
#[pyclass(name = "RegexMatch", from_py_object)]
#[derive(Clone)]
pub struct PyRegexMatch {
    /// Row where the match starts (0-indexed; negative in scrollback,
    /// -1 is directly above the screen)
    pub row: isize,
    /// Column where the match starts (0-indexed)
    pub col: usize,
    /// Row where the match ends (0-indexed; negative in scrollback).
    /// A match can cross a soft wrap, so this can be greater than `row`
    pub end_row: isize,
    /// Column just past the end of the match, on `end_row`
    pub end_col: usize,
    /// The matched text
    pub text: String,
    /// Regex capture groups
    pub captures: Vec<String>,
}

#[pymethods]
impl PyRegexMatch {
    fn __repr__(&self) -> String {
        format!(
            "RegexMatch(row={}, col={}, text={:?})",
            self.row, self.col, self.text
        )
    }
}

impl From<&crate::terminal::RegexMatch> for PyRegexMatch {
    fn from(m: &crate::terminal::RegexMatch) -> Self {
        PyRegexMatch {
            // The core stores a scrollback row two's-complement.
            row: m.row as isize,
            col: m.col,
            end_row: m.end_row as isize,
            end_col: m.end_col,
            text: m.text.clone(),
            captures: m.captures.clone(),
        }
    }
}

crate::python_bindings::common::impl_enum_reduce!(PySelectionMode);

/// Registers this module's pyclasses on the `_native` module (ENH-054).
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PySearchMatch>()?;
    m.add_class::<PyDetectedItem>()?;
    m.add_class::<PySelection>()?;
    m.add_class::<PyRegexMatch>()?;
    m.add_class::<PySelectionMode>()?;
    Ok(())
}
