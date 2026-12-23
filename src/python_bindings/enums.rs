//! Python enums for cursor and underline styles
//!
//! This module contains enum definitions for cursor styles (DECSCUSR)
//! and underline styles (SGR 4:x) that are used throughout the terminal API.

use pyo3::prelude::*;

use crate::unicode_normalization_config::NormalizationForm as CoreNormalizationForm;
use crate::unicode_width_config::UnicodeVersion as CoreUnicodeVersion;

/// Both `From` directions between a Python enum and its core enum, from one
/// `PyVariant => CoreVariant` list (QA-214).
macro_rules! bidirectional_from {
    ($py:ident <=> $core:ident { $($py_variant:ident => $core_variant:ident),+ $(,)? }) => {
        impl From<$core> for $py {
            fn from(value: $core) -> Self {
                match value {
                    $($core::$core_variant => $py::$py_variant,)+
                }
            }
        }

        impl From<$py> for $core {
            fn from(value: $py) -> Self {
                match value {
                    $($py::$py_variant => $core::$core_variant,)+
                }
            }
        }
    };
}

/// Cursor style/shape (DECSCUSR)
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "CursorStyle",
    frozen,
    eq,
    hash,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyCursorStyle {
    /// Blinking block (default)
    BlinkingBlock = 1,
    /// Steady block
    SteadyBlock = 2,
    /// Blinking underline
    BlinkingUnderline = 3,
    /// Steady underline
    SteadyUnderline = 4,
    /// Blinking bar (I-beam)
    BlinkingBar = 5,
    /// Steady bar (I-beam)
    SteadyBar = 6,
}

impl From<crate::cursor::CursorStyle> for PyCursorStyle {
    fn from(style: crate::cursor::CursorStyle) -> Self {
        match style {
            crate::cursor::CursorStyle::BlinkingBlock => PyCursorStyle::BlinkingBlock,
            crate::cursor::CursorStyle::SteadyBlock => PyCursorStyle::SteadyBlock,
            crate::cursor::CursorStyle::BlinkingUnderline => PyCursorStyle::BlinkingUnderline,
            crate::cursor::CursorStyle::SteadyUnderline => PyCursorStyle::SteadyUnderline,
            crate::cursor::CursorStyle::BlinkingBar => PyCursorStyle::BlinkingBar,
            crate::cursor::CursorStyle::SteadyBar => PyCursorStyle::SteadyBar,
        }
    }
}

/// Underline style for text decoration (SGR 4:x)
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "UnderlineStyle",
    frozen,
    eq,
    hash,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyUnderlineStyle {
    /// No underline
    None = 0,
    /// Straight/single underline (default)
    Straight = 1,
    /// Double underline
    Double = 2,
    /// Curly underline (for spell check, errors)
    Curly = 3,
    /// Dotted underline
    Dotted = 4,
    /// Dashed underline
    Dashed = 5,
}

impl From<crate::cell::UnderlineStyle> for PyUnderlineStyle {
    fn from(style: crate::cell::UnderlineStyle) -> Self {
        match style {
            crate::cell::UnderlineStyle::None => PyUnderlineStyle::None,
            crate::cell::UnderlineStyle::Straight => PyUnderlineStyle::Straight,
            crate::cell::UnderlineStyle::Double => PyUnderlineStyle::Double,
            crate::cell::UnderlineStyle::Curly => PyUnderlineStyle::Curly,
            crate::cell::UnderlineStyle::Dotted => PyUnderlineStyle::Dotted,
            crate::cell::UnderlineStyle::Dashed => PyUnderlineStyle::Dashed,
        }
    }
}

/// Mouse encoding format for mouse event reporting
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "MouseEncoding",
    frozen,
    eq,
    hash,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyMouseEncoding {
    /// Default X11 encoding (values 32-255)
    Default = 0,
    /// UTF-8 encoding (supports larger coordinates)
    Utf8 = 1,
    /// SGR encoding (1006) - recommended for modern terminals
    Sgr = 2,
    /// URXVT encoding (1015)
    Urxvt = 3,
}

