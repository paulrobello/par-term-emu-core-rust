//! Broadcast and reply sinks: client fan-out, contained dispatch, pane
//! output wiring, layout/exit replays, and capture ranges.

use super::*;
use crate::mux::ids::SessionId;

/// Push one line to every connected client, dropping the senders whose
/// client has gone — the single fan-out every broadcast and sink shares.
///
/// ARC-011, byte-budgeted: the queues are bounded at
/// [`CLIENT_QUEUE_BYTES`]; a client whose queue exceeds the budget (it
/// stopped reading the socket) is EVICTED here, tmux's policy for a
/// control client that stops draining. Eviction also raises the client's
/// flag so its own connection threads tear it down: dropping the queue
/// sender alone cannot free a wedged client — its writer stays blocked
/// in a full socket buffer and its reader parked on input, retaining the
/// queued lines (ENH-012, measured live). The flagged threads exit, the
/// queue drops, and the client observes a clean disconnect within about
/// two [`EVICTION_POLL`]s. On Windows the flag alone is not enough —
/// named pipes never wake a parked reader or writer on a timeout — so
/// eviction also aborts the blocked I/O through the entry's
/// [`ConnectionAbort`].
pub(crate) fn push_to_clients(clients: &Clients, line: String) {
    fan_out(clients, None, BroadcastKind::General, line);
}

/// [`push_to_clients`] skipping one client (the announcement's subject, who
/// must not hear about itself). Eviction rules are identical.
pub(super) fn push_to_clients_except(clients: &Clients, skip: u64, line: String) {
    fan_out(clients, Some(skip), BroadcastKind::General, line);
}

enum BroadcastKind<'a> {
    General,
    LivePaneOutput(&'a OutputTally, PaneId),
}

fn fan_out(clients: &Clients, skip: Option<u64>, kind: BroadcastKind<'_>, line: String) {
    fan_out_each(clients, skip, kind, line, |_| None);
}

/// [`fan_out`] where `own` may give a client its own form of the line.
fn fan_out_each(
    clients: &Clients,
    skip: Option<u64>,
    kind: BroadcastKind<'_>,
    line: String,
    mut own: impl FnMut(u64) -> Option<String>,
) {
    let mut clients = clients.lock();
    let subscribed = |entry: &ClientEntry| match kind {
        BroadcastKind::General => true,
        BroadcastKind::LivePaneOutput(..) => entry.5,
    };
    // A mirror is sent its own pane's output only, and still counts toward
    // the bound below.
    let delivers = |client: u64| match kind {
        BroadcastKind::General => true,
        BroadcastKind::LivePaneOutput(tally, pane) => tally.sends(client, pane),
    };
    // Aggregate byte bound (ARC-008): the per-client budget alone lets K
    // stalled clients pin K x CLIENT_QUEUE_BYTES, so once the summed queue
    // byte counters cross [`CLIENT_QUEUE_AGGREGATE_BYTES`] the client
    // holding the deepest queue is evicted on this push. Only a queue at a
    // quarter of the per-client budget can be the victim: the sum crossing
    // the cap through shallow queues is a healthy crowd, not a stall, and
    // the per-client bound remains their correct bound. The counters are an
    // approximation of the channel's queued bytes (reply lines are
    // uncounted, and a drain lags its push), which a stall bound can
    // afford: a stalled client's counter climbs monotonically toward
    // eviction.
    let aggregate: usize = clients
        .iter()
        .filter(|entry| subscribed(entry))
        .map(|(_, _, queued, ..)| queued.load(Ordering::Relaxed))
        .sum();
    let victim = if aggregate >= CLIENT_QUEUE_AGGREGATE_BYTES {
        clients
            .iter()
            .filter(|entry| subscribed(entry))
            .filter(|(id, _, queued, ..)| {
                skip != Some(*id) && queued.load(Ordering::Relaxed) >= CLIENT_QUEUE_BYTES / 4
            })
            .max_by_key(|(_, _, queued, ..)| queued.load(Ordering::Relaxed))
            .map(|(id, ..)| *id)
    } else {
        None
    };
    clients.retain(|entry| {
        let (id, tx, queued, evicted, abort, _) = entry;
        if victim == Some(*id) {
            log::warn!(
                "par-mux: evicting client {id}: {aggregate} broadcast bytes queued across \
                 all clients exceeds the {CLIENT_QUEUE_AGGREGATE_BYTES} aggregate bound \
                 (deepest queue, stalled)"
            );
            evicted.store(true, Ordering::Relaxed);
            abort.cancel_blocked_io();
            return false;
        }
        if skip == Some(*id) || !subscribed(entry) || !delivers(*id) {
            return true;
        }
        if tx.len() >= CLIENT_QUEUE_MAX_ITEMS {
            log::warn!(
                "par-mux: evicting client {id}: {CLIENT_QUEUE_MAX_ITEMS} broadcast queue \
                 items undelivered (pathological item backstop — stalled, or draining \
                 slower than the burst)"
            );
            evicted.store(true, Ordering::Relaxed);
            abort.cancel_blocked_io();
            return false;
        }
        let line = own(*id).unwrap_or_else(|| line.clone());
        let length = line.len();
        if tx.send(line).is_err() {
            return false;
        }
        let total = queued.fetch_add(length, Ordering::Relaxed) + length;
        if total >= CLIENT_QUEUE_BYTES {
            log::warn!(
                "par-mux: evicting client {id}: {total} broadcast bytes queued \
                 exceeds the {CLIENT_QUEUE_BYTES} per-client byte budget \
                 (stalled, or draining slower than the burst)"
            );
            evicted.store(true, Ordering::Relaxed);
            abort.cancel_blocked_io();
            false
        } else {
            true
        }
    });
}

