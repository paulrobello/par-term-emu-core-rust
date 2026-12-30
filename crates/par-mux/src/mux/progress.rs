//! Agent progress a pane shows without a PTY byte or a hook report — the
//! liveness signal for headless workers. A `claude -p` pane writes nothing
//! to its terminal until it finishes, so the roster's activity clock (pane
//! output, hook reports) stood still for its whole run and every worker
//! past five minutes read `stalled=1`. This tick watches what such a pane
//! still gives off: its session transcript growing, and its process tree
//! burning CPU. Either is activity for `last_activity_at` and the `stalled`
//! derivation, and the agent's own argv marks the pane print-mode.
//!
//! Cadence and cost: the daemon's cadence loop runs this every
//! [`PROGRESS_INTERVAL`] while a claimed pane is running, and keeps no
//! interval otherwise, because it reads the OS process table (the `sysctl`
//! snapshot the scrape pass takes) plus one sysinfo pass over each claimed
//! pane's process tree — all off the tree lock, the discipline every
//! process-table read here keeps. The
//! first observation of each signal is a baseline, never progress.

use crate::mux::foreground::ProcessTable;
use crate::mux::ids::PaneId;
use crate::mux::pane::now_epoch_ms;
use crate::mux::tree::MuxTree;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The transcript-growth source: one `progress=` value on the roster.
pub(crate) const TRANSCRIPT: &str = "transcript";

/// The process-CPU source: the other `progress=` value on the roster.
pub(crate) const PROCESS: &str = "process";

/// The in-flight-model-request source: the third `progress=` value. A
/// request entry open at the transcript's tail, with the agent's process
/// tree alive, means the turn is waiting on the model — the one long
/// silence the transcript and CPU signals cannot see (card 01a2496d, the
/// measured 355-second turn).
pub(crate) const REQUEST: &str = "request";

/// How often the cadence loop samples progress.
pub(crate) const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// CPU milliseconds a pane's process tree must burn between two samples to
/// count as progress. An idle agent still ticks over — measured
/// 2026-12-05 at 10 ms/s for a print-mode worker waiting on its model and
/// 30 ms/s for an interactive claude sitting at its prompt — so the tree's
/// total is compared against the previous sample under a bar those idle
/// rates stay below (50 and 150 ms per interval), while a tool that runs
/// (a build, a test suite) crosses it many times over.
pub(crate) const CPU_PROGRESS_MS: u64 = 250;

/// A transcript file as last observed: modification time and length.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TranscriptStamp {
    modified_ms: u64,
    len: u64,
}

/// What the daemon has observed of a pane's agent beyond output and
/// reports. Ephemeral, never persisted; cleared with the claim.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AgentProgress {
    /// Epoch ms of the last observed progress (0 = none).
    pub(crate) last_progress_at: u64,
    /// Which signal advanced last: [`TRANSCRIPT`] or [`PROCESS`].
    pub(crate) source: Option<&'static str>,
    /// The transcript's last observation — what the next sample compares
    /// against.
    transcript: Option<TranscriptStamp>,
    /// The process tree's cumulative CPU ms at the last sample.
    cpu_ms: Option<u64>,
    /// The agent was started with a print flag. `None` until its argv was
    /// read: never on Windows, where there is no process table.
    pub(crate) print_mode: Option<bool>,
    /// The transcript's tail last showed an open `api-request` entry (the
    /// agent waiting on its model). Fail-closed: an unreadable or
    /// marker-less tail is `false`.
    in_flight: bool,
}

impl AgentProgress {
    /// The pane's agent runs headless, as far as the daemon has observed.
    pub(crate) fn print_mode(&self) -> bool {
        self.print_mode == Some(true)
    }