impl From<crate::mouse::MouseEncoding> for PyMouseEncoding {
    fn from(encoding: crate::mouse::MouseEncoding) -> Self {
        match encoding {
            crate::mouse::MouseEncoding::Default => PyMouseEncoding::Default,
            crate::mouse::MouseEncoding::Utf8 => PyMouseEncoding::Utf8,
            crate::mouse::MouseEncoding::Sgr => PyMouseEncoding::Sgr,
            crate::mouse::MouseEncoding::Urxvt => PyMouseEncoding::Urxvt,
        }
    }
}

impl From<PyMouseEncoding> for crate::mouse::MouseEncoding {
    fn from(encoding: PyMouseEncoding) -> Self {
        match encoding {
            PyMouseEncoding::Default => crate::mouse::MouseEncoding::Default,
            PyMouseEncoding::Utf8 => crate::mouse::MouseEncoding::Utf8,
            PyMouseEncoding::Sgr => crate::mouse::MouseEncoding::Sgr,
            PyMouseEncoding::Urxvt => crate::mouse::MouseEncoding::Urxvt,
        }
    }
}

/// Progress bar state from OSC 9;4 sequences (ConEmu/Windows Terminal style)
///
/// This enum represents the different visual states of a progress bar:
/// - Hidden: Progress bar is not displayed
/// - Normal: Standard progress indicator (0-100%)
/// - Error: Progress with error status (e.g., red)
/// - Indeterminate: Busy/loading indicator (no specific percentage)
/// - Warning: Progress with warning/paused status (e.g., yellow)
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "ProgressState",
    frozen,
    eq,
    hash
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyProgressState {
    /// Progress bar is hidden (state 0)
    Hidden = 0,
    /// Normal progress display (state 1)
    Normal = 1,
    /// Error state - operation failed (state 2)
    Error = 2,
    /// Indeterminate/busy indicator (state 3)
    Indeterminate = 3,
    /// Warning/paused state - operation may have issues (state 4)
    Warning = 4,
}

impl<'a, 'py> FromPyObject<'a, 'py> for PyProgressState {
    type Error = PyErr;
    fn extract(ob: pyo3::Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        let bound: &Bound<'py, PyAny> = &ob;
        let val: &Bound<'py, Self> = bound.cast()?;
        Ok(*val.borrow())
    }
}

impl PyProgressState {
    /// Check if the state represents an active (visible) progress bar
    pub fn is_active(&self) -> bool {
        !matches!(self, PyProgressState::Hidden)
    }

    /// Check if the state requires a progress percentage
    pub fn requires_progress(&self) -> bool {
        matches!(
            self,
            PyProgressState::Normal | PyProgressState::Warning | PyProgressState::Error
        )
    }
}

#[pymethods]
impl PyProgressState {
    /// Get a human-readable description of the state
    fn description(&self) -> &'static str {
        match self {
            PyProgressState::Hidden => "hidden",
            PyProgressState::Normal => "normal",
            PyProgressState::Indeterminate => "indeterminate",
            PyProgressState::Warning => "warning",
            PyProgressState::Error => "error",
        }
    }
}

crate::python_bindings::common::impl_repr!(PyProgressState, |s| format!(
    "ProgressState.{}",
    s.description().to_uppercase()
));

impl From<crate::terminal::ProgressState> for PyProgressState {
    fn from(state: crate::terminal::ProgressState) -> Self {
        match state {
            crate::terminal::ProgressState::Hidden => PyProgressState::Hidden,
            crate::terminal::ProgressState::Normal => PyProgressState::Normal,
            crate::terminal::ProgressState::Indeterminate => PyProgressState::Indeterminate,
            crate::terminal::ProgressState::Warning => PyProgressState::Warning,
            crate::terminal::ProgressState::Error => PyProgressState::Error,
        }
    }
}

