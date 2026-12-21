//! Process-wide log capture for lib unit tests. QA-003 keeps several test
//! suites outside the src tree and pulls them in with `#[path]`, so they
//! all land in ONE test binary — and the `log` facade has a single
//! logger slot per process. Every capture goes through this module
//! instead of racing `set_logger`; tests hold the window lock for their
//! whole body so two captures never interleave records or level windows.

static CAPTURED: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());
static WINDOW: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        CAPTURED.lock().push(record.args().to_string());
    }
    fn flush(&self) {}
}

/// Installs the shared capture on first use (whichever test gets there
/// first) and returns the process-wide window guard. Hold it for the
/// whole test body.
pub(crate) fn lock_window() -> parking_lot::MutexGuard<'static, ()> {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        // SAFETY (log's set_logger_racy contract): the single Once is the
        // only set attempt in this binary; the logger itself is a
        // stateless lock-protected sink.
        let _ = unsafe { log::set_logger_racy(&Capture) };
        log::set_max_level(log::LevelFilter::Warn);
    });
    WINDOW.lock()
}

/// Empty the buffer after taking the window lock; assertions run against
/// only this test's records.
pub(crate) fn clear() {
    CAPTURED.lock().clear();
}

/// The captured `log` record arguments (level applied by the max level,
/// not echoed into the text).
pub(crate) fn lines() -> parking_lot::MutexGuard<'static, Vec<String>> {
    CAPTURED.lock()
}
