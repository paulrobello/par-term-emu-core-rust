//! Terminal access, input writes, and output forwarding.

use super::{MuxError, MuxPane};
use par_term_emu_core::pty_error::PtyError;
use par_term_emu_core::pty_session::{OutputDamageCallback, OutputInjector, PtyInputHandle};
use par_term_emu_core::terminal::{ObserverDispatchBatch, Terminal};
use parking_lot::RwLock;
use std::sync::Arc;

/// A pane output sink carried into the spawn so it is installed before the
/// reader thread starts (ARC-103). A newtype so [`super::SpawnContext`] keeps
/// `Debug`. Holds the damage-aware callback type, so a sink installed here
/// also receives the chunk's damage generation and viewport row ranges.
#[derive(Clone)]
pub struct OutputSink(pub OutputDamageCallback);

impl std::fmt::Debug for OutputSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OutputSink(..)")
    }
}

impl MuxPane {
    /// The terminal emulator backing this pane. Mutate through
    /// [`Self::with_terminal_mut`] instead of this lock, so the session's
    /// geometry mirror stays current (QA-195).
    pub fn terminal(&self) -> Arc<RwLock<Terminal>> {
        self.session.terminal()
    }

    /// Run `f` with exclusive access to the pane's terminal, then republish
    /// the session's wait-free geometry mirror, so `cursor_position()` and
    /// `size()` reflect what `f` did (QA-195).
    pub fn with_terminal_mut<R>(&self, f: impl FnOnce(&mut Terminal) -> R) -> R {
        self.session.with_terminal_mut(f)
    }

    /// The session's wait-free published cursor — what a mirror-reading
    /// consumer sees, as opposed to the terminal's own cursor.
    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn published_cursor(&self) -> (usize, usize) {
        self.session.cursor_position()
    }

    /// The pane's update generation — bumped on every processed PTY read,
    /// so it is the liveness signal a test (or embedder) can poll to know a
    /// pane's terminal has stopped changing.
    pub fn update_generation(&self) -> u64 {
        self.session.update_generation()
    }

    /// A lock-free handle that blocks until this pane's terminal applies
    /// new output — what `wait-output` parks on instead of polling, with
    /// the tree lock released.
    pub(crate) fn update_waiter(&self) -> par_term_emu_core::pty_session::UpdateWaiter {
        self.session.update_waiter()
    }

    /// Sample the replay fence while holding this pane's terminal read lock.
    /// The in-flight read's eventual stamp comes from the post-apply bump,
    /// so any chunk at or below this fence is already on the exported grid.
    pub(crate) fn apply_generation(&self) -> u64 {
        self.session.update_generation()
    }

    /// Install the sink that receives raw PTY output for this pane.
    ///
    /// The server wires this to the control-mode emitter so bytes become
    /// `%output` lines as they are produced — the push path that a snapshot
    /// API cannot provide.
    pub fn on_output<F>(&mut self, callback: F)
    where
        F: Fn(&[u8]) + Send + Sync + 'static,
    {
        // OutputCallback is Arc<dyn Fn(&[u8]) + Send + Sync>, so the sink is
        // shared, not boxed.
        self.session.set_output_callback(Arc::new(callback));
    }

    /// [`Self::on_output`] for a sink already shared as an [`OutputSink`] —
    /// the dispatcher re-installs the one it handed the spawn, so a factory
    /// that ignored [`super::SpawnContext::output`] still forwards (ARC-103).
    /// Damage-aware: the sink receives the chunk's damage generation and
    /// viewport row ranges, which the control-mode fan-out forwards as the
    /// adjacent `%pane-damage` line.
    pub fn on_output_sink(&mut self, sink: OutputSink) {
        self.session.set_output_callback_with_damage(sink.0);
    }

    /// Feed `bytes` to the pane's terminal as if the program printed them
    /// — a daemon note such as a gone start directory. Goes through the
    /// geometry-publishing write path, so `cursor_position()` is current
    /// afterwards (QA-195). Observer events the note raises are delivered
    /// after the terminal's write lock drops.
    pub fn write_note(&self, bytes: &[u8]) {
        self.write_note_deferred(bytes).deliver();
    }

