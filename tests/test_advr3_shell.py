"""Shell integration scripts, driven through real shells in a PTY.

Needs only the standard library. Every shell gets a scratch HOME and its own
rc file, so none of the developer's configuration is read.
"""

import os
import re
import select
import shutil
import subprocess
import sys
import time
from collections.abc import Callable
from pathlib import Path

import pytest
from conftest import WAIT

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs a Unix PTY")

SI = Path(__file__).resolve().parent.parent / "shell_integration"
SCRIPTS = {
    ext: SI / f"par_term_emu_core_rust_shell_integration.{ext}"
    for ext in ("bash", "zsh", "fish")
}
PROMPT_END = b"\x1b]133;B\x07"
BASHES = sorted(
    {
        p
        for p in ("/bin/bash", "/opt/homebrew/bin/bash", shutil.which("bash"))
        if p and os.path.exists(p)
    }
)
ZSH = shutil.which("zsh")
FISH = shutil.which("fish")


def _major_minor(bash: str) -> tuple[int, int]:
    out = subprocess.check_output(
        [bash, "-c", "echo ${BASH_VERSINFO[0]} ${BASH_VERSINFO[1]}"]
    )
    major, minor = out.split()
    return int(major), int(minor)


PS0_BASHES = [b for b in BASHES if _major_minor(b) >= (4, 4)]


def _fish_version() -> tuple[int, int]:
    if FISH is None:
        return (0, 0)
    out = subprocess.check_output(
        [FISH, "--no-config", "-c", "echo $version"], timeout=WAIT
    )
    found = re.match(rb"(\d+)\.(\d+)", out)
    assert found, out
    return int(found.group(1)), int(found.group(2))


# fish sends A itself from 4.0 on, and B from 4.3 on
FISH_NATIVE_MARKS = _fish_version() >= (4, 0)
FISH_NATIVE_PROMPT_END = _fish_version() >= (4, 3)


def _write_bash_rc(path: Path, home: Path, text: str) -> None:
    """Write an rc for a test bash, undoing what the host's system rc did.

    Debian and Ubuntu read /etc/bash.bashrc before ``--rcfile``: it may set a
    PROMPT_COMMAND, and prints a sudo hint when HOME has no .hushlogin.
    """
    (home / ".hushlogin").touch()
    path.write_text(f"unset PROMPT_COMMAND\n{text}")


class Shell:
    """An interactive shell on a PTY, reading only the given rc text."""

    def __init__(
        self,
        shell: str,
        home: Path,
        rc: str,
        env: dict[str, str] | None = None,
    ) -> None:
        import pty

        full_env = {
            "HOME": str(home),
            "ZDOTDIR": str(home),
            "TERM": "xterm-256color",
            "PATH": "/usr/bin:/bin",
            "HISTFILE": str(home / "history"),
            **(env or {}),
        }
        if shell.endswith("zsh"):
            (home / ".zshrc").write_text(rc)
            argv = ["zsh", "-d", "-i"]
        else:
            _write_bash_rc(home / "rc", home, rc)
            argv = ["bash", "--noprofile", "--rcfile", str(home / "rc"), "-i"]
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(home)
            os.execve(shell, argv, full_env)

    def read_until(self, needle: bytes, count: int = 1) -> bytes:
        out = b""
        deadline = time.monotonic() + WAIT
        while out.count(needle) < count:
            if time.monotonic() > deadline:
                raise AssertionError(f"no {needle!r} within {WAIT:.0f} s: {out!r}")
            if select.select([self.fd], [], [], 0.05)[0]:
                try:
                    data = os.read(self.fd, 65536)
                except OSError:
                    data = b""
                if not data:
                    raise AssertionError(f"the shell exited: {out!r}")
                out += data
        return out

    def run(self, line: str) -> bytes:
        os.write(self.fd, line.encode() + b"\n")
        return self.read_until(PROMPT_END)

    def close(self) -> None:
        os.close(self.fd)
        os.waitpid(self.pid, 0)


def _command_done(out: bytes) -> bool:
    """A finished command followed by the whole of the next prompt."""
    return b"133;D" in out and PROMPT_END in out.rsplit(b"133;D", 1)[1]


