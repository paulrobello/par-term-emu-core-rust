//! `par-mux plugin`, driven through the binary.

#![cfg(all(feature = "mux", unix))]

#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use common::MuxFixture;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A `par-mux` command whose home and state directory lie under `home`.
fn par_mux(fixture: &MuxFixture, home: &str) -> Command {
    let home = fixture.dir().join(home);
    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .arg("--socket")
        .arg(fixture.socket())
        .env("PAR_MUX_CONFIG", "/dev/null")
        .env("PAR_MUX_NO_APP_WRAPPER", "1")
        .env("PAR_MUX_NO_LAUNCHD", "1")
        .env("SHELL", "/bin/sh")
        .env("HOME", &home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env_remove("PAR_MUX_ENV")
        .env_remove("PAR_MUX_SOCKET")
        .env_remove("PAR_MUX_CONTROL_SOCKET")
        .env_remove("PAR_MUX_PANE_ID")
        .stdin(Stdio::null());
    command
}

fn output(command: &mut Command) -> Output {
    command.output().expect("par-mux runs")
}

fn succeeds(command: &mut Command) -> String {
    let out = output(command);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A plugin source directory under the fixture.
fn source(fixture: &MuxFixture, name: &str, version: &str) -> PathBuf {
    let dir = fixture.dir().join(format!("src-{name}"));
    std::fs::create_dir_all(&dir).expect("source dir");
    write_manifest(&dir, name, version);
    dir
}

fn write_manifest(dir: &Path, name: &str, version: &str) {
    std::fs::write(
        dir.join("par-mux-plugin.toml"),
        format!(
            "name = \"{name}\"\nversion = \"{version}\"\n[[hook]]\n\
             event = \"notification\"\ncommand = \"true\"\n"
        ),
    )
    .expect("manifest");
}

/// Stops a detached daemon no `Child` handle exists for.
struct StopOnDrop<'a>(&'a MuxFixture);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let _ = par_mux(self.0, "a").arg("--stop").output();
    }
}

/// r2-new-code-01: a plugin command from a shell with another platform state
/// directory acts on the one the running daemon loads.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_plugin_install_from_another_environment_lands_with_the_daemon() {
    let fixture = MuxFixture::new("penv");
    let _stop = StopOnDrop(&fixture);
    succeeds(par_mux(&fixture, "a").args(["--no-attach", "--keep-alive"]));
    let src = source(&fixture, "bell", "1");
    succeeds(
        par_mux(&fixture, "b")
            .args(["plugin", "install", "--trust"])
            .arg(&src),
    );
    let listed = succeeds(par_mux(&fixture, "a").args(["plugin", "list"]));
    assert!(listed.starts_with("bell "), "{listed}");
}

/// `plugin <args>` against the fixture's own state directory.
fn plugin(fixture: &MuxFixture, args: &[&str]) -> Output {
    output(
        par_mux(fixture, "a")
            .arg("--state-dir")
            .arg(fixture.state_dir())
            .arg("plugin")
            .args(args),
    )
}

fn plugins_dir(fixture: &MuxFixture) -> PathBuf {
    fixture.state_dir().join("par-mux/plugins")
}