impl From<PyProgressState> for crate::terminal::ProgressState {
    fn from(state: PyProgressState) -> Self {
        match state {
            PyProgressState::Hidden => crate::terminal::ProgressState::Hidden,
            PyProgressState::Normal => crate::terminal::ProgressState::Normal,
            PyProgressState::Indeterminate => crate::terminal::ProgressState::Indeterminate,
            PyProgressState::Warning => crate::terminal::ProgressState::Warning,
            PyProgressState::Error => crate::terminal::ProgressState::Error,
        }
    }
}

/// Unicode version for character width calculation tables.
///
/// Different Unicode versions have different character width assignments,
/// particularly for newly added emoji and other characters.
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "UnicodeVersion",
    frozen,
    eq,
    hash,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyUnicodeVersion {
    /// Unicode 9.0 (June 2016) - Pre-emoji standardization
    Unicode9 = 9,
    /// Unicode 10.0 (June 2017)
    Unicode10 = 10,
    /// Unicode 11.0 (June 2018)
    Unicode11 = 11,
    /// Unicode 12.0 (March 2019)
    Unicode12 = 12,
    /// Unicode 13.0 (March 2020)
    Unicode13 = 13,
    /// Unicode 14.0 (September 2021)
    Unicode14 = 14,
    /// Unicode 15.0 (September 2022)
    Unicode15 = 15,
    /// Unicode 15.1 (September 2023)
    Unicode15_1 = 151,
    /// Unicode 16.0 (September 2024)
    Unicode16 = 16,
    /// Use the latest available Unicode version (default)
    Auto = 0,
}

#[pymethods]
impl PyUnicodeVersion {
    /// Get a human-readable version string
    fn version_string(&self) -> &'static str {
        match self {
            PyUnicodeVersion::Unicode9 => "9.0",
            PyUnicodeVersion::Unicode10 => "10.0",
            PyUnicodeVersion::Unicode11 => "11.0",
            PyUnicodeVersion::Unicode12 => "12.0",
            PyUnicodeVersion::Unicode13 => "13.0",
            PyUnicodeVersion::Unicode14 => "14.0",
            PyUnicodeVersion::Unicode15 => "15.0",
            PyUnicodeVersion::Unicode15_1 => "15.1",
            PyUnicodeVersion::Unicode16 => "16.0",
            PyUnicodeVersion::Auto => "auto",
        }
    }

    /// Check if this is the Auto setting
    fn is_auto(&self) -> bool {
        matches!(self, PyUnicodeVersion::Auto)
    }
}

crate::python_bindings::common::impl_repr!(PyUnicodeVersion, |s| format!(
    "UnicodeVersion.{}",
    s.version_string().replace('.', "_").to_uppercase()
));

bidirectional_from!(PyUnicodeVersion <=> CoreUnicodeVersion {
    Unicode9 => Unicode9,
    Unicode10 => Unicode10,
    Unicode11 => Unicode11,
    Unicode12 => Unicode12,
    Unicode13 => Unicode13,
    Unicode14 => Unicode14,
    Unicode15 => Unicode15,
    Unicode15_1 => Unicode15_1,
    Unicode16 => Unicode16,
    Auto => Auto,
});

/// Treatment of East Asian Ambiguous width characters.
///
/// Ambiguous characters include Greek/Cyrillic letters, some symbols, and
/// other characters that may display as either 1 or 2 cells depending on context.
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "AmbiguousWidth",
    frozen,
    eq,
    hash,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyAmbiguousWidth {
    /// Narrow (1 cell) - Western/default terminal behavior
    Narrow = 1,
    /// Wide (2 cells) - CJK terminal behavior
    Wide = 2,
}