/// Execute one command with panic containment (QA-113): a panicking
/// handler becomes an error block for the issuer plus an error log,
/// instead of tearing down the client thread with no reply and no trace.
/// The tree lock is a parking_lot guard, so unwinding releases it — the
/// server keeps serving whatever survived the panic.
pub(super) fn dispatch_contained(
    command: crate::mux::command::MuxCommand,
    ctx: &Ctx<'_>,
    persist: Option<&PersistTx>,
    issuer: Option<&crate::mux::dispatch::Issuer<'_>>,
) -> String {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch_command(command, ctx, persist, issuer)
    })) {
        Ok(reply) => reply,
        Err(_) => {
            // Not the panic's message: it can quote pane content. The panic
            // hook has already recorded where it happened.
            log::error!("par-mux: command {} panicked", ctx.command_number);
            emit_block(ctx.command_number, "internal error", false)
        }
    }
}

/// Push one notification line to every connected client.
///
/// The lifecycle counterpart of [`broadcast_layout_change`]: a client that
/// did not issue the mutating command still learns about the window it
/// affected, which is what a push-driven sync layer consumes.
pub(crate) fn broadcast_notification(clients: &Clients, notification: &TmuxNotification) {
    // The plugin tier sees exactly what clients see, from the same
    // emitter — no-op unless a daemon loaded plugins (plugins.rs).
    crate::mux::plugins::dispatch_notification(notification);
    push_to_clients(clients, emit(notification));
}

/// Record the notification into the tree's replayable event ring, then
/// broadcast it — the seam every lifecycle notification producer calls
/// instead of [`broadcast_notification`]. Recording takes the tree lock
/// briefly and releases it BEFORE the broadcast takes the clients lock, so
/// the documented lock order (tree then clients) holds and no caller may
/// hold the tree lock here (every current caller already releases it before
/// broadcasting — the invariant the Registration doc cites).
pub(crate) fn record_and_broadcast(
    tree: &Arc<Mutex<MuxTree>>,
    clients: &Clients,
    notification: &TmuxNotification,
) {
    if crate::mux::events::wants(notification) {
        let line = emit(notification);
        if !line.is_empty() {
            tree.lock().events.record_line(line.trim_end_matches('\n'));
        }
    }
    broadcast_notification(clients, notification);
}

/// One server's record of its panes' output. The epoch is bumped once per
/// `%output` fan-out BEFORE the push, so the pane-stream seed's race check
/// can tell that a quiet pane stayed quiet (a bumped epoch means some pane
/// produced output, and the seed re-exports under the lock instead).
///
/// The cadence worker reads the same count to know that a pane produced
/// output ([`Self::note_output`]): the scrape tier reads the screen, so it
/// runs after output changes it.
pub(crate) struct OutputTally {
    /// The one pane each streaming mirror (`pane-info -M`) is sent the
    /// output of: the others' would fill its queue and get it evicted.
    /// Locked after the clients and tree locks.
    mirrors: Mutex<std::collections::HashMap<u64, PaneId>>,
    /// What seeded clients are owed. Locked after the clients and tree locks.
    tails: Mutex<SeedTails>,
    /// How many tails are owed, so the output path takes no lock at zero.
    owed: std::sync::atomic::AtomicUsize,
    epoch: std::sync::atomic::AtomicU64,
    /// Whether an output wake is already waiting for the cadence worker.
    woke: std::sync::atomic::AtomicBool,
    /// The clock an output wake goes to: the daemon's, or a test's own.
    clock: crate::mux::background::Clock,
}

