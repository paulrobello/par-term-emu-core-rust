//! Module-level cell border switches for a `Terminal` (card 7).
//!
//! The `Terminal` and `PtyTerminal` classes are frozen (ARC-001), so the
//! two host-configuration switches the core exposes
//! (`Terminal::set_cell_borders`, `Terminal::set_cell_border_features`)
//! ship as free functions, the way the width and colour helpers do.

use std::str::FromStr;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

use super::terminal::PyTerminal;
use crate::cell_borders::CellBorderFeatures;

/// Parse the spec's comma-separated feature list into a
/// [`CellBorderFeatures`], refusing anything that would advertise less
/// than the caller wrote.
///
/// `CellBorderFeatures::from_str` is infallible and silently drops unknown
/// names, so `"bogus"` would parse to an empty set and the terminal would
/// store borders while advertising none. Each trimmed name must therefore
/// parse to a non-empty set whose `Display` is that same name; an empty
/// list, a blank entry or an unknown name is a `ValueError`. Order and
/// duplicates are accepted and normalised by the bit set.
fn parse_features(features: &str) -> PyResult<CellBorderFeatures> {
    let mut parsed = CellBorderFeatures::empty();
    for name in features.split(',') {
        let name = name.trim();
        let feature =
            CellBorderFeatures::from_str(name).expect("CellBorderFeatures::from_str is infallible");
        if name.is_empty() || feature.is_empty() || feature.to_string() != name {
            return Err(PyValueError::new_err(format!(
                "unknown cell border feature {name:?}; expected a comma-separated list of: \
                 pen, rect, half, center, palette, priority, style, round, outside, radius"
            )));
        }
        parsed |= feature;
    }
    Ok(parsed)
}

/// Choose whether `DCS 1 + b cell-border` commands in the byte stream are
/// applied, and what the capability query advertises.
///
/// Off (the default) the commands are discarded and the capability query is
/// never answered, so applications fall back to box-drawing characters. On,
/// `pen` and the rectangle commands change the pen and the screen, and the
/// masks appear on `Attributes.border_segment_mask` and
/// `Attributes.border_joint_mask`. This is host configuration, not state
/// learned from the stream: it survives RIS and is not part of a snapshot.
///
/// Takes a `Terminal`, not a `PtyTerminal`: a `PtyTerminal` owns its
/// terminal privately and hands out no handle to pass here.
///
/// Args:
///     terminal: The terminal to configure.
///     enabled: Whether the protocol is applied.
///     features: The feature list the capability query answers with, as the
///         spec's comma-separated names (`"pen,rect,half,center,palette"`).
///         Giving it also enables the protocol, because a terminal that
///         advertises borders must store them. Omit it to store borders and
///         never answer the query, which is what a mirror that does not own
///         the PTY must do. Advertise only what the renderer can draw.
///
/// Raises:
///     ValueError: `features` holds an unknown or empty name; the terminal
///         is left unchanged.
///
/// Returns:
///     None
///
/// Example:
///     >>> from par_term_emu_core_rust import Terminal, set_cell_borders
///     >>> term = Terminal(80, 24)
///     >>> set_cell_borders(term, True)
///     >>> set_cell_borders(term, True, features="pen,rect,half,round")
#[pyfunction]
#[pyo3(name = "set_cell_borders", signature = (terminal, enabled, features=None))]
pub fn set_cell_borders(
    terminal: &mut PyTerminal,
    enabled: bool,
    features: Option<&str>,
) -> PyResult<()> {
    let features = match features {
        Some(list) => Some(parse_features(list)?),
        None => None,
    };
    terminal.inner.set_cell_borders(enabled);
    if let Some(features) = features {
        terminal.inner.set_cell_border_features(Some(features));
    }
    Ok(())
}

/// The cell border features `terminal` advertises, or `None` when it never
/// answers the capability query.
///
/// The counterpart of `set_cell_borders`' `features` argument: the same
/// comma-separated names in the spec's order, as the query
/// `DCS 1 + b cell-border;q` is answered with. `None` means applications
/// detect no support and fall back, whether or not borders are stored.
///
/// Takes a `Terminal`, not a `PtyTerminal`.
///
/// Args:
///     terminal: The terminal to read.
///
/// Returns:
///     str | None: The advertised feature list, or None when nothing is advertised.
///
/// Example:
///     >>> from par_term_emu_core_rust import Terminal, cell_border_features
///     >>> term = Terminal(80, 24)
///     >>> cell_border_features(term) is None
///     True
#[pyfunction]
#[pyo3(name = "cell_border_features")]
pub fn cell_border_features(terminal: &PyTerminal) -> Option<String> {
    terminal
        .inner
        .cell_border_features()
        .map(|features| features.to_string())
}