#[pymethods]
impl PyAmbiguousWidth {
    /// Get the width value (1 or 2)
    fn width(&self) -> usize {
        match self {
            PyAmbiguousWidth::Narrow => 1,
            PyAmbiguousWidth::Wide => 2,
        }
    }

    /// Check if this is the narrow setting
    fn is_narrow(&self) -> bool {
        matches!(self, PyAmbiguousWidth::Narrow)
    }

    /// Check if this is the wide setting
    fn is_wide(&self) -> bool {
        matches!(self, PyAmbiguousWidth::Wide)
    }
}

crate::python_bindings::common::impl_repr!(PyAmbiguousWidth, |s| match s {
    PyAmbiguousWidth::Narrow => "AmbiguousWidth.NARROW".to_string(),
    PyAmbiguousWidth::Wide => "AmbiguousWidth.WIDE".to_string(),
});

impl From<crate::unicode_width_config::AmbiguousWidth> for PyAmbiguousWidth {
    fn from(width: crate::unicode_width_config::AmbiguousWidth) -> Self {
        match width {
            crate::unicode_width_config::AmbiguousWidth::Narrow => PyAmbiguousWidth::Narrow,
            crate::unicode_width_config::AmbiguousWidth::Wide => PyAmbiguousWidth::Wide,
        }
    }
}

impl From<PyAmbiguousWidth> for crate::unicode_width_config::AmbiguousWidth {
    fn from(width: PyAmbiguousWidth) -> Self {
        match width {
            PyAmbiguousWidth::Narrow => crate::unicode_width_config::AmbiguousWidth::Narrow,
            PyAmbiguousWidth::Wide => crate::unicode_width_config::AmbiguousWidth::Wide,
        }
    }
}

/// Configuration for Unicode width calculations.
///
/// This class combines Unicode version and ambiguous width settings
/// to control how character widths are calculated in the terminal.
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "WidthConfig",
    from_py_object
)]
#[derive(Debug, Clone)]
pub struct PyWidthConfig {
    /// Unicode version for width tables
    #[pyo3(get, set)]
    pub unicode_version: PyUnicodeVersion,
    /// Treatment of East Asian Ambiguous width characters
    #[pyo3(get, set)]
    pub ambiguous_width: PyAmbiguousWidth,
}

#[pymethods]
impl PyWidthConfig {
    /// Pickle and copy support.
    fn __reduce__<'py>(
        &self,
        py: Python<'py>,
    ) -> (
        Bound<'py, pyo3::types::PyType>,
        (PyUnicodeVersion, PyAmbiguousWidth),
    ) {
        (
            <Self as pyo3::PyTypeInfo>::type_object(py),
            (self.unicode_version, self.ambiguous_width),
        )
    }

    /// Create a new WidthConfig with specified settings
    ///
    /// Args:
    ///     unicode_version: Unicode version for width tables (default: Auto)
    ///     ambiguous_width: Treatment of ambiguous characters (default: Narrow)
    #[new]
    #[pyo3(signature = (unicode_version=None, ambiguous_width=None))]
    fn new(
        unicode_version: Option<PyUnicodeVersion>,
        ambiguous_width: Option<PyAmbiguousWidth>,
    ) -> Self {
        Self {
            unicode_version: unicode_version.unwrap_or(PyUnicodeVersion::Auto),
            ambiguous_width: ambiguous_width.unwrap_or(PyAmbiguousWidth::Narrow),
        }
    }

    /// Create a WidthConfig optimized for CJK environments
    ///
    /// Returns:
    ///     WidthConfig with Auto Unicode version and Wide ambiguous width
    #[staticmethod]
    fn cjk() -> Self {
        Self {
            unicode_version: PyUnicodeVersion::Auto,
            ambiguous_width: PyAmbiguousWidth::Wide,
        }
    }

    /// Create a WidthConfig optimized for Western environments
    ///
    /// Returns:
    ///     WidthConfig with Auto Unicode version and Narrow ambiguous width
    #[staticmethod]
    fn western() -> Self {
        Self {
            unicode_version: PyUnicodeVersion::Auto,
            ambiguous_width: PyAmbiguousWidth::Narrow,
        }
    }
}

