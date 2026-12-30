//! Card 01a24c8b: the cross-workspace switch whose session-strip refit
//! holes the shown pane (sighting 2026-12-06 09:06 PST). Two facts the
//! card's criteria gate on: the seed's first size report must already
//! carry the strip-included geometry, so the switch resizes the target
//! pane at most once (criterion 2), and no repaint between the first and
//! last of the switch may paint the pane holed (criteria 3-4). The panes'
//! program is a full-frame SIGWINCH repainter so every state the daemon
//! and client pass through is cell-comparable against `capture-pane`.

use super::*;

/// The panes' program: repaint every row `<label>01..` at the current
/// height whenever `stty size` changes, on a 20 ms poll so the shown
/// pane's writes interleave with a switch in flight (the sighting's app
/// repainted within 10-20 ms of the strip refit). The label argument
/// (`L` for beta, `G` for gamma) tells the panes apart on the screen.
const WINCH_REPAINTER: &str = r#"LBL=${1:-L}
last=0
while :; do
  r=$(stty size | cut -d ' ' -f1)
  if [ "$r" != "$last" ]; then
    i=1
    while [ $i -le $r ]; do
      printf '\033[%d;1H%s%02d' "$i" "$LBL" "$i"
      i=$((i + 1))
    done
    last=$r
  fi
  sleep 0.02
done
"#;

/// One pane-size transition a probe thread recorded: (ms since that
/// thread's start, cols, rows).
type SizeEvent = (u128, usize, usize);

