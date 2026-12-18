//! Card 01a28a09: a compaction-scale diff wave landing while the client
//! switches onto the pane's window (sighting 2026-12-18 08:30 PST). The
//! pane's program repaints its live region the way claude does, with
//! cursor-relative motion from wherever the cursor sits, so an emulator
//! whose grid or cursor sits off the daemon's paints the live region at
//! the wrong rows and nothing heals it. This guard is green on main: a
//! ~40 KB transcript rewrite plus a cursor-relative live region, painted
//! when the client re-seeds onto an unwatched split window (side panel up,
//! 200x57 host, a daemon `select-window` mid-wave) and again when the
//! pane repaints after the host resize, equals `capture-pane` row for
//! row. The sighting is not reproduced here and the card stays open.

use super::*;

/// The pane's program. After `go` appears it rewrites the whole
/// transcript (about 75 KB: 2800 lines under the pane width, so capture-pane rows stay physical rows), then repaints a four-line live region
/// (spinner, rule, input, footer) with `ESC[nA` / `ESC[2K` for the rest of
/// its run, and leaves the final frame standing.
const WAVE_PANE: &str = r#"GO="$1"
paint() {
    printf '\033[2J\033[H'
    i=1
    while [ $i -le 2800 ]; do
        printf 'transcript %04d %012d\r\n' "$i" "$i"
        i=$((i + 1))
    done
    printf 'SPIN-0\r\nRULE\r\nINPUT\r\nFOOT'
}
last=""
n=0
while [ "$n" -lt 40 ]; do
    now=$(stty size)
    if [ "$now" != "$last" ] && [ -e "$GO" ]; then
        paint
        last=$now
    elif [ -n "$last" ]; then
        n=$((n + 1))
        printf '\033[3A\033[2K\rSPIN-%d\033[B\033[2K\rRULE\033[B\033[2K\rINPUT\033[B\033[2K\rFOOT' "$n"
    fi
    sleep 0.1
done
sleep 60
"#;

#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_wave_landing_during_a_window_switch_paints_the_live_region_where_the_daemon_holds_it() {
    let fixture = MuxFixture::new("renderwave");
    let _daemon = common::spawn_daemon_with_daemon_keys(
        &fixture,
        &["xterm-resize-reflow = true".to_string()],
    );
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    let go = fixture.dir().join("go");
    let script = fixture.dir().join("wave-pane.sh");
    std::fs::write(&script, WAVE_PANE).expect("write the pane script");
    common::send(&mut client, "new-session -s att -x 80 -y 24 -- sleep 600").expect("session");
    common::send(
        &mut client,
        &format!(
            "new-window -t $0 -- sh {} {}",
            script.display(),
            go.display()
        ),
    )
    .expect("new-window");
    common::send(&mut client, "rename-window -t @0 one").expect("rename @0");
    common::send(&mut client, "rename-window -t @1 two").expect("rename @1");
    common::send(&mut client, "select-window -t @0").expect("back to @0");
    common::send(&mut client, "split-window -h -t @1 -- sleep 600").expect("split");
    let wave_pane = session_first_pane(&mut client, "$0");
    let wave_pane = {
        let windows = common::send(&mut client, "list-panes -t @1").expect("list-panes");
        windows
            .iter()
            .filter_map(|l| l.split_whitespace().next())
            .find(|t| t.starts_with('%'))
            .map(str::to_string)
            .unwrap_or(wave_pane)
    };

    let stderr_path = fixture.dir().join("attach-trace.log");
    let (mut host, stderr) = spawn_attach_host(
        &fixture,
        &["-t", "@0"],
        "render",
        "[client]\nsidebar-on-launch = true\n",
        &[("PAR_MUX_INPUT_TRACE", "1")],
        false,
        Some(&stderr_path),
    );
    let _ = wait_for_output(&host, b"\x00-never", Duration::from_millis(1500));
    host.master
        .resize(PtySize {
            rows: 57,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("host resize");
    let _ = wait_for_output(&host, b"\x00-never", Duration::from_millis(1500));
    while host.output_rx.try_recv().is_ok() {}

    // The wave starts, and the client switches onto its window at once.
    std::fs::write(&go, b"go").expect("release the wave");
    client.send("select-window -t @1").expect("select-window");

    let mut bytes = expect_output(
        &host,
        b"FOOT",
        Duration::from_secs(20),
        "the wave's footer reached the host screen",
    );
    // The program ends 3 s after the wave; wait for its final frame.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        bytes.extend_from_slice(&wait_for_output(
            &host,
            b"\x00-never",
            Duration::from_millis(500),
        ));
        let capture = client
            .send(&format!("capture-pane -t {wave_pane}"))
            .expect("capture-pane");
        if capture.iter().any(|row| row.starts_with("SPIN-40")) || Instant::now() > deadline {
            break;
        }
    }
    bytes.extend_from_slice(&wait_for_output(
        &host,
        b"\x00-never",
        Duration::from_millis(800),
    ));
    assert!(
        child_exit(&mut host, Duration::from_millis(200)).is_none(),
        "the render client exited early; stderr: {}",
        stderr.lock().unwrap()
    );

    let capture: Vec<String> = client
        .send(&format!("capture-pane -t {wave_pane}"))
        .expect("capture-pane");
    let trace = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    let painted = reconstructed_screen(&bytes, 57, 200).0;
    let foot_daemon = capture
        .iter()
        .rposition(|row| row.starts_with("FOOT"))
        .unwrap_or_else(|| panic!("the daemon grid holds the footer: {capture:?}"));
    let foot_painted: Vec<usize> = painted
        .iter()
        .enumerate()
        .filter(|(_, row)| row.contains("FOOT"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        foot_painted.len(),
        1,
        "the footer paints once; painted {foot_painted:?}; screen: {painted:?}; trace: {trace}"
    );
    let bottom = foot_painted[0];
    let top = bottom + 1 - (foot_daemon + 1);
    let left = painted[bottom]
        .chars()
        .position(|c| c == 'F')
        .expect("footer column");
    let cols = {
        let info = client
            .send(&format!("pane-info -t {wave_pane}"))
            .expect("pane-info")
            .join(" ");
        let token = info
            .split_whitespace()
            .find(|t| t.contains('x'))
            .expect("COLSxROWS");
        token
            .split_once('x')
            .expect("COLSxROWS")
            .0
            .parse::<usize>()
            .expect("cols")
    };
    for (offset, daemon_row) in capture.iter().enumerate().take(foot_daemon + 1) {
        let painted_row: String = painted
            .get(top + offset)
            .map(|row| row.chars().skip(left).take(cols).collect())
            .unwrap_or_default();
        assert_eq!(
            painted_row.trim_end(),
            daemon_row.trim_end(),
            "pane row {offset} paints as the daemon holds it (top {top}, left {left}); \
             capture: {capture:?}; screen: {painted:?}"
        );
    }
    host.killer.kill().ok();
}
