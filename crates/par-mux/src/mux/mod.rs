//! Terminal multiplexer server.
//!
//! Owns PTYs and a session/window/pane tree, and speaks tmux control-mode
//! protocol over a local Unix socket so that control-mode clients — including
//! `par-term-tmux` — can attach to it in place of tmux.
//!
//! This module is the *emitter* side of the format that [`par_term_emu_core::tmux_control`]
//! parses. That parser is the format reference and the conformance oracle for
//! everything here; see `par-mux.md`.

// ARC-008: the agent-integration cluster's files live grouped under
// `agent/`; the `#[path]` declarations keep every published module path
// (`crate::mux::plugins`, …) and every nextest full test name identical —
// the nextest profile filters exact names.
#[path = "agent/agent_resume.rs"]
pub mod agent_resume;
pub mod allocator;
#[cfg(feature = "attach")]
pub mod attach;
/// The daemon's background alarm clock: what its idle workers park on.
pub(crate) mod background;
pub mod client;
pub mod command;
pub mod config;
#[path = "agent/discovery.rs"]
pub mod discovery;
#[path = "agent/doctor.rs"]
pub mod doctor;
pub mod emit;
pub(crate) mod dir_check;
pub mod events;
pub(crate) mod fd_reserve;
#[path = "agent/foreground.rs"]
pub(crate) mod foreground;
pub use foreground::started_at_a_shell;
#[path = "agent/git_status.rs"]
pub(crate) mod git_status;
pub mod handshake;
pub mod hooks;
#[path = "agent/host_probe.rs"]
pub(crate) mod host_probe;
pub(crate) mod host_reset;
pub(crate) mod host_stream;
pub mod ids;
// The installers back the binary's one-shot flags only (ARC-143, the
// ARC-106 binary-only rule).
#[cfg(feature = "mux-bin")]
pub mod integrations;
pub mod ipc;
pub mod json_strict;
pub mod layout;
#[cfg(feature = "mux-bin")]
#[path = "agent/machine_config.rs"]
pub mod machine_config;
pub mod metrics;
pub mod pane;
pub mod pane_stream;
pub mod persist;
/// Saved-machine profiles and the ssh relay command (mux-bin: the CLI's
/// machine subcommands and --machine relay read it; toml_edit rides mux-bin).
#[path = "agent/plugins.rs"]
pub mod plugins;
pub mod popup;
pub(crate) mod process_cpu;
pub(crate) mod progress;
pub mod scrape;
pub mod server;
#[cfg(all(target_os = "linux", feature = "shutdown-inhibit"))]
pub mod shutdown_inhibit;
#[cfg(feature = "mux-bin")]
pub mod skill_installer;
pub mod subprocess;
#[cfg(all(test, unix))]
pub(crate) mod test_log;
#[cfg(test)]
pub(crate) mod test_wait;
pub mod theme;
#[cfg(feature = "mux-bin")]
pub(crate) mod toml_comments;
pub mod tree;
/// The self-update tier (mux-bin: clap's Channel rides it).
#[cfg(feature = "mux-bin")]
pub mod update;
pub mod uploads;
#[path = "agent/win_resume.rs"]
pub mod win_resume;
#[path = "agent/worktree.rs"]
pub(crate) mod worktree;

/// Per-command dispatch — private, reached only through `server` (the
/// socket loop) and its line-level test shims.
mod dispatch;

pub use client::{MuxClient, Reply};
pub use command::{parse_command, MuxCommand};
/// Re-exported because [`MuxClient::notifications`] hands embedders a
/// `&crossbeam_channel::Receiver` (card 01a19d78): draining it must not
/// require declaring crossbeam-channel in the embedder's own manifest.
pub use crossbeam_channel;
pub use emit::{emit, emit_block, emit_block_flags, escape_output};
pub use ids::{
    AnyTarget, IdAllocator, PaneId, ParseIdError, SessionId, Target, WindowId, WorkspaceId,
};
pub use ipc::{
    accept_connection, bind_local_listener, connect_local_stream, default_socket_path,
    prepare_socket_path, resolve_socket_path, LocalListener, LocalStream,
};
pub use layout::{LayoutTree, NoSuchLeaf, PaneGeometry, SplitDirection};
pub use pane::{MuxError, MuxPane, PaneFactory, ShellPaneFactory};
pub use persist::{PersistError, PersistState, FORMAT_VERSION};
pub use scrape::{scrape_tick, ScrapeEngine};
pub use server::MuxServer;
pub use tree::{MuxSession, MuxTree, MuxWindow, MuxWorkspace, WorktreeLink};