/// Poll `pane-info` for each pane on dedicated control connections until
/// the 6 s deadline, recording every size transition per pane. A 5 ms
/// cadence sees a 49-then-48 double resize without loading the daemon's
/// fan-out path enough to perturb the race under test.
fn trace_pane_sizes(
    socket: std::path::PathBuf,
    panes: Vec<String>,
) -> std::thread::JoinHandle<Vec<(String, Vec<SizeEvent>)>> {
    /// One pane's probe state: the pane id, its control connection, the
    /// last observed size, and the transitions recorded so far.
    struct PaneProbe {
        pane: String,
        client: par_mux::mux::MuxClient,
        last: (usize, usize),
        events: Vec<SizeEvent>,
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        // timing: observation window.
        let deadline = start + Duration::from_secs(6);
        let mut probes: Vec<PaneProbe> = panes
            .into_iter()
            .map(|pane| PaneProbe {
                client: par_mux::mux::MuxClient::connect(&socket).expect("probe connect"),
                pane,
                last: (0usize, 0usize),
                events: Vec::new(),
            })
            .collect();
        while std::time::Instant::now() < deadline {
            for entry in probes.iter_mut() {
                if let Some(size) = probe_pane_size(&mut entry.client, &entry.pane) {
                    if size != entry.last {
                        entry
                            .events
                            .push((start.elapsed().as_millis(), size.0, size.1));
                        entry.last = size;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        probes
            .into_iter()
            .map(|probe| (probe.pane, probe.events))
            .collect()
    })
}

/// `pane-info`'s `COLSxROWS` token, parsed defensively (the reply rides
/// the control protocol; a missing token is a probe failure, not a panic
/// inside the poll thread).
fn probe_pane_size(client: &mut par_mux::mux::MuxClient, pane: &str) -> Option<(usize, usize)> {
    let info = client.send(&format!("pane-info -t {pane}")).ok()?;
    let token = info
        .join(" ")
        .split_whitespace()
        .find(|t| t.contains('x'))?
        .to_string();
    let (cols, rows) = token.split_once('x')?;
    Some((cols.parse().ok()?, rows.parse().ok()?))
}

/// [`expect_output`], returning what arrived behind `needle`: one read can
/// carry the clear and the first rows of its frame.
fn expect_after(host: &AttachHost, needle: &[u8], deadline: Duration, what: &str) -> Vec<u8> {
    let mut bytes = expect_output(host, needle, deadline, what);
    let at = find_subslice(&bytes, needle).expect("the needle is in the raw bytes");
    bytes.split_off(at + needle.len())
}

/// Split `bytes` at every full-screen erase (`ESC[2J`) and return the
/// settled screen each segment leaves behind — the shape a holed repaint
/// shows (a full clear followed by a partial pane paint).
fn screens_per_clear_segment(bytes: &[u8]) -> Vec<Vec<String>> {
    let mut segments: Vec<&[u8]> = Vec::new();
    let mut rest = bytes;
    while let Some(pos) = find_subslice(rest, b"\x1b[2J") {
        let (head, tail) = rest.split_at(pos);
        if !head.is_empty() {
            segments.push(head);
        }
        rest = &tail[4..];
    }
    if !rest.is_empty() {
        segments.push(rest);
    }
    segments
        .iter()
        .map(|seg| reconstructed_screen(seg, 24, 80).0)
        .collect()
}

/// `memchr`-style byte search without a new dependency.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn cross_workspace_strip_switch_resizes_the_target_pane_once_and_paints_hole_free() {
    let fixture = MuxFixture::new("switchhole");
    let _daemon = common::spawn_daemon_with_daemon_keys(
        &fixture,
        &["xterm-resize-reflow = true".to_string()],
    );
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");

    // Workspace main: gamma then beta, both repainting with distinct
    // labels, so whichever session the switch lands on shows a labelled
    // pane; two sessions make the session strip visible in auto mode.
    // Workspace src: exactly one session (alpha), so the strip is hidden
    // there and the switch carries the sighting's one-row strip delta.
    let script = fixture.dir().join("winch-repainter.sh");
    std::fs::write(&script, WINCH_REPAINTER).expect("write the repainter script");
    let gamma_cmd = format!("new-session -s gamma -- sh {} G", script.display());
    common::send(&mut client, &gamma_cmd).expect("gamma");
    let beta_cmd = format!("new-session -s beta -- sh {} L", script.display());
    common::send(&mut client, &beta_cmd).expect("beta");
    let beta_pane = session_first_pane(&mut client, "$1");
    let gamma_pane = session_first_pane(&mut client, "$0");
    common::send(&mut client, "new-workspace -n src").expect("src workspace");
    let alpha_pane = session_first_pane(&mut client, "$2");

    let stderr_path = fixture.dir().join("attach-trace.log");
    let (mut host, stderr) = spawn_attach_host(
        &fixture,
        &["-t", &alpha_pane],
        "render",
        DEFAULT_CLIENT_CONFIG,
        &[("PAR_MUX_INPUT_TRACE", "1")],
        false,
        Some(&stderr_path),
    );

    // The seed frame: a plain shell pane paints no text needle, so give
    // the seed round trips a bounded quiet window and discard the bytes
    // (the switch's ESC[2J needle must read only post-switch bytes).
    let _seed = wait_for_output(&host, b"\x00-never", Duration::from_millis(1200));

    // Start the size trace, then switch workspaces (prefix W): src ->
    // main. Landing in main shows a labelled repainter pane; the session
    // strip appears, and the client re-reports with the strip reserved.
    let trace = trace_pane_sizes(
        fixture.socket().to_path_buf(),
        vec![beta_pane.clone(), gamma_pane.clone()],
    );
    host.to_child.write_all(&[0x02, b'W']).expect("prefix W");
    host.to_child.flush().ok();

    // The switch's full repaint (the resize_to clear, the sighting's
    // frame B), then quiet.
    let mut all = expect_after(
        &host,
        b"\x1b[2J",
        Duration::from_secs(10),
        "the switch's full repaint",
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

    // Whichever labelled pane the switch landed on is the criterion
    // subject; its label locates the pane rows on the host screen.
    let painted = reconstructed_screen(&all, 24, 80).0;
    let (label, shown_pane) = if painted.iter().any(|row| row.contains("L01")) {
        ("L", &beta_pane)
    } else {
        ("G", &gamma_pane)
    };

    // Ground truth at settle: the daemon's own grid of the shown pane.
    let (_, rows) = pane_size_of(&mut client, shown_pane);
    let capture: Vec<String> = client
        .send(&format!("capture-pane -t {shown_pane}"))
        .expect("capture-pane");
    let trace_log = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    assert_eq!(
        capture.len(),
        rows,
        "capture-pane returns the pane's rows; client trace: {trace_log}"
    );

    // Criterion 2: the seed's first report already carries the final
    // geometry, so the switch resizes the shown pane at most once. The
    // trace is the criterion-1 record and rides every failure message.
    let traces = trace.join().expect("trace thread");
    let shown_events = traces
        .iter()
        .find(|(pane, _)| pane == shown_pane)
        .map(|(_, events)| events)
        .expect("the shown pane's trace");
    let trace_text = format!("pane-size trace ({shown_pane}): {shown_events:?}");
    let drops: Vec<String> = trace_log
        .lines()
        .filter(|line| {
            line.contains("drop pane")
                || line.contains("seed discards")
                || line.contains("size report")
                || line.contains("replay panes")
                || line.contains("strip flip")
        })
        .map(str::to_string)
        .collect();
    // The probe's first event is the pre-switch baseline; every later
    // transition happened during or after the switch.
    let switch_events = shown_events.len().saturating_sub(1);
    assert!(
        switch_events <= 1,
        "the switch resized the pane more than once (criterion 2): \
         {switch_events} transitions after the baseline; {trace_text}; \
         fence/seed trace: {drops:?}"
    );

    // Criterion 3: the painted pane equals the daemon grid at settle.
    // The painted rows frame the content with the pane box's edge
    // glyphs, so locate the interior's left edge from the L01 row and
    // compare that slice (the render_reflow pattern).
    let needle = format!("{label}01");
    let top = painted
        .iter()
        .position(|row| row.contains(&needle))
        .unwrap_or_else(|| panic!("the painted pane's first row ({needle}) is on the host screen; screen: {painted:?}"));
    let left = painted[top]
        .find(&needle)
        .expect("the content's left column");
    let content_cols = capture[0].chars().count();
    for (offset, daemon_row) in capture.iter().enumerate() {
        let painted_row = painted
            .get(top + offset)
            .map(String::as_str)
            .unwrap_or_default();
        let interior = painted_row
            .get(left..left + content_cols)
            .unwrap_or_default();
        assert_eq!(
            interior.trim_end(),
            daemon_row.trim_end(),
            "pane row {offset} paints as the daemon holds it (top {top}, left {left}); \
             screen: {painted:?}; {trace_text}; fence/seed trace: {drops:?}; stderr: {}",
            stderr.lock().unwrap()
        );
    }

    // Criterion 4: no clear-delimited repaint of the switch paints the
    // pane holed — every pane row must hold its label after every full
    // repaint. Segments from before the landing carry no pane labels and
    // skip themselves (the src seed belongs to a different window).
    for (idx, screen) in screens_per_clear_segment(&all).iter().enumerate() {
        let Some(row) = screen.iter().position(|r| r.contains(&needle)) else {
            continue;
        };
        for offset in 0..capture.len() {
            let painted_row = screen
                .get(row + offset)
                .map(String::as_str)
                .unwrap_or_default();
            assert!(
                painted_row.contains(&format!("{label}{:02}", offset + 1)),
                "clear-segment {idx} paints pane row {offset} holed \
                 (expected {label}{:02}, got {painted_row:?}); {trace_text}; \
                 fence/seed trace: {drops:?}",
                offset + 1
            );
        }
    }
    host.killer.kill().ok();
}

/// Card 01a24cd9: the gone-view LADDER landing can cross workspaces
/// (the cached landing cannot — it lands on a sibling window of the
/// same session), so its re-seed arms the strip before its size report
/// the way the switch seed's does. The repro kills the shown session
/// while the client sits on a one-session workspace; the ladder lands
/// on a two-session workspace (strip delta) through
/// `reseed_window_armed`, and the landed repainter pane must show one
/// resize and a paint equal to `capture-pane`.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn gone_view_ladder_landing_arms_the_strip_before_its_reseed_report() {
    let fixture = MuxFixture::new("ladderlanding");
    let _daemon = common::spawn_daemon_with_daemon_keys(
        &fixture,
        &["xterm-resize-reflow = true".to_string()],
    );
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");

    // Workspace main: gamma then beta, both repainters with distinct
    // labels (strip on: two sessions). Workspace src: alpha alone,
    // plain shell (strip off) — the attach lands there.
    let script = fixture.dir().join("winch-repainter.sh");
    std::fs::write(&script, WINCH_REPAINTER).expect("write the repainter script");
    let gamma_cmd = format!("new-session -s gamma -- sh {} G", script.display());
    common::send(&mut client, &gamma_cmd).expect("gamma");
    let beta_cmd = format!("new-session -s beta -- sh {} L", script.display());
    common::send(&mut client, &beta_cmd).expect("beta");
    let beta_pane = session_first_pane(&mut client, "$1");
    let gamma_pane = session_first_pane(&mut client, "$0");
    common::send(&mut client, "new-workspace -n src").expect("src workspace");
    let alpha_pane = session_first_pane(&mut client, "$2");

    let stderr_path = fixture.dir().join("attach-trace.log");
    let (mut host, stderr) = spawn_attach_host(
        &fixture,
        &["-t", &alpha_pane],
        "render",
        DEFAULT_CLIENT_CONFIG,
        &[("PAR_MUX_INPUT_TRACE", "1")],
        false,
        Some(&stderr_path),
    );

    // The src seed frame: a bounded quiet window, bytes discarded (the
    // ladder assertions read only post-kill bytes).
    let _seed = wait_for_output(&host, b"\x00-never", Duration::from_millis(1200));

    // Start the size trace, then kill the shown session: the client's
    // SessionGone walks the cached landing (no survivor — alpha's whole
    // session died) to the interactive ladder, whose re-seed is armed.
    let trace = trace_pane_sizes(
        fixture.socket().to_path_buf(),
        vec![beta_pane.clone(), gamma_pane.clone()],
    );
    common::send(&mut client, "kill-session -t $2").expect("kill alpha");

    // The ladder landing's full repaint, then quiet.
    let mut all = expect_after(
        &host,
        b"\x1b[2J",
        Duration::from_secs(10),
        "the ladder landing's full repaint",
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

    // Whichever labelled pane the ladder landed on is the subject.
    let painted = reconstructed_screen(&all, 24, 80).0;
    let (label, shown_pane) = if painted.iter().any(|row| row.contains("L01")) {
        ("L", &beta_pane)
    } else {
        ("G", &gamma_pane)
    };

    // Ground truth at settle: the daemon's own grid of the shown pane.
    let (_, rows) = pane_size_of(&mut client, shown_pane);
    let capture: Vec<String> = client
        .send(&format!("capture-pane -t {shown_pane}"))
        .expect("capture-pane");
    let trace_log = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    println!("ladder-landing client trace: {trace_log}");
    assert_eq!(
        capture.len(),
        rows,
        "capture-pane returns the pane's rows; client trace: {trace_log}"
    );

    // The armed path ran: the reseed trace line is on the client's
    // record (the pump's view-change reseed and the ladder's share it).
    assert!(
        trace_log.contains("reseed_window"),
        "the landing reseeded through the reseed path; client trace: {trace_log}"
    );

    // The authoritative gate (Patterns/probe-sampling-misses-intermediates):
    // the daemon coalesces same-tick contributions, so a sampled probe can
    // miss the intermediate. The FIRST size report the landing re-seed
    // sends must already carry the settled geometry — no pre-strip
    // intermediate on the wire.
    let reseed_at = trace_log.rfind("reseed_window").expect("a reseed marker");
    let after_reseed = &trace_log[reseed_at..];
    let first_report_rows = report_rows_after(after_reseed)
        .expect("a size report follows the landing reseed on the client trace");
    let last_report_rows = report_rows_last(&trace_log).expect("a size report on the client trace");
    assert_eq!(
        first_report_rows, last_report_rows,
        "the landing's first report already carries the settled geometry \
         (first {first_report_rows} rows, settled {last_report_rows} rows); \
         client trace: {trace_log}"
    );

    // One resize per pane: the ladder's re-seed carried the final
    // geometry, so the landed pane takes at most one transition after
    // its pre-kill baseline (criterion 2's landing variant).
    let traces = trace.join().expect("trace thread");
    for (pane, events) in traces.iter() {
        let transitions = events.len().saturating_sub(1);
        assert!(
            transitions <= 1,
            "the landing resized {pane} more than once: {events:?}; \
             client trace: {trace_log}"
        );
    }

    // The painted pane equals the daemon grid at settle (interior
    // columns, the render_reflow pattern).
    let needle = format!("{label}01");
    let top = painted
        .iter()
        .position(|row| row.contains(&needle))
        .unwrap_or_else(|| panic!("the painted pane's first row ({needle}) is on the host screen; screen: {painted:?}"));
    let left = painted[top]
        .find(&needle)
        .expect("the content's left column");
    let content_cols = capture[0].chars().count();
    for (offset, daemon_row) in capture.iter().enumerate() {
        let painted_row = painted
            .get(top + offset)
            .map(String::as_str)
            .unwrap_or_default();
        let interior = painted_row
            .get(left..left + content_cols)
            .unwrap_or_default();
        assert_eq!(
            interior.trim_end(),
            daemon_row.trim_end(),
            "pane row {offset} paints as the daemon holds it (top {top}, left {left}); \
             screen: {painted:?}; client trace: {trace_log}; stderr: {}",
            stderr.lock().unwrap()
        );
    }
    host.killer.kill().ok();
}

/// The row count of the first `size report WxH (pane %N)` trace line in
/// `log`, for the authoritative first-report gate.
fn report_rows_after(log: &str) -> Option<u16> {
    let marker = "size report ";
    let start = log.find(marker)? + marker.len();
    let rest = &log[start..];
    let rows = rest.split("x").nth(1)?;
    let token: String = rows.chars().take_while(|c| c.is_ascii_digit()).collect();
    token.parse().ok()
}

/// The row count of the LAST `size report` trace line in `log` — the
/// settled geometry.
fn report_rows_last(log: &str) -> Option<u16> {
    let marker = "size report ";
    let start = log.rfind(marker)? + marker.len();
    let rest = &log[start..];
    let rows = rest.split("x").nth(1)?;
    let token: String = rows.chars().take_while(|c| c.is_ascii_digit()).collect();
    token.parse().ok()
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