impl OutputTally {
    /// A tally whose output wakes `clock`.
    pub(crate) fn on(clock: crate::mux::background::Clock) -> Self {
        Self {
            mirrors: Mutex::default(),
            tails: Mutex::default(),
            owed: std::sync::atomic::AtomicUsize::new(0),
            epoch: std::sync::atomic::AtomicU64::new(0),
            woke: std::sync::atomic::AtomicBool::new(false),
            clock,
        }
    }

    /// How many times `pane`'s output has been cut off from its clients.
    /// Read under the tree lock together with the seed's export.
    pub(super) fn breaks(&self, pane: PaneId) -> u64 {
        self.tails.lock().breaks.get(&pane).copied().unwrap_or(0)
    }

    /// Record what `client`'s seed of `pane`, taken at apply stamp `after`,
    /// does not show; an empty `tail` clears an earlier one. A break since the
    /// export (`breaks`) means the tail no longer leads the pane's output. The
    /// caller holds the clients lock across this and the seed's enqueue.
    pub(super) fn owe(
        &self,
        clients: &[ClientEntry],
        client: u64,
        pane: PaneId,
        breaks: u64,
        after: u64,
        tail: Vec<u8>,
    ) {
        let mut tails = self.tails.lock();
        tails
            .owed
            .retain(|(id, _), _| clients.iter().any(|entry| entry.0 == *id));
        if tail.is_empty()
            || tails.cut.contains(&pane)
            || tails.breaks.get(&pane).copied().unwrap_or(0) != breaks
        {
            tails.owed.remove(&(client, pane));
        } else {
            let tail = SeedTail { after, bytes: tail };
            tails.owed.insert((client, pane), tail);
        }
        self.owed
            .store(tails.owed.len(), std::sync::atomic::Ordering::Release);
    }

    /// From now `client` is sent `pane`'s output and no other's.
    pub(crate) fn show_only(&self, client: u64, pane: PaneId) {
        self.mirrors.lock().insert(client, pane);
    }

    /// [`Self::show_only`] for a client that is already a mirror.
    pub(super) fn move_mirror(&self, client: u64, pane: PaneId) {
        if let Some(own) = self.mirrors.lock().get_mut(&client) {
            *own = pane;
        }
    }

    /// Whether `client` is sent `pane`'s output.
    fn sends(&self, client: u64, pane: PaneId) -> bool {
        self.mirrors
            .lock()
            .get(&client)
            .is_none_or(|own| *own == pane)
    }

    /// `client` is gone: drop what it is owed.
    pub(super) fn forget_client(&self, client: u64) {
        self.mirrors.lock().remove(&client);
        let mut tails = self.tails.lock();
        tails.owed.retain(|(id, _), _| *id != client);
        self.owed
            .store(tails.owed.len(), std::sync::atomic::Ordering::Release);
    }

    /// The bytes to put before `client`'s chunk of `pane` stamped `stamp`. A
    /// chunk the seed covers takes nothing: the client may drop it.
    fn take_tail(&self, client: u64, pane: PaneId, stamp: u64) -> Option<Vec<u8>> {
        if self.owed.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return None;
        }
        let mut tails = self.tails.lock();
        if tails.owed.get(&(client, pane))?.after >= stamp {
            return None;
        }
        let tail = tails.owed.remove(&(client, pane));
        self.owed
            .store(tails.owed.len(), std::sync::atomic::Ordering::Release);
        tail.map(|tail| tail.bytes)
    }

    /// `pane`'s output stops reaching clients: what they are owed is stale,
    /// and nothing more is owed until [`Self::restore_output`]. Called under
    /// the tree lock, with the change it reports.
    pub(crate) fn cut_output(&self, pane: PaneId) {
        let mut tails = self.tails.lock();
        tails.cut.insert(pane);
        *tails.breaks.entry(pane).or_default() += 1;
        tails.owed.retain(|(_, id), _| *id != pane);
        self.owed
            .store(tails.owed.len(), std::sync::atomic::Ordering::Release);
    }

    /// `pane` forwards output again, possibly from a new terminal: a seed
    /// exported while it was cut is stale too.
    pub(crate) fn restore_output(&self, pane: PaneId) {
        let mut tails = self.tails.lock();
        if tails.cut.remove(&pane) {
            *tails.breaks.entry(pane).or_default() += 1;
        }
    }

    /// The epoch: how many output chunks the panes have produced.
    pub(crate) fn get(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Count one output chunk and wake the cadence worker for it. The
    /// first chunk after a scrape wakes; the chunks that follow before the
    /// worker scrapes only count, so a pane that floods costs one wake per
    /// scrape and not one per chunk.
    pub(crate) fn note_output(&self) {
        self.epoch
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        if !self.woke.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.clock.wake();
        }
    }

    /// The cadence worker is starting a scrape: the next chunk must be
    /// able to wake it again. Returns the epoch as of now, which is what
    /// that scrape covers.
    pub(crate) fn scraping(&self) -> u64 {
        self.woke.store(false, std::sync::atomic::Ordering::Release);
        self.get()
    }
}

