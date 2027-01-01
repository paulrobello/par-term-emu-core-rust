//! Golden wire test for the app <-> protobuf conversions (ARC-006).
//!
//! Captured from the hand-written conversions before they moved to the
//! `ProtoConvert` derive: every message variant's encoded bytes and decoded
//! value, plus the lossy decode paths a round trip never reaches (clamps,
//! truncations, presence checks, error strings). A conversion change that
//! alters any of them fails here.
//!
//! Regenerate (only for an intended wire change):
//! `PROTO_GOLDEN_UPDATE=1 cargo test --lib --no-default-features --features pyo3/auto-initialize,streaming proto_golden`

use super::*;
use crate::streaming::protocol::{
    CpuStats, DiskStats, InlineImageFrame, LoadAverage, MemoryStats, MuxTreePane as AppMuxTreePane,
    MuxTreeSession as AppMuxTreeSession, MuxTreeWindow as AppMuxTreeWindow,
    MuxTreeWorkspace as AppMuxTreeWorkspace, NetworkInterfaceStats,
};
use std::fmt::Write as _;

const GOLDEN_PATH: &str = "src/streaming/testdata/proto_golden.txt";
const GOLDEN: &str = include_str!("testdata/proto_golden.txt");

fn theme() -> AppThemeInfo {
    let mut normal = [(0u8, 0u8, 0u8); 8];
    let mut bright = [(0u8, 0u8, 0u8); 8];
    for i in 0..8u8 {
        normal[i as usize] = (i, i + 10, i + 20);
        bright[i as usize] = (i + 100, i + 110, i + 120);
    }
    AppThemeInfo {
        name: "golden-theme".into(),
        background: (1, 2, 3),
        foreground: (250, 251, 252),
        normal,
        bright,
    }
}

fn agent(pane_id: u32) -> AppAgentEntry {
    AppAgentEntry {
        pane_id,
        agent: "claude".into(),
        state: "working".into(),
        source: "hook".into(),
        reason: "tool".into(),
        workspace: "+0".into(),
        ..Default::default()
    }
}

/// A roster row carrying every v0.72 activity/presence stat, so the
/// golden pins the wire encoding of the non-zero additive fields.
/// A tree window with a two-pane split, so the golden pins the nested
/// pane geometry encoding.
fn tree_window() -> AppMuxTreeWindow {
    AppMuxTreeWindow {
        id: "@0".into(),
        name: "editor".into(),
        active: true,
        layout: "0000,81x24,0,0{40x24,0,0,0,40x24,41,0,1}".into(),
        panes: vec![
            AppMuxTreePane {
                id: "%0".into(),
                title: "shell".into(),
                active: true,
                cols: 40,
                rows: 24,
                x: 0,
                y: 0,
                // The non-zero lifecycle fields, so the golden pins their
                // wire encoding too.
                process_state: "exited".into(),
                exit_code: Some(7),
            },
            AppMuxTreePane {
                id: "%1".into(),
                title: String::new(),
                active: false,
                cols: 40,
                rows: 24,
                x: 41,
                y: 0,
                ..Default::default()
            },
        ],
    }
}

fn agent_stats() -> AppAgentEntry {
    AppAgentEntry {
        last_activity_at: 1_700_000_000_000,
        last_report_at: 1_700_000_000_500,
        last_input_at: 1_700_000_001_000,
        viewer_count: 2,
        last_viewed_at: 1_700_000_002_000,
        cpu_ms: 42_000,
        stalled: true,
        ..agent(9)
    }
}

