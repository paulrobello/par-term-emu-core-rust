"""The bash shell integration, driven through a real interactive bash.

Needs only the standard library: the script's output is read straight from
the PTY.
"""

import os
import re
import select
import shutil
import subprocess
import sys
import time
from pathlib import Path
from urllib.parse import unquote_to_bytes

import pytest
from conftest import WAIT, needs_en_us_utf8

pytestmark = pytest.mark.skipif(
    sys.platform == "win32", reason="needs a Unix PTY and bash"
)

SCRIPT = (
    Path(__file__).resolve().parent.parent
    / "shell_integration"
    / "par_term_emu_core_rust_shell_integration.bash"
)
PROMPT_END = b"\x1b]133;B\x07"
BASHES = sorted(
    {p for p in ("/bin/bash", shutil.which("bash")) if p and os.path.exists(p)}
)


def _read_prompt(fd: int) -> bytes:
    """Read until a decorated prompt has been drawn."""
    out = b""
    deadline = time.monotonic() + WAIT
    while PROMPT_END not in out:
        if time.monotonic() > deadline:
            raise AssertionError(f"no prompt within {WAIT:.0f} s: {out!r}")
        if select.select([fd], [], [], 0.05)[0]:
            out += os.read(fd, 65536)
    return out


def _write_bash_rc(path: Path, home: Path, text: str) -> None:
    """Write an rc for a test bash, undoing what the host's system rc did.

    Debian and Ubuntu read /etc/bash.bashrc before ``--rcfile``: it may set a
    PROMPT_COMMAND, and prints a sudo hint when HOME has no .hushlogin.
    """
    (home / ".hushlogin").touch()
    path.write_text(f"unset PROMPT_COMMAND\n{text}")


def _session(
    bash: str,
    home: Path,
    before: str,
    lines: list[str],
    after: str = "",
    env: dict[str, str] | None = None,
) -> list[bytes]:
    """Run each line at its own prompt and return what each one produced.

    ``before`` and ``after`` are rc lines around the ``source`` of the script.
    """
    import pty

    rc = home / "rc"
    _write_bash_rc(rc, home, f'PS1="$ "\n{before}\nsource "{SCRIPT}"\n{after}\n')
    pid, fd = pty.fork()
    if pid == 0:
        os.execve(
            bash,
            ["bash", "--noprofile", "--rcfile", str(rc), "-i"],
            {
                "HOME": str(home),
                "TERM": "xterm-256color",
                "PATH": "/usr/bin:/bin",
                "HISTFILE": str(home / "history"),
                **(env or {}),
            },
        )
    try:
        first = _read_prompt(fd)
        assert first.count(PROMPT_END) == 1, first
        results = []
        for line in lines:
            os.write(fd, line.encode() + b"\n")
            results.append(_read_prompt(fd))
        return results
    finally:
        os.close(fd)
        os.waitpid(pid, 0)


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize(
    "before",
    ["", "PROMPT_COMMAND='PS1=\"theme$ \"'"],
    ids=["plain", "existing-prompt-command"],
)
def test_command_executed_precedes_output(
    bash: str, before: str, tmp_path: Path
) -> None:
    ran, failed, empty = _session(
        bash, tmp_path, before, ["echo OUT-$((1+1))", "false", ""]
    )

    marker = b"\x1b]133;C;echo OUT-$((1+1))\x07"
    assert marker in ran, ran
    assert ran.index(marker) < ran.index(b"OUT-2\r\n")
    assert ran.index(b"OUT-2\r\n") < ran.index(b"\x1b]133;D;0\x07")
    assert ran.count(b"\x1b]133;C;") == 1

    assert b"\x1b]133;C;false\x07" in failed, failed
    assert b"\x1b]133;D;1\x07" in failed, failed

    # An empty line has no command to name.
    assert b"\x1b]133;C;\x07" in empty, empty
    assert empty.count(b"\x1b]133;C;") == 1