class _Fish:
    """fish on a PTY, answering its terminal queries and reading until quiet."""

    def __init__(self, home: Path) -> None:
        import pty

        assert FISH
        env = {
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_DATA_HOME": str(home / "data"),
            "TERM": "xterm-256color",
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
        }
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(home)
            os.execve(FISH, ["fish", "-i"], env)

    def settle(
        self, until: Callable[[bytes], bool] | None = None, quiet: float = 0.7
    ) -> bytes:
        """Read until ``until`` accepts the output and fish then stays quiet."""
        until = until or _command_done
        out = b""
        deadline = time.monotonic() + WAIT
        last = time.monotonic()
        while not until(out) or time.monotonic() - last < quiet:
            assert time.monotonic() < deadline, f"fish: incomplete output {out!r}"
            if select.select([self.fd], [], [], 0.05)[0]:
                data = os.read(self.fd, 65536)
                if not data:
                    break
                if b"\x1b[6n" in data:
                    os.write(self.fd, b"\x1b[1;1R")
                if b"\x1b[c" in data or b"\x1b[0c" in data:
                    os.write(self.fd, b"\x1b[?62;c")
                out += data
                last = time.monotonic()
        return out

    def send(self, data: bytes, until: Callable[[bytes], bool] | None = None) -> bytes:
        os.write(self.fd, data)
        return self.settle(until)

    def run_line(self, line: str) -> bytes:
        """Run a line whose prompt may lack its marks."""
        marker = b"RAN-LINE\r\n"
        return self.send(
            f"{line}; echo RAN-''LINE\r".encode(),
            lambda out: marker in out and b"> " in out.rsplit(marker, 1)[1],
        )

    def close(self) -> None:
        os.kill(self.pid, 9)
        os.close(self.fd)
        os.waitpid(self.pid, 0)


def _bash_rc(before: str = "", after: str = "") -> str:
    return f'PS1="$ "\n{before}\nsource "{SCRIPTS["bash"]}"\n{after}\n'


def _zsh_rc(before: str = "", after: str = "") -> str:
    return f'PS1="$ "\n{before}\nsource "{SCRIPTS["zsh"]}"\n{after}\n'


def _session(
    shell: str,
    home: Path,
    rc: str,
    lines: list[str],
    env: dict[str, str] | None = None,
) -> tuple[bytes, list[bytes]]:
    """The startup output and what each line produced."""
    sh = Shell(shell, home, rc, env)
    try:
        start = sh.read_until(PROMPT_END)
        return start, [sh.run(line) for line in lines]
    finally:
        sh.close()


def _c(text: str) -> bytes:
    return b"\x1b]133;C;%s\x07" % text.encode()


def _assert_c_before(ran: bytes, text: str, output: bytes) -> None:
    assert ran.count(b"\x1b]133;C;") == 1, ran
    assert _c(text) in ran, ran
    assert ran.index(_c(text)) < ran.index(output), ran


OUT = "echo OUT-$((1+1))"
OUT_BYTES = b"OUT-2\r\n"


# R3-006
@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize("opts", ["set -u", "set -eu", "set -euo pipefail"])
def test_bash_under_nounset_and_errexit(bash: str, opts: str, tmp_path: Path) -> None:
    start, (failed, ran, empty) = _session(
        bash, tmp_path, _bash_rc(opts), ["false && :", OUT, ""]
    )

    assert b"unbound variable" not in start + failed + ran + empty, start
    assert b"\x1b]133;D;1\x07" in failed, failed
    _assert_c_before(ran, OUT, OUT_BYTES)
    assert b"\x1b]133;D;0\x07" in ran, ran


# R3-022
@pytest.mark.parametrize("bash", BASHES)
def test_bash_posix_mode_runs_no_dash_command(bash: str, tmp_path: Path) -> None:
    start, (ran, trap) = _session(
        bash, tmp_path, _bash_rc("set -o posix"), [OUT, "trap -p DEBUG"]
    )

    assert b"not found" not in start + ran + trap, start + ran + trap
    assert b"\n-\r" not in trap and b"\n-\n" not in trap, trap
    _assert_c_before(ran, OUT, OUT_BYTES)