    /// Fold one tick's sample in, stamping `now_ms` on whatever advanced.
    /// The first observation of a signal only records its baseline.
    pub(crate) fn observe(&mut self, sample: ProgressSample, now_ms: u64) {
        if let Some(print) = sample.print_mode {
            self.print_mode = Some(print);
        }
        if let Some(stamp) = sample.transcript {
            if self.transcript.is_some_and(|prior| prior != stamp) {
                self.advance(now_ms, TRANSCRIPT);
            }
            self.transcript = Some(stamp);
        }
        if let Some(total) = sample.cpu_ms {
            let prior = self.cpu_ms.unwrap_or(total);
            if total.saturating_sub(prior) >= CPU_PROGRESS_MS {
                self.advance(now_ms, PROCESS);
            }
            self.cpu_ms = Some(total);
        }
        // An open request at the transcript's tail, with the agent's
        // process tree readable this tick, holds the stall off: the turn
        // is waiting on the model. A state, not a delta — the first tick
        // that sees it stamps, no baseline first. Fail-closed: without a
        // readable tree (Windows) the hold never applies.
        if let Some(open) = sample.in_flight {
            self.in_flight = open;
            if open && sample.cpu_ms.is_some() {
                self.advance(now_ms, REQUEST);
            }
        }
    }

    /// Stamp `now_ms` as progress from `source`.
    fn advance(&mut self, now_ms: u64, source: &'static str) {
        self.last_progress_at = now_ms;
        self.source = Some(source);
    }
}

/// One pane's signals as a single tick measured them. `None` means the
/// signal could not be read this tick; the stored baseline then stays, so
/// a file that turns unreadable and back is still compared against what it
/// was.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ProgressSample {
    pub(crate) print_mode: Option<bool>,
    pub(crate) transcript: Option<TranscriptStamp>,
    pub(crate) cpu_ms: Option<u64>,
    /// The transcript tail's in-flight-request state (`None` when the
    /// pane has no transcript path at all).
    pub(crate) in_flight: Option<bool>,
}

/// One claimed, running pane as the tick probes it.
struct Probe {
    pane: PaneId,
    agent: String,
    /// The pane's direct child: the root of the process tree sampled.
    root: Option<u32>,
    /// The pid the claim stamped, when it did — the agent's own process.
    prefer: Option<i32>,
    transcript: Option<PathBuf>,
}

/// Whether an agent's argv puts it in headless print mode — today Claude's
/// `-p`/`--print`. A flag counts only before a `--` separator: the prompt
/// rides as one argv element after the options (a prompt mentioning `-p`
/// is one token, never the flag), and a prompt that is exactly `-p` can
/// only follow `--`.
pub(crate) fn print_mode_argv(agent: &str, argv: &[String]) -> bool {
    agent == "claude"
        && argv
            .iter()
            .skip(1)
            .take_while(|arg| arg.as_str() != "--")
            .any(|arg| arg == "-p" || arg == "--print" || arg.starts_with("--print="))
}

/// A transcript file's current stamp, or `None` when it cannot be stat'ed
/// or is not a regular file.
fn transcript_stamp(path: &Path) -> Option<TranscriptStamp> {
    let metadata = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    // A modification time before the epoch reads as "unchanged forever"
    // rather than wrapping.
    let modified_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(u64::MAX, |since| since.as_millis() as u64);
    Some(TranscriptStamp {
        modified_ms,
        len: metadata.len(),
    })
}

/// How many tail bytes of a transcript the in-flight reader examines: the
/// last request/reply pair lives in the last few lines; 64 KiB covers a
/// generously-line-wrapped one.
const IN_FLIGHT_TAIL_BYTES: u64 = 64 * 1024;

/// Open a reported transcript path for reading, a regular file only. The
/// path is the agent's word, and a blocking open of a FIFO never returns:
/// this runs on the cadence worker, which also reaps.
fn open_transcript(path: &Path) -> Option<(std::fs::File, u64)> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok().filter(|m| m.is_file())?;
    Some((file, metadata.len()))
}