fn server_fixtures() -> Vec<AppServerMessage> {
    use AppServerMessage as S;
    vec![
        S::Output {
            data: "out\x1b[1mput".into(),
            timestamp: Some(11),
            damage: Vec::new(),
            damage_generation: None,
        },
        // Card 01a19ca4: the damage shape — both fields present — and the
        // generation-only shape (advanced, zero changed rows). The two
        // pre-damage fixtures above/below pin the absent-field shape an
        // old client decodes unchanged.
        S::Output {
            data: "dmg".into(),
            timestamp: None,
            damage: vec![
                super::super::protocol::DamageRange {
                    start_row: 0,
                    end_row: 5,
                },
                super::super::protocol::DamageRange {
                    start_row: 9,
                    end_row: 9,
                },
            ],
            damage_generation: Some(42),
        },
        S::Output {
            data: String::new(),
            timestamp: None,
            damage: Vec::new(),
            damage_generation: Some(43),
        },
        S::UploadStarted { upload_id: 7 },
        S::UploadFinished {
            upload_id: 7,
            path: Some("/tmp/par-mux-uploads/upload-000007-photo.png".into()),
            error: None,
        },
        S::UploadFinished {
            upload_id: 7,
            path: None,
            error: Some("aborted".into()),
        },
        S::Output {
            data: String::new(),
            timestamp: None,
            damage: Vec::new(),
            damage_generation: None,
        },
        S::Resize {
            cols: 132,
            rows: 43,
        },
        S::Title {
            title: "title ✓".into(),
        },
        S::Connected {
            cols: 100,
            rows: 30,
            initial_screen: Some("screen".into()),
            session_id: "sess".into(),
            theme: Some(theme()),
            badge: Some("badge".into()),
            faint_text_alpha: Some(0.25),
            cwd: Some("/tmp".into()),
            modify_other_keys: Some(2),
            client_id: Some("cid".into()),
            readonly: Some(true),
            pointer_shape: Some("text".into()),
            graphics: vec![InlineImageFrame {
                image_id: 7,
                pane_id: Some(3),
                format: "rgba".into(),
                width: 4,
                height: 2,
                data: vec![1, 2, 3, 4],
                col: 12,
                row: 34,
                pane: Some("pane-3".into()),
                cols: None,
                rows: None,
            }],
            pane_create_allowed: Some(true),
            cwd_hostname: Some("mirror-host".into()),
            cwd_is_local: Some(false),
            pane_resize_reflow: None,
            cell_borders: Some(bordered_update(true)),
            drop_cell_supported: Some(true),
        },
        S::Connected {
            cols: 1,
            rows: 2,
            initial_screen: None,
            session_id: String::new(),
            graphics: vec![],
            theme: None,
            badge: None,
            faint_text_alpha: None,
            cwd: None,
            modify_other_keys: None,
            client_id: None,
            readonly: None,
            pointer_shape: None,
            pane_create_allowed: None,
            cwd_hostname: None,
            cwd_is_local: None,
            pane_resize_reflow: None,
            cell_borders: None,
            drop_cell_supported: None,
        },
        S::Refresh {
            cols: 7,
            rows: 8,
            screen_content: "refresh".into(),
        },
        S::CursorPosition {
            col: 3,
            row: 4,
            visible: true,
        },
        S::Bell,
        S::CwdChanged {
            old_cwd: Some("/old".into()),
            new_cwd: "/new".into(),
            hostname: Some("host".into()),
            username: Some("user".into()),
            timestamp: Some(12),
            is_local: Some(false),
        },
        S::TriggerMatched {
            trigger_id: 13,
            row: 5,
            col: 6,
            end_col: 9,
            text: "match".into(),
            captures: vec!["a".into(), "b".into()],
            timestamp: 14,
        },
        S::ActionNotify {
            trigger_id: 15,
            title: "nt".into(),
            message: "nm".into(),
        },
        S::ActionMarkLine {
            trigger_id: 16,
            row: 17,
            label: Some("label".into()),
            color: Some((9, 8, 7)),
        },
        S::ActionMarkLine {
            trigger_id: 0,
            row: 0,
            label: None,
            color: None,
        },
        S::Error {
            message: "err".into(),
            code: Some("E1".into()),
        },
        S::Shutdown {
            reason: "bye".into(),
        },
        S::Pong,
        S::ModeChanged {
            mode: "mode".into(),
            enabled: true,
        },
        S::GraphicsAdded {
            row: 18,
            format: Some("sixel".into()),
            pane: None,
        },
        S::HyperlinkAdded {
            url: "https://x".into(),
            row: 19,
            col: 20,
            id: Some("id".into()),
        },
        S::UserVarChanged {
            name: "n".into(),
            value: "v".into(),
            old_value: Some("o".into()),
        },
        S::ProgressBarChanged {
            action: "set".into(),
            id: "pb".into(),
            state: Some("normal".into()),
            percent: Some(42),
            label: Some("lbl".into()),
        },
        S::BadgeChanged {
            badge: Some("b".into()),
        },
        S::SelectionChanged {
            start_col: Some(1),
            start_row: Some(2),
            end_col: Some(3),
            end_row: Some(4),
            text: Some("sel".into()),
            mode: "block".into(),
            cleared: false,
        },
        S::SelectionChanged {
            start_col: None,
            start_row: None,
            end_col: None,
            end_row: None,
            text: None,
            mode: "chars".into(),
            cleared: true,
        },
        S::ClipboardSync {
            operation: "set".into(),
            content: "clip".into(),
            target: Some("c".into()),
        },
        S::ShellIntegrationEvent {
            event_type: "command_finished".into(),
            command: Some("ls".into()),
            exit_code: Some(-2),
            timestamp: Some(21),
            cursor_line: Some(22),
        },
        S::SystemStats {
            cpu: Some(CpuStats {
                overall_usage_percent: 12.5,
                physical_core_count: 8,
                per_core_usage_percent: vec![1.0, 2.5],
                brand: Some("cpu".into()),
                frequency_mhz: Some(3200),
            }),
            memory: Some(MemoryStats {
                total_bytes: 100,
                used_bytes: 50,
                available_bytes: 40,
                swap_total_bytes: 30,
                swap_used_bytes: 20,
            }),
            disks: vec![DiskStats {
                name: "disk".into(),
                mount_point: "/".into(),
                total_bytes: 1000,
                available_bytes: 500,
                kind: "SSD".into(),
                file_system: "apfs".into(),
                is_removable: true,
            }],
            networks: vec![NetworkInterfaceStats {
                name: "en0".into(),
                received_bytes: 1,
                transmitted_bytes: 2,
                total_received_bytes: 3,
                total_transmitted_bytes: 4,
                packets_received: 5,
                packets_transmitted: 6,
                errors_received: 7,
                errors_transmitted: 8,
            }],
            load_average: Some(LoadAverage {
                one_minute: 0.5,
                five_minutes: 1.5,
                fifteen_minutes: 2.5,
            }),
            hostname: Some("h".into()),
            os_name: Some("os".into()),
            os_version: Some("1".into()),
            kernel_version: Some("k".into()),
            uptime_secs: Some(23),
            timestamp: Some(24),
        },
        S::SystemStats {
            cpu: None,
            memory: None,
            disks: vec![],
            networks: vec![],
            load_average: None,
            hostname: None,
            os_name: None,
            os_version: None,
            kernel_version: None,
            uptime_secs: None,
            timestamp: None,
        },
        S::ZoneOpened {
            zone_id: 25,
            zone_type: "prompt".into(),
            abs_row_start: 26,
        },
        S::ZoneClosed {
            zone_id: 27,
            zone_type: "output".into(),
            abs_row_start: 28,
            abs_row_end: 29,
            exit_code: Some(1),
        },
        S::ZoneScrolledOut {
            zone_id: 30,
            zone_type: "command".into(),
        },
        S::EnvironmentChanged {
            key: "K".into(),
            value: "V".into(),
            old_value: Some("O".into()),
        },
        S::RemoteHostTransition {
            hostname: "rh".into(),
            username: Some("ru".into()),
            old_hostname: Some("oh".into()),
            old_username: Some("ou".into()),
        },
        S::SubShellDetected {
            depth: 31,
            shell_type: Some("zsh".into()),
        },
        S::SemanticSnapshot {
            snapshot_json: "{\"a\":1}".into(),
        },
        S::FileTransferStarted {
            id: 32,
            direction: "download".into(),
            filename: Some("f".into()),
            total_bytes: Some(33),
        },
        S::FileTransferProgress {
            id: 34,
            bytes_transferred: 35,
            total_bytes: Some(36),
        },
        S::FileTransferCompleted {
            id: 37,
            filename: Some("g".into()),
            size: 38,
        },
        S::FileTransferFailed {
            id: 39,
            reason: "nope".into(),
        },
        S::UploadRequested {
            format: "tgz".into(),
        },
        S::ScreenCleared {
            include_scrollback: true,
            lines_dropped: 40,
            screen_top_row: 41,
            alternate: true,
        },
        S::AgentRoster {
            agents: vec![agent(0), agent(7), agent_stats()],
        },
        S::AgentStateChanged {
            agent: agent(0),
            released: true,
        },
        S::PointerShapeChanged {
            shape: Some("ew-resize".into()),
        },
        S::PointerShapeChanged { shape: None },
        S::PaneSizeStatus {
            cols: 80,
            rows: 24,
            column_viewer: Some("attach:7".into()),
            row_viewer: Some("stream:8".into()),
        },
        S::PaneSizeStatus {
            cols: 80,
            rows: 24,
            column_viewer: None,
            row_viewer: None,
        },
        S::ViewerPresence {
            count: 3,
            viewers: vec!["attach:7".into(), "web:abc".into(), "mobile:def".into()],
        },
        S::ViewerPresence {
            count: 0,
            viewers: vec![],
        },
        S::InlineImage {
            image_id: 7,
            pane_id: Some(3),
            format: "png".into(),
            width: 640,
            height: 480,
            data: vec![1, 2, 3, 0xff],
            col: 12,
            row: 34,
            pane: None,
            cols: None,
            rows: None,
        },
        S::InlineImage {
            image_id: 0,
            pane_id: None,
            format: String::new(),
            width: 0,
            height: 0,
            data: vec![],
            col: 0,
            row: 0,
            pane: None,
            cols: None,
            rows: None,
        },
        S::InlineImage {
            image_id: 9,
            pane_id: Some(3),
            format: "rgba".into(),
            width: 1,
            height: 1,
            data: vec![1, 2, 3, 0xff],
            col: 0,
            row: 2,
            pane: Some("pane-3".into()),
            cols: Some(20),
            rows: Some(3),
        },
        S::MuxTreeSnapshot {
            workspaces: vec![AppMuxTreeWorkspace {
                id: "+1".into(),
                name: "main".into(),
                active: true,
                sessions: vec![AppMuxTreeSession {
                    id: "$0".into(),
                    name: "work".into(),
                    active: true,
                    windows: vec![tree_window()],
                }],
            }],
        },
        S::MuxTreeSnapshot { workspaces: vec![] },
        // The held-pane lifecycle event: with a captured status, and
        // running with the status absent (both spellings the drain loop
        // and the seed paths emit).
        S::PaneProcessState {
            pane_id: "%9".into(),
            state: "exited".into(),
            exit_code: Some(13),
        },
        S::PaneProcessState {
            pane_id: "%9".into(),
            state: "exited".into(),
            exit_code: None,
        },
        S::PaneProcessState {
            pane_id: "%2".into(),
            state: "running".into(),
            exit_code: None,
        },
        // The pane-create reply: every field populated, and the echo of a
        // request whose correlation id is the client-chosen "" (empty
        // strings are present on the wire, not omitted).
        S::PaneCreated {
            correlation_id: "create-7".into(),
            session_id: "$0".into(),
            window_id: "@3".into(),
            pane_id: "%6".into(),
        },
        S::PaneCreated {
            correlation_id: String::new(),
            session_id: String::new(),
            window_id: String::new(),
            pane_id: String::new(),
        },
        // The cell-border side channel: a snapshot with a fully populated
        // set (every colour kind, the optional outside colour, joints,
        // radius), a screen row with two runs and a scrollback row, and an
        // update with a newly defined set and a row that clears (no runs).
        S::cell_borders(bordered_update(true).sets, bordered_rows()),
        S::cell_border_rows(vec![border_set_entry(7, true)], bordered_rows()),
        // An empty update: no rows, no sets.
        S::cell_border_rows(Vec::new(), Vec::new()),
    ]
}

