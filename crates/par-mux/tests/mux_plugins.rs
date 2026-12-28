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