/// Whether the transcript's last request-or-reply entry is an open
/// request — the agent waiting on its model. Claude Code writes an
/// `api-request` entry when a turn's request starts and `assistant`
/// entries when a response lands, and metadata between the two (measured
/// 2026-12-07: `last-prompt`, `session-owner`, `atis-latch`,
/// `api-request-route`), so the LAST entry of either kind decides.
/// Fail-closed, per the card's constraint: an unreadable file, a
/// truncated or garbled line, a marker-less tail — all read as NOT in
/// flight, and an unknown entry type is never evidence of anything.
fn transcript_request_in_flight(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Some((mut file, len)) = open_transcript(path) else {
        return false;
    };
    if len == 0
        || file
            .seek(SeekFrom::Start(len.saturating_sub(IN_FLIGHT_TAIL_BYTES)))
            .is_err()
    {
        return false;
    }
    let mut buf = Vec::new();
    // Bounded: the file can grow while it is read.
    if file
        .take(IN_FLIGHT_TAIL_BYTES)
        .read_to_end(&mut buf)
        .is_err()
    {
        return false;
    }
    // None = no marker seen yet; Some(false) = open request;
    // Some(true) = a reply landed.
    let mut last_marker: Option<bool> = None;
    for line in buf.split(|byte| *byte == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        match value.get("type").and_then(|kind| kind.as_str()) {
            Some("api-request") => last_marker = Some(false),
            Some("assistant") => last_marker = Some(true),
            _ => {}
        }
    }
    last_marker == Some(false)
}

/// Measure one pane against `table` and the CPU clock `cpu` (cumulative
/// CPU ms per pid). No locks: everything here reads the OS or the file
/// system.
fn measure(
    probe: &Probe,
    table: Option<&ProcessTable>,
    cpu: &dyn Fn(u32) -> Option<u64>,
) -> ProgressSample {
    let (print_mode, cpu_ms) = match (table, probe.root) {
        (Some(table), Some(root)) => (
            table
                .agent_argv(root, &probe.agent, probe.prefer)
                .map(|argv| print_mode_argv(&probe.agent, &argv)),
            table.descendants(root).map(|tree| {
                tree.iter()
                    .filter_map(|&pid| cpu(pid as u32))
                    .fold(0u64, u64::saturating_add)
            }),
        ),
        _ => (None, None),
    };
    ProgressSample {
        print_mode,
        transcript: probe.transcript.as_deref().and_then(transcript_stamp),
        cpu_ms,
        in_flight: probe
            .transcript
            .as_deref()
            .map(transcript_request_in_flight),
    }
}

/// The claimed, running panes and what each probe reads.
fn collect(tree: &Mutex<MuxTree>) -> Vec<Probe> {
    crate::mux::tree::with_tree(tree, |guard| {
        guard
            .sessions()
            .iter()
            .filter_map(|session| guard.session(*session))
            .flat_map(|session| session.windows.clone())
            .filter_map(|window| guard.window(window))
            .flat_map(|window| window.panes())
            .filter_map(|pane_id| {
                let pane = guard.pane(pane_id)?;
                if !pane.is_running() {
                    return None;
                }
                let claim = pane.agent_claim()?;
                Some(Probe {
                    pane: pane_id,
                    agent: claim.agent,
                    root: pane.child_pid(),
                    prefer: claim.agent_pid,
                    transcript: claim.session_path.map(PathBuf::from),
                })
            })
            .collect()
    })
}

/// Write one tick's samples back.
fn apply(tree: &Arc<Mutex<MuxTree>>, measured: Vec<(PaneId, ProgressSample)>) {
    let now = now_epoch_ms();
    crate::mux::tree::with_tree_mut(tree, |guard| {
        for (pane_id, sample) in measured {
            if let Some(pane) = guard.pane_mut(pane_id) {
                pane.apply_progress(sample, now);
            }
        }
    });
}