impl Default for OutputTally {
    fn default() -> Self {
        Self::on(crate::mux::background::clock())
    }
}

#[derive(Default)]
struct SeedTails {
    owed: std::collections::HashMap<(u64, PaneId), SeedTail>,
    /// Per pane, only for panes whose output has been cut off.
    breaks: std::collections::HashMap<PaneId, u64>,
    /// Panes not forwarding output just now.
    cut: std::collections::HashSet<PaneId>,
}

struct SeedTail {
    after: u64,
    bytes: Vec<u8>,
}

/// cap: Bytes of an open synchronized update that a seed tail carries.
/// Escaped as `%output` this stays under half a client's queue budget.
const MAX_SEED_TAIL_UPDATE_BYTES: usize = 1024 * 1024;

/// cap: Raw bytes in one `%output` line that carries a seed tail.
/// The size of one PTY read.
const MAX_OUTPUT_LINE_DATA_BYTES: usize = 16 * 1024;

/// What a screen seed of `terminal` does not show and the pane's later
/// `%output` does not repeat: an unfinished escape sequence or character, and
/// an open synchronized update.
pub(super) fn seed_tail(terminal: &par_term_emu_core::terminal::Terminal) -> Vec<u8> {
    let update = terminal.synchronized_update_buffer();
    // An over-long update completes whatever preceded it, so sending the
    // unfinished bytes without it would put a stale opener on the client.
    if terminal.synchronized_updates() && update.len() > MAX_SEED_TAIL_UPDATE_BYTES {
        return Vec::new();
    }
    // What the sinks were not given is not theirs to complete.
    let mut tail = Vec::new();
    if !terminal.forward_withholds_sequence() {
        tail = terminal.unfinished_sequence();
        // A cut character was held before the update began buffering raw bytes.
        tail.extend_from_slice(terminal.unfinished_character());
    }
    if terminal.synchronized_updates() {
        tail.splice(..0, *b"\x1b[?2026h");
        tail.extend_from_slice(&par_term_emu_core::pty_session::strip_held_images(
            terminal, update,
        ));
    }
    tail
}

/// A server's [`OutputTally`], shared by its panes' sinks, its connections
/// and its cadence worker.
pub(crate) type OutputEpoch = std::sync::Arc<OutputTally>;