crate::python_bindings::common::impl_repr!(PyWidthConfig, |s| format!(
    "WidthConfig(unicode_version={}, ambiguous_width={})",
    s.unicode_version.__repr__(),
    s.ambiguous_width.__repr__()
));

impl From<crate::unicode_width_config::WidthConfig> for PyWidthConfig {
    fn from(config: crate::unicode_width_config::WidthConfig) -> Self {
        Self {
            unicode_version: config.unicode_version.into(),
            ambiguous_width: config.ambiguous_width.into(),
        }
    }
}

impl From<PyWidthConfig> for crate::unicode_width_config::WidthConfig {
    fn from(config: PyWidthConfig) -> Self {
        Self {
            unicode_version: config.unicode_version.into(),
            ambiguous_width: config.ambiguous_width.into(),
        }
    }
}

impl From<&PyWidthConfig> for crate::unicode_width_config::WidthConfig {
    fn from(config: &PyWidthConfig) -> Self {
        Self {
            unicode_version: config.unicode_version.into(),
            ambiguous_width: config.ambiguous_width.into(),
        }
    }
}

/// Unicode normalization form for terminal text.
///
/// Controls how Unicode text is normalized before being stored in terminal cells.
/// Normalization ensures consistent representation for search and comparison.
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "NormalizationForm",
    frozen,
    eq,
    hash,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyNormalizationForm {
    /// No normalization - store text as received
    Disabled = 0,
    /// Canonical Decomposition, followed by Canonical Composition (default)
    NFC = 1,
    /// Canonical Decomposition
    NFD = 2,
    /// Compatibility Decomposition, followed by Canonical Composition
    NFKC = 3,
    /// Compatibility Decomposition
    NFKD = 4,
}

#[pymethods]
impl PyNormalizationForm {
    /// Get a human-readable name for the normalization form
    fn name(&self) -> &'static str {
        match self {
            PyNormalizationForm::Disabled => "none",
            PyNormalizationForm::NFC => "NFC",
            PyNormalizationForm::NFD => "NFD",
            PyNormalizationForm::NFKC => "NFKC",
            PyNormalizationForm::NFKD => "NFKD",
        }
    }

    /// Check if normalization is disabled
    fn is_none(&self) -> bool {
        matches!(self, PyNormalizationForm::Disabled)
    }
}

crate::python_bindings::common::impl_repr!(PyNormalizationForm, |s| match s {
    PyNormalizationForm::Disabled => "NormalizationForm.Disabled".to_string(),
    _ => format!("NormalizationForm.{}", s.name()),
});

bidirectional_from!(PyNormalizationForm <=> CoreNormalizationForm {
    Disabled => None,
    NFC => NFC,
    NFD => NFD,
    NFKC => NFKC,
    NFKD => NFKD,
});

crate::python_bindings::common::impl_enum_reduce!(PyCursorStyle);

crate::python_bindings::common::impl_enum_reduce!(PyUnderlineStyle);

crate::python_bindings::common::impl_enum_reduce!(PyMouseEncoding);

crate::python_bindings::common::impl_enum_reduce!(PyProgressState);

crate::python_bindings::common::impl_enum_reduce!(PyUnicodeVersion);

crate::python_bindings::common::impl_enum_reduce!(PyAmbiguousWidth);

crate::python_bindings::common::impl_enum_reduce!(PyNormalizationForm);

