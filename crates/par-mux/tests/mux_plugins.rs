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