/// The per-pane output sink: PTY bytes become `%output` lines pushed to every
/// connected client as they are produced, and — when the chunk carries damage
/// (non-empty ranges, or the pane's damage generation advanced) — the adjacent
/// `%pane-damage` line rides the SAME fan-out write, so a consumer never sees
/// another pane's line between the pair (the adjacency contract,
/// docs/MUX.md "Notifications").
///
/// Shared by pane creation (`new-session`/`new-window`/`split-window` wiring)
/// and the restore path — a restored pane pushes output exactly like a
/// freshly created one.
pub(crate) fn pane_output_sink(
    clients: &Clients,
    pane_id: PaneId,
    epoch: &OutputEpoch,
) -> impl Fn(&[u8], u64, u64, &[(u32, u32)]) + Send + Sync + 'static {
    let sinks = Arc::clone(clients);
    let epoch = Arc::clone(epoch);
    // The last damage generation this sink forwarded. `u64::MAX` is the
    // never-forwarded sentinel: the first chunk always counts as advanced,
    // which keeps the chain conservative — a consumer that missed earlier
    // chunks sees a present generation and scans nothing stale.
    let last_generation = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    move |bytes: &[u8], generation: u64, stamp: u64, ranges: &[(u32, u32)]| {
        epoch.note_output();
        let last = last_generation.swap(generation, std::sync::atomic::Ordering::AcqRel);
        let advanced = generation != last;
        let pane = pane_id.to_string();
        let output = |data: Vec<u8>| {
            emit(&TmuxNotification::Output {
                pane_id: pane.clone(),
                // The chunk's apply stamp (card 01a205ba) — the client's replay
                // fence anchor: the reader bumps it AFTER applying the bytes,
                // while holding the terminal write guard, so a stamp at or
                // below the replay fence is already on the exported grid.
                generation: Some(stamp),
                data,
            })
        };
        // One push carries both lines: per-client queues and sockets see
        // the pair atomically, which is the adjacency contract.
        let damage = if !ranges.is_empty() || advanced {
            emit(&TmuxNotification::OutputDamage {
                pane_id: pane.clone(),
                generation,
                ranges: ranges.to_vec(),
            })
        } else {
            String::new()
        };
        // A header held back by the reader arrives at once, and can be longer
        // than a reader takes in one line.
        let lines = |data: &[u8]| -> String {
            if data.is_empty() {
                return output(Vec::new());
            }
            data.chunks(MAX_OUTPUT_LINE_DATA_BYTES)
                .map(|chunk| output(chunk.to_vec()))
                .collect()
        };
        let line = lines(bytes) + &damage;
        fan_out_each(
            &sinks,
            None,
            BroadcastKind::LivePaneOutput(&epoch, pane_id),
            line,
            |client| {
                let mut data = epoch.take_tail(client, pane_id, stamp)?;
                data.extend_from_slice(bytes);
                Some(lines(&data) + &damage)
            },
        );
    }
}

/// Wire every pane in `tree` to push its output to `clients` — the restore
/// path's counterpart of the dispatcher's spawn-and-wire. Restore is exempt
/// from carrying the sink in the spawn context (ARC-103): `persist` spawns
/// every pane before `clients` exists, and no client can connect before the
/// accept loop starts, so no audience exists for the early bytes. They
/// still land in the grid that clients seed from.
pub(super) fn wire_all_pane_outputs(
    tree: &Arc<Mutex<MuxTree>>,
    clients: &Clients,
    epoch: &OutputEpoch,
) {
    let pane_ids: Vec<PaneId> = {
        let guard = tree.lock();
        guard
            .sessions()
            .iter()
            .filter_map(|s| guard.session(*s))
            .flat_map(|s| s.windows.clone())
            .filter_map(|w| guard.window(w))
            .flat_map(|w| w.panes())
            .collect()
    };
    let mut guard = tree.lock();
    for pane_id in pane_ids {
        if let Some(pane) = guard.pane_mut(pane_id) {
            pane.on_output_sink(OutputSink(Arc::new(pane_output_sink(
                clients, pane_id, epoch,
            ))));
        }
    }
}

/// Push a `%layout-change` for `window_id` to every connected client.
///
/// tmux subscribers re-render their local pane grid from the wire layout
/// string; the visible-layout copy and raw flags mirror tmux's frame shape.
/// While a pane is zoomed (`resize-pane -Z`) the layout string stays the
/// true (untouched) tree — that is what makes unzoom restore exact — and
/// the zoom shows in the other two fields instead: the visible layout is
/// the zoomed pane alone at full extent, and the raw flags carry `Z`
/// (tmux's zoom flag).
/// Render the `%layout-change` line for `window_id` against `tree` — the
/// line-rendering half of [`broadcast_layout_change`], shared with ENH-037's
/// registration replay so the broadcast and replay forms cannot drift.
/// `None` when the window is gone.
pub(super) fn render_layout_change(tree: &MuxTree, window_id: WindowId) -> Option<String> {
    layout_change_notification(tree, window_id).map(|n| emit(&n))
}