# Names that end an OSC early, or that a file:// URL reads as something else.
HOSTILE_DIRS = [
    "a\x1b]52;c;SEk=\x07b",
    "c#1",
    "q?x",
    "a%20b",
    "with space",
    "caf\u00e9 \u65e5\u672c",
    "c1\u009d52;c;SEk=\u009c",
]


def _osc7_path(output: bytes) -> str:
    """The directory the terminal would record from the last OSC 7."""
    url = output.rsplit(b"\x1b]7;file://", 1)[1].split(b"\x07", 1)[0]
    assert all(0x20 < byte < 0x7F for byte in url), url
    assert b"#" not in url and b"?" not in url, url
    path = url[url.index(b"/") :]
    return unquote_to_bytes(path).decode()


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize("locale", ["C", "en_US.UTF-8"])
@pytest.mark.parametrize("name", HOSTILE_DIRS)
def test_working_directory_is_percent_encoded(
    bash: str, locale: str, name: str, tmp_path: Path
) -> None:
    home = Path(os.path.realpath(tmp_path))
    target = home / name
    target.mkdir()
    (target / "keep").touch()
    (home / "link").symlink_to(target)
    after = 'cd "$HOME/link" && cd -P .'
    (seen,) = _session(bash, home, "", [""], after=after, env={"LC_ALL": locale})

    assert b"\x1b]52;" not in seen, seen
    assert b"\xc2\x9d" not in seen.split(b"\x1b]7;")[-1], seen
    assert _osc7_path(seen) == str(target)


@needs_en_us_utf8
@pytest.mark.parametrize("bash", BASHES)
def test_encoding_leaves_the_locale_alone(bash: str, tmp_path: Path) -> None:
    (seen,) = _session(
        bash,
        tmp_path,
        "",
        ["x=$'\\xc3\\xa9'; echo \"LEN=${#x} LC=${LC_ALL}\""],
        env={"LC_ALL": "en_US.UTF-8"},
    )
    assert b"LEN=1 LC=en_US.UTF-8\r\n" in seen, seen


@pytest.mark.parametrize("bash", BASHES)
def test_command_text_cannot_end_its_marker(bash: str, tmp_path: Path) -> None:
    # A literal control byte reaches the command line through quoted-insert.
    ran, user_var = _session(
        bash,
        tmp_path,
        "",
        [
            "echo 'w\x16\tx\x16\x07\x16\x1b]52;c;SEk=\x16\x07y\u009dz\u00e9\u65e5\u672c' >/dev/null",
            "par_term_emu_set_user_var $'k\\a\\e]52;c;SEk=\\a' v",
        ],
        env={"LC_ALL": "en_US.UTF-8"},
    )
    marker = ran.split(b"\x1b]133;C;", 1)[1].split(b"\x07", 1)[0]
    assert marker == "echo 'w x]52;c;SEk=yz\u00e9\u65e5\u672c' >/dev/null".encode(), ran
    assert (
        b"\x1b]52;"
        not in user_var.split(b"\x1b]133;D", 1)[0]
        .split(b"\x1b]133;C;", 1)[1]
        .split(b"\x07", 1)[1]
    ), user_var
    assert b"\x1b]1337;SetUserVar=k]52;c;SEk==dg==\x07" in user_var, user_var


def _assert_marked(ran: bytes, command: str) -> None:
    """D, A, B of the next prompt follow the one marker naming the command."""
    marker = b"\x1b]133;C;%s\x07" % command.encode()
    assert ran.count(b"\x1b]133;C;") == 1, ran
    assert marker in ran, ran
    assert ran.index(marker) < ran.index(b"OUT-2\r\n"), ran
    tail = ran[ran.index(b"OUT-2\r\n") :]
    assert tail.index(b"\x1b]133;D;0\x07") < tail.index(b"\x1b]133;A\x07"), ran
    assert tail.index(b"\x1b]133;A\x07") < tail.index(PROMPT_END), ran


