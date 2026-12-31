//! Python bindings module
//!
//! This module contains all Python-facing bindings organized into submodules:
//! - `terminal`: PyTerminal struct and its implementation
//! - `pty`: PyPtyTerminal struct and its implementation (PTY support)
//! - `types`: Data types (PyAttributes, PyScreenSnapshot, PyShellIntegration, PyGraphic)
//! - `enums`: Enum types (PyCursorStyle, PyUnderlineStyle)
//! - `conversions`: Type conversions and parsing utilities
//! - `color_utils`: Color utility functions for contrast adjustment
//! - `cell_borders`: Module-level cell border switches for a `Terminal`

pub mod cell_borders;
pub mod color_utils;
pub mod common;
pub mod conversions;
pub mod enums;
pub mod observer;
pub mod pty;
pub mod screenshot_config;
pub mod streaming;
pub mod terminal;
pub mod types;

// Re-export public types for convenience
pub use cell_borders::{cell_border_features, set_cell_borders};
pub use color_utils::{
    py_adjust_contrast_rgb, py_adjust_hue, py_adjust_saturation, py_char_width, py_char_width_cjk,
    py_color_luminance, py_complementary_color, py_contrast_ratio, py_darken_rgb, py_hex_to_rgb,
    py_hsl_to_rgb, py_is_dark_color, py_is_east_asian_ambiguous, py_lighten_rgb, py_meets_wcag_aa,
    py_meets_wcag_aaa, py_mix_colors, py_perceived_brightness_rgb, py_rgb_to_ansi_256,
    py_rgb_to_hex, py_rgb_to_hsl, py_str_width, py_str_width_cjk,
};
pub use enums::{
    PyAmbiguousWidth, PyCursorStyle, PyMouseEncoding, PyNormalizationForm, PyProgressState,
    PyUnderlineStyle, PyUnicodeVersion, PyWidthConfig,
};
pub use pty::{pty_encode_key, pty_mouse_encoding, PyPtyTerminal};
pub use screenshot_config::PyScreenshotConfig;
pub use streaming::{
    decode_client_message, decode_server_message, encode_client_message, encode_server_message,
    PyStreamingConfig, PyStreamingServer,
};
pub use terminal::PyTerminal;
pub use types::{
    PyAttributes, PyBenchmarkResult, PyBenchmarkSuite, PyBookmark, PyClipboardEntry,
    PyClipboardHistoryEntry, PyClipboardSyncEvent, PyColorHSL, PyColorHSV, PyColorPalette,
    PyCommandExecution, PyComplianceReport, PyComplianceTest, PyCoprocessConfig, PyCwdChange,
    PyDamageRegion, PyDetectedItem, PyEscapeSequenceProfile, PyFrameTiming, PyGraphic,
    PyImageDimension, PyImageFormat, PyImagePlacement, PyImageProtocol, PyInlineImage,
    PyJoinedLines, PyLineDiff, PyMacro, PyMacroEvent, PyMouseEvent, PyMousePosition,
    PyNotification, PyNotificationConfig, PyNotificationEvent, PyPerformanceMetrics,
    PyProfilingData, PyProgressBar, PyRecordingEvent, PyRecordingSession, PyRegexMatch,
    PyRenderingHint, PyScreenSnapshot, PyScrollbackStats, PySearchMatch, PySelection,
    PySelectionMode, PyShellIntegration, PyShellIntegrationStats, PySnapshotDiff,
    PyTmuxNotification, PyTrigger, PyTriggerAction, PyTriggerMatch,
};

use pyo3::prelude::*;

/// Registers every pyclass on the `_native` module, one `register` per
/// binding module (ENH-054).
pub fn register_classes(m: &Bound<'_, PyModule>) -> PyResult<()> {
    for register in [
        terminal::register,
        pty::register,
        screenshot_config::register,
        enums::register,
        types::register,
        streaming::register,
    ] {
        register(m)?;
    }
    Ok(())
}
