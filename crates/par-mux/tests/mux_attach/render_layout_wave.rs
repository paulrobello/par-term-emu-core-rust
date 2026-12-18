//! Card 01a28a09 (sightings 12 and 13, 2026-12-18): opening or closing a
//! neighbor pane in the tab corrupts the surviving pane while a program
//! in it keeps repainting its live region with cursor-relative motion.
//! The guard splits the window and kills the new pane under that load
//! (side panel up, 200x57 host), then compares the painted pane to
//! `capture-pane` row for row.

use super::*;

/// The pane's program: a transcript above a four-line live region
/// (spinner, rule, input, footer) painted with `ESC[nA` / `ESC[2K`. A
/// changed tty size repaints everything, the way claude re-renders on
/// SIGWINCH. The `done` file ends the run on a final frame.
const LIVE_PANE: &str = r#"DONE="$1"
paint() {
    printf '\033[2J\033[H'
    i=1
    while [ $i -le 30 ]; do
        printf 'transcript %04d\r\n' "$i"
        i=$((i + 1))
    done
    printf 'SPIN-0\r\nRULE\r\nINPUT\r\nFOOT'
}
last=""
n=0
while :; do
    now=$(stty size)
    if [ "$now" != "$last" ]; then
        paint
        last=$now
    else
        n=$((n + 1))
        printf '\033[3A\033[2K\rSPIN-%d\033[B\033[2K\rRULE\033[B\033[2K\rINPUT\033[B\033[2K\rFOOT' "$n"
    fi
    if [ -e "$DONE" ]; then
        printf '\033[3A\033[2K\rSPIN-END\033[B\033[2K\rRULE\033[B\033[2K\rINPUT\033[B\033[2K\rFOOT'
        break
    fi
    sleep 0.05
done
sleep 60
"#;

fn pane_cols(client: &mut par_mux::mux::MuxClient, pane: &str) -> usize {
    let info = client
        .send(&format!("pane-info -t {pane}"))
        .expect("pane-info")
        .join(" ");
    info.split_whitespace()
        .find(|t| t.contains('x') && t.split('x').all(|p| p.parse::<usize>().is_ok()))
        .expect("COLSxROWS")
        .split_once('x')
        .expect("COLSxROWS")
        .0
        .parse()
        .expect("cols")
}

fn run(reflow: bool, steps: &[&str]) {
    let fixture = MuxFixture::new("renderlayoutwave");
    let daemon_keys = if reflow {
        vec!["xterm-resize-reflow = true".to_string()]
    } else {
        Vec::new()
    };
    let _daemon = common::spawn_daemon_with_daemon_keys(&fixture, &daemon_keys);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    let done = fixture.dir().join("done");
    let script = fixture.dir().join("live-pane.sh");
    std::fs::write(&script, LIVE_PANE).expect("write the pane script");
    common::send(
        &mut client,
        &format!(
            "new-session -s att -x 80 -y 24 -- sh {} {}",
            script.display(),
            done.display()
        ),
    )
    .expect("session");
    let live = session_first_pane(&mut client, "$0");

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
    let mut bytes = wait_for_output(&host, b"\x00-never", Duration::from_millis(1500));
    // The footer paints once (later frames only change the spinner's
    // digit), so it may already sit in the settle wait's bytes.
    if !output_contains(&bytes, b"FOOT") {
        bytes.extend_from_slice(&expect_output(
            &host,
            b"FOOT",
            Duration::from_secs(20),
            "the pane's footer reached the host screen",
        ));
    }

    for step in steps {
        client.send(step).expect("layout step");
        bytes.extend_from_slice(&wait_for_output(
            &host,
            b"\x00-never",
            Duration::from_millis(1500),
        ));
    }

    std::fs::write(&done, b"done").expect("end the program");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        bytes.extend_from_slice(&wait_for_output(
            &host,
            b"\x00-never",
            Duration::from_millis(500),
        ));
        let capture = client
            .send(&format!("capture-pane -t {live}"))
            .expect("capture-pane");
        if capture.iter().any(|row| row.starts_with("SPIN-END")) || Instant::now() > deadline {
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

    let capture = client
        .send(&format!("capture-pane -t {live}"))
        .expect("capture-pane");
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
    let trace = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    assert_eq!(
        foot_painted.len(),
        1,
        "the footer paints once; painted {foot_painted:?}; steps {steps:?}; screen: {painted:#?}; \
         daemon: {capture:#?}; trace: {trace}"
    );
    let bottom = foot_painted[0];
    let top = (bottom + 1).saturating_sub(foot_daemon + 1);
    let left = painted[bottom]
        .chars()
        .position(|c| c == 'F')
        .expect("footer column");
    let cols = pane_cols(&mut client, &live);
    for (offset, daemon_row) in capture.iter().enumerate().take(foot_daemon + 1) {
        let painted_row: String = painted
            .get(top + offset)
            .map(|row| row.chars().skip(left).take(cols).collect())
            .unwrap_or_default();
        assert_eq!(
            painted_row.trim_end(),
            daemon_row.trim_end(),
            "pane row {offset} paints as the daemon holds it (top {top}, left {left}, steps {steps:?}); \
             capture: {capture:#?}; screen: {painted:#?}"
        );
    }
    host.killer.kill().ok();
}

#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn closing_a_neighbor_pane_leaves_the_live_pane_painted_as_the_daemon_holds_it() {
    run(
        true,
        &["split-window -h -t @0 -- sleep 600", "kill-pane -t %1"],
    );
}

#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn opening_a_neighbor_pane_leaves_the_live_pane_painted_as_the_daemon_holds_it() {
    run(true, &["split-window -h -t @0 -- sleep 600"]);
}

#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn closing_a_neighbor_pane_without_xterm_reflow_leaves_the_live_pane_painted() {
    run(
        false,
        &["split-window -h -t @0 -- sleep 600", "kill-pane -t %1"],
    );
}

#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_stacked_neighbor_opening_and_closing_leaves_the_live_pane_painted() {
    run(
        true,
        &[
            "split-window -v -t @0 -- sleep 600",
            "kill-pane -t %1",
            "split-window -h -t @0 -- sleep 600",
            "kill-pane -t %2",
        ],
    );
}
