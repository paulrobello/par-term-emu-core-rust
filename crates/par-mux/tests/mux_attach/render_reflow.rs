//! Pane resize reflow in lockstep with a real daemon (card 01a22d75).

use super::*;

/// The pane's program: a full screen of labelled rows for whatever size
/// the pane has, the cursor left on the last row; then, once the row count
/// has held still for two seconds, one more line on the last row — the
/// cell-level update a bottom-anchored TUI makes after a resize.
const ANCHORED_FRAME: &str = r#"set -- $(stty size)
i=1
while [ $i -le $1 ]; do
    printf '\033[%d;1HL%02d' "$i" "$i"
    i=$((i + 1))
done
last=$1
stable=0
while [ $stable -lt 2 ]; do
    sleep 1
    set -- $(stty size)
    if [ "$1" = "$last" ]; then stable=$((stable + 1)); else stable=0; last=$1; fi
done
printf '\033[%d;1HBOTTOM-ANCHORED' "$last"
sleep 60
"#;

/// The pane's PTY size from `pane-info` (`COLSxROWS`).
fn pane_size(client: &mut par_mux::mux::MuxClient, pane: &str) -> (usize, usize) {
    let info = client
        .send(&format!("pane-info -t {pane}"))
        .expect("pane-info");
    let token = info
        .join(" ")
        .split_whitespace()
        .find(|token| token.contains('x'))
        .expect("the pane's COLSxROWS")
        .to_string();
    let (cols, rows) = token.split_once('x').expect("COLSxROWS");
    (cols.parse().expect("cols"), rows.parse().expect("rows"))
}

/// A daemon started with `xterm-resize-reflow` reflows its pane grids the
/// xterm.js way and flags the pane's replay reply. The render client puts
/// its emulator on the same mode, so when the host loses a row — the refit
/// a chrome row appearing performs, which replays no pane already on
/// screen — the emulator stays on the daemon's base: the pane's rows paint
/// exactly as `capture-pane` reads them, update included. On the default
/// resize the emulator keeps its top row and loses the bottom one instead,
/// and every row paints one line off.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_reflow_pane_stays_on_the_daemon_base_when_the_host_loses_a_row() {
    let fixture = MuxFixture::new("renderreflow");
    let _daemon = common::spawn_daemon_with_daemon_keys(
        &fixture,
        &["xterm-resize-reflow = true".to_string()],
    );
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    let script = fixture.dir().join("anchored-frame.sh");
    std::fs::write(&script, ANCHORED_FRAME).expect("write the pane script");
    common::send(
        &mut client,
        &format!("new-session -s att -x 80 -y 24 -- sh {}", script.display()),
    )
    .expect("new-session");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    assert!(
        client
            .send(&format!("pane-info -t {pane}"))
            .expect("pane-info")
            .join(" ")
            .contains("reflow=1"),
        "the daemon advertises the pane's reflow mode"
    );

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    expect_output(
        &host,
        b"L24",
        Duration::from_secs(10),
        "the seeded frame reached the host screen",
    );
    while host.output_rx.try_recv().is_ok() {}

    // The host loses a row, and every pane with it.
    host.master
        .resize(PtySize {
            rows: 23,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("host resize");
    // The pane's own update follows: on the daemon's grid, then on the
    // host screen. Everything read past the resize is painted at 23 rows.
    let got = expect_output(
        &host,
        b"BOTTOM-ANCHORED",
        Duration::from_secs(20),
        "the pane's update after the resize reached the host screen",
    );
    let mut painted_bytes = got;
    painted_bytes.extend_from_slice(&wait_for_output(
        &host,
        b"\x00-never",
        Duration::from_millis(400),
    ));
    assert!(
        child_exit(&mut host, Duration::from_millis(200)).is_none(),
        "the render client exited early; stderr: {}",
        stderr.lock().unwrap()
    );

    // Ground truth: the daemon's own grid.
    let (cols, rows) = pane_size(&mut client, &pane);
    let capture: Vec<String> = client
        .send(&format!("capture-pane -t {pane}"))
        .expect("capture-pane");
    assert_eq!(capture.len(), rows, "capture-pane returns the pane's rows");
    assert_eq!(capture[rows - 1].trim_end(), "BOTTOM-ANCHORED");
    let first_label: usize = capture[0]
        .trim_start_matches('L')
        .trim()
        .parse()
        .expect("the first row still holds a label");
    assert!(
        first_label > 1,
        "rows left the pane since the 24-row draw: {:?}",
        &capture[..3]
    );

    // The painted pane: find its last row, then compare upwards.
    let painted = reconstructed_screen(&painted_bytes, 23, 80).0;
    let bottom = painted
        .iter()
        .position(|row| row.contains("BOTTOM-ANCHORED"))
        .expect("the update is on the host screen");
    assert!(
        bottom + 1 >= rows,
        "the pane's rows fit above its last painted row: bottom {bottom}, rows {rows}"
    );
    let left = painted[bottom]
        .find("BOTTOM-ANCHORED")
        .expect("the update's column");
    assert_eq!(
        &painted[bottom][left..left + "BOTTOM-ANCHORED".len()],
        "BOTTOM-ANCHORED"
    );
    let top = bottom + 1 - rows;
    for (offset, daemon_row) in capture.iter().enumerate() {
        let painted_row = &painted[top + offset];
        let end = (left + cols).min(painted_row.len());
        assert_eq!(
            painted_row.get(left..end).unwrap_or_default().trim_end(),
            daemon_row.trim_end(),
            "pane row {offset} paints as the daemon holds it (top {top}, left {left}); stderr: {}",
            stderr.lock().unwrap()
        );
    }
    host.killer.kill().ok();
}
