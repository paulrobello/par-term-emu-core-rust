#!/bin/bash
# par-term-emu-core-rust Shell Integration for Bash
#
# SPDX-License-Identifier: GPL-2.0-or-later
# Derived from iTerm2's shell integration. The GPL-2.0 text is in
# shell_integration/LICENSE. The rest of par-term-emu-core-rust is MIT.
#
# This script also contains code from bash-preexec
# (https://github.com/rcaloras/bash-preexec), under the MIT License:
#
# The MIT License
#
# Copyright (c) 2017 Ryan Caloras and contributors (see https://github.com/rcaloras/bash-preexec)
#
# Permission is hereby granted, free of charge, to any person obtaining a copy
# of this software and associated documentation files (the "Software"), to deal
# in the Software without restriction, including without limitation the rights
# to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
# copies of the Software, and to permit persons to whom the Software is
# furnished to do so, subject to the following conditions:
#
# The above copyright notice and this permission notice shall be included in
# all copies or substantial portions of the Software.
#
# THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
# IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
# FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
# AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
# LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
# OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
# THE SOFTWARE.
#
# This script provides shell integration markers for par-term-emu-core-rust terminal.
# Based on OSC 133 standard (also used by iTerm2, VSCode, etc.)
#
# Features:
# - Prompt navigation (jump between commands)
# - Command status tracking (exit codes)
# - Working directory tracking
# - Command duration measurement
# - Smart selection (select command vs output)
#
# Usage:
#   Add to your ~/.bashrc (and to the file a login shell reads, if it does not
#   read ~/.bashrc):
#     source "${XDG_CONFIG_HOME:-$HOME/.config}/par-term-emu-core-rust/shell_integration.bash"

# Only install if:
# - Running in interactive mode
# - Not already installed
# - Not in tmux/screen (unless explicitly enabled)
# - Not in dumb/linux terminal
# Every expansion here has a default: under `set -u` a bare one ends the shell.
# Under `set -k` any unquoted name=value argument moves into the environment, so
# declare a local first and assign it on the next line.
if [[ "${ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX-}${TERM-}" != screen* && \
      "${ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX-}${TERM-}" != tmux* && \
      "${PAR_TERM_EMU_SHELL_INTEGRATION_INSTALLED-}" = "" && \
      "$-" == *i* && \
      "${TERM-}" != linux && \
      "${TERM-}" != dumb ]]; then

# Check for incompatible bash features
if shopt extdebug | grep on > /dev/null; then
  echo "par-term-emu-core-rust Shell Integration not installed."
  echo ""
  echo "Your shell has 'extdebug' turned on."
  echo "This is incompatible with shell integration."
  echo "Find 'shopt -s extdebug' in bash's rc scripts and remove it."
  return 0
fi

# Read the attribute: a trial assignment ends a sourced script on bash 3.2
__par_term_emu_readonly_prompt() {
    local attr
    attr=$(declare -p "$1" 2>/dev/null)
    attr="${attr#declare }"
    [[ "${attr%% *}" == -*r* ]]
}
for __par_term_emu_var in PROMPT_COMMAND PS1; do
  if __par_term_emu_readonly_prompt "$__par_term_emu_var"; then
    echo "par-term-emu-core-rust Shell Integration not installed."
    echo ""
    echo "$__par_term_emu_var is readonly, so the prompt cannot be marked."
    unset __par_term_emu_var
    return 0
  fi
done
unset __par_term_emu_var

# Bash 4.4 prints PS0, where the start of a command is marked. A readonly one
# stays as it is, and the DEBUG trap sends the mark, as on older versions.
__par_term_emu_use_ps0=""
if (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )); then
  if __par_term_emu_readonly_prompt PS0; then
    echo "par-term-emu-core-rust Shell Integration: PS0 is readonly and stays as it is."
  else
    __par_term_emu_use_ps0="yes"
  fi
fi

PAR_TERM_EMU_SHELL_INTEGRATION_INSTALLED=Yes
# Under set -a it would be exported, and a nested shell would not install
export -n PAR_TERM_EMU_SHELL_INTEGRATION_INSTALLED
# Unset, so that a nested shell keeps the prompt of its own startup files: an
# older integration, or set -a, exports them.
unset PAR_TERM_EMU_ORIG_PS1 PAR_TERM_EMU_PREV_PS1
PAR_TERM_EMU_PREV_PS1="$PS1"

# A readonly LC_ALL stays as the user set it, without an error message.
# Used by the prompt functions too, which also run beside another bash-preexec
# The newest history line, with its number. Call in $( ) only: it sets LC_ALL.
__bp_history_entry() {
    export "LC_ALL=C" 2>/dev/null || :
    __bp_history_list 1
}

