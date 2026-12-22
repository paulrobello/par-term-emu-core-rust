//! Python conversion utilities
//!
//! This module contains parsing utilities for terminal configuration options.
//! Note: Type conversion implementations (e.g., PtyError to PyErr) are defined in lib.rs
//! to avoid conflicting trait implementations.

use pyo3::prelude::*;

/// Largest grid a constructor or resize accepts. Both screens are allocated
/// eagerly and a failed allocation aborts the interpreter.
const MAX_GRID_CELLS: usize = 4_000_000;

/// The size check every `Terminal`/`PtyTerminal` constructor and resize
/// binding applies: both dimensions must be non-zero (QA-214), no more than
/// `u16::MAX`, and their product at most [`MAX_GRID_CELLS`].
pub(crate) fn check_positive_dims(cols: usize, rows: usize) -> PyResult<()> {
    if cols == 0 || rows == 0 {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "Dimensions must be greater than 0",
        ));
    }
    let limit = usize::from(u16::MAX);
    if cols > limit || rows > limit || cols.saturating_mul(rows) > MAX_GRID_CELLS {
        return Err(pyo3::exceptions::PyValueError::new_err(format!(
            "Dimensions {cols}x{rows} are too large: each must be at most {limit} \
             and cols * rows at most {MAX_GRID_CELLS}"
        )));
    }
    Ok(())
}

/// A row or column argument. A value no grid can hold, negative included,
/// becomes an index past the end, so getters answer `None` for it.
pub(crate) struct Pos(pub(crate) usize);

impl<'a, 'py> FromPyObject<'a, 'py> for Pos {
    type Error = PyErr;

    fn extract(obj: pyo3::Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        let past_end = u32::MAX as usize;
        match obj.extract::<i64>() {
            Ok(value) => Ok(Self(
                usize::try_from(value).map_or(past_end, |v| v.min(past_end)),
            )),
            Err(e) if e.is_instance_of::<pyo3::exceptions::PyOverflowError>(obj.py()) => {
                Ok(Self(past_end))
            }
            Err(e) => Err(e),
        }
    }
}

/// A `timeout` in seconds as a `Duration`: negative means do not wait, and
/// infinity (or anything past about 30 years) waits without limit.
pub(crate) fn timeout_duration(timeout: f64) -> PyResult<std::time::Duration> {
    if timeout.is_nan() {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "timeout must not be NaN",
        ));
    }
    Ok(std::time::Duration::from_secs_f64(timeout.clamp(0.0, 1e9)))
}