# R3-023
@pytest.mark.parametrize("bash", PS0_BASHES)
def test_bash_subshell_command_is_marked_first(bash: str, tmp_path: Path) -> None:
    command = "(echo SUB-$((1+1)); exit 3)"
    _, (ran, after, _, status) = _session(
        bash, tmp_path, _bash_rc(), [command, "echo $?", "false", 'echo "S=$?"']
    )
    assert b"S=1\r\n" in status, status

    _assert_c_before(ran, command, b"SUB-2\r\n")
    assert b"\x1b]133;D;3\x07" in ran, ran
    assert b"\x073\r\n" in after, after


@pytest.mark.parametrize("bash", PS0_BASHES)
def test_bash_repeated_subshell_with_ignoreboth(bash: str, tmp_path: Path) -> None:
    command = "(echo SUB-$((1+1)))"
    _, (_, again, hidden) = _session(
        bash,
        tmp_path,
        _bash_rc("HISTCONTROL=ignoreboth"),
        [command, command, " echo HID-$((1+1))"],
    )

    # Neither is recorded and no DEBUG trap fires for them, so they are not
    # named, and never after the earlier command.
    _assert_c_before(again, "", b"SUB-2\r\n")
    _assert_c_before(hidden, "", b"HID-2\r\n")


@pytest.mark.parametrize("bash", PS0_BASHES)
def test_bash_user_ps0_is_kept(bash: str, tmp_path: Path) -> None:
    _, (ran, again, status) = _session(
        bash,
        tmp_path,
        _bash_rc("PS0='USER-PS0 '"),
        [OUT, OUT, 'false; echo "S=$?"'],
    )

    for seen in (ran, again):
        assert seen.count(b"USER-PS0 ") == 1, seen
        _assert_c_before(seen, OUT, OUT_BYTES)
    assert b"S=1\r\n" in status, status


# R3-077
@pytest.mark.parametrize("bash", BASHES)
def test_bash_user_hooks_run_and_see_the_status(bash: str, tmp_path: Path) -> None:
    hooks = 'precmd() { echo "[PRE""CMD]"; }; preexec() { echo "[PRE""EXEC]"; }'
    after = 'pc() { echo "[PC:$?]"; }; precmd_functions+=(pc)'
    rc = _bash_rc(f"{hooks}\nf() {{ return 7; }}", after)
    start, (ran,) = _session(bash, tmp_path, rc, ["f"])

    assert start.count(b"[PRECMD]") == 1, start
    assert b"[PC:7]" in ran, ran
    assert b"[PRECMD]" in ran and b"[PREEXEC]" in ran, ran


# R3-078
@pytest.mark.parametrize("bash", BASHES)
def test_bash_promptvars_off_keeps_exit_codes(bash: str, tmp_path: Path) -> None:
    _, (_, failed, ran) = _session(
        bash, tmp_path, _bash_rc(), ["shopt -u promptvars", "false", OUT]
    )

    assert b"\x1b]133;D;1\x07" in failed, failed
    assert b"$?" not in failed and b"$(__" not in failed + ran, failed + ran
    _assert_c_before(ran, OUT, OUT_BYTES)


@pytest.mark.parametrize("bash", BASHES)
def test_bash_exit_code_survives_user_prompt_command(bash: str, tmp_path: Path) -> None:
    _, (failed,) = _session(bash, tmp_path, _bash_rc("PROMPT_COMMAND=true"), ["false"])

    assert b"\x1b]133;D;1\x07" in failed, failed


# R3-080
@pytest.mark.parametrize("bash", BASHES)
def test_bash_command_equal_to_a_prompt_command(bash: str, tmp_path: Path) -> None:
    _, (ran, empty) = _session(
        bash, tmp_path, _bash_rc("PROMPT_COMMAND='echo q'"), ["echo q", ""]
    )

    _assert_c_before(ran, "echo q", b"\x07q\r\n")
    assert empty.count(b"\x1b]133;C;") == 1 and _c("") in empty, empty


# R3-081
@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize(
    "disable", ["HISTSIZE=0", "set +o history"], ids=["histsize", "set"]
)
def test_bash_without_history_marks_before_output(
    bash: str, disable: str, tmp_path: Path
) -> None:
    _, (_, ran, again) = _session(bash, tmp_path, _bash_rc(), [disable, OUT, OUT])

    for seen in (ran, again):
        _assert_c_before(seen, "", OUT_BYTES)