/// Whether any claimed pane is running, and so whether [`progress_tick`]
/// has anything to sample. The cadence worker keeps its progress deadline
/// only while this holds: a daemon whose panes carry no claim never wakes
/// for progress.
pub(crate) fn tracks_any(tree: &Arc<Mutex<MuxTree>>) -> bool {
    !collect(tree).is_empty()
}

/// One progress tick over the real process table and sysinfo's CPU clock.
/// Reads nothing when no claimed pane is running.
pub(crate) fn progress_tick(tree: &Arc<Mutex<MuxTree>>) {
    let probes = collect(tree);
    if probes.is_empty() {
        return;
    }
    // The process table reads the whole OS process list: off the lock.
    let table = ProcessTable::snapshot();
    let mut system = sysinfo::System::new().ok();
    if let (Some(system), Some(table)) = (&mut system, table.as_ref()) {
        let pids: Vec<sysinfo::Pid> = probes
            .iter()
            .filter_map(|probe| probe.root)
            .filter_map(|root| table.descendants(root))
            .flatten()
            .map(|pid| sysinfo::Pid::from_u32(pid as u32))
            .collect();
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&pids),
            true,
            sysinfo::ProcessRefreshKind::nothing().with_cpu(),
        );
    }
    let cpu = |pid: u32| {
        system
            .as_ref()
            .and_then(|system| system.process(sysinfo::Pid::from_u32(pid)))
            .map(|process| process.accumulated_cpu_time())
    };
    let measured = probes
        .iter()
        .map(|probe| (probe.pane, measure(probe, table.as_ref(), &cpu)))
        .collect();
    apply(tree, measured);
}