/// Parse sixel rendering mode from string
pub fn parse_sixel_mode(mode: &str) -> PyResult<crate::screenshot::SixelRenderMode> {
    match mode.to_lowercase().as_str() {
        "disabled" | "none" | "false" => Ok(crate::screenshot::SixelRenderMode::Disabled),
        "pixels" | "pixel" | "full" => Ok(crate::screenshot::SixelRenderMode::Pixels),
        "halfblocks" | "half-blocks" | "half_blocks" | "blocks" | "true" => {
            Ok(crate::screenshot::SixelRenderMode::HalfBlocks)
        }
        _ => Err(pyo3::exceptions::PyValueError::new_err(format!(
            "Invalid sixel_mode: '{}'. Valid options: 'disabled', 'pixels', 'halfblocks'",
            mode
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_sixel_mode_disabled() {
        assert_eq!(
            parse_sixel_mode("disabled").unwrap(),
            crate::screenshot::SixelRenderMode::Disabled
        );
        assert_eq!(
            parse_sixel_mode("none").unwrap(),
            crate::screenshot::SixelRenderMode::Disabled
        );
        assert_eq!(
            parse_sixel_mode("false").unwrap(),
            crate::screenshot::SixelRenderMode::Disabled
        );
    }

    #[test]
    fn test_parse_sixel_mode_pixels() {
        assert_eq!(
            parse_sixel_mode("pixels").unwrap(),
            crate::screenshot::SixelRenderMode::Pixels
        );
        assert_eq!(
            parse_sixel_mode("pixel").unwrap(),
            crate::screenshot::SixelRenderMode::Pixels
        );
        assert_eq!(
            parse_sixel_mode("full").unwrap(),
            crate::screenshot::SixelRenderMode::Pixels
        );
    }

    #[test]
    fn test_parse_sixel_mode_halfblocks() {
        assert_eq!(
            parse_sixel_mode("halfblocks").unwrap(),
            crate::screenshot::SixelRenderMode::HalfBlocks
        );
        assert_eq!(
            parse_sixel_mode("half-blocks").unwrap(),
            crate::screenshot::SixelRenderMode::HalfBlocks
        );
        assert_eq!(
            parse_sixel_mode("half_blocks").unwrap(),
            crate::screenshot::SixelRenderMode::HalfBlocks
        );
        assert_eq!(
            parse_sixel_mode("blocks").unwrap(),
            crate::screenshot::SixelRenderMode::HalfBlocks
        );
        assert_eq!(
            parse_sixel_mode("true").unwrap(),
            crate::screenshot::SixelRenderMode::HalfBlocks
        );
    }

    #[test]
    fn test_parse_sixel_mode_case_insensitive() {
        assert_eq!(
            parse_sixel_mode("DISABLED").unwrap(),
            crate::screenshot::SixelRenderMode::Disabled
        );
        assert_eq!(
            parse_sixel_mode("Pixels").unwrap(),
            crate::screenshot::SixelRenderMode::Pixels
        );
        assert_eq!(
            parse_sixel_mode("HalfBlocks").unwrap(),
            crate::screenshot::SixelRenderMode::HalfBlocks
        );
        assert_eq!(
            parse_sixel_mode("HALF-BLOCKS").unwrap(),
            crate::screenshot::SixelRenderMode::HalfBlocks
        );
    }

    #[test]
    fn test_parse_sixel_mode_mixed_case() {
        assert_eq!(
            parse_sixel_mode("DiSaBlEd").unwrap(),
            crate::screenshot::SixelRenderMode::Disabled
        );
        assert_eq!(
            parse_sixel_mode("pIxElS").unwrap(),
            crate::screenshot::SixelRenderMode::Pixels
        );
    }

    #[test]
    fn test_parse_sixel_mode_invalid() {
        let result = parse_sixel_mode("invalid");
        assert!(result.is_err());

        let result = parse_sixel_mode("unknown");
        assert!(result.is_err());

        let result = parse_sixel_mode("");
        assert!(result.is_err());

        let result = parse_sixel_mode("half blocks");
        assert!(result.is_err()); // Space instead of hyphen/underscore
    }

    #[test]
    fn test_parse_sixel_mode_error_message() {
        let result = parse_sixel_mode("badvalue");
        assert!(result.is_err());
        if let Err(e) = result {
            let err_msg = e.to_string();
            assert!(err_msg.contains("Invalid sixel_mode"));
            assert!(err_msg.contains("badvalue"));
            assert!(err_msg.contains("disabled"));
            assert!(err_msg.contains("pixels"));
            assert!(err_msg.contains("halfblocks"));
        }
    }

    #[test]
    fn test_parse_sixel_mode_all_valid_variants() {
        // Test all documented variants
        let disabled_variants = vec!["disabled", "none", "false"];
        for variant in disabled_variants {
            assert!(
                parse_sixel_mode(variant).is_ok(),
                "Failed for disabled variant: {}",
                variant
            );
        }

        let pixels_variants = vec!["pixels", "pixel", "full"];
        for variant in pixels_variants {
            assert!(
                parse_sixel_mode(variant).is_ok(),
                "Failed for pixels variant: {}",
                variant
            );
        }

        let halfblocks_variants =
            vec!["halfblocks", "half-blocks", "half_blocks", "blocks", "true"];
        for variant in halfblocks_variants {
            assert!(
                parse_sixel_mode(variant).is_ok(),
                "Failed for halfblocks variant: {}",
                variant
            );
        }
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    /// RC-089: a timeout no `Duration` can hold must not panic.
    #[test]
    fn timeouts_are_clamped() {
        for (given, secs) in [(-1.0, 0.0), (f64::INFINITY, 1e9), (0.5, 0.5)] {
            assert_eq!(
                timeout_duration(given).expect("accepted").as_secs_f64(),
                secs
            );
        }
        assert!(timeout_duration(f64::NAN).is_err());
    }
}
