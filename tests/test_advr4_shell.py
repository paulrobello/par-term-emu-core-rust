"""Shell integration findings of adversarial round 4, driven through real shells.

A shell that is not installed is skipped.
"""

import glob
import os
import re
import select
import signal
import struct
import subprocess
import sys
from pathlib import Path

import pytest
from conftest import WAIT
from test_advr3_shell import (
    BASHES,
    FISH,
    FISH_NATIVE_MARKS,
    FISH_NATIVE_PROMPT_END,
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

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs a Unix PTY")
if sys.platform != "win32":
    import fcntl
    import termios
import time

ALL_BASHES = sorted({*BASHES, *glob.glob("/opt/bashes/*/bin/bash")})
ARRAY_BASHES = [b for b in ALL_BASHES if _major_minor(b) >= (5, 1)]
PS0_BASHES = [b for b in ALL_BASHES if _major_minor(b) >= (4, 4)]
BASH_PREEXEC = os.environ.get("BASH_PREEXEC_SH", "/opt/bash-preexec/bash-preexec.sh")
PROMPT_START = b"\x1b]133;A\x07"


def _run(
    shell: str, home: Path, rc: str, lines: list[str]
) -> tuple[bytes, list[bytes]]:
    """The startup output and what each line, then a closing one, produced."""
    sh = Shell(shell, home, rc)
    try:
        start = sh.read_until(PROMPT_END)
        return start, [sh.run(line) for line in [*lines, "echo EN''D"]]
    finally:
        sh.close()


def _marks(out: bytes, kind: bytes) -> list[bytes]:
    return re.findall(rb"\x1b\]133;" + kind + rb"(?:;([^\x07]*))?\x07", out)


def _one_of_each_per_prompt(out: bytes) -> None:
    prompts = out.split(PROMPT_START)[1:]
    assert prompts, out
    assert [p.count(PROMPT_END) for p in prompts] == [1] * len(prompts), out


# f-18
@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_marks_are_whole_under_xtrace(bash: str, tmp_path: Path) -> None:
    sh = Shell(bash, tmp_path, _bash_rc())
    try:
        sh.read_until(PROMPT_END)
        # The trace of PS1 holds the marks, so wait for output instead.
        lines = ["set -x", "false", "(exit 5)", "par_term_emu_set_user_var k v"]
        os.write(sh.fd, "\n".join([*lines, "set +x", "echo EN''D", ""]).encode())
        seen = sh.read_until(b"END\r\n")
    finally:
        sh.close()

    assert {b"1", b"5"} <= set(_marks(seen, b"D")), seen
    assert b"\x1b]1337;SetUserVar=k=dg==\x07" in seen, seen


# f-09
@pytest.mark.parametrize("shell", ALL_BASHES + ([ZSH] if ZSH else []))
def test_user_var_is_not_split_on_ifs(shell: str, tmp_path: Path) -> None:
    if shell.endswith("zsh"):
        rc = _zsh_rc("setopt shwordsplit")
    else:
        rc = _bash_rc()
    _, outs = _run(shell, tmp_path, rc, ["IFS=':='; par_term_emu_set_user_var k abcd"])

    assert b"\x1b]1337;SetUserVar=k=YWJjZA==\x07" in outs[0], outs[0]


# f-04
@pytest.mark.parametrize("bash", ARRAY_BASHES)
@pytest.mark.parametrize("opts", ["", "set -e", "set -eu"])
def test_bash_every_prompt_command_element_sees_the_status(
    bash: str, opts: str, tmp_path: Path
) -> None:
    before = f"{opts}\nPROMPT_COMMAND=('echo A:$?' 'echo B:$?')"
    _, (failed, _) = _run(bash, tmp_path, _bash_rc(before), ["(exit 7) && :"])

    assert b"A:7\r\n" in failed and b"B:7\r\n" in failed, failed
    assert b"\x1b]133;D;7\x07" in failed, failed


# Below 5.1 the assignment replaces the integration as a whole.
@pytest.mark.parametrize("bash", ARRAY_BASHES)
def test_bash_prompt_command_replaced_later(bash: str, tmp_path: Path) -> None:
    new = "PROMPT_COMMAND='echo F:$?'"
    _, (_, first, second, _) = _run(
        bash, tmp_path, _bash_rc(), [new, "(exit 3)", "(exit 4)"]
    )

    assert first.count(b"F:3\r\n") == 1 and second.count(b"F:4\r\n") == 1
    assert b"\x1b]133;D;3\x07" in first, first
    assert b"\x1b]133;D;4\x07" in second, second


@pytest.mark.parametrize("bash", ARRAY_BASHES)
@pytest.mark.parametrize(
    "after", ["", 'PROMPT_COMMAND="$PROMPT_COMMAND;h"', "PROMPT_COMMAND+=(h)"]
)
def test_bash_array_entries_run_once_over_several_prompts(
    bash: str, after: str, tmp_path: Path
) -> None:
    hooks = "; ".join(f'{n}() {{ printf {n} >>"$HOME/ran"; }}' for n in "fgh")
    _run(
        bash,
        tmp_path,
        _bash_rc(f"{hooks}\nPROMPT_COMMAND=(f g)", after),
        [": >$HOME/ran", "", ""],
    )

    # Truncated by the first line, so it holds four prompts' worth.
    names = "fgh" if after else "fg"
    ran = (tmp_path / "ran").read_text()
    assert sorted(ran) == sorted(names * 4), ran


# f-03
@pytest.mark.parametrize("bash", ARRAY_BASHES)
def test_bash_prompt_command_sees_the_pipestatus(bash: str, tmp_path: Path) -> None:
    before = "PROMPT_COMMAND='echo \"PS:$?:${PIPESTATUS[*]}\"'"
    _, (ran, _) = _run(bash, tmp_path, _bash_rc(before), ["false | true | (exit 3)"])

    assert b"PS:3:1 0 3\r\n" in ran, ran


# bash 3.2 loses PIPESTATUS under any DEBUG trap.
@pytest.mark.parametrize("bash", [b for b in ALL_BASHES if _major_minor(b) >= (4, 0)])
def test_bash_bp_pipestatus(bash: str, tmp_path: Path) -> None:
    before = "PROMPT_COMMAND='echo \"BP:${BP_PIPESTATUS[*]}\"'"
    _, (ran, _) = _run(bash, tmp_path, _bash_rc(before), ["false | true | (exit 3)"])

    assert b"BP:1 0 3\r\n" in ran, ran
    assert "BP_PIPESTATUS" in (SI / "README.md").read_text()


# f-02
@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_err_trap_runs_once_per_failure(bash: str, tmp_path: Path) -> None:
    before = "PROMPT_COMMAND='echo A:$?'\ntrap 'echo ERR:$?' ERR"
    start, outs = _run(bash, tmp_path, _bash_rc(before), ["false", "", "true"])
    seen = start + b"".join(outs)

    assert seen.count(b"ERR:") == 1, seen
    assert b"A:1\r\n" in outs[0], outs[0]


@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_errexit_prompt_command_sees_the_status(bash: str, tmp_path: Path) -> None:
    before = "set -eu\nPROMPT_COMMAND='echo A:$?'"
    _, (failed, _) = _run(bash, tmp_path, _bash_rc(before), ["false && :"])

    assert b"A:1\r\n" in failed, failed
    assert b"\x1b]133;D;1\x07" in failed, failed


# f-24
@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_prompt_command_made_readonly_later(bash: str, tmp_path: Path) -> None:
    before = "PROMPT_COMMAND=true"
    start, (failed, again, _) = _run(
        bash,
        tmp_path,
        _bash_rc(before, "readonly PROMPT_COMMAND"),
        ["(exit 7)", "(exit 8)"],
    )

    assert b"readonly" not in start + failed + again, start + failed + again
    assert b"\x1b]133;D;7\x07" in failed, failed
    assert b"\x1b]133;D;8\x07" in again, again


@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_readonly_prompt_command_is_not_installed(
    bash: str, tmp_path: Path
) -> None:
    rc = _bash_rc("PROMPT_COMMAND=true\nreadonly PROMPT_COMMAND")
    sh = Shell(bash, tmp_path, rc)
    try:
        os.write(sh.fd, b"trap -p DEBUG; echo AL''IVE\n")
        seen = sh.read_until(b"ALIVE\r\n")
    finally:
        sh.close()

    assert b"Shell Integration not installed" in seen, seen
    assert b"\x1b]133;" not in seen and b"trap --" not in seen, seen


# f-01
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("where", ["before", "after"])
def test_bash_printing_debug_trap_under_functrace(
    bash: str, where: str, tmp_path: Path
) -> None:
    hook = "set -T\ntrap 'echo \"DBG:$BASH_COMMAND\"' DEBUG"
    before, after = (hook, "") if where == "before" else ("", hook)
    start, outs = _run(bash, tmp_path, _bash_rc(before, after), ["(exit 7)", "echo hi"])
    failed, ran = outs[0], outs[1]

    assert b"command not found" not in start + b"".join(outs), start + failed
    assert b"\x1b]133;D;7\x07" in failed, failed
    # What a shell without the integration prints for this line.
    assert ran.count(b"DBG:") == 1 and b"DBG:echo hi\r\n" in ran, ran
    for osc in re.findall(rb"\x1b\][^\x07]*\x07", start + b"".join(outs)):
        assert b"DBG:" not in osc, osc


# f-15
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("opts", ["", "set -T"])
def test_bash_debug_trap_skips_the_integration(
    bash: str, opts: str, tmp_path: Path
) -> None:
    hook = (
        "mine() { :; }\nPROMPT_COMMAND=mine\n"
        'hook() { printf "%s|%s|%s\\n" "$1" "$2" "$BASH_COMMAND" >>"$HOME/log"; }\n'
        f'{opts}\ntrap \'hook "$?" "$_"\' DEBUG'
    )
    _run(bash, tmp_path, _bash_rc(hook), [": >$HOME/log", "false", ": x", "true"])

    log = (tmp_path / "log").read_text().splitlines()
    commands = [line.split("|", 2)[2] for line in log]
    ours = [c for c in commands if re.match(r"(__bp_|__par_term_emu_|par_term_)", c)]
    assert not ours, log
    assert any(line.endswith("|true") and "|x|" in line for line in log), log
    assert "mine" in commands, log


@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_debug_trap_sees_status_and_last_argument(
    bash: str, tmp_path: Path
) -> None:
    hook = 'trap \'printf "%s|%s|%s\\n" "$?" "$_" "$BASH_COMMAND" >>"$HOME/log"\' DEBUG'
    _, outs = _run(
        bash,
        tmp_path,
        _bash_rc(hook),
        [": a-arg; false", ': last-arg; echo "U=$_"'],
    )

    log = (tmp_path / "log").read_text().splitlines()
    assert "0|a-arg|false" in log, log
    assert any(x.endswith('|last-arg|echo "U=$_"') for x in log), log
    assert b"U=last-arg\r\n" in outs[1], outs[1]


# f-22
@pytest.mark.parametrize("bash", PS0_BASHES)
@pytest.mark.parametrize(
    "after",
    [
        "PROMPT_COMMAND+=$'\\n''echo x | cat >/dev/null'",
        "PROMPT_COMMAND+=('echo x | cat >/dev/null')",
        "PROMPT_COMMAND+=('true && true')",
    ],
    ids=["string-pipe", "array-pipe", "array-and"],
)
def test_bash_late_compound_prompt_command_is_not_a_command(
    bash: str, after: str, tmp_path: Path
) -> None:
    (tmp_path / "history").write_text("rm -rf old-session-command\n")
    before = 'preexec() { echo "PE:$1"; }'
    start, (empty, one, _) = _run(
        bash, tmp_path, _bash_rc(before, after), ["", "echo one"]
    )

    assert b"133;C" not in start and b"PE:" not in start + empty, start + empty
    assert b"PE:echo one\r\n" in one, one
    assert _marks(one, b"C") == [b"echo one"], one


# f-05
@pytest.mark.parametrize("bash", PS0_BASHES)
@pytest.mark.parametrize("opts", ["", "set -eu"])
def test_bash_user_ps0_sees_the_status(bash: str, opts: str, tmp_path: Path) -> None:
    before = f"{opts}\ntrap 'echo ERR' ERR\nPS0='ps0:$?|'"
    _, (_, ran, again, _) = _run(
        bash, tmp_path, _bash_rc(before), ["(exit 7) && :", "true", "true"]
    )

    assert b"ps0:7|" in ran, ran
    assert b"ps0:0|" in again and again.count(b"ps0:") == 1, again
    assert b"ERR" not in ran + again, ran + again
    assert _marks(ran, b"C") == [b"true"], ran


# f-06
@pytest.mark.skipif(not os.path.exists(BASH_PREEXEC), reason="needs bash-preexec")
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("prompt", ["", "PROMPT_COMMAND=true", "PROMPT_COMMAND=(true)"])
def test_bash_first_command_beside_bash_preexec(
    bash: str, prompt: str, tmp_path: Path
) -> None:
    before = (
        f'{prompt}\nsource "{BASH_PREEXEC}"\n'
        'pe() { echo "PE:$1"; }\npreexec_functions+=(pe)'
    )
    start, (one, two, _) = _run(
        bash, tmp_path, _bash_rc(before), ["echo one", "echo two"]
    )

    assert b"PE:" not in start, start
    for ran, name in ((one, b"one"), (two, b"two")):
        hook = b"PE:echo " + name + b"\r\n"
        assert hook in ran and _marks(ran, b"C") == [b"echo " + name], ran
        printed = re.search(rb"[\n\x07]" + name + rb"\r\n", ran)
        assert printed, ran
        output = printed.start()
        assert ran.index(hook) < output and ran.index(b"133;C") < output, ran
    assert b"\x1b]133;D;0\x07" in two, two


@pytest.mark.skipif(not os.path.exists(BASH_PREEXEC), reason="needs bash-preexec")
@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_scalar_prompt_command_stays_scalar(bash: str, tmp_path: Path) -> None:
    before = f'PROMPT_COMMAND=true\nsource "{BASH_PREEXEC}"'
    probe = 'declare -p PROMPT_COMMAND >"$HOME/attr"'
    _run(bash, tmp_path, _bash_rc(before, probe), [])
    with_it = (tmp_path / "attr").read_text().split()[1]
    # From 5.1 bash-preexec makes it an array itself: compare with that.
    subprocess.run(
        [bash, "--norc", "-i", "-c", f"{before}\n{probe}"],
        env={"HOME": str(tmp_path), "TERM": "xterm-256color", "PATH": "/usr/bin:/bin"},
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=WAIT,
        check=True,
    )

    assert with_it == (tmp_path / "attr").read_text().split()[1], bash


@pytest.mark.skipif(not os.path.exists(BASH_PREEXEC), reason="needs bash-preexec")
@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_preexec_loaded_after_the_integration(bash: str, tmp_path: Path) -> None:
    after = f'source "{BASH_PREEXEC}"\npreexec() {{ echo "PE:$1"; }}'
    _, (one, failed, _) = _run(
        bash, tmp_path, _bash_rc(after=after), ["echo one", "(exit 6)"]
    )

    assert b"PE:echo one\r\n" in one and _marks(one, b"C") == [b"echo one"], one
    assert b"\x1b]133;D;6\x07" in failed, failed


# f-11
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("control", ["", "HISTCONTROL=erasedups"])
def test_bash_multiline_command_without_cmdhist(
    bash: str, control: str, tmp_path: Path
) -> None:
    before = f'shopt -u cmdhist\n{control}\npreexec() {{ echo "PE:$1"; }}'
    _, (_, ran, single, _) = _run(
        bash, tmp_path, _bash_rc(before), ["true", "echo 'one\ntwo'", "echo three"]
    )

    assert _marks(ran, b"C") == [b"echo 'one two'"], ran
    assert _marks(single, b"C") == [b"echo three"], single


@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_first_command_multiline_without_cmdhist(
    bash: str, tmp_path: Path
) -> None:
    rc = _bash_rc("shopt -u cmdhist")
    _, (ran, _) = _run(bash, tmp_path, rc, ["echo 'one\ntwo'"])

    assert _marks(ran, b"C") == [b"echo 'one two'"], ran


# f-07
@pytest.mark.parametrize("shell", ALL_BASHES + ([ZSH] if ZSH else []))
def test_edited_prompt_collects_no_marks(shell: str, tmp_path: Path) -> None:
    hook = 'h() { PS1="$((++n))|${PS1#*|}"; }'
    if shell.endswith("zsh"):
        rc = _zsh_rc("PS1='0|> '", f"{hook}\nprecmd_functions+=(h)")
    else:
        rc = _bash_rc(f"{hook}\nPROMPT_COMMAND=h\nPS1='0|> '")
    start, outs = _run(shell, tmp_path, rc, ["", "", "true", "", ""])
    seen = start + b"".join(outs)

    # zsh: the first prompt belongs to the hook added later.
    _one_of_each_per_prompt(seen)


# f-23
@pytest.mark.skipif(ZSH is None, reason="needs zsh")
@pytest.mark.parametrize(
    "trap",
    ["TRAPDEBUG() { print -r -- DBG; }", "trap 'print -r -- DBG' DEBUG"],
    ids=["function", "trap"],
)
def test_zsh_debug_trap_does_not_flood(trap: str, tmp_path: Path) -> None:
    assert ZSH
    _, (first, second, _) = _run(ZSH, tmp_path, _zsh_rc(after=trap), ["true", "true"])

    for ran in (first, second):
        assert 1 <= ran.count(b"DBG") <= 11, ran


def _fish(home: Path, command: str) -> bytes:
    assert FISH
    env = {"HOME": str(home), "TERM": "xterm-256color", "PATH": "/usr/bin:/bin"}
    return subprocess.run(
        [str(FISH), "--no-config", "-i", "-c", command],
        env=env,
        capture_output=True,
        timeout=WAIT,
        check=True,
    ).stdout


# f-08
@pytest.mark.skipif(FISH is None, reason="needs fish")
@pytest.mark.parametrize(
    "mode",
    ["function fish_mode_prompt; end", "function fish_mode_prompt; echo -n M; end"],
    ids=["no-mode-prompt", "mode-prompt"],
)
def test_fish_prompt_sees_the_pipestatus(mode: str, tmp_path: Path) -> None:
    prompt = (
        "function fish_prompt; set -l p $pipestatus; set -l s $status; "
        'echo "one $s"; echo -n "[$p] > "; end'
    )
    out = _fish(
        tmp_path,
        f"{mode}; {prompt}; source '{SCRIPTS['fish']}'; "
        "false | true; fish_prompt; true | false; fish_prompt",
    )

    assert b"one 0\n[1 0] > " in out, out
    assert b"one 1\n[0 1] > " in out, out


@pytest.mark.skipif(FISH is None, reason="needs fish")
def test_fish_mode_prompt_sees_the_pipestatus(tmp_path: Path) -> None:
    mode = 'function fish_mode_prompt; echo -n "{$pipestatus}"; end'
    out = _fish(
        tmp_path,
        f"{mode}; source '{SCRIPTS['fish']}'; false | true; fish_mode_prompt",
    )

    assert b"{1 0}" in out, out


@pytest.mark.skipif(FISH is None, reason="needs fish")
def test_fish_empty_prompt(tmp_path: Path) -> None:
    out = _fish(
        tmp_path,
        "function fish_mode_prompt; end; function fish_prompt; end; "
        f"source '{SCRIPTS['fish']}'; fish_prompt",
    )

    assert (PROMPT_END in out) != FISH_NATIVE_PROMPT_END, out


def _readme_block(language: str) -> str:
    section = (SI / "README.md").read_text().split("### Embedding Markers")[1]
    found = re.search(rf"```{language}\n(.*?)```", section, re.DOTALL)
    assert found
    return found.group(1)


# f-12
@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_readme_prompt_example(bash: str, tmp_path: Path) -> None:
    example = _readme_block("bash")
    rc = _bash_rc(after=example)
    start, outs = _run(bash, tmp_path, rc, ["true", "", "true"])

    assert "\\[$(par_term_emu_prompt_mark)\\]" in example, example
    assert "\\[$(par_term_emu_prompt_suffix)\\]" in example, example
    # The first prompt is drawn from the embedded marks alone.
    _one_of_each_per_prompt(start + b"".join(outs))


@pytest.mark.skipif(FISH is None, reason="needs fish")
@pytest.mark.parametrize("mode", ["end", "echo -n M; end"])
def test_fish_readme_prompt_example(mode: str, tmp_path: Path) -> None:
    out = _fish(
        tmp_path,
        f"function fish_mode_prompt; {mode}; {_readme_block('fish')}; "
        f"source '{SCRIPTS['fish']}'; fish_mode_prompt; fish_prompt",
    )

    ends = 0 if FISH_NATIVE_PROMPT_END else 1
    assert out.count(PROMPT_END) == ends, out
    starts = 0 if FISH_NATIVE_MARKS else 1
    assert out.count(PROMPT_START) == starts, out


# Combinations of the above
@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_functrace_debug_and_err_traps(bash: str, tmp_path: Path) -> None:
    before = (
        "set -T\nPROMPT_COMMAND=('echo A:$?')\n"
        "trap 'echo \"DBG:$BASH_COMMAND\"' DEBUG\ntrap 'echo ERR:$?' ERR"
    )
    start, outs = _run(bash, tmp_path, _bash_rc(before), ["false", "", "echo hi"])
    seen = start + b"".join(outs)

    assert b"command not found" not in seen, seen
    # DBG: lines quote the trap text, which holds "ERR:" too.
    assert len(re.findall(rb"(?<!echo )ERR:", seen)) == 1, seen
    assert b"A:1\r\n" in outs[0] and _marks(outs[0], b"D") == [b"1"], outs[0]
    # The typed command and the user's own entry, as in a plain shell.
    traced = re.findall(rb"DBG:([^\r\n]*)", outs[2])
    assert traced == [b"echo hi", b"echo A:$?"], outs[2]
    for osc in re.findall(rb"\x1b\][^\x07]*\x07", seen):
        assert b"DBG:" not in osc and b"ERR:" not in osc, osc
    _one_of_each_per_prompt(seen)


# r2-embed-02
LIQUIDPROMPT = os.environ.get("LIQUIDPROMPT", "/opt/liquidprompt/liquidprompt")
BASH4 = [b for b in ALL_BASHES if _major_minor(b) >= (4, 4)]


@pytest.mark.parametrize("bash", BASH4)
def test_bash_liquidprompt_trap_becomes_a_preexec_hook(
    bash: str, tmp_path: Path
) -> None:
    before = (
        "__lp_preexec() { echo LP-RAN; }\n"
        "__lp_before_command() { :; }\n"
        "trap '__lp_before_command \"$_\"' DEBUG"
    )
    probe = 'echo "${preexec_functions[*]}"'
    start, (one, empty, names, _) = _run(
        bash, tmp_path, _bash_rc(before), ["true", "", probe]
    )

    assert one.count(b"LP-RAN\r\n") == 1, one
    assert b"LP-RAN" not in start + empty, start + empty
    assert names.count(b"__lp_preexec") == 1, names


@pytest.mark.skipif(not os.path.exists(LIQUIDPROMPT), reason="needs liquidprompt")
@pytest.mark.parametrize("bash", BASH4)
def test_bash_liquidprompt_shows_the_exit_status(bash: str, tmp_path: Path) -> None:
    before = (
        "export LP_ENABLE_TITLE=0 LP_ENABLE_LOAD=0 LP_ENABLE_BATT=0\n"
        f"source '{LIQUIDPROMPT}'\n"
        '_lp_t_theme_prompt() { PS1="[$lp_error]$ "; }\n'
        "lp_theme t"
    )
    _, (failed, empty, _) = _run(bash, tmp_path, _bash_rc(before), ["false", ""])
    plain = [re.sub(rb"\x1b(\[[0-9;]*m|\(B)|\x0f", b"", o) for o in (failed, empty)]

    assert b"[1]$ " in plain[0], failed
    assert b"[0]$ " in plain[1], empty


# r2-embed-03
@pytest.mark.skipif(not os.path.exists(BASH_PREEXEC), reason="needs bash-preexec")
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("prompt", ["", "PROMPT_COMMAND=true", "PROMPT_COMMAND=(true)"])
def test_bash_first_prompt_is_marked_after_a_theme_hook(
    bash: str, prompt: str, tmp_path: Path
) -> None:
    before = (
        f'{prompt}\nsource "{BASH_PREEXEC}"\n'
        "theme() { PS1='x$ '; }\nprecmd_functions+=(theme)"
    )
    sh = Shell(bash, tmp_path, _bash_rc(before))
    try:
        seen = sh.read_until(b"x$ ")
        os.write(sh.fd, b"echo \"F=${precmd_functions[*]}\"; echo EN''D\n")
        seen += sh.read_until(b"END\r\n")
    finally:
        sh.close()

    first = seen.split(b"\x1b]133;C")[0]
    assert first.count(PROMPT_START) == 1 and first.count(PROMPT_END) == 1, seen
    assert b"\x1b]133;D" not in first, seen
    functions = re.search(rb"F=([^\r\n]*)\r\n", seen)
    assert functions and b"__par_term_emu_first_prompt" not in functions[1], seen


# r2-embed-10
BLE_SH = os.environ.get("BLE_SH", "/opt/blesh/ble.sh")


def _until_prompt(sh: Shell, line: str) -> bytes:
    """What the line produced, up to the end mark behind its exit status."""
    os.write(sh.fd, line.encode() + b"\r")
    seen = b""
    while True:
        seen += sh.read_until(PROMPT_END)
        status = seen.find(b"\x1b]133;D")
        if status >= 0 and PROMPT_END in seen[status:]:
            return seen


@pytest.mark.skipif(not os.path.exists(BLE_SH), reason="needs ble.sh")
@pytest.mark.timeout(90)  # CI's --timeout=5 overrides the ini limit
@pytest.mark.parametrize("bash", BASH4)
@pytest.mark.parametrize("order", ["ble-first", "ble-last", "noattach"])
def test_bash_blesh_empty_line_is_not_a_command(
    bash: str, order: str, tmp_path: Path
) -> None:
    ble = f'source "{BLE_SH}"'
    hook = 'preexec() { echo "$1" >>"$HOME/ran"; }'
    if order == "ble-first":
        rc = _bash_rc(f"{ble}\n{hook}")
    elif order == "ble-last":
        rc = _bash_rc(hook, ble)
    else:
        rc = _bash_rc(f"{ble} --noattach\n{hook}", "ble-attach")
    lines = ["echo hi", "(exit 3)", "", "false", ""]
    sh = Shell(bash, tmp_path, rc)
    try:
        # ble.sh can still be drawing its first prompts, marks and all.
        os.write(sh.fd, b"echo EN''D\r")
        started = sh.read_until(b"END\r\n")
        if PROMPT_END not in started.rsplit(b"END\r\n", 1)[1]:
            sh.read_until(PROMPT_END)
        outs = [_until_prompt(sh, line) for line in lines]
    finally:
        sh.close()

    names = [_marks(o, b"C") for o in outs]
    assert names == [[b"echo hi"], [b"(exit 3)"], [b""], [b"false"], [b""]], outs
    ran = (tmp_path / "ran").read_text().splitlines()
    assert ran == ["echo EN''D", "echo hi", "(exit 3)", "false"], ran


# r3-embed-01. Only bash 5.2 ends the shell; the others pin the same behaviour.
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize(
    "setup,signum",
    [
        ("trap 'x=1' USR1", signal.SIGUSR1),
        ("set -o posix\ntrap 'x=1' USR1", signal.SIGUSR1),
        ("set -b\ntrap 'x=1' CHLD", signal.SIGCHLD),
    ],
    ids=["usr1", "posix", "chld"],
)
def test_bash_due_signal_trap_does_not_end_the_shell(
    bash: str, setup: str, signum: int, tmp_path: Path
) -> None:
    sh = Shell(bash, tmp_path, _bash_rc(setup))
    try:
        sh.read_until(PROMPT_END)
        for i in range(3):
            os.kill(sh.pid, signum)
            out = sh.run(f"echo word{i}")
            # The signal can make readline redraw the prompt it is at, ahead
            # of the typed line.
            while f"word{i}\r\n".encode() not in out.rsplit(PROMPT_END, 2)[-2]:
                out += sh.read_until(PROMPT_END)
            # Below 4.4 there is no PS0, so a trap at the prompt reads as one.
            if _major_minor(bash) >= (4, 4):
                assert _marks(out, b"C") == [f"echo word{i}".encode()], out
    finally:
        sh.close()


# r3-embed-01: only a trap on a signal gives up the name of a ( ) command.
@pytest.mark.parametrize("bash", PS0_BASHES)
def test_bash_other_traps_keep_the_subshell_name(bash: str, tmp_path: Path) -> None:
    before = "trap '' USR2\ntrap 'true' EXIT\ntrap 'true' ERR"
    _, (ran, _) = _run(bash, tmp_path, _bash_rc(before), ["(echo SUB)"])

    assert _marks(ran, b"C") == [b"(echo SUB)"], ran
    assert ran.index(b"133;C") < ran.index(b"SUB\r\n"), ran


# r3-embed-02
@pytest.mark.parametrize("bash", PS0_BASHES)
@pytest.mark.parametrize("trap", ["", "trap 'true' USR1"], ids=["plain", "trapped"])
def test_bash_bound_key_is_not_a_command(bash: str, trap: str, tmp_path: Path) -> None:
    before = (
        "pick() { READLINE_LINE='echo picked'; READLINE_POINT=${#READLINE_LINE}; }\n"
        f"bind -x '\"\\C-t\": pick'\n{trap}"
    )
    sh = Shell(bash, tmp_path, _bash_rc(before))
    try:
        sh.read_until(PROMPT_END)
        sh.run("echo one")
        os.write(sh.fd, b"\x14")
        key = sh.read_until(b"echo picked")
        os.write(sh.fd, b"\r")
        ran = sh.read_until(PROMPT_END)
    finally:
        sh.close()

    assert not _marks(key, b"C"), key
    assert _marks(ran, b"C") == [b"echo picked"], ran


def _next_prompt(sh: Shell) -> bytes:
    """Read to the next prompt, waking a readline that sat on a signal.

    bash can take a ^C that arrives after it drew the prompt but before it
    waits for input, and then acts on it only when the next byte comes. Ctrl-A
    on an empty line is such a byte and changes nothing. Plain bash does the
    same without the integration script.
    """
    out = b""
    deadline = time.monotonic() + WAIT
    woken = time.monotonic()
    while PROMPT_END not in out:
        assert time.monotonic() < deadline, f"no prompt: {out!r}"
        if select.select([sh.fd], [], [], 0.05)[0]:
            out += os.read(sh.fd, 65536)
        elif time.monotonic() - woken > 1.0:
            os.write(sh.fd, b"\x01")
            woken = time.monotonic()
    return out


# r3-embed-02: a trap that runs at the prompt is no command either.
@pytest.mark.parametrize("bash", PS0_BASHES)
@pytest.mark.parametrize("event", ["resize", "interrupt"])
def test_bash_trap_at_the_prompt_is_not_a_command(
    bash: str, event: str, tmp_path: Path
) -> None:
    signame = "WINCH" if event == "resize" else "INT"
    sh = Shell(bash, tmp_path, _bash_rc(f"trap 'true && true' {signame}"))
    try:
        sh.read_until(PROMPT_END)
        seen = sh.run("echo one")
        assert _marks(seen, b"C") == [b"echo one"], seen
        if event == "resize":
            size = struct.pack("4H", 30, 100, 0, 0)
            fcntl.ioctl(sh.fd, termios.TIOCSWINSZ, size)
            os.write(sh.fd, b"\r")
        else:
            os.write(sh.fd, b"\x03")
        seen = _next_prompt(sh)
        seen += sh.run("echo two")
    finally:
        sh.close()

    assert b"echo one" not in _marks(seen, b"C"), seen


# r4-embed-04
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("cmdhist", ["-s", "-u"], ids=["cmdhist", "no-cmdhist"])
def test_bash_return_trap_stays_out_of_names_and_prompt(
    bash: str, cmdhist: str, tmp_path: Path
) -> None:
    before = f"shopt {cmdhist} cmdhist\nset -T\nmine() {{ :; }}\ntrap 'echo RT' RETURN"
    _, (ran, sub, user, _) = _run(
        bash, tmp_path, _bash_rc(before), ["echo hi", "(echo sub)", "mine"]
    )

    assert _marks(ran, b"C") == [b"echo hi"], ran
    # Below 4.4 there is no PS0 to name a ( ) command from.
    if _major_minor(bash) >= (4, 4):
        assert _marks(sub, b"C") == [b"(echo sub)"], sub
    for out in (ran, sub, user):
        assert b"RT" not in out.split(PROMPT_START)[-1], out
    # The user's own functions still run it.
    assert b"RT\r\n" in user.split(b"\x1b]133;D")[0], user


# r4-embed-02
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("cmdhist", ["-s", "-u"], ids=["cmdhist", "no-cmdhist"])
@pytest.mark.parametrize("fmt", ["%F %T  ", ""], ids=["timed", "empty"])
def test_bash_readonly_histtimeformat(
    bash: str, cmdhist: str, fmt: str, tmp_path: Path
) -> None:
    lines = ["echo one", "echo one", " echo spaced", "echo 'a\nb'", "(echo sub)", ""]
    marks = {}
    for attr in ("", "readonly HISTTIMEFORMAT"):
        home = tmp_path / (attr[:1] or "plain")
        home.mkdir()
        before = (
            f"HISTCONTROL=ignoreboth\nshopt {cmdhist} cmdhist\n"
            f"HISTTIMEFORMAT='{fmt}'\n{attr}"
        )
        start, outs = _run(bash, home, _bash_rc(before), lines)
        seen = start + b"".join(outs)
        assert b"readonly variable" not in seen, seen
        marks[attr] = [_marks(out, b"C") for out in outs]

    assert marks["readonly HISTTIMEFORMAT"] == marks[""], marks
    assert marks[""][0] == [b"echo one"], marks


# r4-embed-01
@pytest.mark.skipif(ZSH is None, reason="needs zsh")
def test_zsh_prompt_set_by_a_widget_survives_enter(tmp_path: Path) -> None:
    assert ZSH
    widget = (
        "retitle() { PS1='NEW> '; zle reset-prompt; }\n"
        'prepend() { PS1="(v)$PS1"; zle reset-prompt; }\n'
        "zle -N retitle\nzle -N prepend\n"
        "bindkey '^T' retitle\nbindkey '^Y' prepend"
    )
    sh = Shell(ZSH, tmp_path, _zsh_rc("PS1='OLD> '", widget))
    try:
        sh.read_until(PROMPT_END)
        os.write(sh.fd, b"\x14")
        sh.read_until(b"NEW> ")
        first = sh.run("true")
        second = sh.run("print -r -- ${PS1%% *}")
        os.write(sh.fd, b"\x19")
        sh.read_until(b"(v)")
        third = sh.run("true")
    finally:
        sh.close()

    assert b"NEW> " in first.split(PROMPT_START)[-1], first
    # Unchanged since the last prompt: the command reads the raw PS1.
    assert b"NEW>\r\n" in second, second
    assert b"(v)" + PROMPT_START + b"NEW> " in third, third
    for out in (first, second, third):
        _one_of_each_per_prompt(out)


# r4-embed-05
@pytest.mark.skipif(FISH is None, reason="needs fish")
@pytest.mark.timeout(90)  # CI's --timeout=5 overrides the ini limit
@pytest.mark.parametrize(
    "mode",
    ["function fish_mode_prompt; end", "function fish_mode_prompt; echo -n M; end"],
    ids=["no-mode-prompt", "mode-prompt"],
)
def test_fish_syntax_error_does_not_finish_a_command_again(
    mode: str, tmp_path: Path
) -> None:
    if FISH_NATIVE_MARKS:
        pytest.skip("fish sends these marks itself")
    rc = tmp_path / ".config" / "fish" / "config.fish"
    rc.parent.mkdir(parents=True)
    rc.write_text(f"{mode}\nsource '{SCRIPTS['fish']}'\n")
    sh = _Fish(tmp_path)
    try:
        sh.settle(lambda out: PROMPT_END in out)
        failed = sh.send(b"false\r")
        # fish refuses the line: an error message, and no command runs.
        error = sh.send(b"echo )\r", lambda out: b"fish: " in out)
        # Ctrl-U drops the refused line.
        sh.send(b"\x15", bool)
        after = sh.send(b"true\r")
    finally:
        sh.close()

    assert re.findall(rb"133;D;(\d+)", failed) == [b"1"], failed
    assert failed.index(b"133;D") < failed.rindex(PROMPT_START), failed
    assert b"133;D" not in error, error
    assert re.findall(rb"133;D;(\d+)", after) == [b"0"], after