/// What `plugin list` and the installed manifest say about `bell`.
fn installed(fixture: &MuxFixture) -> (String, String, String) {
    let dir = plugins_dir(fixture);
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    (
        String::from_utf8_lossy(&plugin(fixture, &["list"]).stdout).into_owned(),
        read(dir.join("bell/par-mux-plugin.toml")),
        read(dir.join("installed.json")),
    )
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("plugins dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name != ".lock")
        .collect();
    names.sort();
    names
}

/// r2-daemon-01: an update that only previews, or cannot finish, leaves the
/// installed plugin as it was.
#[test]
fn an_update_that_does_not_finish_keeps_the_plugin() {
    let fixture = MuxFixture::new("upd");
    let src = source(&fixture, "bell", "1");
    let out = plugin(&fixture, &["install", "--trust", src.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    let before = installed(&fixture);
    assert!(before.0.starts_with("bell "), "{before:?}");
    let unchanged = |what: &str, out: &Output, succeeds: bool| {
        assert_eq!(out.status.success(), succeeds, "{what}: {out:?}");
        assert_eq!(installed(&fixture), before, "{what}: {out:?}");
        assert_eq!(
            entries(&plugins_dir(&fixture)),
            ["bell", "installed.json"],
            "{what}"
        );
    };

    write_manifest(&src, "bell", "2");
    let out = plugin(&fixture, &["update", "bell"]);
    unchanged("preview", &out, true);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("bell v2"),
        "{out:?}"
    );

    write_manifest(&src, "other", "2");
    let out = plugin(&fixture, &["update", "bell", "--trust"]);
    unchanged("another name", &out, false);

    std::fs::write(src.join("par-mux-plugin.toml"), "not a manifest").expect("write");
    let out = plugin(&fixture, &["update", "bell", "--trust"]);
    unchanged("invalid manifest", &out, false);

    write_manifest(&src, "bell", "2");
    std::os::unix::fs::symlink("/dev/null", src.join("bad")).expect("symlink");
    let out = plugin(&fixture, &["update", "bell", "--trust"]);
    unchanged("failed copy", &out, false);
    std::fs::remove_file(src.join("bad")).expect("remove");

    let moved = fixture.dir().join("moved");
    std::fs::rename(&src, &moved).expect("rename");
    let out = plugin(&fixture, &["update", "bell", "--trust"]);
    unchanged("missing source", &out, false);
    std::fs::rename(&moved, &src).expect("rename");

    std::fs::write(src.join("extra"), "new").expect("write");
    let out = plugin(&fixture, &["update", "bell", "--trust"]);
    assert!(out.status.success(), "{out:?}");
    let after = installed(&fixture);
    assert!(after.0.starts_with("bell  v2"), "{after:?}");
    assert!(after.1.contains("version = \"2\""), "{after:?}");
    let pin = par_mux::mux::plugins::manifest_digest(&after.1);
    assert!(after.2.contains(&pin), "{after:?}");
    assert!(plugins_dir(&fixture).join("bell/extra").is_file());
    assert_eq!(entries(&plugins_dir(&fixture)), ["bell", "installed.json"]);
}

/// r5-daemon-07: a relative local source is recorded as an absolute path, so
/// an update from another directory reads the same plugin.
#[test]
fn a_relative_source_is_recorded_as_the_place_it_named() {
    let fixture = MuxFixture::new("rel");
    let base = fixture.dir().canonicalize().expect("fixture dir");
    for (cwd, version) in [("good", "1"), ("other", "9")] {
        let dir = base.join(cwd).join("plug");
        std::fs::create_dir_all(&dir).expect("source dir");
        write_manifest(&dir, "bell", version);
    }
    std::fs::create_dir(base.join("empty")).expect("empty dir");
    let run = |cwd: &str, args: &[&str]| {
        succeeds(
            par_mux(&fixture, "a")
                .current_dir(base.join(cwd))
                .arg("--state-dir")
                .arg(fixture.state_dir())
                .arg("plugin")
                .args(args),
        )
    };
    let absolute = base.join("good/plug").display().to_string();
    let preview = run("good", &["install", "./plug"]);
    assert!(
        preview.contains(&format!("source: {absolute}\n")),
        "{preview}"
    );
    run("good", &["install", "--trust", "./plug"]);
    let listed = run("empty", &["list"]);
    assert!(listed.contains(&format!("from {absolute}\n")), "{listed}");
    for (cwd, version) in [("empty", "2"), ("other", "3")] {
        write_manifest(&base.join("good/plug"), "bell", version);
        run(cwd, &["update", "bell", "--trust"]);
        let listed = run(cwd, &["list"]);
        assert!(
            listed.starts_with(&format!("bell  v{version} ")),
            "{listed}"
        );
    }

    // A record an older par-mux wrote still reads from the current directory,
    // and the trusted update stores where that was.
    let records = plugins_dir(&fixture).join("installed.json");
    let old = std::fs::read_to_string(&records).expect("installed.json");
    std::fs::write(&records, old.replace(&absolute, "./plug")).expect("write");
    run("good", &["update", "bell", "--trust"]);
    let listed = run("empty", &["list"]);
    assert!(listed.contains(&format!("from {absolute}\n")), "{listed}");
}

/// r2-daemon-16: installs that overlap are all recorded.
#[test]
fn overlapping_installs_are_all_recorded() {
    let fixture = MuxFixture::new("par");
    for round in 0..5 {
        let names: Vec<String> = (0..6).map(|n| format!("p{round}-{n}")).collect();
        let children: Vec<_> = names
            .iter()
            .map(|name| {
                let src = source(&fixture, name, "1");
                par_mux(&fixture, "a")
                    .arg("--state-dir")
                    .arg(fixture.state_dir())
                    .args(["plugin", "install", "--trust"])
                    .arg(src)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawns")
            })
            .collect();
        for child in children {
            let out = child.wait_with_output().expect("exits");
            assert!(out.status.success(), "{out:?}");
        }
        let listed = String::from_utf8_lossy(&plugin(&fixture, &["list"]).stdout).into_owned();
        for name in &names {
            assert!(listed.contains(&format!("{name}  v1")), "{name}: {listed}");
        }
    }
}

/// r2-daemon-16: a directory with no record is not overwritten, and `remove`
/// deletes it so the plugin can be installed again.
#[test]
fn an_unrecorded_plugin_directory_can_be_removed_and_installed_again() {
    let fixture = MuxFixture::new("orphan");
    let src = source(&fixture, "bell", "1");
    let install = ["install", "--trust", src.to_str().unwrap()];
    let kept = plugins_dir(&fixture).join("bell/mine");
    std::fs::create_dir_all(kept.parent().unwrap()).expect("dir");
    std::fs::write(&kept, "mine").expect("write");

    let out = plugin(&fixture, &install);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("plugin remove bell"),
        "{out:?}"
    );
    assert!(kept.is_file(), "the install deleted it");

    let out = plugin(&fixture, &["remove", "bell"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!kept.exists());
    let out = plugin(&fixture, &["remove", "bell"]);
    assert!(!out.status.success(), "{out:?}");
    let out = plugin(&fixture, &["remove", "installed.json"]);
    assert!(!out.status.success(), "{out:?}");
    let out = plugin(&fixture, &install);
    assert!(out.status.success(), "{out:?}");
}

/// r4-daemon-11: a hook on `layout-change` or `session-changed` runs once
/// for each change the daemon tells clients about, and not for the replay a
/// size report that changes nothing sends to its own client.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn hooks_run_for_layout_change_and_session_changed() {
    use interprocess::TryClone;
    use std::io::BufReader;

    let fixture = MuxFixture::new("hooks");
    let ran = fixture.dir().join("ran");
    let src = fixture.dir().join("src-z");
    std::fs::create_dir_all(&src).expect("source dir");
    let hooks: String = ["layout-change", "session-changed"]
        .iter()
        .map(|event| {
            format!(
                "[[hook]]\nevent = \"{event}\"\ncommand = \"echo $PAR_MUX_EVENT >> '{}'\"\n",
                ran.display()
            )
        })
        .collect();
    std::fs::write(
        src.join("par-mux-plugin.toml"),
        format!("name = \"z\"\nversion = \"1\"\n{hooks}"),
    )
    .expect("manifest");
    let out = plugin(&fixture, &["install", "--trust", src.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");

    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    common::wait_listening(fixture.socket());
    let mut stream = par_mux::mux::connect_local_stream(fixture.socket()).expect("connect");
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut send = |line: &str| {
        let reply = common::command(&mut stream, &mut reader, line);
        assert!(
            reply.last().unwrap().starts_with("%end"),
            "{line}: {reply:?}"
        );
    };
    let count = |event: &str| {
        let text = std::fs::read_to_string(&ran).unwrap_or_default();
        text.lines().filter(|line| *line == event).count()
    };
    // Each step waits for its own hooks, so no run is dropped for want of
    // a slot and a run too many shows up in a later step's count.
    let mut step = |line: &str, layouts: usize, sessions: usize| {
        send(line);
        common::wait_until_true(&format!("{line}: hook runs"), || {
            count("layout-change") >= layouts && count("session-changed") >= sessions
        });
        assert_eq!(
            (count("layout-change"), count("session-changed")),
            (layouts, sessions),
            "{line}"
        );
    };

    step("new-session -s a -- sleep 300", 0, 1);
    step("new-session -d -s b -- sleep 300", 0, 1);
    step("split-window -t %0 -- sleep 300", 1, 1);
    step("resize-pane -t %0 -y 5", 2, 1);
    step("kill-pane -t %2", 3, 1);
    step("split-window -t %0 -- /bin/sh -c 'read x'", 4, 1);
    // The reaper removes the pane that ends.
    step("send-keys -t %3 Enter", 5, 1);
    step("refresh-client -t %0 -C 70x20 -T", 6, 1);
    step("refresh-client -t %0 -C 70x20 -T", 6, 1);
    step("resize-pane -t %0 -Z", 7, 1);
}