/// `s` without its control characters (C0, DEL, C1 — `char::is_control`)
/// and without the bidi/invisible format characters
/// (`is_spoofing_format_char`). User-supplied names and titles are
/// echoed into the status row and `par-mux -c` stdout verbatim, so an
/// embedded ESC or BEL would reach the viewer's terminal as a live
/// sequence (SEC-209), and a bidi override reorders everything after it
/// (PM-027: `safe\u{202E}txt.exe` reads as `exe.txt.fats`). Borrowed
/// when `s` is already clean.
pub fn strip_controls(s: &str) -> std::borrow::Cow<'_, str> {
    if s.chars()
        .any(|c| char::is_control(c) || is_spoofing_format_char(c))
    {
        std::borrow::Cow::Owned(
            s.chars()
                .filter(|c| !char::is_control(*c) && !is_spoofing_format_char(*c))
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// [`strip_controls`] for a multi-line message bound for a terminal: line
/// breaks and tabs stay, every other control and spoofing character goes.
pub fn strip_controls_keeping_lines(s: &str) -> String {
    s.chars()
        .filter(|c| {
            matches!(c, '\n' | '\t') || (!char::is_control(*c) && !is_spoofing_format_char(*c))
        })
        .collect()
}

/// Invisible format characters that reorder or hide text: the bidi
/// embeddings/overrides (U+202A–U+202E), isolates (U+2066–U+2069),
/// marks (U+200E, U+200F, U+061C), U+200B ZERO WIDTH SPACE and U+FEFF
/// BOM. A pane can put them in a title or agent label so chrome reads
/// as another pane (SEC-212). ZWJ/ZWNJ (U+200D/U+200C) are NOT here:
/// emoji sequences and Persian/Indic text need them.
pub(crate) fn is_spoofing_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{061C}'
            | '\u{200B}'
            | '\u{FEFF}'
    )
}

/// The build identity of THIS crate compilation: the crate version plus the
/// git sha it was built from (`0.50.0+a02b2b3`, `-dirty` appended when the
/// checkout had uncommitted tracked changes). Outside a repository (a
/// crates.io tarball) the sha is a content digest of the crate source
/// (`0.52.0+src-0123456789abcdef`), so same-version drift stays detectable
/// in release builds; only a build with neither identity available stamps
/// `+unknown`.
///
/// Both sides of a daemon/client pair read this same function — the daemon
/// serves it as the `version` command's reply, clients compare their own
/// linked value against that reply — because the env var is baked into the
/// rlib at compile time: a client's stamp is the stamp of the core IT
/// linked, which is exactly what a daemon comparison needs to be against.
pub fn build_stamp() -> &'static str {
    concat!(
        env!("CARGO_PKG_VERSION"),
        "+",
        env!("PAR_TERM_CORE_BUILD_SHA")
    )
}

/// Why starting a daemon here would nest it under another: this process runs
/// inside a par-mux pane (`PAR_MUX_ENV=1` in the pane env contract) and
/// nesting is not explicitly allowed. `None` when starting is fine.
///
/// The daemon's serve path and [`MuxClient`]'s auto-spawn both consult this
/// so their refusals cannot drift. One-shot client mode (`--cmd`), `--stop`
/// and `--restart` never do — a pane must keep reaching and restarting its
/// own daemon, as tmux allows `kill-server` from inside.
pub fn nested_daemon_refusal() -> Option<&'static str> {
    std::env::var_os("PAR_MUX_ENV")?;
    if std::env::var("PAR_MUX_ALLOW_NESTED").ok().as_deref() == Some("1") {
        return None;
    }
    Some(
        "refusing to start a nested daemon: PAR_MUX_ENV is set, so this process runs \
         inside a par-mux pane — set PAR_MUX_ALLOW_NESTED=1 to override",
    )
}

/// Marker type used by the feature-isolation test to prove this module is
/// reachable exactly when the `mux` feature is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxMarker;