/// The `%window-add` notification for `window_id` against `tree`, its
/// layout triple formatted exactly as [`broadcast_layout_change`] renders
/// a `%layout-change` (card 01a0ef3b) — shared by the dispatch spawn
/// sites and `window-add-replay` so the broadcast and replay forms cannot
/// drift. `None` when the window is gone.
pub(crate) fn window_add_notification(
    tree: &MuxTree,
    window_id: WindowId,
) -> Option<TmuxNotification> {
    let window = tree.window(window_id)?;
    let layout = window
        .layout
        .render(0, 0, window.cols as usize, window.rows as usize);
    let (visible_layout, raw_flags) = match window.zoomed {
        Some(pane) => (
            // The single-pane form render_node produces for a leaf.
            format!("0000,{}x{},0,0,{}", window.cols, window.rows, pane.0),
            "Z".to_string(),
        ),
        None => (layout.clone(), String::new()),
    };
    Some(TmuxNotification::WindowAdd {
        window_id: window_id.to_string(),
        window_layout: layout,
        window_visible_layout: visible_layout,
        window_raw_flags: raw_flags,
    })
}

/// The `%window-add` wire lines for every live window of `session`, in
/// window-id order — the replay form `window-add-replay` answers with.
/// Called under the tree lock; each line carries its trailing newline.
pub(crate) fn replay_window_add_lines(tree: &MuxTree, session: SessionId) -> Vec<String> {
    let Some(session) = tree.session(session) else {
        return Vec::new();
    };
    let mut windows: Vec<WindowId> = session.windows.clone();
    windows.sort_unstable();
    windows
        .into_iter()
        .filter_map(|id| window_add_notification(tree, id).map(|n| emit(&n)))
        .collect()
}

/// The `%layout-change` notification for `window_id` against `tree` —
/// the shared builder of the broadcast form and the issuer-only form a
/// non-owner size report answers with: the reporting client still needs
/// the geometry, but its report moved nothing, so nobody else is woken.
pub(crate) fn layout_change_notification(
    tree: &MuxTree,
    window_id: WindowId,
) -> Option<TmuxNotification> {
    let window = tree.window(window_id)?;
    let layout = window
        .layout
        .render(0, 0, window.cols as usize, window.rows as usize);
    let (visible_layout, raw_flags) = match window.zoomed {
        Some(pane) => (
            // The single-pane form render_node produces for a leaf.
            format!("0000,{}x{},0,0,{}", window.cols, window.rows, pane.0),
            "Z".to_string(),
        ),
        None => (layout.clone(), String::new()),
    };
    Some(TmuxNotification::LayoutChange {
        window_id: window_id.to_string(),
        window_layout: layout,
        window_visible_layout: visible_layout,
        window_raw_flags: raw_flags,
    })
}

/// Re-render `window_id`'s layout triple from the tree and push the
/// layout-change notification to every client; a window that no longer
/// renders produces no line. Called from the dispatch tail and the
/// dead-pane reaper — every path that can reshape a window.
pub(crate) fn broadcast_layout_change(
    tree: &Arc<Mutex<MuxTree>>,
    clients: &Clients,
    window_id: WindowId,
) {
    let notification = {
        let guard = tree.lock();
        layout_change_notification(&guard, window_id)
    };
    // Not `record_and_broadcast`: layout changes are not in the event ring.
    if let Some(notification) = notification {
        broadcast_notification(clients, &notification);
    }
}

/// The `%pane-exited` half of the held-state replay: one line per held
/// pane, sorted by id, each with its trailing newline. Shared by the
/// registration replay and the `pane-exited-replay` command (ENH-042).
/// Called under the tree lock.
pub(crate) fn replay_pane_exited_lines(tree: &MuxTree) -> Vec<String> {
    let mut exits: Vec<(PaneId, String)> = tree
        .panes
        .iter()
        .filter(|(_, pane)| pane.dead())
        .map(|(id, pane)| {
            let line = emit(&TmuxNotification::PaneExited {
                pane_id: id.to_string(),
                exit_code: pane.exit_code(),
            });
            (*id, line)
        })
        .collect();
    exits.sort_by_key(|(id, _)| *id);
    exits.into_iter().map(|(_, line)| line).collect()
}

/// ENH-037: the held state a client that registers now has missed — one
/// `%pane-exited` line per held pane and one `%layout-change` per zoomed
/// window, each sorted by id for deterministic tests. Called under the tree
/// lock; every line carries its trailing newline, ready for the client's
/// own queue ahead of its first command's reply.
pub(super) fn held_state_replay_lines(tree: &MuxTree) -> Vec<String> {
    let mut lines = replay_pane_exited_lines(tree);

    let mut zoomed: Vec<WindowId> = tree
        .sessions()
        .into_iter()
        .filter_map(|s| tree.session(s))
        .flat_map(|s| s.windows.iter().copied())
        .filter(|w| tree.window(*w).is_some_and(|win| win.zoomed.is_some()))
        .collect();
    zoomed.sort();
    for window_id in zoomed {
        lines.extend(render_layout_change(tree, window_id));
    }
    lines
}

