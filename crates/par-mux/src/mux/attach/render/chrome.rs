//! The window's chrome rows: the status row, the session strip, the tab
//! strip, the status-bar toggle, and the transient flash cue drawn in
//! the status row's head.

use super::FLASH_LIFETIME;
use crate::mux::attach::status::StatusRow;
use crate::mux::attach::tabs::TabStrip;
use std::time::Instant;

pub(super) struct ChromeRows {
    /// The bottom row: paint/diff pair.
    pub(super) status_row: StatusRow,
    /// The topmost row when it shows: the workspace's sessions,
    /// clickable. One TabStrip instance reused for the session list.
    pub(super) session_strip: TabStrip,
    /// Whether the session strip row shows (the `session-strip` setting
    /// AND the workspace's session count).
    pub(super) session_strip_on: bool,
    /// The tab strip row: the shown session's windows, clickable.
    pub(super) tab_strip: TabStrip,
    /// The status bar's visibility (the `status_bar` chord toggles it;
    /// shown by default).
    pub(super) status_bar_on: bool,
    /// A transient confirmation/error cue drawn in place of the status
    /// line's head and cleared after about a second.
    flash: Option<String>,
    /// When the current flash clears: armed by the first tick that sees
    /// it, so every flash site stays a plain call. Wall-clock, not a tick
    /// count: a pump woken early by a burst of events would burn a tick
    /// budget in milliseconds (QA-235).
    pub(super) flash_until: Option<Instant>,
}

impl ChromeRows {
    pub(super) fn new(cols: u16) -> Self {
        Self {
            status_row: StatusRow::new(cols),
            session_strip: TabStrip::new(cols),
            session_strip_on: false,
            tab_strip: TabStrip::new(cols),
            status_bar_on: true,
            flash: None,
            flash_until: None,
        }
    }

    /// Raise the flash cue; the arming tick paints it (see [`tick`]). A
    /// flash raised over another, the same text included, starts afresh.
    pub(super) fn flash(&mut self, text: impl Into<String>) {
        self.flash = Some(text.into());
        self.flash_until = None;
    }

    pub(super) fn flash_text(&self) -> Option<&str> {
        self.flash.as_deref()
    }

    /// Age the flash: true when the status row must repaint — the tick
    /// that first arms a fresh flash (flash sites do not repaint the
    /// row themselves, so a raised flash paints the moment the pump
    /// next ticks, not only when it clears) and the tick that clears
    /// it.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        if self.flash.is_none() {
            self.flash_until = None;
            return false;
        }
        let armed_here = self.flash_until.is_none();
        let until = *self.flash_until.get_or_insert(now + FLASH_LIFETIME);
        if now >= until {
            self.flash = None;
            self.flash_until = None;
            return true;
        }
        armed_here
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const TICK: Duration = Duration::from_millis(1);

    /// A flash raised at `start` and armed there, and the instant just
    /// before it expires, when `next` is raised over it.
    fn raised_late_over(first: &str, next: &str) -> (ChromeRows, Instant) {
        let start = Instant::now();
        let mut rows = ChromeRows::new(80);
        rows.flash(first);
        assert!(rows.tick(start));
        let late = start + FLASH_LIFETIME - TICK;
        assert!(!rows.tick(late));
        rows.flash(next);
        (rows, late)
    }

    #[test]
    fn a_lone_flash_is_painted_once_and_cleared_at_its_deadline() {
        let start = Instant::now();
        let mut rows = ChromeRows::new(80);
        rows.flash("labels on");
        assert!(rows.tick(start), "painted on the tick that arms it");
        assert!(!rows.tick(start + FLASH_LIFETIME - TICK));
        assert_eq!(rows.flash_text(), Some("labels on"));
        assert!(rows.tick(start + FLASH_LIFETIME), "repainted to clear it");
        assert_eq!(rows.flash_text(), None);
        assert!(!rows.tick(start + FLASH_LIFETIME + TICK));
    }

    #[test]
    fn a_flash_over_another_is_painted_at_the_next_tick() {
        for next in ["labels off", "labels on"] {
            let (mut rows, late) = raised_late_over("labels on", next);
            assert!(rows.tick(late), "{next}");
        }
    }

    #[test]
    fn a_flash_over_another_gets_its_own_lifetime() {
        for next in ["labels off", "labels on"] {
            let (mut rows, late) = raised_late_over("labels on", next);
            rows.tick(late);
            rows.tick(late + FLASH_LIFETIME - TICK);
            assert_eq!(rows.flash_text(), Some(next));
            rows.tick(late + FLASH_LIFETIME);
            assert_eq!(rows.flash_text(), None);
        }
    }
}