# R3-082
@pytest.mark.parametrize("bash", BASHES)
def test_bash_redraw_does_not_finish_the_command_again(
    bash: str, tmp_path: Path
) -> None:
    sh = Shell(bash, tmp_path, _bash_rc())
    try:
        sh.read_until(PROMPT_END)
        assert b"\x1b]133;D;1\x07" in sh.run("false")
        os.write(sh.fd, b"\x0c")
        redraw = sh.read_until(PROMPT_END)
        os.write(sh.fd, b"\x0c")
        redraw += sh.read_until(PROMPT_END)
    finally:
        sh.close()

    assert b"\x1b]133;D" not in redraw, redraw


# R3-083
@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize("append", ["", 'PROMPT_COMMAND="$PROMPT_COMMAND;true"'])
def test_bash_prompt_command_keeps_blank_lines(
    bash: str, append: str, tmp_path: Path
) -> None:
    before = 'PROMPT_COMMAND=\'printf "%s\\n" "[a\n\nb]"\''
    start, (_, second, size, same) = _session(
        bash,
        tmp_path,
        _bash_rc(before, append),
        ["", "", "n=${#PROMPT_COMMAND}", 'echo "G=$((${#PROMPT_COMMAND}-n))"'],
    )

    assert b"[a\r\n\r\nb]" in start, start
    assert b"[a\r\n\r\nb]" in second, second
    assert b"G=0\r\n" in same, size + same


# R3-112
@pytest.mark.parametrize("shell", BASHES + ([ZSH] if ZSH else []))
def test_nested_shell_sends_no_finish_before_its_first_prompt(
    shell: str, tmp_path: Path
) -> None:
    zsh = shell.endswith("zsh")
    rc = _zsh_rc() if zsh else _bash_rc()
    command = f"{shell} -d -i" if zsh else f'{shell} --noprofile --rcfile "$HOME/rc" -i'
    start, (nested, _) = _session(shell, tmp_path, rc, [command, "exit"])

    assert b"\x1b]133;D" not in start, start
    assert b"\x1b]133;D" not in nested, nested
    assert b"\x1b]133;A\x07" in nested, nested


# R3-102
@pytest.mark.parametrize("shell", BASHES + ([ZSH] if ZSH else []))
@pytest.mark.parametrize("term", ["screen", "screen-256color", "tmux", "tmux-256color"])
def test_not_installed_inside_a_multiplexer(
    shell: str, term: str, tmp_path: Path
) -> None:
    rc = _zsh_rc() if shell.endswith("zsh") else _bash_rc()
    sh = Shell(shell, tmp_path, rc, {"TERM": term})
    try:
        os.write(sh.fd, b"echo AL''IVE\n")
        seen = sh.read_until(b"ALIVE\r\n")
    finally:
        sh.close()
    assert b"\x1b]133;" not in seen, seen

    # The opt-in still installs.
    opted = {"TERM": term, "ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX": "1"}
    start, _ = _session(shell, tmp_path, rc, [], opted)
    assert PROMPT_END in start, start


# R3-109
@pytest.mark.parametrize("shell", BASHES + ([ZSH] if ZSH else []))
def test_no_hostname_program_is_silent(shell: str, tmp_path: Path) -> None:
    tools = tmp_path / "bin"
    tools.mkdir()
    for name in ("sed", "grep", "base64", "tr", "uname"):
        found = shutil.which(name, path="/usr/bin:/bin")
        assert found
        (tools / name).symlink_to(found)
    rc = _zsh_rc() if shell.endswith("zsh") else _bash_rc()
    start, (ran,) = _session(shell, tmp_path, rc, [""], {"PATH": str(tools)})

    assert b"not found" not in start + ran, start + ran
    assert re.search(rb"\x1b\]7;file://[a-zA-Z0-9._-]+/", ran), ran


# R3-076
@pytest.mark.skipif(ZSH is None, reason="needs zsh")
def test_zsh_without_prompt_percent(tmp_path: Path) -> None:
    assert ZSH
    start, (ran,) = _session(ZSH, tmp_path, _zsh_rc("unsetopt promptpercent"), ["true"])

    assert b"%{" not in start + ran, start + ran
    assert b"\x1b]133;A\x07" in ran, ran


