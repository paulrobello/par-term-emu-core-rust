//! Card 01a28a09: the compaction-scale diff wave whose bottom two lines
//! painted ~36 rows above their true positions in the attach client's
//! composite (sighting 2026-12-18 08:30 PST). The pane program replays the
//! sighting's shape: a transcript fill, then a ~80 KB styled burst during
//! which the bottom two lines repaint via absolute CUPs (claude's footer
//! and its last transcript line), then quiet bottom-line repaints — the
//! sighting's persistence window. The gate: the client's painted composite
//! keeps the bottom two lines at their true rows (never mid-pane, exactly
//! once) and equals the daemon grid (`capture-pane`) at settle.

use super::*;

/// The pane's program: fill a transcript, then run the compaction wave.
/// The wave's transcript lines are styled (per-run SGR) like claude's
/// word-by-word output, the bottom two lines repaint via absolute CUPs
/// between bursts, and after the wave the bottom two lines keep repainting
/// on a quiet screen for a while — a stuck view shows as a persistent
/// wrong-position emission instead of healing on the next frame.
const CLAUDE_SIM: &str = r#"LBL=">> You were interrupted by a daemon restart. Before doing anything else."
FOOT="\033[38;5;3m\033[1m>> bypass permissions on\033[0m\033[38;2;168;168;168m (shift+tab to cycle) | esc to interrupt"
i=1
while [ $i -le 30 ]; do
  printf 'T%03d %s\n' "$i" "$(printf 'x%.0s' $(seq 1 90))"
  i=$((i + 1))
done
w=1
while [ $w -le 40 ]; do
  j=1
  while [ $j -le 20 ]; do
    printf '\033[38;5;%dm\033[48;2;0;0;0mW%02dx%02d %s\033[0m\n' "$((w % 8 + 1))" "$w" "$j" "$(printf 'y%.0s' $(seq 1 70))"
    j=$((j + 1))
  done
  r=$(stty size | cut -d ' ' -f1)
  printf '\033[%d;1H%s' "$((r - 1))" "$LBL"
  printf '\033[%d;1H%b' "$r" "$FOOT"
  w=$((w + 1))
done
q=0
while [ $q -lt 25 ]; do
  r=$(stty size | cut -d ' ' -f1)
  printf '\033[%d;1H%s' "$((r - 1))" "$LBL"
  printf '\033[%d;1H%b' "$r" "$FOOT"
  sleep 0.1
  q=$((q + 1))
done
printf 'WAVE-DONE\n'
"#;

/// The two needles whose POSITION the criteria gate on: claude's last
/// transcript line and its footer. The wave repaints both via absolute
/// CUPs; the sighting painted both mid-pane and nothing healed them.
const FOOTER_NEEDLE: &str = "bypass permissions on";
const LBL_NEEDLE: &str = "You were interrupted by a daemon restart";

