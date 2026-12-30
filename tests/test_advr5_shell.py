"""Shell integration findings of adversarial round 5, driven through real shells.

A shell that is not installed is skipped.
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
from test_advr3_shell import (
    BASHES,
    FISH,
    FISH_NATIVE_MARKS,
    PROMPT_END,
    SCRIPTS,
    SI,
    ZSH,
    Shell,
    _bash_rc,
    _Fish,
    _major_minor,
    _zsh_rc,
)
from test_advr4_shell import ALL_BASHES, PROMPT_START, _marks

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs a Unix PTY")


# r5-embed-06
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("where", ["before", "after"])
def test_bash_marks_under_set_k(bash: str, where: str, tmp_path: Path) -> None:
    hooks = ("set -k", "") if where == "before" else ("", "set -k")
    sh = Shell(bash, tmp_path, _bash_rc(*hooks))
    try:
        sh.read_until(PROMPT_END)
        failed = sh.run("false")
        piped = sh.run('false | true; echo "P=${PIPESTATUS[*]}"')
        var = sh.run("par_term_emu_set_user_var k v")
    finally:
        sh.close()

    assert _marks(failed, b"D") == [b"1"], failed
    assert _marks(failed, b"C") == [b"false"], failed
    # bash 3.2 loses PIPESTATUS under any DEBUG trap.
    if _major_minor(bash) >= (4, 0):
        assert b"P=1 0\r\n" in piped, piped
    assert b"\x1b]1337;SetUserVar=k=dg==\x07" in var, var


# r5-embed-08
NON_ASCII_DIR = "d\u00e9 \u0416"


@pytest.mark.parametrize("shell", ALL_BASHES + ([ZSH] if ZSH else []))
@pytest.mark.parametrize("posix", ["", "set -o posix"], ids=["default", "posix"])
@pytest.mark.parametrize("locale", ["C.UTF-8", "C"])
def test_readonly_lc_all(shell: str, locale: str, posix: str, tmp_path: Path) -> None:
    if shell.endswith("zsh") and posix:
        pytest.skip("a bash option")
    before = f"{posix}\nLC_ALL={locale}; readonly LC_ALL"
    rc = _zsh_rc(before) if shell.endswith("zsh") else _bash_rc(before)
    (tmp_path / NON_ASCII_DIR).mkdir()
    sh = Shell(shell, tmp_path, rc)
    try:
        start = sh.read_until(PROMPT_END)
        # A C locale cannot take the name from the keyboard.
        moved = sh.run("cd d*/")
        var = sh.run("par_term_emu_set_user_var $'a\\001\\tb' v")
    finally:
        sh.close()

    seen = start + moved + var
    assert b"readonly variable" not in seen, seen
    assert b"read-only variable" not in seen, seen
    assert _marks(moved, b"C") == [b"cd d*/"], moved
    assert b"/d%C3%A9%20%D0%96\x07" in moved, moved
    assert b"\x1b]1337;SetUserVar=a b=dg==\x07" in var, var


# r5-embed-07
def _source_again(shell: str) -> str:
    return f'source "{SCRIPTS["zsh" if shell.endswith("zsh") else "bash"]}"'


@pytest.mark.parametrize("shell", ALL_BASHES + ([ZSH] if ZSH else []))
def test_nested_shell_of_an_exporting_shell_is_marked(
    shell: str, tmp_path: Path
) -> None:
    zsh = shell.endswith("zsh")
    rc = _zsh_rc("setopt all_export") if zsh else _bash_rc("set -a")
    nested = f"'{shell}' -d -i" if zsh else f"'{shell}' --noprofile --rcfile rc -i"
    sh = Shell(shell, tmp_path, rc)
    try:
        sh.read_until(PROMPT_END)
        # The second prompt of the outer shell has exported its state.
        sh.run("true")
        os.write(sh.fd, nested.encode() + b"\n")
        start = sh.read_until(PROMPT_END)
        failed = sh.run("false")
        sh.run("exit")
    finally:
        sh.close()

    assert PROMPT_START in start, start
    # A new shell has run no command.
    assert not _marks(start.split(b"133;C", 1)[1], b"D"), start
    assert _marks(failed, b"C") == [b"false"], failed
    assert _marks(failed, b"D") == [b"1"], failed
    assert failed.count(PROMPT_START) == 1 and failed.count(PROMPT_END) == 1, failed


@pytest.mark.parametrize("shell", ALL_BASHES + ([ZSH] if ZSH else []))
@pytest.mark.parametrize("export", [False, True], ids=["default", "exporting"])
def test_second_source_gives_one_set_of_marks(
    shell: str, export: bool, tmp_path: Path
) -> None:
    again = _source_again(shell)
    if shell.endswith("zsh"):
        rc = _zsh_rc("setopt all_export" if export else "", again)
    else:
        rc = _bash_rc("set -a" if export else "", again)
    sh = Shell(shell, tmp_path, rc)
    try:
        sh.read_until(PROMPT_END)
        sh.run(again)
        failed = sh.run("false")
    finally:
        sh.close()

    assert _marks(failed, b"C") == [b"false"], failed
    assert _marks(failed, b"D") == [b"1"], failed
    assert failed.count(PROMPT_START) == 1 and failed.count(PROMPT_END) == 1, failed


def _fish_until(sh: _Fish, done: Callable[[bytes], bool]) -> bytes:
    """Read from fish, answering its terminal queries, until ``done``."""
    out = b""
    deadline = time.monotonic() + 60
    while not done(out):
        assert time.monotonic() < deadline, out
        if select.select([sh.fd], [], [], 0.05)[0]:
            data = os.read(sh.fd, 65536)
            assert data, out
            if b"\x1b[6n" in data:
                os.write(sh.fd, b"\x1b[1;1R")
            if b"\x1b[c" in data or b"\x1b[0c" in data:
                os.write(sh.fd, b"\x1b[?62;c")
            out += data
    return out


# r5-embed-01: fish 3.1 and older run no fish_postexec after a Ctrl-C that ends
# the job. Erasing the handler gives a newer fish the same order of events.
@pytest.mark.skipif(FISH is None, reason="needs fish")
@pytest.mark.parametrize(
    "mode",
    ["function fish_mode_prompt; end", "function fish_mode_prompt; echo -n M; end"],
    ids=["no-mode-prompt", "mode-prompt"],
)
def test_fish_prompt_ends_a_command_without_postexec(mode: str, tmp_path: Path) -> None:
    if FISH_NATIVE_MARKS:
        pytest.skip("fish sends these marks itself")
    rc = tmp_path / ".config" / "fish" / "config.fish"
    rc.parent.mkdir(parents=True)
    rc.write_text(
        f'function fish_prompt; echo -n "> "; end\n{mode}\n'
        f"source '{SCRIPTS['fish']}'\nfunctions -e par_term_emu_postexec\n"
    )

    def prompt_after(mark: bytes) -> Callable[[bytes], bool]:
        return lambda out: mark in out and PROMPT_END in out.split(mark, 1)[1]

    sh = _Fish(tmp_path)
    try:
        _fish_until(sh, lambda out: PROMPT_END in out)
        os.write(sh.fd, b"false\r")
        failed = _fish_until(sh, prompt_after(b"133;C;false"))
        os.write(sh.fd, b"true\r")
        ran = _fish_until(sh, prompt_after(b"133;C;true"))
    finally:
        sh.close()

    for out, status in ((failed, b"1"), (ran, b"0")):
        assert _marks(out, b"D") == [status], out
        assert out.count(PROMPT_START) == 1, out
        assert out.index(b"133;D") < out.index(PROMPT_START), out


@pytest.mark.skipif(FISH is None, reason="needs fish")
def test_fish_prompt_run_by_hand_does_not_end_the_command(tmp_path: Path) -> None:
    if FISH_NATIVE_MARKS:
        pytest.skip("fish sends these marks itself")
    rc = tmp_path / ".config" / "fish" / "config.fish"
    rc.parent.mkdir(parents=True)
    rc.write_text(
        f"function fish_prompt; echo -n \"> \"; end\nsource '{SCRIPTS['fish']}'\n"
    )
    sh = _Fish(tmp_path)
    try:
        _fish_until(sh, lambda out: PROMPT_END in out)
        os.write(sh.fd, b"fish_prompt; false\r")
        ran = _fish_until(
            sh, lambda out: b"133;D" in out and PROMPT_END in out.split(b"133;D")[-1]
        )
    finally:
        sh.close()

    assert _marks(ran, b"D") == [b"1"], ran


def _install(home: Path, shell: str) -> None:
    subprocess.run(
        ["/bin/bash", str(SI / "install.sh"), shell],
        env={"HOME": str(home), "PATH": "/usr/bin:/bin"},
        capture_output=True,
        timeout=60,
        check=True,
    )


RC_FILES = {"bash": ".bashrc", "zsh": ".zshrc", "fish": ".config/fish/config.fish"}
MARKER = "# par-term-emu-core-rust shell integration"


def _live_lines(rc: Path) -> list[str]:
    return [
        x for x in rc.read_text().splitlines() if x.strip() and not x.startswith("#")
    ]


# r5-embed-09
@pytest.mark.parametrize("shell", ["bash", "zsh", "fish"])
def test_installer_ignores_a_commented_out_block(shell: str, tmp_path: Path) -> None:
    rc = tmp_path / RC_FILES[shell]
    rc.parent.mkdir(parents=True, exist_ok=True)
    _install(tmp_path, shell)
    block = rc.read_text()
    commented = "".join(f"  #{x}\n" for x in block.splitlines())
    rc.write_text(commented)

    _install(tmp_path, shell)
    first = rc.read_text()
    _install(tmp_path, shell)

    assert first == commented + block, first
    assert rc.read_text() == first
    assert _live_lines(rc)


def _login_env(home: Path) -> dict[str, str]:
    return {"HOME": str(home), "TERM": "xterm-256color", "PATH": "/usr/bin:/bin"}


def _bash_has_it(bash: str, home: Path, flags: list[str]) -> bool:
    out = subprocess.run(
        [bash, *flags, "-i", "-c", "type -t par_term_emu_prompt_mark || echo no"],
        env=_login_env(home),
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=60,
        check=False,
    ).stdout
    # The escapes the script prints at load come first, on the same line.
    return out.endswith(b"function\n")


# r5-embed-10
@pytest.mark.skipif(not Path("/bin/bash").exists(), reason="needs /bin/bash")
@pytest.mark.parametrize(
    "existing",
    [
        [],
        [".bash_profile"],
        [".bash_login"],
        [".profile"],
        [".bash_profile", ".profile"],
    ],
    ids=["none", "bash_profile", "bash_login", "profile", "both"],
)
def test_installer_without_a_bashrc(existing: list[str], tmp_path: Path) -> None:
    for name in existing:
        (tmp_path / name).write_text("# mine\n")

    _install(tmp_path, "bash")
    after = {p.name: p.read_text() for p in tmp_path.iterdir() if p.is_file()}
    _install(tmp_path, "bash")

    assert after == {p.name: p.read_text() for p in tmp_path.iterdir() if p.is_file()}
    assert after[".bashrc"].count(MARKER) == 1
    # No login file is created, and only the one that bash reads is changed.
    assert set(after) == {".bashrc", *existing}
    assert [n for n in existing if MARKER in after[n]] == existing[:1]
    assert _bash_has_it("/bin/bash", tmp_path, [])
    if existing:
        assert _bash_has_it("/bin/bash", tmp_path, ["-l"])
    if existing == [".profile"] and shutil.which("dash"):
        sh = subprocess.run(
            ["dash", "-c", '. "$HOME/.profile"'],
            env=_login_env(tmp_path),
            capture_output=True,
            timeout=60,
            check=True,
        )
        assert sh.stderr == b"", sh.stderr


@pytest.mark.parametrize(
    "text",
    [
        ". ~/.bashrc\n",
        'source "${XDG_CONFIG_HOME}/par-term-emu-core-rust/shell_integration.bash"\n',
    ],
    ids=["reads-bashrc", "installed"],
)
def test_installer_leaves_a_login_file_that_needs_no_block(
    text: str, tmp_path: Path
) -> None:
    (tmp_path / ".profile").write_text(text)

    _install(tmp_path, "bash")

    assert (tmp_path / ".profile").read_text() == text
    assert MARKER in (tmp_path / ".bashrc").read_text()


# r5-embed-02
@pytest.mark.parametrize(
    "shell",
    [BASHES[0], ZSH] if ZSH else [BASHES[0]],
    ids=lambda s: Path(s).name,
)
def test_readme_troubleshooting_check(shell: str, tmp_path: Path) -> None:
    name = "zsh" if shell.endswith("zsh") else "bash"
    text = (SI / "README.md").read_text()
    section = text.split("### Integration not working")[1].split("\n### ")[0]
    found = re.search(rf"{name}: `(print[^`]+)`", section)
    assert found, section
    rc = _zsh_rc() if name == "zsh" else _bash_rc()
    sh = Shell(shell, tmp_path, rc)
    try:
        sh.read_until(PROMPT_END)
        # To a file, so the marks of the prompts are not taken for its output
        sh.run(f"{found[1]} > check")
    finally:
        sh.close()

    value = (tmp_path / "check").read_text()
    assert "133;A" in value and "133;B" in value, value


# r5-embed-04
@pytest.mark.parametrize(
    "name",
    [
        "README.md",
        "install.sh",
        *(f"par_term_emu_core_rust_shell_integration.{e}" for e in SCRIPTS),
    ],
)
def test_shell_integration_file_names_its_licence(name: str) -> None:
    text = (SI / name).read_text()

    assert "GPL-2.0-or-later" in text, name
    if name.endswith(".bash"):
        assert "Permission is hereby granted" in text, name


# r5-embed-01: fish takes a status subcommand without dashes only from 2.5 on,
# and the script promises 2.3.
def test_fish_status_subcommands_have_dashes() -> None:
    bare = re.compile(r"\bstatus\s+(is-|current-|filename|function|line-number)")
    found = [
        line.strip()
        for line in SCRIPTS["fish"].read_text().splitlines()
        if not line.lstrip().startswith("#") and bare.search(line)
    ]

    assert not found, found