@pytest.mark.skipif(ZSH is None, reason="needs zsh")
@pytest.mark.parametrize("extra", ["", "setopt ksharrays"])
def test_zsh_with_parameter_warnings(extra: str, tmp_path: Path) -> None:
    assert ZSH
    rc = _zsh_rc(f"setopt warncreateglobal warnnestedvar\n{extra}")
    start, outputs = _session(
        ZSH, tmp_path, rc, ["true", "", "par_term_emu_set_user_var k v"]
    )

    seen = start + b"".join(outputs)
    assert b"in function" not in seen, seen
    assert b"SetUserVar=k=dg==" in seen, seen


# R3-079
@pytest.mark.skipif(ZSH is None, reason="needs zsh")
@pytest.mark.parametrize("extra", ["", "setopt ksharrays"])
def test_zsh_marks_survive_a_later_prompt_hook(extra: str, tmp_path: Path) -> None:
    assert ZSH
    after = 'h() { PS1="H$((++n))> "; }; precmd_functions+=(h)'
    sh = Shell(ZSH, tmp_path, _zsh_rc(extra, after))
    try:
        # The first prompt belongs to the later hook; marks return afterwards.
        sh.read_until(b"H1> ")
        os.write(sh.fd, b"false\n")
        second = sh.read_until(PROMPT_END)
        third = sh.run("false")
    finally:
        sh.close()

    for seen in (second, third):
        assert b"\x1b]133;A\x07" in seen and b"\x1b]133;D;1\x07" in seen, seen
    assert b"H3> \x1b]133;B\x07" in third, third


@pytest.mark.skipif(ZSH is None, reason="needs zsh")
def test_zsh_manual_marks_are_not_doubled(tmp_path: Path) -> None:
    assert ZSH
    ps1 = "PS1='%{$(par_term_emu_prompt_mark)%}> '"
    _, (ran,) = _session(ZSH, tmp_path, _zsh_rc("setopt promptsubst", ps1), ["true"])

    assert ran.count(b"\x1b]133;A\x07") == 1, ran


# R3-025, R3-075
@pytest.mark.parametrize("shell", ["bash", "zsh", "fish"])
def test_installer_adds_one_block(shell: str, tmp_path: Path) -> None:
    home = tmp_path / "home"
    config = tmp_path / "xdg"
    home.mkdir()
    env = {"HOME": str(home), "XDG_CONFIG_HOME": str(config), "PATH": "/usr/bin:/bin"}
    stderr = b""
    for _ in range(3):
        stderr = subprocess.run(
            ["/bin/bash", str(SI / "install.sh"), shell],
            env=env,
            capture_output=True,
            timeout=WAIT,
            check=True,
        ).stderr
    rc = {
        "bash": home / ".bashrc",
        "zsh": home / ".zshrc",
        "fish": config / "fish" / "config.fish",
    }[shell]

    assert rc.read_text().count("# par-term-emu-core-rust shell integration") == 1
    assert b"already installed" in stderr, stderr


def test_installer_respects_a_manual_install(tmp_path: Path) -> None:
    home = tmp_path / "home"
    fish = home / ".config" / "fish"
    fish.mkdir(parents=True)
    manual = 'source "$__par_term_emu_config_dir/shell_integration.fish"\n'
    (fish / "config.fish").write_text(manual)
    subprocess.run(
        ["/bin/bash", str(SI / "install.sh"), "fish"],
        env={"HOME": str(home), "PATH": "/usr/bin:/bin"},
        capture_output=True,
        timeout=WAIT,
        check=True,
    )

    assert (fish / "config.fish").read_text() == manual


# R3-101
def test_readme_names_real_files_and_functions() -> None:
    readme = (SI / "README.md").read_text()
    for name in re.findall(r"^cp (\S+) ", readme, re.MULTILINE):
        assert (SI / name).is_file(), name
    for block in re.findall(r"```zsh\n(.*?)```", readme, re.DOTALL):
        assert "par_term_emu_prompt_suffix" not in block, block
    assert "par_term_emu_shell_integration" not in readme


