//! Pane scrape: the fallback state tier for agents without state hooks.
//!
//! Phase 5's owner amendment (card `01a0c76308c476918806db673626bf80`):
//! hooks stay primary and authoritative, and a pane whose agent cannot
//! report state through the T5.2 endpoint has its state read from rendered
//! content instead — title and screen text matched against per-agent
//! pattern rules ported from herdr. The honesty property the original D1
//! ruling protected survives mechanically: a scrape that matches no rule
//! produces NO state (a prior scrape's guess is cleared, never coerced to
//! `idle`), and every surfaced value carries `scrape` provenance beside
//! the `hook` provenance of a claim. The one exception is opt-in per set:
//! `idle_fallback = true` ports herdr's known-agent idle default for CLIs
//! that draw no idle marker (droid, copilot, cursor), and fires only while
//! the process table proves the agent runs in the pane, stored under the
//! rule id [`IDLE_FALLBACK_RULE`].
//!
//! Patterns ship bundled (`include_str!`, one TOML per agent under
//! `patterns/`) and a local override file shadows the bundled set for its
//! agent — precedence bundled < override, no remote catalog (the T1+T3
//! ruling). An override that fails to parse or validate falls back to
//! bundled with a warning, never silently disabling the agent.
//!
//! Three seams, each carrying the tests for its own code: `source` (where
//! pattern sets come from), `matcher` (a pattern file's grammar and its
//! evaluation against a pane snapshot), and `tick` (the pass that
//! writes transitions into pane metadata and returns the notifications).
//! Every item the rest of the crate reaches at the historical
//! `crate::mux::scrape::` path is re-exported below.

mod matcher;
mod source;
mod tick;

pub use matcher::{CompiledSet, PaneSnapshot, RuleMatch, IDLE_FALLBACK_RULE};
pub use source::ScrapeEngine;
pub use tick::scrape_tick;
#[cfg(all(test, unix))]
pub(crate) use tick::scrape_tick_with;
pub(crate) use tick::{classify_claimed_pane, evaluate_pane, liveness_confirm_pending};