# `history $1` without the time HISTTIMEFORMAT adds. A readonly one cannot be
# emptied, so cut its width, taken from the time now, from each numbered line:
# only the first one when $1 is 1. A format whose width varies (%B, %A) can be
# cut wrongly for an old entry.
__bp_history_list() {
    # No time is added: nothing to empty, and nothing to start
    if [[ -z "${HISTTIMEFORMAT-}" ]]; then
        builtin history "$1"
        return
    fi
    local attr
    # ${v@a} needs no subshell
    if (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )); then
        attr="-${HISTTIMEFORMAT@a}"
    else
        attr=$(declare -p HISTTIMEFORMAT 2>/dev/null) || :
        attr="${attr#declare }"
    fi
    if [[ "${attr%% *}" != -*r* ]]; then
        HISTTIMEFORMAT= builtin history "$1"
        return
    fi
    local now line
    line=""
    now=$(date "+$HISTTIMEFORMAT")
    (( $1 != 1 )) || line=1
    builtin history "$1" | sed "$line s/^\\( *[0-9][0-9]*[* ] \\).\\{${#now}\\}/\\1/"
}

__bp_history_text() {
    export "LC_ALL=C" 2>/dev/null || :
    sed '1 s/^ *[0-9][0-9]*[* ] //' <<< "$1"
}

# The text of the command just entered, $1 being the newest entry. Call in $( )
# only. Without cmdhist each line of a command is an entry of its own, so take
# all that are newer than the one remembered at the prompt.
__bp_history_command() {
    export "LC_ALL=C" 2>/dev/null || :
    if ! shopt -q cmdhist; then
        local new old
        new="${1#"${1%%[0-9]*}"}"
        old="${__bp_last_history-}"
        old="${old#"${old%%[0-9]*}"}"
        new="${new%%[!0-9]*}"
        old="${old%%[!0-9]*}"
        # Nothing was in the history at the prompt
        old="${old:-0}"
        if [[ -n "$new" ]] && (( new - old > 1 && new - old <= 100 )); then
            __bp_history_list "$(( new - old ))" | sed 's/^ *[0-9][0-9]*[* ] //'
            return
        fi
    fi
    __bp_history_text "$1"
}

__bp_history_can_skip() {
    [[ "${HISTCONTROL:-}" == *ignorespace* || "${HISTCONTROL:-}" == *ignoreboth* || -n "${HISTIGNORE:-}" ]]
}

# Install bash-preexec for precmd/preexec support
# This is a minimal inline version - for full version see https://github.com/rcaloras/bash-preexec
_install_bash_preexec () {

# Avoid duplicate inclusion
if [[ -n "${bash_preexec_imported:-}" ]]; then
    return 0
fi
bash_preexec_imported="defined"
export -n bash_preexec_imported
# set -a in an outer shell hands these down, as of a shell that has installed
__bp_trap_installed="" __bp_arranged=""

__bp_last_ret_value="$?"
BP_PIPESTATUS=("${PIPESTATUS[@]}")
__bp_last_argument_prev_command="$_"

__bp_first_line='__bp_precmd_invoke_cmd && __bp_noop'
__bp_inside_precmd=0
__bp_inside_preexec=0
__bp_preexec_interactive_mode=""

__bp_trim_whitespace() {
    local var text
    var=${1:?}
    text=${2:-}
    text="${text#"${text%%[![:space:]]*}"}"
    text="${text%"${text##*[![:space:]]}"}"
    printf -v "$var" '%s' "$text"
}

__bp_interactive_mode() {
    __bp_preexec_interactive_mode="on";
}

__bp_precmd_invoke_cmd() {
    __bp_last_ret_value="$?" BP_PIPESTATUS=("${PIPESTATUS[@]}")

    if (( __bp_inside_precmd > 0 )); then
      return
    fi
    local __bp_inside_precmd
    __bp_inside_precmd=1

    __bp_arrange_prompt_command

    local precmd_function
    for precmd_function in ${precmd_functions[@]+"${precmd_functions[@]}"}; do
        if type -t "$precmd_function" 1>/dev/null; then
            __bp_set_ret_value "$__bp_last_ret_value" && :
            "$precmd_function"
        fi
    done
    # For the next entry. The caller tests it with &&, so it fires neither the
    # ERR trap nor errexit.
    return "$__bp_last_ret_value"
}

__bp_noop() { :; }

# Whether bash runs every element of a PROMPT_COMMAND array
__bp_runs_array() {
    (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) ))
}