    /// [`Self::write_note`] with observer delivery left to the caller, as
    /// [`Self::resize_deferred`]: a caller holding the tree lock parks the
    /// batch until that lock drops.
    pub(crate) fn write_note_deferred(&self, bytes: &[u8]) -> ObserverDispatchBatch {
        self.with_terminal_mut(|term| term.process_deferred(bytes))
    }

    /// A handle that adds bytes to this pane's output, used with the tree
    /// lock dropped: injecting waits for output being delivered.
    pub(crate) fn output_injector(&self) -> OutputInjector {
        self.session.output_injector()
    }

    /// Stop forwarding this pane's output (ARC-089). On return, no sink
    /// call is in flight and none will start: the reader invokes the sink
    /// while holding the same lock this takes. The terminal keeps
    /// processing output; only the forward stops.
    pub fn detach_output(&mut self) {
        self.session.clear_output_callback();
    }

    /// Write client input to the pane's PTY.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), MuxError> {
        self.session.write(bytes).map_err(MuxError::from)
    }

    /// The pane's input path for a write issued with no tree lock held
    /// (QA-225): snapshot this under the tree mutex, drop the mutex, then
    /// write — a paste can block in `write_all` on a full PTY buffer.
    pub(crate) fn input_handle(&self) -> Result<PtyInputHandle, MuxError> {
        self.session
            .input_handle()
            .ok_or(MuxError::Pty(PtyError::NotStartedError))
    }

    /// Resize the pane.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), MuxError> {
        self.session.resize(cols, rows).map_err(MuxError::from)
    }

    /// Whether a re-fit to `cols`x`rows` at the client's per-cell pixel size
    /// would change nothing.
    pub(crate) fn holds_size(&self, cols: u16, rows: u16, cell: Option<(u16, u16)>) -> bool {
        let pixels = cell.map(|(cell_w, cell_h)| {
            (
                par_term_emu_core::pty_session::pixel_extent(cols, cell_w),
                par_term_emu_core::pty_session::pixel_extent(rows, cell_h),
            )
        });
        self.session.holds_size(cols, rows, pixels)
    }

    /// [`Self::resize`] with observer delivery left to the caller: the
    /// returned batch is delivered once the caller's tree lock drops, so an
    /// observer callback never runs under it. The batch returns even when
    /// the PTY resize fails — the terminal has already resized.
    pub(crate) fn resize_deferred(
        &mut self,
        cols: u16,
        rows: u16,
    ) -> (Result<(), MuxError>, ObserverDispatchBatch) {
        let (result, batch) = self.session.resize_deferred(cols, rows);
        (result.map_err(MuxError::from), batch)
    }

    /// [`Self::resize`] with the client's per-cell pixel size and observer
    /// delivery left to the caller, as [`Self::resize_deferred`]: the
    /// derived text-area pixels make XTWINOPS reports (`CSI 14 t`/`16 t`),
    /// `TIOCGWINSZ`, and image cell-span math carry the size the client
    /// actually renders cells at instead of the 10×20 construction default.
    /// Total text-area pixels are derived per pane (`cols × cell_w`)
    /// because the protocol carries the cell size — the one
    /// renderer-metric every pane shares — while grid extents differ per
    /// pane.
    pub(crate) fn resize_with_cell_pixels_deferred(
        &mut self,
        cols: u16,
        rows: u16,
        cell_w: u16,
        cell_h: u16,
    ) -> (Result<(), MuxError>, ObserverDispatchBatch) {
        let (result, batch) = self.session.resize_with_pixels_deferred(
            cols,
            rows,
            par_term_emu_core::pty_session::pixel_extent(cols, cell_w),
            par_term_emu_core::pty_session::pixel_extent(rows, cell_h),
        );
        (result.map_err(MuxError::from), batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::ids::PaneId;
    use crate::mux::pane::{PaneFactory, ShellPaneFactory, SpawnContext};
    #[cfg(unix)]
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn output_callback_receives_pty_bytes() {
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(2), 80, 24, None, &SpawnContext::default())
            .expect("pane should spawn");

        let seen = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&seen);
        pane.on_output(move |bytes: &[u8]| {
            if !bytes.is_empty() {
                counter.fetch_add(bytes.len(), Ordering::Relaxed);
            }
        });

        // Typed only now: output printed before the callback is installed
        // never reaches it.
        pane.write(b"echo par-mux-marker\r").expect("types");

        // The shell needs a moment to run and flush. Poll rather than sleep a
        // fixed duration so a fast machine does not wait and a slow one does.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while seen.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        assert!(
            seen.load(Ordering::Relaxed) > 0,
            "output callback should have received PTY bytes within 5s"
        );
    }

    /// ARC-103: a sink carried in the spawn context is live before the
    /// reader starts, so output printed immediately at spawn is forwarded
    /// without any `on_output` call.
    #[cfg(unix)]
    #[test]
    fn spawn_context_output_sink_sees_the_first_byte() {
        let collected = Arc::new(Mutex::new(Vec::new()));
        let into = Arc::clone(&collected);
        let sink = OutputSink(Arc::new(
            move |bytes: &[u8], _gen: u64, _stamp: u64, _rows: &[(u32, u32)]| {
                into.lock().extend_from_slice(bytes)
            },
        ));
        let _pane = ShellPaneFactory::default()
            .create_pane(
                PaneId(12),
                80,
                24,
                Some("printf FIRST-BYTE-MARK; exec sleep 5"),
                &SpawnContext {
                    output: Some(&sink),
                    ..SpawnContext::default()
                },
            )
            .expect("pane should spawn");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !String::from_utf8_lossy(&collected.lock()).contains("FIRST-BYTE-MARK") {
            assert!(
                std::time::Instant::now() < deadline,
                "the context sink never saw the first output: {:?}",
                String::from_utf8_lossy(&collected.lock())
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// ARC-089: a killed pane's exit output (a SIGHUP trap, a TUI's
    /// alt-screen exit) must not reach its sink — the id may already
    /// belong to a respawned replacement.
    #[cfg(unix)]
    #[test]
    fn a_killed_panes_late_output_is_not_forwarded() {
        // `sleep & wait`, not a foreground sleep: the shell runs a trap only
        // after its foreground child returns, which a 1 s sleep delays past
        // portable-pty's ~200 ms SIGHUP grace, so SIGKILL would win and the
        // test would pass without the fix. `wait` returns on the signal.
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(
                PaneId(3),
                80,
                24,
                Some("trap 'echo OLD-PANE-BYE; exit 0' HUP; echo READY-MARK; while :; do sleep 5 & wait; done"),
                &SpawnContext::default(),
            )
            .expect("pane should spawn");
        let collected = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&collected);
        pane.on_output(move |bytes: &[u8]| sink.lock().extend_from_slice(bytes));

        // The marker proves the trap is installed; a SIGHUP before it
        // kills the shell without running the trap. Read it off the screen:
        // the shell can print it before `on_output` registers.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !pane.terminal().read().content().contains("READY-MARK") {
            assert!(
                std::time::Instant::now() < deadline,
                "the ready marker never reached the pane screen"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        pane.kill().expect("kill succeeds");
        std::thread::sleep(std::time::Duration::from_millis(300));

        let seen = String::from_utf8_lossy(&collected.lock()).into_owned();
        assert!(
            !seen.contains("OLD-PANE-BYE"),
            "the dying process's output was forwarded: {seen:?}"
        );
    }

    /// Card 01a0d9e6f2ef70e383213a2911689228: a kitty `t=t` (temp file)
    /// image must render in a mux pane. The daemon-side terminal processes
    /// the PTY bytes first, but client mirrors rebuild their grid from the
    /// same raw bytes forwarded over `%output` — and the t=t contract has
    /// the reading terminal delete the file. If the daemon's read deletes
    /// it, no client can ever load the graphic. The daemon must retain the
    /// file; the client mirror that actually renders it is the one whose
    /// read deletes it.
    ///
    /// Unix-only, measured on the Windows 11 VM (card 01a0defb, 2026-09-26):
    /// conhost's VT parser consumes an APC (`ESC _ … ESC \`) and never
    /// re-emits it to the ConPTY reader. A pane child that printed
    /// `ALIVE`, the escape, `DONE` delivered both markers to the daemon
    /// sink with the escape missing — through a cmd /C line, a
    /// `powershell -Command` argv, and a `powershell -File` script alike
    /// (the persist resume control passes on the same transport in
    /// 0.34s). No pane child on Windows can deliver kitty APC over the
    /// PTY, so the daemon-retain/mirror-delete contract is asserted where
    /// the medium exists.
    #[cfg(unix)]
    #[test]
    fn kitty_temp_file_graphic_survives_for_client_mirrors() {
        use base64::Engine as _;

        // A real 2x1 PNG so decode_pixels succeeds in both terminals.
        let img = image::RgbaImage::from_pixel(2, 1, image::Rgba([9, 8, 7, 6]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();

        // The t=t sender's temp file. The escape carries its path
        // base64-encoded — the wire payload is always base64; the file
        // medium resolves the path after decode. Real senders name the
        // file per kitty's spec, which the SEC-101 file-media gate
        // requires before the daemon terminal will load (and a client
        // delete) it.
        let mut temp = tempfile::Builder::new()
            .prefix("tty-graphics-protocol-")
            .tempfile()
            .expect("temp file");
        std::io::Write::write_all(&mut temp, &png).unwrap();
        let path = temp.path().to_path_buf();
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(path.to_string_lossy().as_bytes());
        // Single-quoted printf: the path is tempfile-safe (alphanumerics,
        // '/', '.', '_', '-') and the escape contains no single quotes.
        // The leading sleep keeps the child's output behind the test's
        // sink registration — create_pane spawns before on_output can be
        // called, so an immediate printf races the callback wiring.
        let command = format!("sleep 1; printf '%s' '\x1b_Ga=T,f=100,t=t;{encoded}\x1b\\'");

        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(9), 80, 24, Some(&command), &SpawnContext::default())
            .expect("pane should spawn");

        // Capture exactly what pane_output_sink would forward to clients.
        let sink_bytes = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&sink_bytes);
        pane.on_output(move |bytes: &[u8]| captured.lock().extend_from_slice(bytes));

        // Wait until the sink holds the printf's complete escape — it ends
        // with the ST terminator. Under the reordered reader loop the output
        // callback fires after the bytes are applied to the daemon terminal,
        // so complete sink bytes imply the graphic is already in the
        // daemon's store.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !sink_bytes.lock().ends_with(b"\x1b\\") && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let sink_text = String::from_utf8_lossy(&sink_bytes.lock().clone()).to_string();
        assert_eq!(
            pane.terminal().read().graphics_store().all_graphics().len(),
            1,
            "daemon terminal should hold the t=t graphic; sink bytes so far: {sink_text:?}"
        );

        assert!(
            path.exists(),
            "daemon processing must not delete the t=t file client mirrors still need to read"
        );

        // The client mirror replays the forwarded bytes and must render the
        // same graphic — a plain Terminal, exactly what a mux client embeds.
        let mut mirror = par_term_emu_core::terminal::Terminal::new(80, 24);
        mirror.process(&sink_bytes.lock().clone());
        assert_eq!(
            mirror.graphics_store().all_graphics().len(),
            1,
            "client mirror must render the t=t graphic from forwarded bytes"
        );

        assert!(
            !path.exists(),
            "the rendering client mirror deletes the temp file after its read"
        );
    }

    /// A terminal sized without its PTY, as a restored snapshot leaves it,
    /// is not at the target: the re-fit must still reach the kernel.
    #[test]
    fn a_terminal_sized_without_its_pty_does_not_hold_the_size() {
        let mut pane = ShellPaneFactory::default()
            .create_pane(PaneId(3), 80, 24, None, &SpawnContext::default())
            .expect("pane should spawn");
        assert!(pane.holds_size(80, 24, None));
        pane.terminal().write().resize(60, 10);
        assert!(!pane.holds_size(60, 10, None));
        pane.resize(60, 10).expect("resize");
        assert!(pane.holds_size(60, 10, None));
        assert!(!pane.holds_size(60, 10, Some((12, 24))));
    }

    #[test]
    fn resize_updates_the_terminal_dimensions() {
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(4), 80, 24, None, &SpawnContext::default())
            .unwrap();
        pane.resize(100, 30).expect("resize should succeed");
        let terminal = pane.terminal();
        let guard = terminal.read();
        assert_eq!(guard.size(), (100, 30));
    }
}