# r3-embed-10
@pytest.mark.skipif(FISH is None, reason="needs fish")
def test_readme_fish_blocks_are_fish(tmp_path: Path) -> None:
    assert FISH
    readme = (SI / "README.md").read_text()
    section = readme.split("#### Fish", 1)[1].split("\n## ", 1)[0]
    blocks = re.findall(r"^```(\w*)\n(.*?)^```", readme, re.MULTILINE | re.DOTALL)
    # Every block of the manual installation section is one a fish user runs.
    manual = re.findall(r"^```(\w+)$", section.split("\n## ")[0], re.MULTILINE)
    assert manual and set(manual) == {"fish"}, manual
    for i, (language, text) in enumerate(blocks):
        if language == "fish":
            script = tmp_path / f"{i}.fish"
            script.write_text(text)
            subprocess.run([FISH, "--no-config", "-n", str(script)], check=True)


# R3-024
@pytest.mark.skipif(FISH is None, reason="needs fish")
def test_fish_marks_each_step_once(tmp_path: Path) -> None:
    assert FISH
    calls = "par_term_emu_status 0; par_term_emu_prompt_mark; emit fish_preexec x; false; emit fish_postexec x"
    env = {"HOME": str(tmp_path), "TERM": "xterm-256color", "PATH": "/usr/bin:/bin"}

    def run(command: str) -> bytes:
        return subprocess.run(
            [str(FISH), "--no-config", "-i", "-c", command],
            env=env,
            capture_output=True,
            timeout=WAIT,
            check=True,
        ).stdout

    version = run("echo $version")
    # A mode prompt, which fish 3 ships, would take the prompt logic over.
    setup = f"function fish_mode_prompt; end; source '{SCRIPTS['fish']}'"
    out = run(f"{setup}; {calls}; fish_prompt")
    major = int(re.search(rb"(\d+)\.", version).group(1))  # type: ignore[union-attr]

    assert (PROMPT_END in out) != FISH_NATIVE_PROMPT_END, out
    if major >= 4:
        for mark in (b"133;A", b"133;C", b"133;D"):
            assert mark not in out, out
    else:
        # One mark from the direct call, one for the command before the prompt.
        assert out.count(b"133;D") == 2, out


# R3-082
@pytest.mark.skipif(FISH is None, reason="needs fish")
def test_fish_repaint_reports_the_exit_status_once(tmp_path: Path) -> None:
    assert FISH
    env = {"HOME": str(tmp_path), "TERM": "xterm-256color", "PATH": "/usr/bin:/bin"}
    command = (
        f"function fish_mode_prompt; end; source '{SCRIPTS['fish']}'; fish_prompt; "
        "emit fish_preexec x; false; emit fish_postexec x; fish_prompt; fish_prompt"
    )

    def run(command: str) -> bytes:
        return subprocess.run(
            [str(FISH), "--no-config", "-i", "-c", command],
            env=env,
            capture_output=True,
            timeout=WAIT,
            check=True,
        ).stdout

    major = re.search(rb"(\d+)\.", run("echo $version"))
    assert major
    if int(major.group(1)) < 4:
        out = run(command)
        assert re.findall(rb"133;D;(\d+)", out) == [b"1"], out


@pytest.mark.parametrize("bash", BASHES)
def test_bash_beside_an_existing_bash_preexec_calls_nothing_missing(
    bash: str, tmp_path: Path
) -> None:
    before = (
        "bash_preexec_imported=defined\n"
        "__bp_interactive_mode() { :; }\n"
        "PROMPT_COMMAND=__bp_interactive_mode"
    )
    start, (ran, empty) = _session(bash, tmp_path, _bash_rc(before), [OUT, ""])

    assert b"not found" not in start + ran + empty, start + ran + empty
    assert b"\x1b]133;D;0\x07" in ran, ran