/// Resolve a `-S`/`-E` capture range against a pane's composed buffer.
///
/// tmux anchors line `0` at the first line of the visible pane; negative
/// numbers are history lines counted back from there (`-1` is the line
/// directly above the screen) and positive numbers are screen lines below
/// the first. Both bounds are inclusive, offsets beyond the buffer clamp to
/// its edges, and a start past the end yields an empty capture. A `None`
/// bound keeps tmux's defaults — start at the first visible line, end at
/// the last — so `-S -3` alone captures three history lines plus the whole
/// screen.
///
/// History lines are `export_scrollback`'s grid rows while screen lines are
/// `content()`'s logical lines, so offsets count lines of the composed
/// text, not of the raw grid. `scrollback` arrives newest-first, as
/// `export_scrollback` emits it, and is reversed to chronological order
/// before composing with `screen`.
pub(crate) fn capture_range(
    scrollback: &str,
    screen: &str,
    start: Option<i64>,
    end: Option<i64>,
) -> String {
    let mut lines: Vec<&str> = Vec::new();
    if !scrollback.is_empty() {
        // export_scrollback emits newest-first (its loop walks the
        // logical indices backwards), so reverse to chronological before
        // composing with the screen — tmux offsets count oldest-first.
        let mut history: Vec<&str> = scrollback.trim_end_matches('\n').split('\n').collect();
        history.reverse();
        lines.extend(history);
    }
    let history = lines.len() as i64;
    if !screen.is_empty() {
        lines.extend(screen.split('\n'));
    }
    if lines.is_empty() {
        return String::new();
    }

    let screen_len = lines.len() as i64 - history;
    let resolve = |offset: Option<i64>, default: i64| -> usize {
        offset
            .unwrap_or(default)
            .saturating_add(history)
            .clamp(0, lines.len() as i64 - 1) as usize
    };
    let first = resolve(start, 0);
    let last = resolve(end, screen_len - 1);
    if first > last {
        return String::new();
    }
    lines[first..=last].join("\n")
}

#[cfg(test)]
mod aggregate_bound_tests {
    use super::*;

    /// Mirrors of other panes are not sent a line, and still count toward the
    /// aggregate bound.
    #[test]
    fn stalled_mirrors_of_other_panes_count_toward_the_aggregate_bound() {
        let clients: Clients = Arc::default();
        let epoch: OutputEpoch = Arc::default();
        let mut entries = Vec::new();
        for id in 1..=5u64 {
            let (tx, rx) = client_channel();
            // Each below the per-client budget, together above the aggregate.
            let depth = CLIENT_QUEUE_BYTES / 2 + if id == 3 { 4096 } else { 0 };
            let queued = Arc::new(AtomicUsize::new(depth));
            let evicted = Arc::new(AtomicBool::new(false));
            clients.lock().push((
                id,
                tx,
                Arc::clone(&queued),
                Arc::clone(&evicted),
                ConnectionAbort::none(),
                true,
            ));
            epoch.show_only(id, PaneId(id as u32));
            entries.push((rx, evicted));
        }
        pane_output_sink(&clients, PaneId(1), &epoch)(b"a", 1, 2, &[]);
        let evicted: Vec<bool> = entries
            .iter()
            .map(|(_, evicted)| evicted.load(Ordering::Relaxed))
            .collect();
        assert_eq!(evicted, [false, false, true, false, false]);
        assert!(!entries[0].0.is_empty(), "the pane's own mirror is sent it");
        assert!(entries[1].0.is_empty(), "a mirror of another pane is not");
    }
}

#[cfg(test)]
mod seed_tail_tests {
    #[test]
    fn a_held_update_repeats_no_image_to_a_pane_with_graphics_off() {
        let mut term = par_term_emu_core::terminal::Terminal::new(20, 5);
        term.process(b"\x1b[?2026ha\x1bPq#0;2;100;0;0#0!6~\x1b\\b");
        assert!(super::seed_tail(&term)
            .windows(2)
            .any(|part| part == b"\x1bP"));
        term.set_graphics_enabled(false);
        assert_eq!(super::seed_tail(&term), b"\x1b[?2026hab");
    }