/// A border table entry exercising every stroke field, every colour kind
/// and the optional fields.
fn border_set_entry(id: u32, outside: bool) -> crate::streaming::protocol::BorderSetEntry {
    use crate::streaming::protocol::{
        BorderColorInfo, BorderSetEntry, BorderSetInfo, BorderStrokeInfo, BORDER_SEGMENT_COUNT,
    };
    let mut strokes = vec![BorderStrokeInfo::EMPTY; BORDER_SEGMENT_COUNT];
    strokes[0] = BorderStrokeInfo {
        width: 32,
        color: BorderColorInfo::rgb(0x80_c5b7),
        centered: true,
        above: false,
        priority: 3,
        style: "double".into(),
    };
    strokes[8] = BorderStrokeInfo {
        width: 4,
        color: BorderColorInfo::palette(7),
        centered: false,
        above: true,
        priority: 0,
        style: "dotted".into(),
    };
    strokes[11] = BorderStrokeInfo {
        width: 64,
        color: BorderColorInfo::DEFAULT_FG,
        centered: false,
        above: false,
        priority: 0,
        style: "dashed".into(),
    };
    BorderSetEntry {
        id,
        set: BorderSetInfo {
            strokes,
            joints: 0b1001_0001,
            outside: outside.then(|| BorderColorInfo {
                kind: "default_bg".into(),
                value: 0,
            }),
            radius: 96,
        },
    }
}