/// The tick with the process table and the CPU clock injected — the test
/// seam; [`progress_tick`] reads the real ones. Unix-only like the
/// dispatch tests that inject it, so the Windows cross-target check (which
/// compiles the test cfg with `-D warnings`) sees no orphan.
#[cfg(all(test, unix))]
pub(crate) fn progress_tick_with(
    tree: &Arc<Mutex<MuxTree>>,
    table: Option<&ProcessTable>,
    cpu: &dyn Fn(u32) -> Option<u64>,
) {
    let probes = collect(tree);
    let measured = probes
        .iter()
        .map(|probe| (probe.pane, measure(probe, table, cpu)))
        .collect();
    apply(tree, measured);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn transcript(modified_ms: u64, len: u64) -> ProgressSample {
        ProgressSample {
            transcript: Some(TranscriptStamp { modified_ms, len }),
            ..ProgressSample::default()
        }
    }

    fn cpu(cpu_ms: u64) -> ProgressSample {
        ProgressSample {
            cpu_ms: Some(cpu_ms),
            ..ProgressSample::default()
        }
    }

    fn in_flight(open: bool) -> ProgressSample {
        ProgressSample {
            in_flight: Some(open),
            cpu_ms: Some(1_000),
            ..ProgressSample::default()
        }
    }

    /// Claude's print flags mark the pane wherever they sit among the
    /// options, behind an interpreter, or with an attached value.
    #[test]
    fn claudes_print_flags_mark_print_mode() {
        for args in [
            argv(&["claude", "-p", "do it"]),
            argv(&["claude", "-p"]),
            argv(&["claude", "--print", "do it"]),
            argv(&["/usr/local/bin/claude", "--model", "x", "-p", "do it"]),
            argv(&[
                "node",
                "/x/claude-cli/cli.js",
                "--print=stream-json",
                "do it",
            ]),
        ] {
            assert!(print_mode_argv("claude", &args), "{args:?}");
        }
    }

    /// The prompt is data: one argv element that mentions `-p` is not the
    /// flag, a bare `-p` behind `--` is the prompt, and no other agent has
    /// a print mode yet.
    #[test]
    fn prompt_text_and_other_agents_never_mark_print_mode() {
        for (agent, args) in [
            ("claude", argv(&["claude", "fix -p now"])),
            ("claude", argv(&["claude", "--", "-p"])),
            ("claude", argv(&["claude", "--resume", "sess-1"])),
            ("claude", argv(&["claude"])),
            ("codex", argv(&["codex", "exec", "-p"])),
            ("pi", argv(&["pi", "-p"])),
        ] {
            assert!(!print_mode_argv(agent, &args), "{agent} {args:?}");
        }
    }

    /// A growing transcript is progress; the same transcript twice is not;
    /// a stamp that cannot be read leaves the baseline alone.
    #[test]
    fn a_growing_transcript_counts_once_per_change() {
        let mut progress = AgentProgress::default();
        progress.observe(transcript(1_000, 10), 10_000);
        assert_eq!(progress.last_progress_at, 0, "the first look is a baseline");
        progress.observe(transcript(1_000, 10), 20_000);
        assert_eq!(progress.last_progress_at, 0, "unchanged is not progress");
        progress.observe(transcript(1_500, 20), 30_000);
        assert_eq!(
            (progress.last_progress_at, progress.source),
            (30_000, Some(TRANSCRIPT))
        );
        progress.observe(ProgressSample::default(), 40_000);
        assert_eq!(
            progress.transcript,
            Some(TranscriptStamp {
                modified_ms: 1_500,
                len: 20
            }),
            "an unreadable transcript keeps the baseline"
        );
    }

    /// The process bar: an idle tick-over stays under it, a running tool
    /// crosses it, and each sample compares against the one before.
    #[test]
    fn process_cpu_counts_only_past_the_bar() {
        let mut progress = AgentProgress::default();
        progress.observe(cpu(1_000), 10_000);
        assert_eq!(
            progress.last_progress_at, 0,
            "the first sample is a baseline"
        );
        // Idle tick-over, sample after sample: each stays under the bar
        // even though the total creeps up.
        progress.observe(cpu(1_000 + CPU_PROGRESS_MS - 1), 20_000);
        progress.observe(cpu(1_000 + 2 * CPU_PROGRESS_MS - 2), 25_000);
        assert_eq!(progress.last_progress_at, 0, "under the bar is idle");
        // One interval past the bar since the sample before it.
        progress.observe(cpu(1_000 + 3 * CPU_PROGRESS_MS - 2), 30_000);
        assert_eq!(
            (progress.last_progress_at, progress.source),
            (30_000, Some(PROCESS))
        );
        // A tool exiting drops the total: no progress, and the next
        // comparison starts from the lower sample.
        progress.observe(cpu(600), 40_000);
        assert_eq!(progress.last_progress_at, 30_000);
        progress.observe(cpu(600 + CPU_PROGRESS_MS - 1), 45_000);
        assert_eq!(progress.last_progress_at, 30_000);
        progress.observe(cpu(600 + 2 * CPU_PROGRESS_MS - 1), 50_000);
        assert_eq!(progress.last_progress_at, 50_000, "the next tool counts");
    }

    /// The print marker follows each readable argv and is left alone when
    /// the argv could not be read.
    #[test]
    fn the_print_marker_follows_the_last_readable_argv() {
        let print = ProgressSample {
            print_mode: Some(true),
            ..ProgressSample::default()
        };
        let interactive = ProgressSample {
            print_mode: Some(false),
            ..ProgressSample::default()
        };
        let mut progress = AgentProgress::default();
        assert!(!progress.print_mode(), "unobserved is not print-mode");
        progress.observe(print, 10_000);
        assert!(progress.print_mode());
        progress.observe(ProgressSample::default(), 20_000);
        assert!(progress.print_mode(), "an unreadable argv keeps the marker");
        progress.observe(interactive, 30_000);
        assert!(
            !progress.print_mode(),
            "a readable interactive argv clears it"
        );
    }

    /// The O1 hold (card 01a2496d): an open request with a readable
    /// process tree stamps progress every tick — no baseline first, it is
    /// a state — and a reply, a garbled tail, or a dead tree ends it.
    #[test]
    fn an_open_model_request_holds_the_stall_off() {
        let mut progress = AgentProgress::default();
        // An open request on the very first tick stamps at once: a state,
        // not a delta.
        progress.observe(in_flight(true), 10_000);
        assert_eq!(
            (progress.last_progress_at, progress.source),
            (10_000, Some(REQUEST)),
            "an open request is activity on first sight"
        );
        // Every tick while it stays open re-stamps: the clock never
        // stales mid-turn.
        progress.observe(in_flight(true), 20_000);
        assert_eq!(progress.last_progress_at, 20_000);
        // The reply lands: the hold ends and the clock stales again.
        progress.observe(in_flight(false), 30_000);
        assert_eq!(progress.last_progress_at, 20_000);
        // A new request opens: the hold applies again.
        progress.observe(in_flight(true), 40_000);
        assert_eq!(
            (progress.last_progress_at, progress.source),
            (40_000, Some(REQUEST))
        );
    }

    /// The hold needs a live process tree: without a readable CPU sample
    /// (Windows, or the tree died) an open request is no activity.
    #[test]
    fn the_request_hold_needs_a_live_process_tree() {
        let mut progress = AgentProgress::default();
        let sample = ProgressSample {
            in_flight: Some(true),
            cpu_ms: None,
            ..ProgressSample::default()
        };
        progress.observe(sample, 10_000);
        assert_eq!(
            progress.last_progress_at, 0,
            "an open request without a readable tree is no activity"
        );
    }

    /// The tail reader's shapes, against tempfiles: an open request (even
    /// with metadata entries after it — the live shape), a reply, no
    /// markers, garbage, and an absent file.
    #[test]
    fn the_tail_reader_discriminates_request_from_reply() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        assert!(
            !transcript_request_in_flight(&path),
            "an absent file is not in flight"
        );
        for (body, open) in [
            (
                "{\"type\":\"user\"}\n{\"type\":\"api-request\"}\n",
                true,
            ),
            (
                // The live shape: metadata lands after the request.
                "{\"type\":\"api-request\"}\n{\"type\":\"last-prompt\"}\n{\"type\":\"atis-latch\"}\n",
                true,
            ),
            (
                "{\"type\":\"api-request\"}\n{\"type\":\"assistant\"}\n",
                false,
            ),
            ("not json at all\n", false),
            ("", false),
        ] {
            std::fs::write(&path, body).expect("seed");
            assert_eq!(
                transcript_request_in_flight(&path),
                open,
                "tail {body:?}"
            );
        }
    }

    /// The transcript stamp carries the modification time and the length,
    /// and an unreadable path is no stamp at all.
    /// r5-daemon-01: nothing ever writes to this FIFO, so a blocking open
    /// of it never returns.
    #[cfg(unix)]
    #[test]
    fn a_fifo_transcript_neither_blocks_nor_counts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fifo");
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: `name` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let read = (transcript_request_in_flight(&path), transcript_stamp(&path));
            let _ = tx.send((read.0, read.1.is_some()));
        });
        let read = rx
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("the FIFO was opened without blocking");
        assert_eq!(read, (false, false));
    }

    #[test]
    fn the_transcript_stamp_reads_mtime_and_length() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        assert_eq!(transcript_stamp(&path), None, "absent is unreadable");
        std::fs::write(&path, b"one\n").expect("seed");
        let first = transcript_stamp(&path).expect("statted");
        assert_eq!(first.len, 4);
        assert!(
            first.modified_ms > 1_500_000_000_000,
            "epoch ms: {}",
            first.modified_ms
        );
        std::fs::write(&path, b"one\ntwo\n").expect("grow");
        assert_ne!(
            transcript_stamp(&path),
            Some(first),
            "growth changes the stamp"
        );
    }
}