    /// Graphics came back while an image the sinks are not given was open.
    #[test]
    fn a_seed_repeats_nothing_of_an_image_still_withheld() {
        let mut session = par_term_emu_core::pty_session::PtySession::new(20, 5, 100);
        session.set_output_callback(std::sync::Arc::new(|_: &[u8]| {}));
        session.set_strip_undisplayed_images(true);
        session.with_terminal_mut(|term| term.set_graphics_enabled(false));
        session
            .output_injector()
            .inject(b"\x1b[?2026ha\x1bPq#0;2;100;0;0");
        session.with_terminal_mut(|term| term.set_graphics_enabled(true));
        let terminal = session.terminal();
        assert_eq!(super::seed_tail(&terminal.read()), b"\x1b[?2026ha");
    }

    /// Graphics went off while an image the sinks were given was open.
    #[test]
    fn a_seed_keeps_the_start_of_an_image_the_sinks_were_given() {
        const OPEN: &[u8] = b"\x1b[?2026ha\x1bPq#0;2;100;0;0";
        let mut session = par_term_emu_core::pty_session::PtySession::new(20, 5, 100);
        session.set_output_callback(std::sync::Arc::new(|_: &[u8]| {}));
        session.set_strip_undisplayed_images(true);
        session.output_injector().inject(OPEN);
        session.with_terminal_mut(|term| term.set_graphics_enabled(false));
        let terminal = session.terminal();
        assert_eq!(super::seed_tail(&terminal.read()), OPEN);
    }

    /// The opener was parsed before the update; its parts are held in it.
    #[test]
    fn a_seed_repeats_no_part_of_an_image_opened_before_the_update() {
        let mut term = par_term_emu_core::terminal::Terminal::new(20, 5);
        term.set_graphics_enabled(false);
        term.process(b"\x1b]1337;MultipartFile=inline=1\x07");
        term.process(b"\x1b[?2026ha\x1b]1337;FilePart=iVBORw0K\x07\x1b]1337;FileEnd\x07b");
        assert_eq!(super::seed_tail(&term), b"\x1b[?2026hab");
        // Opened while graphics were on: the same once they are off.
        let mut term = par_term_emu_core::terminal::Terminal::new(20, 5);
        term.process(b"\x1b]1337;MultipartFile=inline=1\x07");
        const HELD: &[u8] = b"\x1b[?2026ha\x1b]1337;FilePart=iVBORw0K\x07b";
        term.process(HELD);
        assert_eq!(super::seed_tail(&term), HELD);
        term.set_graphics_enabled(false);
        assert_eq!(super::seed_tail(&term), b"\x1b[?2026hab");
    }

    #[test]
    fn a_seed_keeps_the_parts_of_a_download_opened_before_the_update() {
        const HELD: &[u8] = b"\x1b[?2026ha\x1b]1337;FilePart=aGk=\x07\x1b]1337;FileEnd\x07b";
        let mut term = par_term_emu_core::terminal::Terminal::new(20, 5);
        term.set_graphics_enabled(false);
        term.process(b"\x1b]1337;MultipartFile=name=YQ==\x07");
        term.process(HELD);
        assert_eq!(super::seed_tail(&term), HELD);
    }

    #[test]
    fn a_seed_repeats_no_image_opened_inside_the_update() {
        const IMAGES: &[&[u8]] = &[
            b"\x1b]1337;File=inline=1:iVBORw0K\x07",
            b"\x1b]1337;MultipartFile=inline=1\x07\x1b]1337;FilePart=iVBORw0K\x07\x1b]1337;FileEnd\x07",
            b"\x1b_Ga=T,f=24,s=1,v=1;/wAA\x1b\\",
            // The first chunk came before the update, so the viewer missed it.
            b"\x1b_Gm=0;/wAA\x1b\\",
            b"\x1bPq#0;2;100;0;0#0!6~\x1b\\",
        ];
        for image in IMAGES {
            let mut term = par_term_emu_core::terminal::Terminal::new(20, 5);
            term.process(b"\x1b_Ga=T,f=24,s=1,v=2,m=1;/wAA\x1b\\");
            term.process(&[&b"\x1b[?2026ha"[..], image, b"b"].concat());
            let kept = super::seed_tail(&term);
            assert_eq!(kept, [&b"\x1b[?2026ha"[..], image, b"b"].concat());
            term.set_graphics_enabled(false);
            assert_eq!(super::seed_tail(&term), b"\x1b[?2026hab", "{image:?}");
        }
    }
}