fn bordered_rows() -> Vec<crate::streaming::protocol::BorderRow> {
    use crate::streaming::protocol::{BorderRow, BorderRun};
    vec![
        BorderRow {
            row: -1,
            runs: vec![BorderRun {
                col: 0,
                len: 80,
                set: 1,
            }],
        },
        BorderRow {
            row: 4,
            runs: vec![
                BorderRun {
                    col: 0,
                    len: 1,
                    set: 1,
                },
                BorderRun {
                    col: 10,
                    len: 30,
                    set: 2,
                },
            ],
        },
        BorderRow {
            row: 5,
            runs: vec![],
        },
    ]
}

fn bordered_update(with_sets: bool) -> crate::streaming::protocol::CellBorderUpdate {
    crate::streaming::protocol::CellBorderUpdate {
        sets: if with_sets {
            vec![border_set_entry(1, true), border_set_entry(2, false)]
        } else {
            Vec::new()
        },
        rows: bordered_rows(),
    }
}

fn client_fixtures() -> Vec<AppClientMessage> {
    use AppClientMessage as C;
    vec![
        C::Input {
            data: "in\x03".into(),
        },
        C::Resize { cols: 90, rows: 33 },
        C::ViewerIdentity {
            kind: "mobile".into(),
        },
        C::Ping,
        C::RequestRefresh,
        C::Subscribe {
            events: vec![AppEventType::Output, AppEventType::ScreenCleared],
        },
        C::Mouse {
            col: 4,
            row: 5,
            button: 200,
            shift: true,
            ctrl: false,
            alt: true,
            event_type: MouseEventType::Scroll,
        },
        C::FocusChange { focused: true },
        C::Paste {
            content: "paste".into(),
        },
        C::SelectionRequest {
            start_col: 1,
            start_row: 2,
            end_col: 3,
            end_row: 4,
            mode: "line".into(),
        },
        C::UploadBegin {
            filename: "photo.png".into(),
            total_bytes: 123456,
        },
        C::UploadChunk {
            data: b"chunk".to_vec(),
        },
        C::UploadCommit {
            drop_col: None,
            drop_row: None,
        },
        C::UploadCommit {
            drop_col: Some(3),
            drop_row: Some(4),
        },
        C::UploadAbort,
        C::ClipboardRequest {
            operation: "get".into(),
            content: Some("x".into()),
            target: None,
        },
        C::SnapshotRequest {
            scope: "full".into(),
            max_commands: Some(9),
        },
        C::MuxTreeRequest,
        C::PaneCreateRequest {
            correlation_id: "create-7".into(),
            session_id: "$0".into(),
            name: Some("agent-bench".into()),
        },
        C::CellBorderSupport {
            features: "pen,rect,half,center,palette,priority,style,round,outside,radius".into(),
        },
        C::CellBorderSupport {
            features: String::new(),
        },
    ]
}