HOOKS = "f() { :; }; g() { :; }; h() { :; }"


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize(
    ("before", "after"),
    [
        ("PROMPT_COMMAND=(f g)", ""),
        ("", "PROMPT_COMMAND+=(h)"),
        ("PROMPT_COMMAND=f", 'PROMPT_COMMAND="$PROMPT_COMMAND;h"'),
        ("", 'PROMPT_COMMAND="h;$PROMPT_COMMAND"'),
    ],
    ids=["array", "array-append", "string-append", "string-prepend"],
)
def test_prompt_command_forms(
    bash: str, before: str, after: str, tmp_path: Path
) -> None:
    command = "echo OUT-$((1+1))"
    first, empty, second = _session(
        bash,
        tmp_path,
        f"{HOOKS}\n{before}",
        [command, "", command],
        after=after,
    )

    _assert_marked(first, command)
    assert empty.count(b"\x1b]133;C;") == 1, empty
    assert b"\x1b]133;C;\x07" in empty, empty
    _assert_marked(second, command)


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize(
    "append",
    ["PROMPT_COMMAND+=(h)", 'PROMPT_COMMAND="$PROMPT_COMMAND;h"'],
    ids=["array", "string"],
)
def test_prompt_command_appended_at_the_prompt(
    bash: str, append: str, tmp_path: Path
) -> None:
    command = "echo OUT-$((1+1))"
    _, first, second, third = _session(
        bash, tmp_path, HOOKS, [append, command, command, command]
    )

    for ran in (first, second, third):
        _assert_marked(ran, command)


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize("where", ["before", "after"])
def test_existing_debug_trap_keeps_running(
    bash: str, where: str, tmp_path: Path
) -> None:
    # The hook records what a native trap sees: BASH_COMMAND, $? and $_.
    hook = (
        'hook() { printf "%s|%s|%s\\n" "$1" "$2" "$BASH_COMMAND" >>"$HOME/log"; }\n'
        'trap \'hook "$?" "$_"\' DEBUG'
    )
    before, after = (hook, "") if where == "before" else ("", hook)
    ran, underscore, again = _session(
        bash,
        tmp_path,
        before,
        ["false", ': last-arg; echo "U=$_"', "echo OUT-$((1+1))"],
        after=after,
    )

    log = (tmp_path / "log").read_text().splitlines()
    assert "1|" in "".join(x[:2] for x in log), log
    assert any(x.endswith('|echo "U=$_"') and "|last-arg|" in x for x in log), log
    assert any(x.endswith("|echo OUT-$((1+1))") for x in log), log
    assert b"U=last-arg\r\n" in underscore, underscore
    assert b"\x1b]133;D;1\x07" in ran, ran
    _assert_marked(again, "echo OUT-$((1+1))")


@pytest.mark.parametrize("bash", BASHES)
def test_nested_shell_keeps_its_own_prompt(bash: str, tmp_path: Path) -> None:
    inner = f'PS1="INNER> "\nsource "{SCRIPT}"\n'
    _write_bash_rc(tmp_path / "inner", tmp_path, inner)
    # An outer shell running an older copy of the script exports these.
    stale = {"PAR_TERM_EMU_ORIG_PS1": "STALE> ", "PAR_TERM_EMU_PREV_PS1": "$ "}
    nested, env = _session(
        bash,
        tmp_path,
        "",
        [f'{bash} --noprofile --rcfile "$HOME/inner" -i', "env | grep '_PS[1]=' ; :"],
        env=stale,
    )

    assert b"INNER> \x1b]133;B\x07" in nested, nested
    assert b"_PS1=" not in env.split(b"\r\n", 1)[1], env


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize("control", ["ignorespace", "ignoreboth"])
def test_unrecorded_command_is_not_named_after_an_earlier_one(
    bash: str, control: str, tmp_path: Path
) -> None:
    (tmp_path / "history").write_text("echo from-last-session\n")
    first, recorded, hidden, repeat, piped, repiped, check = _session(
        bash,
        tmp_path,
        f"HISTCONTROL={control}",
        [
            " echo leading",
            "echo first",
            " echo second",
            "echo first",
            "echo p | cat",
            "echo p | cat",
            'echo "HC=$HISTCONTROL"',
        ],
    )

    assert b"\x1b]133;C;\x07" in first, first
    assert b"\x1b]133;C;echo first\x07" in recorded, recorded
    assert b"\x1b]133;C;\x07" in hidden, hidden
    assert hidden.index(b"\x1b]133;C;\x07") < hidden.index(b"second\r\n", 14), hidden
    assert b"\x1b]133;C;echo first\x07" in repeat, repeat
    assert b"\x1b]133;C;echo p | cat\x07" in piped, piped
    # A repeated pipeline is not recorded either, and no single command of it
    # matches the entry, so it goes unnamed rather than guessed.
    # ignorespace alone does record a repeat.
    unnamed = b"" if control == "ignoreboth" else b"echo p | cat"
    assert b"\x1b]133;C;%s\x07" % unnamed in repiped, repiped
    assert f"HC={control}\r\n".encode() in check, check