# Take our own lines out of $1, into __bp_stripped, and nothing else: the
# user's text can hold blank lines inside a quoted string or a here-document.
__bp_strip_own() {
    local nl text marker
    nl=$'\n'
    text="$nl$1$nl"
    for marker in "${__bp_trap_installer:-}" "$__bp_first_line" __bp_precmd_invoke_cmd \
        __par_term_emu_prompt_command __bp_interactive_mode; do
        [[ -n "$marker" ]] || continue
        while [[ "$text" == *"$nl$marker$nl"* ]]; do
            text=${text//"$nl$marker$nl"/$nl}
        done
        # Joined to the user's code with ;, which keeps their $? this way
        text=${text//"$nl$marker;"/$nl}
        text=${text//";$marker$nl"/$nl}
        # Joined some other way: keep the syntax valid
        text=${text//"$marker"/:}
    done
    text="${text#"$nl"}"
    __bp_stripped="${text%"$nl"}"
}

# The DEBUG trap takes the first command after __bp_interactive_mode for the
# user's, so that must stay the last entry. Entries can be added at any time and
# as array elements, so this lays them out again at every prompt. An element
# each, because bash restores $? and PIPESTATUS before every element.
__bp_arrange_prompt_command() {
    local nl joined i entry after behind array
    nl=$'\n' joined="" after="" behind="" array=""
    local -a entries users appended
    __bp_trailing=()
    # bash before 5.1 runs element 0 only
    if __bp_runs_array; then
        array="yes"
        entries=(${PROMPT_COMMAND[@]+"${PROMPT_COMMAND[@]}"})
    else
        entries=("${PROMPT_COMMAND:-}")
    fi
    printf -v joined '%s\001' ${entries[@]+"${entries[@]}"}
    if [[ "$joined" == "${__bp_arranged-}" ]]; then
        return 0
    fi
    # A readonly PROMPT_COMMAND keeps the layout it has
    if __par_term_emu_readonly_prompt PROMPT_COMMAND; then
        return 0
    fi

    users=()
    appended=()
    for i in ${entries[@]+"${!entries[@]}"}; do
        entry="${entries[i]}"
        # What still runs behind __bp_interactive_mode at this prompt
        if [[ -n "$behind" ]]; then
            after+="$nl$entry"
        elif [[ "$entry" == *__bp_interactive_mode* ]]; then
            behind="yes"
            after+="$nl${entry##*__bp_interactive_mode}"
        fi
        # Text appended to our first element runs behind the other entries
        if [[ -n "$array" && $i == 0 && "$entry" == "$__bp_first_line"?* ]]; then
            __bp_strip_own "$entry"
            [[ -z "$__bp_stripped" ]] || appended+=("$__bp_stripped")
            continue
        fi
        __bp_strip_own "$entry"
        [[ -z "$__bp_stripped" ]] || users+=("$__bp_stripped")
    done

    if [[ -n "$array" ]]; then
        entries=("$__bp_first_line" ${users[@]+"${users[@]}"} ${appended[@]+"${appended[@]}"}
            __par_term_emu_prompt_command __bp_interactive_mode)
        # By index: bash may be running these elements right now
        for i in "${!entries[@]}"; do
            PROMPT_COMMAND[i]="${entries[i]}"
        done
        for i in "${!PROMPT_COMMAND[@]}"; do
            (( i < ${#entries[@]} )) || unset "PROMPT_COMMAND[$i]"
        done
    else
        entry="${users[0]-}"
        PROMPT_COMMAND="$__bp_first_line$nl${entry:+$entry$nl}__par_term_emu_prompt_command${nl}__bp_interactive_mode"
        entries=("$PROMPT_COMMAND")
    fi
    printf -v __bp_arranged '%s\001' "${entries[@]}"

    local line
    while IFS= read -r line; do
        __bp_trim_whitespace line "${line:- }"
        if [[ -n "$line" ]]; then
            __bp_trailing+=("$line")
        fi
    done <<< "${after//;/$nl}"
}

__bp_set_ret_value() {
    return ${1:-}
}

__bp_preexec_invoke_exec() {
    __bp_last_argument_prev_command="${1:-}"

    if (( __bp_inside_preexec > 0 )); then
      return
    fi
    local __bp_inside_preexec
    __bp_inside_preexec=1

    if [[ ! -t 1 && -z "${__bp_delay_install:-}" ]]; then
        return
    fi

    if [[ -n "${COMP_LINE:-}" ]]; then
        return
    fi

    # Under set -T a RETURN trap of the user's runs as __bp_interactive_mode
    # returns, with the mode already on. Below 4.4 nothing else tells its
    # commands from the user's.
    if [[ " ${FUNCNAME[*]-} " == *" __bp_interactive_mode "* ]]; then
        return
    fi

    if [[ -z "${__bp_preexec_interactive_mode:-}" ]]; then
        return
    else
        if [[ 0 -eq "${BASH_SUBSHELL:-}" ]]; then
            __bp_preexec_interactive_mode=""
        fi
    fi

    # Nothing was entered: PROMPT_COMMAND is starting again
    if [[ "${BASH_COMMAND:-}" == __bp_precmd_invoke_cmd ]]; then
        __bp_preexec_interactive_mode=""
        return
    fi

    # PS0 runs for every command entered, so until it has, none was. What runs
    # here is then an added entry, a bind -x function, a trap or ble.sh. That
    # covers the pipes and lists the line match below cannot.
    if [[ -z "${__par_term_emu_ps0_status-}" &&
        ( "${PS0-}" == *"$__par_term_emu_ps0_prefix"* ||
          "${PS0-}" == *"$__par_term_emu_ps0_plain"* ) ]]; then
        __bp_preexec_interactive_mode="on"
        return
    fi
    local i
    for i in "${!__bp_trailing[@]}"; do
        if [[ "${__bp_trailing[i]}" == "${BASH_COMMAND:-}" ]]; then
            unset "__bp_trailing[$i]"
            __bp_preexec_interactive_mode="on"
            return
        fi
    done

    # Empty without a history: after `set +o history` the last entry is stale
    local entry this_command
    entry="" this_command=""
    if [[ -o history ]]; then
        entry=$(trap - RETURN; __bp_history_entry)
        this_command=$(trap - RETURN; __bp_history_command "$entry")
    fi

    # HISTCONTROL and HISTIGNORE can keep a command out of the history, which
    # then still ends with an earlier one. Name it only if it is what runs.
    if [[ "$entry" == "${__bp_last_history:-}" && "$this_command" != "${BASH_COMMAND:-}" ]] &&
        __bp_history_can_skip; then
        this_command=""
    fi
    __bp_last_history="$entry"

    local preexec_function
    for preexec_function in "${preexec_functions[@]:-}"; do
        if type -t "$preexec_function" 1>/dev/null; then
            "$preexec_function" "$this_command"
        fi
    done
}

# Restores the $? a chained DEBUG trap would have seen on its own. The caller
# passes $_ last, which restores that too.
__bp_trap_enter() {
    return "$1"
}

__bp_trap_done() {
    [[ -n "${__bp_trap_installed-}" ]]
}

# Runs once, at the first prompt: only a top-level command can read the DEBUG
# trap the user's startup files set.
__bp_install_trap() {
    local ours
    ours='__bp_preexec_invoke_exec "$_"'
    # $__bp_saved_trap is `trap -- 'command' DEBUG`. In posix mode an unset
    # trap is listed too, with - as its command.
    [[ "${__bp_saved_trap-}" == "trap -- "* ]] || __bp_saved_trap=""
    eval "set -- $__bp_saved_trap"
    if [[ "${3-}" == '__lp_before_command "$_"' ]] && declare -F __lp_preexec > /dev/null; then
        # liquidprompt's trap waits for the last PROMPT_COMMAND entry, which
        # the gate below hides. Run its hook the way it does beside bash-preexec.
        [[ " ${preexec_functions[*]-} " == *" __lp_preexec "* ]] ||
            preexec_functions+=(__lp_preexec)
    elif [[ -n "${3-}" && "${3-}" != - ]]; then
        # The user's trap is for their commands, not for ours. Plain globs:
        # @( ) needs extglob on 3.2. `&& :` keeps a failed status from firing
        # the ERR trap or errexit.
        local gate prefix
        gate=''
        for prefix in __bp_ __par_term_emu_ par_term_emu_; do
            gate+=" && \"\${FUNCNAME[0]-}\" != $prefix* && \"\$BASH_COMMAND\" != $prefix*"
        done
        ours='__bp_trap_status="$?" __bp_trap_arg="$_"'$'\n'"if [[ ${gate# && } ]]; then"$'\n'
        ours+='__bp_trap_enter "$__bp_trap_status" "$__bp_trap_arg" && : "$__bp_trap_arg"'$'\n'"$3"$'\n'
        ours+='fi'$'\n''__bp_preexec_invoke_exec "$__bp_trap_arg"'
    fi
    unset __bp_saved_trap
    __bp_trap_installed="yes"
    # Loaded from HISTFILE by now; none of it ran in this shell
    __bp_last_history=$(trap - RETURN; __bp_history_entry)
    trap "$ours" DEBUG
}

__bp_install() {
    precmd_functions+=(precmd)
    preexec_functions+=(preexec)

    __bp_arrange_prompt_command

    # Once: it stays in a PROMPT_COMMAND made readonly before the first prompt
    __bp_trap_installer='__bp_trap_done || { __bp_functrace="${-//[!T]/}"; set +T; __bp_saved_trap="$(trap -p DEBUG)"; trap - DEBUG; [[ -z "$__bp_functrace" ]] || set -T; __bp_install_trap; }'
    if __bp_runs_array; then
        PROMPT_COMMAND=("$__bp_first_line" "$__bp_trap_installer" "${PROMPT_COMMAND[@]:1}")
    else
        PROMPT_COMMAND="$__bp_first_line"$'\n'"$__bp_trap_installer${PROMPT_COMMAND#"$__bp_first_line"}"
    fi
}

__bp_install

}
_install_bash_preexec
unset -f _install_bash_preexec

# par-term-emu-core-rust specific functions

function par_term_emu_begin_osc {
  printf "\033]"
}

function par_term_emu_end_osc {
  printf "\007"
}

# A path or a command line can hold any byte, and a raw control character
# would end the OSC early. Both helpers work on bytes and use builtins only.

# Percent-encode $1 for a file:// URL into __par_term_emu_clean
__par_term_emu_urlencode() {
  local text char code i
  text="$1"
  __par_term_emu_clean=""
  # In the user's locale the loop below takes characters, not bytes
  if ! local "LC_ALL=C" 2>/dev/null && [[ "$text" == *[![:ascii:]]* ]]; then
    __par_term_emu_urlencode_od "$text"
    return
  fi
  for (( i = 0; i < ${#text}; i++ )); do
    char="${text:i:1}"
    case "$char" in
      [a-zA-Z0-9/._~-]) ;;
      *)
        printf -v code '%d' "'$char"
        # bash 3.2 reads a high byte as negative
        printf -v char '%%%02X' "$(( code & 255 ))"
        ;;
    esac
    __par_term_emu_clean+="$char"
  done
}

# The same for a non-ASCII $1 under a readonly LC_ALL: od reads the bytes
__par_term_emu_urlencode_od() {
  local hex byte char i
  hex=$(printf '%s' "$1" | od -An -v -tx1)
  hex="${hex//[!0-9a-f]/}"
  for (( i = 0; i < ${#hex}; i += 2 )); do
    byte="${hex:i:2}"
    printf -v char "\\x$byte"
    if (( 0x$byte > 127 )) || [[ "$char" != [a-zA-Z0-9/._~-] ]]; then
      printf -v char '%%%02X' "0x$byte"
    fi
    __par_term_emu_clean+="$char"
  done
}

# Remove control characters (C0, DEL, UTF-8 encoded C1) from $1 into
# __par_term_emu_clean
__par_term_emu_strip_controls() {
  local "LC_ALL=C" 2>/dev/null || :
  local c1 before
  c1=$'\302['$'\200'-$'\237'']'
  # Line breaks and tabs of a multi-line command stay word separators
  __par_term_emu_clean="${1//[$'\n\t']/ }"
  __par_term_emu_clean="${__par_term_emu_clean//[[:cntrl:]]/}"
  while [[ "$__par_term_emu_clean" == *$c1* ]]; do
    before="$__par_term_emu_clean"
    __par_term_emu_clean="${__par_term_emu_clean//$c1/}"
    [[ "$__par_term_emu_clean" != "$before" ]] || break
  done
}

# The host name for OSC 7, into __par_term_emu_host
__par_term_emu_lookup_hostname() {
  __par_term_emu_host=$(hostname -f 2>/dev/null || hostname 2>/dev/null) || :
  __par_term_emu_host="${__par_term_emu_host##*$'\n'}"
  __par_term_emu_host="${__par_term_emu_host:-${HOSTNAME-}}"
}

# A name lookup can be slow, so ask once. macOS asks at each prompt: its name
# can change and the call is fast.
if [[ -z "${par_term_emu_hostname-}" && "$(uname 2>/dev/null)" != Darwin ]]; then
  __par_term_emu_lookup_hostname
  par_term_emu_hostname="$__par_term_emu_host"
fi

function par_term_emu_print_state_data() {
  local __par_term_emu_host
  __par_term_emu_host="${par_term_emu_hostname-}"
  [[ -n "$__par_term_emu_host" ]] || __par_term_emu_lookup_hostname

  # Send current directory (OSC 7)
  local __par_term_emu_clean
  __par_term_emu_urlencode "$PWD" 2>/dev/null
  # One printf per sequence: xtrace writes between commands
  printf '\033]7;file://%s%s\007' "${__par_term_emu_host//[^a-zA-Z0-9._-]/}" "$__par_term_emu_clean"

  # Send custom user vars if defined
  par_term_emu_print_user_vars
}

# Users can define this function to set custom variables
# Example:
#   function par_term_emu_print_user_vars() {
#     par_term_emu_set_user_var "git_branch" "$(git branch --show-current 2>/dev/null)"
#   }
if ! declare -F par_term_emu_print_user_vars > /dev/null; then
  function par_term_emu_print_user_vars() {
    true
  }
fi

# Set a user-defined variable
# Usage: par_term_emu_set_user_var key value
function par_term_emu_set_user_var() {
  local __par_term_emu_clean
  __par_term_emu_strip_controls "$1" 2>/dev/null
  printf '\033]1337;SetUserVar=%s=%s\007' "$__par_term_emu_clean" "$(printf "%s" "$2" | base64 | tr -d '\n')"
}

# OSC 133 ; A - Mark prompt start
function par_term_emu_prompt_mark() {
  printf '\033]133;A\007'
}

# OSC 133 ; B - Mark prompt end (command input starts)
function par_term_emu_prompt_suffix() {
  printf '\033]133;B\007'
}

# OSC 133 ; D ; exit_code - Report last command exit code
function par_term_emu_prompt_prefix() {
  printf '\033]133;D;%s\007' "${1-$?}"
}

# OSC 133 ; C - Mark command execution start, $1 is the command line
__par_term_emu_mark_executed() {
    local __par_term_emu_clean
    __par_term_emu_strip_controls "$1" 2>/dev/null
    printf '\033]133;C;%s\007' "$__par_term_emu_clean"
}

# PS0 (bash 4.4) is printed before anything runs, a ( ) command included, which
# the DEBUG trap only sees afterwards or not at all. It runs in a subshell, and
# its status tells the shell whether the mark has been sent.
__par_term_emu_ps0() {
    # Under set -T a RETURN trap of the user's runs in this subshell, and what
    # it prints would be part of the text. Each $( ) that calls one of our
    # functions clears it.
    trap - RETURN
    local entry text
    entry="" text=""
    if [[ -o history ]]; then
        entry=$(__bp_history_entry)
        text=$(__bp_history_command "$entry")
        # Not recorded, or recorded before: the DEBUG trap can compare the
        # command itself
        if [[ -n "$entry" && "$entry" == "${__bp_last_history:-}" ]] &&
            __bp_history_can_skip; then
            # It never fires ahead of a ( ) command: after one, mark it here,
            # without a name
            [[ "$text" == "("* ]] || return 1
            text=""
        fi
    fi
    __par_term_emu_mark_executed "$text"
}
__par_term_emu_ps0_prefix='$(__par_term_emu_ps0)${__par_term_emu_empty:$((__par_term_emu_ps0_status=$?,0)):0}'
# $( ) in the prefix leaves $? at the helper's status. This piece puts the old
# one back for the user's PS0.
__par_term_emu_ps0_restore='$(__par_term_emu_return "${__bp_last_ret_value-0}")'
__par_term_emu_return() {
    trap - RETURN
    return "$1"
}
# bash 5.2 runs a due signal trap while it parses a $( ) in PS0, and that ends
# the shell. This prefix has none: status 1 leaves the mark to the DEBUG trap.
__par_term_emu_ps0_plain='${__par_term_emu_empty:$((__par_term_emu_ps0_status=1,0)):0}'

# One entry of `trap -p`: the command, then the signal
__par_term_emu_trap_entry() {
    [[ -z "$1" || "$1" == - ]] && return 0
    case "$2" in
        EXIT|DEBUG|ERR|RETURN) ;;
        *) __par_term_emu_signal_trap="yes" ;;
    esac
}

# Whether this bash can end its shell over the $( ) in PS0. Match by excluding
# names: posix mode lists a signal without SIG.
__par_term_emu_trap_can_exit() {
    (( BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] == 2 )) || return 1
    local __par_term_emu_signal_trap list
    __par_term_emu_signal_trap=""
    list=$(trap -p)
    eval "${list//trap -- /__par_term_emu_trap_entry }"
    [[ -n "$__par_term_emu_signal_trap" ]]
}
__par_term_emu_empty=""
__par_term_emu_ps0_status=""
__par_term_emu_prompted=""

# Runs before command execution
__par_term_emu_preexec() {
    # $1 contains the command line (provided by bash-preexec)
    if [[ "${__par_term_emu_ps0_status:-}" != 0 ]]; then
        __par_term_emu_mark_executed "${1:-}"
    fi

    __par_term_emu_restore_ps1
    par_term_emu_ran_preexec="yes"
    return 0
}

# Restore PS1 if we modified it
__par_term_emu_restore_ps1() {
    if [[ -n "${PAR_TERM_EMU_ORIG_PS1+xxx}" && "$PS1" == "$PAR_TERM_EMU_PREV_PS1" ]]; then
      PS1="$PAR_TERM_EMU_ORIG_PS1"
    fi
}

# Returns $1: run directly before a hook of the user's, which then reads it as $?
__par_term_emu_status_of() {
    return "$1"
}

# Runs before prompt display
function __par_term_emu_prompt_command () {
    # A "local" line ahead of this would replace $? and PIPESTATUS
    __par_term_emu_last_status="$?" __par_term_emu_last_pipes=("${PIPESTATUS[@]}")
    local status
    local -a pipes
    status="$__par_term_emu_last_status"
    pipes=("${__par_term_emu_last_pipes[@]}")

    # PROMPT_COMMAND=foo replaced our first element, so nothing saved this
    # status. bash 5.1+ restored it for us.
    if [[ "${PROMPT_COMMAND[*]-}" != *__bp_precmd_invoke_cmd* ]] &&
        declare -F __bp_arrange_prompt_command > /dev/null && __bp_runs_array; then
        __bp_last_ret_value="$status" BP_PIPESTATUS=("${pipes[@]}")
        __bp_arrange_prompt_command
    fi

    # The user's PROMPT_COMMAND entries have run since, so prefer the saved one
    local code
    code="${__bp_last_ret_value-$status}"

    # A new shell has run no command: a mark here would finish the one that
    # started it
    if [[ -n "$__par_term_emu_prompted" ]]; then
        # Handle ^C and an empty line (nothing marked the start)
        if [[ -z "${par_term_emu_ran_preexec:-}" && "$__par_term_emu_ps0_status" != 0 ]]; then
            __par_term_emu_mark_executed ""
        fi
        # Printed here, not from PS1, which is drawn again on every redraw
        par_term_emu_prompt_prefix "$code"
    fi
    __par_term_emu_prompted="yes"
    par_term_emu_ran_preexec=""
    __par_term_emu_ps0_status=""
    __par_term_emu_restore_ps1

    if [[ -n "$__par_term_emu_use_ps0" ]]; then
        local ps0
        ps0="${PS0-}"
        ps0=${ps0//"$__par_term_emu_ps0_prefix"/}
        ps0=${ps0//"$__par_term_emu_ps0_restore"/}
        ps0=${ps0//"$__par_term_emu_ps0_plain"/}
        # Without promptvars the prefix would be printed as text
        if ! shopt -q promptvars; then
            PS0="$ps0"
        elif __par_term_emu_trap_can_exit; then
            PS0="$__par_term_emu_ps0_plain$ps0"
        else
            PS0="$__par_term_emu_ps0_prefix${ps0:+$__par_term_emu_ps0_restore$ps0}"
        fi
    fi

    # The history as it is before the next command
    __bp_last_history=$(trap - RETURN; __bp_history_entry)

    # Save original PS1 on first run
    if [ -z "${PAR_TERM_EMU_ORIG_PS1+xxx}" ]; then
      PAR_TERM_EMU_ORIG_PS1="$PS1"
    fi

    # Allow dynamic PS1 generation
    if declare -F par_term_emu_generate_ps1 > /dev/null; then
      # `&& :` keeps a failed status from firing the ERR trap or errexit
      __par_term_emu_status_of "$code" && :
      par_term_emu_generate_ps1
    fi

    # Update ORIG_PS1 if user changed PS1
    if [[ "$PS1" != "$PAR_TERM_EMU_PREV_PS1" ]]; then
      PAR_TERM_EMU_ORIG_PS1="$PS1"
    fi

    # Add prompt mark unless PS1 already contains it
    local mark
    mark=""
    if [[ $PAR_TERM_EMU_ORIG_PS1 != *'$(par_term_emu_prompt_mark)'* &&
          $PAR_TERM_EMU_ORIG_PS1 != *"$(trap - RETURN; par_term_emu_prompt_mark)"* ]]; then
      mark="$(trap - RETURN; par_term_emu_prompt_mark)"
    fi
    local suffix
    suffix=""
    if [[ $PAR_TERM_EMU_ORIG_PS1 != *'$(par_term_emu_prompt_suffix)'* &&
          $PAR_TERM_EMU_ORIG_PS1 != *"$(trap - RETURN; par_term_emu_prompt_suffix)"* ]]; then
      suffix="$(trap - RETURN; par_term_emu_prompt_suffix)"
    fi

    # Send state data (directory, etc.)
    par_term_emu_print_state_data

    # Build PS1 with markers
    PS1="\[$mark\]$PAR_TERM_EMU_ORIG_PS1\[$suffix\]"
    PAR_TERM_EMU_PREV_PS1="$PS1"

    # Both name our functions. Exported by the user, they would hand those to
    # shells that lack them, which print errors at every prompt.
    export -n PROMPT_COMMAND PS0
}

# A theme's precmd hook runs behind the prompt function at the first prompt and
# can replace the marked PS1, so mark it once more. It reported no command.
__par_term_emu_first_prompt() {
    local i
    for i in "${!precmd_functions[@]}"; do
        [[ "${precmd_functions[i]}" != __par_term_emu_first_prompt ]] ||
            unset "precmd_functions[$i]"
    done
    [[ "$PS1" != "${PAR_TERM_EMU_PREV_PS1-}" ]] || return 0
    __par_term_emu_prompted=""
    __par_term_emu_prompt_command
}

# Install our functions. PS1 loses our marks ahead of every other hook: a script
# that wraps PS1 too (WezTerm's, iTerm2's) then finds its own text, not ours
# around it. The ${a[@]+...} form is for bash 3.2 under set -u.
preexec_functions=(__par_term_emu_restore_ps1
    ${preexec_functions[@]+"${preexec_functions[@]}"} __par_term_emu_preexec)
precmd_functions=(__par_term_emu_restore_ps1
    ${precmd_functions[@]+"${precmd_functions[@]}"})
# A bash-preexec that was already loaded keeps its own PROMPT_COMMAND, so add the
# prompt function to it, ahead of __bp_interactive_mode.
if ! declare -F __bp_arrange_prompt_command > /dev/null; then
    # Not installed yet: its installer turns interactive mode on, so anything
    # behind it would be taken for the first command.
    __par_term_emu_placed=""
    if [[ -n "${__bp_install_string-}" ]]; then
        for __par_term_emu_i in ${PROMPT_COMMAND[@]+"${!PROMPT_COMMAND[@]}"}; do
            __par_term_emu_tail="${PROMPT_COMMAND[__par_term_emu_i]}"
            [[ "$__par_term_emu_tail" == *"$__bp_install_string"* ]] || continue
            __par_term_emu_head="${__par_term_emu_tail%%"$__bp_install_string"*}"
            __par_term_emu_tail="${__par_term_emu_tail#"$__par_term_emu_head"}"
            __par_term_emu_tail="${__par_term_emu_head}__par_term_emu_prompt_command"$'\n'"$__par_term_emu_tail"
            # An indexed assignment would turn a scalar into an array
            if (( __par_term_emu_i == 0 )); then
                PROMPT_COMMAND="$__par_term_emu_tail"
            else
                PROMPT_COMMAND[__par_term_emu_i]="$__par_term_emu_tail"
            fi
            __par_term_emu_placed="yes"
            precmd_functions+=(__par_term_emu_first_prompt)
            break
        done
    fi
    __par_term_emu_head="${PROMPT_COMMAND%__bp_interactive_mode*}"
    if [[ -n "$__par_term_emu_placed" ]]; then
        :
    elif [[ "$__par_term_emu_head" != "${PROMPT_COMMAND:-}" ]]; then
        __par_term_emu_tail="${PROMPT_COMMAND#"$__par_term_emu_head"}"
        PROMPT_COMMAND="${__par_term_emu_head}__par_term_emu_prompt_command"$'\n'"${__par_term_emu_tail}"
    else
        if [[ -n "${PROMPT_COMMAND:-}" ]]; then
            PROMPT_COMMAND+=$'\n'
        fi
        PROMPT_COMMAND+='__par_term_emu_prompt_command'
    fi
    unset __par_term_emu_head __par_term_emu_tail __par_term_emu_placed __par_term_emu_i
fi

# As at the end of the prompt function: a line behind this script in .bashrc can
# start tmux before the first prompt
export -n PROMPT_COMMAND

# Send initial state
par_term_emu_print_state_data

# Identify shell integration version
printf '\033]1337;ShellIntegrationVersion=1;shell=bash\007'

fi  # End of installation guard