fn color(r: u32, g: u32, b: u32) -> pb::Color {
    pb::Color { r, g, b }
}

/// Hand-built wire messages that exercise the lossy decode paths.
fn lossy_server_inputs() -> Vec<(&'static str, pb::ServerMessage)> {
    use pb::server_message::Message as M;
    let wrap = |m: M| pb::ServerMessage { message: Some(m) };
    let wide_theme = pb::ThemeInfo {
        name: "w".into(),
        background: Some(color(256, 257, 511)),
        foreground: Some(color(1, 2, 3)),
        normal: (0..8).map(|i| color(300 + i, 0, 0)).collect(),
        bright: (0..8).map(|i| color(0, 0, 400 + i)).collect(),
    };
    let connected = |theme: Option<pb::ThemeInfo>| pb::Connected {
        cols: 70_000,
        rows: 65_536,
        initial_screen: Some(vec![0xff, b'a']),
        session_id: "s".into(),
        theme,
        ..Default::default()
    };
    vec![
        ("empty server oneof", pb::ServerMessage { message: None }),
        (
            "output invalid utf8",
            wrap(M::Output(pb::Output {
                data: vec![b'o', 0xc3, 0x28],
                timestamp: None,
                ..Default::default()
            })),
        ),
        (
            "resize truncates u16",
            wrap(M::Resize(pb::Resize {
                cols: 65_537,
                rows: 70_000,
            })),
        ),
        (
            "connected wide theme truncates channels",
            wrap(M::Connected(connected(Some(wide_theme)))),
        ),
        (
            "connected theme missing background",
            wrap(M::Connected(connected(Some(pb::ThemeInfo {
                background: None,
                foreground: Some(color(1, 1, 1)),
                normal: vec![color(0, 0, 0); 8],
                bright: vec![color(0, 0, 0); 8],
                ..Default::default()
            })))),
        ),
        (
            "connected theme missing foreground",
            wrap(M::Connected(connected(Some(pb::ThemeInfo {
                background: Some(color(1, 1, 1)),
                foreground: None,
                normal: vec![color(0, 0, 0); 8],
                bright: vec![color(0, 0, 0); 8],
                ..Default::default()
            })))),
        ),
        (
            "connected theme 7 normal colors",
            wrap(M::Connected(connected(Some(pb::ThemeInfo {
                background: Some(color(1, 1, 1)),
                foreground: Some(color(1, 1, 1)),
                normal: vec![color(0, 0, 0); 7],
                bright: vec![color(0, 0, 0); 8],
                ..Default::default()
            })))),
        ),
        (
            "connected theme 9 bright colors",
            wrap(M::Connected(connected(Some(pb::ThemeInfo {
                background: Some(color(1, 1, 1)),
                foreground: Some(color(1, 1, 1)),
                normal: vec![color(0, 0, 0); 8],
                bright: vec![color(0, 0, 0); 9],
                ..Default::default()
            })))),
        ),
        (
            "mark line color truncates",
            wrap(M::ActionMarkLine(pb::ActionMarkLine {
                trigger_id: 1,
                row: 66_000,
                label: None,
                color: Some(color(256, 300, 1023)),
            })),
        ),
        (
            "progress percent clamps to 100",
            wrap(M::ProgressBarChanged(pb::ProgressBarChanged {
                action: "set".into(),
                id: "p".into(),
                state: None,
                percent: Some(250),
                label: None,
            })),
        ),
        (
            "progress percent above u8",
            wrap(M::ProgressBarChanged(pb::ProgressBarChanged {
                action: "set".into(),
                id: "p".into(),
                state: None,
                percent: Some(1000),
                label: None,
            })),
        ),
        (
            "selection truncates u16",
            wrap(M::SelectionChanged(pb::SelectionChanged {
                start_col: Some(65_536),
                start_row: Some(65_537),
                end_col: None,
                end_row: Some(1),
                text: None,
                mode: "m".into(),
                cleared: false,
            })),
        ),
        (
            "agent state missing agent",
            wrap(M::AgentStateChanged(pb::AgentStateChanged {
                agent: None,
                released: true,
            })),
        ),
        (
            "agent state pane zero default entry",
            wrap(M::AgentStateChanged(pb::AgentStateChanged {
                agent: Some(pb::AgentEntry::default()),
                released: false,
            })),
        ),
        (
            "inline image payload over cap",
            wrap(M::InlineImage(pb::InlineImage {
                image_id: 1,
                pane_id: Some(2),
                format: "rgba".into(),
                width: 1,
                height: 1,
                col: 0,
                row: 0,
                pane: None,
                cols: None,
                rows: None,
                data: vec![0u8; crate::streaming::protocol::MAX_INLINE_IMAGE_BYTES + 1],
            })),
        ),
        (
            "connected graphic payload over cap",
            wrap(M::Connected(pb::Connected {
                cols: 80,
                rows: 24,
                initial_screen: None,
                session_id: "sess".into(),
                theme: None,
                badge: None,
                faint_text_alpha: None,
                cwd: None,
                modify_other_keys: None,
                client_id: None,
                readonly: None,
                pointer_shape: None,
                pane_create_allowed: Some(false),
                cwd_hostname: None,
                cwd_is_local: None,
                pane_resize_reflow: None,
                cell_borders: None,
                drop_cell_supported: None,
                graphics: vec![pb::InlineImage {
                    image_id: 1,
                    pane_id: None,
                    format: "rgba".into(),
                    width: 1,
                    height: 1,
                    col: 0,
                    row: 0,
                    pane: None,
                    cols: None,
                    rows: None,
                    data: vec![0u8; crate::streaming::protocol::MAX_INLINE_IMAGE_BYTES + 1],
                }],
            })),
        ),
        // A border update whose set lists three strokes (not twelve: it
        // decodes as twelve absent strokes), whose entry carries no set at
        // all (the empty default), and whose stroke carries no colour (the
        // default foreground). The frame is kept, never rejected.
        (
            "cell border rows: short stroke list, missing set and colour default",
            pb::ServerMessage {
                message: Some(M::CellBorderRows(pb::CellBorderUpdate {
                    sets: vec![
                        pb::CellBorderSetEntry {
                            id: 3,
                            set: Some(pb::CellBorderSet {
                                strokes: vec![
                                    pb::CellBorderStroke {
                                        width: 32,
                                        color: None,
                                        ..Default::default()
                                    };
                                    3
                                ],
                                joints: 15,
                                outside: None,
                                radius: 128,
                            }),
                        },
                        pb::CellBorderSetEntry { id: 4, set: None },
                    ],
                    rows: vec![pb::CellBorderRow {
                        row: -2,
                        runs: vec![pb::CellBorderRun {
                            col: 0,
                            len: 5,
                            set: 4,
                        }],
                    }],
                })),
            },
        ),
    ]
}