# r3-embed-03: read draws the mode prompt while its command still runs.
@pytest.mark.skipif(FISH is None, reason="needs fish")
@pytest.mark.parametrize(
    "setup",
    [
        "",
        "function fish_mode_prompt; echo -n M; end",
        "set -g fish_key_bindings fish_vi_key_bindings",
    ],
    ids=["default", "mode-prompt", "vi"],
)
@pytest.mark.parametrize(
    "command,answers,status",
    [
        ("read x; false", [b"v\n"], b"1"),
        ("while read x; end; false", [b"v\n", b"\x04"], b"1"),
        # The statuses fish itself has after Ctrl-C in each.
        ("read x", [b"\x03"], b"1"),
        (
            "read x; sh -c 'echo slee\"\"ping; exec sleep 120'",
            [b"v\n", b"\x03"],
            b"130",
        ),
    ],
    ids=["read", "while-read", "interrupt-read", "interrupt-after"],
)
def test_fish_read_does_not_finish_the_command(
    setup: str, command: str, answers: list[bytes], status: bytes, tmp_path: Path
) -> None:
    assert FISH
    if FISH_NATIVE_MARKS:
        pytest.skip("fish sends these marks itself")
    rc = tmp_path / ".config" / "fish" / "config.fish"
    rc.parent.mkdir(parents=True)
    rc.write_text(f"{setup}\nsource '{SCRIPTS['fish']}'\n")
    sh = _Fish(tmp_path)
    try:
        sh.settle(lambda out: PROMPT_END in out)
        sh.send(b"true\r")
        asked = sh.send(command.encode() + b"\r", lambda out: b"133;C;" in out)
        assert b"133;C;" in asked and b"133;D" not in asked, asked
        seen = b""
        for answer in answers[:-1]:
            # The ^C must not arrive before the command that it interrupts runs.
            ready = b"sleeping\r\n" if "sleep" in command else b""
            seen += sh.send(
                answer, lambda out, ready=ready: ready in out and out != b""
            )
        seen += sh.send(answers[-1])
    finally:
        sh.close()

    assert re.findall(rb"133;D;(\d+)", seen) == [status], seen
    after = seen.split(b"133;D", 1)[1]
    assert b"\x1b]133;A\x07" in after and PROMPT_END in after, seen


# r3-embed-09: a slow name lookup must not delay each prompt. macOS keeps asking:
# its name can change and the call is fast.
@pytest.mark.parametrize(
    "shell", BASHES + ([ZSH] if ZSH else []) + ([FISH] if FISH else [])
)
@pytest.mark.parametrize(
    "system,preset", [("Linux", ""), ("Darwin", ""), ("Linux", "mine")]
)
def test_hostname_is_looked_up_once_off_macos(
    shell: str, system: str, preset: str, tmp_path: Path
) -> None:
    tools = tmp_path / "bin"
    tools.mkdir()
    calls = tmp_path / "calls"
    for name, body in (
        ("hostname", f"echo x >>'{calls}'; echo box"),
        ("uname", f"echo {system}"),
    ):
        (tools / name).write_text(f"#!/bin/sh\n{body}\n")
        (tools / name).chmod(0o755)

    def count() -> int:
        return len(calls.read_text().split()) if calls.exists() else 0

    if shell.endswith("fish"):
        rc = tmp_path / ".config" / "fish" / "config.fish"
        rc.parent.mkdir(parents=True)
        user = f"set -g par_term_emu_hostname {preset}\n" if preset else ""
        rc.write_text(
            f"set -gx PATH '{tools}' $PATH\n{user}source '{SCRIPTS['fish']}'\n"
        )
        fish = _Fish(tmp_path)
        try:
            seen = fish.settle(lambda out: PROMPT_END in out)
            loaded = count()
            seen += b"".join(fish.send(b"true\r") for _ in range(3))
        finally:
            fish.close()
    else:
        before = f'export PATH="{tools}:$PATH"\n'
        before += f"par_term_emu_hostname={preset}" if preset else ""
        rc_text = (_zsh_rc if shell.endswith("zsh") else _bash_rc)(before)
        sh = Shell(shell, tmp_path, rc_text)
        try:
            seen = sh.read_until(PROMPT_END)
            loaded = count()
            seen += b"".join(sh.run("true") for _ in range(3))
        finally:
            sh.close()

    names = set(re.findall(rb"\x1b\]7;file://([^/]*)/", seen))
    assert names == {(preset or "box").encode()}, seen
    if preset:
        assert count() == 0, seen
    elif system == "Darwin":
        assert count() >= loaded + 3, seen
    else:
        assert count() == loaded == 1, seen