@pytest.mark.parametrize("bash", BASHES)
def test_repeated_command_keeps_its_name(bash: str, tmp_path: Path) -> None:
    _, repeated = _session(
        bash,
        tmp_path,
        "HISTCONTROL=ignoredups",
        ["echo p | cat", "echo p | cat"],
    )

    assert b"\x1b]133;C;echo p | cat\x07" in repeated, repeated


@pytest.mark.parametrize("bash", BASHES)
def test_prompt_is_marked_beside_an_existing_bash_preexec(
    bash: str, tmp_path: Path
) -> None:
    before = (
        "bash_preexec_imported=defined\n"
        "__bp_interactive_mode() { :; }\n"
        "PROMPT_COMMAND=__bp_interactive_mode"
    )
    (ran,) = _session(bash, tmp_path, before, ["true"])

    assert b"\x1b]133;D;0\x07" in ran and PROMPT_END in ran, ran


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize(
    ("before", "after", "names"),
    [
        ("PROMPT_COMMAND=(f g)", "", "fg"),
        ("", "PROMPT_COMMAND+=(h)", "h"),
        ("PROMPT_COMMAND=f", 'PROMPT_COMMAND="$PROMPT_COMMAND;h"', "fh"),
        ("PROMPT_COMMAND=f", 'PROMPT_COMMAND="h;$PROMPT_COMMAND"', "fh"),
    ],
    ids=["array", "array-append", "string-append", "string-prepend"],
)
def test_every_prompt_command_runs_once_per_prompt(
    bash: str, before: str, after: str, names: str, tmp_path: Path
) -> None:
    version = subprocess.check_output([bash, "-c", "echo $BASH_VERSINFO"])
    if "(" in before + after and int(version) < 5:
        if before:
            names = "f"  # only element 0 ever runs before 5.1
        else:
            names = ""
    hooks = "; ".join(f'{n}() {{ printf {n} >>"$HOME/ran"; }}' for n in "fgh")
    ran = tmp_path / "ran"
    _session(bash, tmp_path, f"{hooks}\n{before}", [": >$HOME/ran", ""], after=after)

    # The command truncates the file, so it holds two prompts' worth.
    assert sorted(ran.read_text()) == sorted(names * 2), ran.read_text()


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize(
    "env",
    [
        pytest.param({"LANG": "en_US.UTF-8"}, marks=needs_en_us_utf8, id="LANG"),
        pytest.param(
            {"LC_CTYPE": "en_US.UTF-8"}, marks=needs_en_us_utf8, id="LC_CTYPE"
        ),
        pytest.param({"LC_ALL": "xx_XX.UTF-8"}, id="missing-locale"),
    ],
)
def test_encoding_leaves_an_unset_locale_alone(
    bash: str, env: dict[str, str], tmp_path: Path
) -> None:
    _, seen = _session(
        bash,
        tmp_path,
        "",
        ["true", "x=$'\\xc3\\xa9'; echo \"LEN=${#x}\""],
        env=env,
    )
    expected = b"LEN=2" if "LC_ALL" in env else b"LEN=1"
    assert expected + b"\r\n" in seen, seen
    assert b"warning" not in seen, seen