fn lossy_client_inputs() -> Vec<(&'static str, pb::ClientMessage)> {
    use pb::client_message::Message as M;
    let wrap = |m: M| pb::ClientMessage { message: Some(m) };
    let mouse = |button: u32, event_type: &str| pb::MouseInput {
        col: 70_000,
        row: 3,
        button,
        shift: false,
        ctrl: true,
        alt: false,
        event_type: event_type.into(),
    };
    vec![
        ("empty client oneof", pb::ClientMessage { message: None }),
        (
            "input invalid utf8",
            wrap(M::Input(pb::Input {
                data: vec![0xff, b'z'],
            })),
        ),
        (
            "mouse button clamps to 255",
            wrap(M::Mouse(mouse(1000, "release"))),
        ),
        (
            "mouse unknown event type is press",
            wrap(M::Mouse(mouse(1, "wiggle"))),
        ),
        (
            "subscribe drops unknown ints",
            wrap(M::Subscribe(pb::Subscribe {
                events: vec![0, 1, 9999, -3, pb::EventType::ScreenCleared as i32],
            })),
        ),
        (
            "selection request truncates u16",
            wrap(M::Selection(pb::SelectionRequest {
                start_col: 65_536,
                start_row: 1,
                end_col: 2,
                end_row: 65_539,
                mode: "w".into(),
            })),
        ),
    ]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn render() -> String {
    let mut out = String::new();
    for msg in server_fixtures() {
        let wire: pb::ServerMessage = (&msg).into();
        let bytes = wire.encode_to_vec();
        let back = AppServerMessage::try_from(pb::ServerMessage::decode(&*bytes).unwrap());
        let _ = writeln!(out, "S {}\n  = {:?}", hex(&bytes), back);
    }
    for msg in client_fixtures() {
        let wire: pb::ClientMessage = (&msg).into();
        let bytes = wire.encode_to_vec();
        let back = AppClientMessage::try_from(pb::ClientMessage::decode(&*bytes).unwrap());
        let _ = writeln!(out, "C {}\n  = {:?}", hex(&bytes), back);
    }
    for (name, wire) in lossy_server_inputs() {
        let _ = writeln!(out, "LS {name}\n  = {:?}", AppServerMessage::try_from(wire));
    }
    for (name, wire) in lossy_client_inputs() {
        let _ = writeln!(out, "LC {name}\n  = {:?}", AppClientMessage::try_from(wire));
    }
    out
}

#[test]
fn proto_golden_wire_conversions_are_unchanged() {
    let rendered = render();
    if std::env::var_os("PROTO_GOLDEN_UPDATE").is_some() {
        std::fs::write(GOLDEN_PATH, &rendered).expect("write golden");
        return;
    }
    // A windows autocrlf checkout hands include_str! CRLF bytes; the
    // golden is authored with LF, so compare LF-normalized (the same rule
    // build.rs applies to the proto drift checksums).
    assert_eq!(
        rendered,
        GOLDEN.replace("\r\n", "\n"),
        "app <-> protobuf conversion output changed; see the module doc to regenerate"
    );
}

/// Every variant appears in the fixtures: the covered set (named per
/// message via `variant_name`) must equal the enum's variant-name
/// registry (`VARIANT_NAMES`, derived) EXACTLY - a fixture-less variant and a
/// registry drift both fail here, naming the variant. The registry is
/// compile-tied to the enum by the `VariantNames` derive's no-wildcard match, so a
/// new variant is a compile error there until named (QA-005).
#[test]
fn proto_golden_fixtures_cover_every_variant() {
    use std::collections::BTreeSet;
    let covered: BTreeSet<&'static str> = server_fixtures()
        .iter()
        .map(|msg| msg.variant_name())
        .collect();
    assert_eq!(
        covered,
        AppServerMessage::VARIANT_NAMES.iter().copied().collect(),
        "server fixtures and the variant registry disagree"
    );
    assert_eq!(
        AppServerMessage::VARIANT_NAMES.len(),
        50,
        "server variant registry count changed - update this count with the enum"
    );

    let covered: BTreeSet<&'static str> = client_fixtures()
        .iter()
        .map(|msg| msg.variant_name())
        .collect();
    assert_eq!(
        covered,
        AppClientMessage::VARIANT_NAMES.iter().copied().collect(),
        "client fixtures and the variant registry disagree"
    );
    assert_eq!(
        AppClientMessage::VARIANT_NAMES.len(),
        19,
        "client variant registry count changed - update this count with the enum"
    );
}