/// Registers this module's pyclasses on the `_native` module (ENH-054).
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyCursorStyle>()?;
    m.add_class::<PyUnderlineStyle>()?;
    m.add_class::<PyMouseEncoding>()?;
    m.add_class::<PyProgressState>()?;
    m.add_class::<PyUnicodeVersion>()?;
    m.add_class::<PyAmbiguousWidth>()?;
    m.add_class::<PyWidthConfig>()?;
    m.add_class::<PyNormalizationForm>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cursor_style_from_rust_blinking_block() {
        let rust_style = crate::cursor::CursorStyle::BlinkingBlock;
        let py_style: PyCursorStyle = rust_style.into();
        assert_eq!(py_style, PyCursorStyle::BlinkingBlock);
        assert_eq!(py_style as u8, 1);
    }

    #[test]
    fn test_cursor_style_from_rust_steady_block() {
        let rust_style = crate::cursor::CursorStyle::SteadyBlock;
        let py_style: PyCursorStyle = rust_style.into();
        assert_eq!(py_style, PyCursorStyle::SteadyBlock);
        assert_eq!(py_style as u8, 2);
    }

    #[test]
    fn test_cursor_style_from_rust_blinking_underline() {
        let rust_style = crate::cursor::CursorStyle::BlinkingUnderline;
        let py_style: PyCursorStyle = rust_style.into();
        assert_eq!(py_style, PyCursorStyle::BlinkingUnderline);
        assert_eq!(py_style as u8, 3);
    }

    #[test]
    fn test_cursor_style_from_rust_steady_underline() {
        let rust_style = crate::cursor::CursorStyle::SteadyUnderline;
        let py_style: PyCursorStyle = rust_style.into();
        assert_eq!(py_style, PyCursorStyle::SteadyUnderline);
        assert_eq!(py_style as u8, 4);
    }

    #[test]
    fn test_cursor_style_from_rust_blinking_bar() {
        let rust_style = crate::cursor::CursorStyle::BlinkingBar;
        let py_style: PyCursorStyle = rust_style.into();
        assert_eq!(py_style, PyCursorStyle::BlinkingBar);
        assert_eq!(py_style as u8, 5);
    }

    #[test]
    fn test_cursor_style_from_rust_steady_bar() {
        let rust_style = crate::cursor::CursorStyle::SteadyBar;
        let py_style: PyCursorStyle = rust_style.into();
        assert_eq!(py_style, PyCursorStyle::SteadyBar);
        assert_eq!(py_style as u8, 6);
    }

    #[test]
    fn test_cursor_style_all_variants() {
        // Ensure all Rust variants are covered
        let variants = vec![
            crate::cursor::CursorStyle::BlinkingBlock,
            crate::cursor::CursorStyle::SteadyBlock,
            crate::cursor::CursorStyle::BlinkingUnderline,
            crate::cursor::CursorStyle::SteadyUnderline,
            crate::cursor::CursorStyle::BlinkingBar,
            crate::cursor::CursorStyle::SteadyBar,
        ];

        for variant in variants {
            let _py_style: PyCursorStyle = variant.into();
            // Successfully converts all variants
        }
    }

    #[test]
    fn test_cursor_style_values_match_decscusr() {
        // DECSCUSR spec values
        assert_eq!(PyCursorStyle::BlinkingBlock as u8, 1);
        assert_eq!(PyCursorStyle::SteadyBlock as u8, 2);
        assert_eq!(PyCursorStyle::BlinkingUnderline as u8, 3);
        assert_eq!(PyCursorStyle::SteadyUnderline as u8, 4);
        assert_eq!(PyCursorStyle::BlinkingBar as u8, 5);
        assert_eq!(PyCursorStyle::SteadyBar as u8, 6);
    }

    #[test]
    fn test_underline_style_from_rust_none() {
        let rust_style = crate::cell::UnderlineStyle::None;
        let py_style: PyUnderlineStyle = rust_style.into();
        assert_eq!(py_style, PyUnderlineStyle::None);
        assert_eq!(py_style as u8, 0);
    }

    #[test]
    fn test_underline_style_from_rust_straight() {
        let rust_style = crate::cell::UnderlineStyle::Straight;
        let py_style: PyUnderlineStyle = rust_style.into();
        assert_eq!(py_style, PyUnderlineStyle::Straight);
        assert_eq!(py_style as u8, 1);
    }

    #[test]
    fn test_underline_style_from_rust_double() {
        let rust_style = crate::cell::UnderlineStyle::Double;
        let py_style: PyUnderlineStyle = rust_style.into();
        assert_eq!(py_style, PyUnderlineStyle::Double);
        assert_eq!(py_style as u8, 2);
    }

    #[test]
    fn test_underline_style_from_rust_curly() {
        let rust_style = crate::cell::UnderlineStyle::Curly;
        let py_style: PyUnderlineStyle = rust_style.into();
        assert_eq!(py_style, PyUnderlineStyle::Curly);
        assert_eq!(py_style as u8, 3);
    }

    #[test]
    fn test_underline_style_from_rust_dotted() {
        let rust_style = crate::cell::UnderlineStyle::Dotted;
        let py_style: PyUnderlineStyle = rust_style.into();
        assert_eq!(py_style, PyUnderlineStyle::Dotted);
        assert_eq!(py_style as u8, 4);
    }

    #[test]
    fn test_underline_style_from_rust_dashed() {
        let rust_style = crate::cell::UnderlineStyle::Dashed;
        let py_style: PyUnderlineStyle = rust_style.into();
        assert_eq!(py_style, PyUnderlineStyle::Dashed);
        assert_eq!(py_style as u8, 5);
    }

    #[test]
    fn test_underline_style_all_variants() {
        // Ensure all Rust variants are covered
        let variants = vec![
            crate::cell::UnderlineStyle::None,
            crate::cell::UnderlineStyle::Straight,
            crate::cell::UnderlineStyle::Double,
            crate::cell::UnderlineStyle::Curly,
            crate::cell::UnderlineStyle::Dotted,
            crate::cell::UnderlineStyle::Dashed,
        ];

        for variant in variants {
            let _py_style: PyUnderlineStyle = variant.into();
            // Successfully converts all variants
        }
    }

    #[test]
    fn test_underline_style_values_match_sgr() {
        // SGR 4:x spec values
        assert_eq!(PyUnderlineStyle::None as u8, 0);
        assert_eq!(PyUnderlineStyle::Straight as u8, 1);
        assert_eq!(PyUnderlineStyle::Double as u8, 2);
        assert_eq!(PyUnderlineStyle::Curly as u8, 3);
        assert_eq!(PyUnderlineStyle::Dotted as u8, 4);
        assert_eq!(PyUnderlineStyle::Dashed as u8, 5);
    }

    #[test]
    fn test_py_cursor_style_clone() {
        let style = PyCursorStyle::BlinkingBlock;
        let cloned = style;
        assert_eq!(style, cloned);
    }

    #[test]
    fn test_py_underline_style_clone() {
        let style = PyUnderlineStyle::Curly;
        let cloned = style;
        assert_eq!(style, cloned);
    }

    #[test]
    fn test_py_cursor_style_debug() {
        let style = PyCursorStyle::SteadyBar;
        let debug_str = format!("{:?}", style);
        assert!(debug_str.contains("SteadyBar"));
    }

    #[test]
    fn test_py_underline_style_debug() {
        let style = PyUnderlineStyle::Double;
        let debug_str = format!("{:?}", style);
        assert!(debug_str.contains("Double"));
    }

    #[test]
    fn test_enum_equality() {
        assert_eq!(PyCursorStyle::BlinkingBlock, PyCursorStyle::BlinkingBlock);
        assert_ne!(PyCursorStyle::BlinkingBlock, PyCursorStyle::SteadyBlock);

        assert_eq!(PyUnderlineStyle::Curly, PyUnderlineStyle::Curly);
        assert_ne!(PyUnderlineStyle::Curly, PyUnderlineStyle::Dotted);
    }
}