# Stand-ins that wrap PS1 the way the real terminal scripts do. Their marks end
# with ST, not BEL: PROMPT_END must be the integration's own mark only.
# WezTerm: a precmd hook wraps PS1, a preexec hook puts the saved one back if
# PS1 is still the wrapped one.
_WEZTERM = r"""
w_run=
w_pre() { if [ "$w_run" != 0 ]; then w_save="$PS1"; PS1="\[\e]133;P;k=i\e\\\\\]$PS1\[\e]133;B\e\\\\\]"; w_check="$PS1"; fi; w_run=0; }
w_exec() { if [ -n "${w_save+1}" ] && [ "${w_check-}" = "$PS1" ]; then PS1="$w_save"; unset w_save; fi; w_run=1; }
precmd_functions+=(w_pre)
preexec_functions+=(w_exec)
"""
# iTerm2: restore PS1 if unchanged, take a changed one for the user's, wrap it.
# No preexec runs for an empty line.
_ITERM2 = r"""
i_restore() { if [ -n "${i_orig+1}" ] && [ "$PS1" = "$i_prev" ]; then PS1="$i_orig"; fi; }
i_pre() { i_restore; [ "$PS1" = "${i_prev-}" ] || i_orig="$PS1"; PS1="\[\e]133;A\e\\\\\]$i_orig\[\e]133;B\e\\\\\]"; i_prev="$PS1"; }
precmd_functions+=(i_pre)
preexec_functions+=(i_restore)
"""


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize("where", ["before", "after"])
@pytest.mark.parametrize("other", [_WEZTERM, _ITERM2], ids=["wezterm", "iterm2"])
def test_prompt_keeps_its_size_beside_another_marking_script(
    bash: str, where: str, other: str, tmp_path: Path
) -> None:
    before, after = (other, "") if where == "before" else ("", other)
    lines = ["true"] * 4 + [""] * 4 + ["true", "", "echo SIZE-DONE"]
    results = _session(bash, tmp_path, before, lines, after=after)

    # A prompt runs from the directory report to the end of the input line
    assert [r.count(PROMPT_END) for r in results] == [1] * len(lines), results
    stream = b"".join(results)
    drawn = re.findall(rb"\x1b\]7;file://[^\x07]*\x07(.*?)\n", stream, re.DOTALL)
    sizes = [len(p) for p in drawn]
    # _session read the first prompt, and the last one has no input line yet
    assert len(sizes) == len(lines) - 1, stream
    # sizes[n] is the prompt at which lines[n + 1] was typed
    commands, empty = sizes[1:3], sizes[4:7]
    assert len(set(commands)) == 1, sizes
    assert len(set(empty)) == 1, sizes
    assert sizes[8] == empty[0], sizes


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize(
    "before",
    [
        "export PS0='[run]'\nexport PROMPT_COMMAND=:",
        (
            "bash_preexec_imported=defined\n__bp_interactive_mode() { :; }\n"
            "export PROMPT_COMMAND=__bp_interactive_mode"
        ),
    ],
    ids=["exported", "beside-bash-preexec"],
)
@pytest.mark.parametrize("when", ["at-a-prompt", "from-the-rc"])
def test_shell_without_the_functions_gets_no_hook_names(
    bash: str, before: str, when: str, tmp_path: Path
) -> None:
    # As tmux or `bash --norc` would be: the environment, none of the functions
    nested = 'echo true | TERM=screen "$BASH" --norc -i 2>"$HOME/err"'
    if "bash_preexec" in before:
        # Its stand-in function does not exist in the nested shell by design
        before += "\nexport -f __bp_interactive_mode"
    after = nested if when == "from-the-rc" else ""
    lines = [nested if when == "at-a-prompt" else "true"]
    _session(bash, tmp_path, before, lines, after=after)

    err = (tmp_path / "err").read_text(errors="replace")
    assert "exit" in err, err  # it ran as an interactive shell to the end
    assert "__par_term_emu" not in err and "__bp_precmd" not in err, err