#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn compaction_wave_keeps_bottom_lines_at_true_rows() {
    let fixture = MuxFixture::new("compactwave");
    let _daemon = common::spawn_daemon_with_daemon_keys(&fixture, &[]);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");

    let script = fixture.dir().join("claude-sim.sh");
    std::fs::write(&script, CLAUDE_SIM).expect("write the claude-sim script");
    common::send(
        &mut client,
        &format!("new-session -s main -- sh {}", script.display()),
    )
    .expect("the wave session");
    let pane = session_first_pane(&mut client, "$0");

    let stderr_path = fixture.dir().join("attach-trace.log");
    let (mut host, stderr) = spawn_attach_host(
        &fixture,
        &["-t", &pane],
        "render",
        DEFAULT_CLIENT_CONFIG,
        &[("PAR_MUX_INPUT_TRACE", "1")],
        false,
        Some(&stderr_path),
    );

    // The seed frame: a bounded quiet window, bytes discarded (the wave
    // assertions read only post-launch bytes).
    let _seed = wait_for_output(&host, b"\x00-never", Duration::from_millis(1200));

    // The wave runs to its done marker (the burst writes fast; the quiet
    // tail repainting the bottom two lines rides the same wait).
    let mut all = expect_output(
        &host,
        b"WAVE-DONE",
        Duration::from_secs(30),
        "the wave's done marker",
    );
    all.extend_from_slice(&wait_for_output(
        &host,
        b"\x00-never",
        Duration::from_millis(600),
    ));

    assert!(
        child_exit(&mut host, Duration::from_millis(200)).is_none(),
        "the render client exited early; stderr: {}",
        stderr.lock().unwrap()
    );

    // Ground truth at settle: the daemon's own grid of the pane.
    let (cols, _rows) = pane_size_of(&mut client, &pane);
    let capture: Vec<String> = client
        .send(&format!("capture-pane -t {pane}"))
        .expect("capture-pane");

    let painted = reconstructed_screen(&all, 24, 80).0;
    let trace_log = std::fs::read_to_string(&stderr_path).unwrap_or_default();

    // Locate the pane interior on the host screen: the daemon grid's
    // first row's text (a unique wave line) marks the interior's top row;
    // its column marks the interior's left edge.
    let top_text = capture[0].trim_end().to_string();
    let top = painted
        .iter()
        .position(|row| row.contains(&top_text))
        .unwrap_or_else(|| {
            panic!(
                "the daemon grid's first row ({top_text:?}) is on the host screen; screen: {painted:?}; client trace: {trace_log}"
            )
        });
    let left = painted[top]
        .find(&top_text)
        .expect("the interior's left column");

    // Criterion 2's settle shape: the painted interior equals the daemon
    // grid, row for row.
    for (offset, daemon_row) in capture.iter().enumerate() {
        let painted_row = painted
            .get(top + offset)
            .map(String::as_str)
            .unwrap_or_default();
        let interior = painted_row.get(left..left + cols).unwrap_or_default();
        assert_eq!(
            interior.trim_end(),
            daemon_row.trim_end(),
            "pane row {offset} paints as the daemon holds it (top {top}, left {left}); \
             screen: {painted:?}; client trace: {trace_log}; stderr: {}",
            stderr.lock().unwrap()
        );
    }

    // Criterion 1's red shape: the bottom two lines paint at their TRUE
    // rows (the interior's last two), exactly once each — never mid-pane,
    // the sighting's wrong-position emission.
    let footer_rows: Vec<usize> = painted
        .iter()
        .enumerate()
        .filter(|(_, row)| row.contains(FOOTER_NEEDLE))
        .map(|(i, _)| i)
        .collect();
    let lbl_rows: Vec<usize> = painted
        .iter()
        .enumerate()
        .filter(|(_, row)| row.contains(LBL_NEEDLE))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        footer_rows,
        vec![top + capture.len() - 1],
        "the footer paints exactly once, at the interior's bottom row; \
         screen: {painted:?}; client trace: {trace_log}; stderr: {}",
        stderr.lock().unwrap()
    );
    assert_eq!(
        lbl_rows,
        vec![top + capture.len() - 2],
        "the interrupted line paints exactly once, at the interior's second-to-last row; \
         screen: {painted:?}; client trace: {trace_log}; stderr: {}",
        stderr.lock().unwrap()
    );
    host.killer.kill().ok();
}

/// `pane-info`'s `COLSxROWS` via the main control client.
fn pane_size_of(client: &mut par_mux::mux::MuxClient, pane: &str) -> (usize, usize) {
    let info = client
        .send(&format!("pane-info -t {pane}"))
        .expect("pane-info");
    let token = info
        .join(" ")
        .split_whitespace()
        .find(|t| t.contains('x'))
        .expect("the pane's COLSxROWS")
        .to_string();
    let (cols, rows) = token.split_once('x').expect("COLSxROWS");
    (cols.parse().expect("cols"), rows.parse().expect("rows"))
}
