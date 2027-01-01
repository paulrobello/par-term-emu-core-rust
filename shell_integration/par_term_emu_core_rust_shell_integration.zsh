#!/bin/zsh
# par-term-emu-core-rust Shell Integration for Zsh
#
# SPDX-License-Identifier: GPL-2.0-or-later
# Derived from iTerm2's shell integration. The GPL-2.0 text is in
# shell_integration/LICENSE. The rest of par-term-emu-core-rust is MIT.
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
#   Add to your ~/.zshrc:
#     source "${XDG_CONFIG_HOME:-$HOME/.config}/par-term-emu-core-rust/shell_integration.zsh"

if [[ -o interactive ]]; then
  if [[ "${ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX-}${TERM-}" != screen* &&
        "${ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX-}${TERM-}" != tmux* &&
        "${PAR_TERM_EMU_SHELL_INTEGRATION_INSTALLED-}" = "" &&
        "${TERM-}" != linux &&
        "${TERM-}" != dumb ]]; then

    if [[ ${(t)PS1} == *readonly* ]]; then
      echo "par-term-emu-core-rust Shell Integration not installed."
      echo ""
      echo "PS1 is readonly, so the prompt cannot be marked."
      return 0
    fi

    PAR_TERM_EMU_SHELL_INTEGRATION_INSTALLED=Yes
    # Under all_export a nested shell would inherit these: it has not installed
    # the integration, and has run no command
    typeset +x PAR_TERM_EMU_SHELL_INTEGRATION_INSTALLED
    unset PAR_TERM_EMU_PROMPTED
    PAR_TERM_EMU_SHOULD_DECORATE_PROMPT="1"

    # A path or a command line can hold any byte, and a raw control character
    # would end the OSC early. Both helpers work on bytes and use builtins only.

    # Percent-encode $1 for a file:// URL into REPLY
    par_term_emu_urlencode() {
      emulate -L zsh
      setopt no_multibyte
      local text=$1 char i
      REPLY=
      for (( i = 1; i <= ${#text}; i++ )); do
        char=$text[i]
        if [[ $char != [a-zA-Z0-9/._~-] ]]; then
          char=%${(l:2::0:)$(( [##16] #char ))}
        fi
        REPLY+=$char
      done
    }

    # Remove control characters (C0, DEL, UTF-8 encoded C1) from $1 into REPLY
    par_term_emu_strip_controls() {
      emulate -L zsh
      setopt no_multibyte
      local c1=$'\302['$'\200'-$'\237'']'
      # Line breaks and tabs of a multi-line command stay word separators
      REPLY=${1//[$'\n\t']/ }
      # A byte range needs no locale, unlike [[:cntrl:]], which outside C also
      # takes bytes out of UTF-8 characters
      REPLY=${REPLY//[$'\0'-$'\037'$'\177']/}
      while [[ $REPLY == *${~c1}* ]]; do
        REPLY=${REPLY//${~c1}/}
      done
    }

    # OSC 133 ; C - Mark command execution start
    # Optional $1: command text (passed by preexec hook)
    par_term_emu_before_cmd_executes() {
      local REPLY
      par_term_emu_strip_controls "${1:-}"
      printf "\033]133;C;%s\007" "$REPLY"
    }

    # Set a user-defined variable
    # Usage: par_term_emu_set_user_var key value
    # Example: par_term_emu_set_user_var git_branch "$(git branch --show-current 2>/dev/null)"
    par_term_emu_set_user_var() {
      local REPLY
      par_term_emu_strip_controls "$1"
      printf "\033]1337;SetUserVar=%s=%s\007" "$REPLY" "$(printf "%s" "$2" | base64 | tr -d '\n')"
    }

    # Users can write their own version of this function
    # It should call par_term_emu_set_user_var but not produce any other output
    whence -v par_term_emu_print_user_vars > /dev/null 2>&1
    if [ $? -ne 0 ]; then
      par_term_emu_print_user_vars() {
          true
      }
    fi

    # The host name for OSC 7, into REPLY
    par_term_emu_lookup_hostname() {
      emulate -L zsh
      REPLY=$(hostname -f 2>/dev/null || hostname 2>/dev/null) || :
      REPLY=${REPLY##*$'\n'}
      REPLY=${REPLY:-${HOST-}}
    }

    # Send current directory and custom user vars
    par_term_emu_print_state_data() {
      local REPLY=${par_term_emu_hostname-}
      [[ -n $REPLY ]] || par_term_emu_lookup_hostname
      local host=${REPLY//[^a-zA-Z0-9._-]/}

      # OSC 7 - Set current directory
      par_term_emu_urlencode "$PWD"
      printf "\033]7;file://%s%s\007" "$host" "$REPLY"

      # Custom user variables
      par_term_emu_print_user_vars
    }

    # OSC 133 ; D ; exit_code - Report command exit status
    par_term_emu_after_cmd_executes() {
      printf "\033]133;D;%s\007" "$STATUS"
    }

    # OSC 133 ; A - Mark prompt start
    par_term_emu_prompt_mark() {
      printf "\033]133;A\007"
    }

    # OSC 133 ; B - Mark prompt end (command input starts)
    par_term_emu_prompt_end() {
      printf "\033]133;B\007"
    }

    # Zsh prompt lifecycle:
    #
    # 1) A command is entered at the prompt and you press return:
    #    * par_term_emu_restore_ps1 is invoked, ahead of other preexec hooks
    #      * PS1 is set to PAR_TERM_EMU_PRECMD_PS1, unless something else set
    #        it during editing (a widget, a zle -F handler)
    #    * par_term_emu_preexec is invoked
    #      * PAR_TERM_EMU_SHOULD_DECORATE_PROMPT is set to 1
    #    * The command executes (possibly reading or modifying PS1)
    #    * par_term_emu_precmd is invoked
    #      * PAR_TERM_EMU_PRECMD_PS1 is set to PS1 (as modified by command)
    #      * PS1 gets our escape sequences added to it
    #    * zsh displays your prompt
    #
    # 2) You press ^C while entering a command, or enter an empty line:
    #    * (preexec hooks are NOT invoked)
    #    * par_term_emu_restore_ps1 is invoked, ahead of other precmd hooks
    #    * par_term_emu_precmd is invoked
    #      * par_term_emu_before_cmd_executes is called
    #      * PS1 gets our escape sequences added to it
    #
    # 3) A new shell is born:
    #    * PS1 has initial value
    #    * par_term_emu_precmd is invoked
    #      * nothing is reported as finished (PAR_TERM_EMU_PROMPTED is unset)
    #      * PAR_TERM_EMU_PRECMD_PS1 is set to initial PS1
    #      * PS1 gets our escape sequences added to it

    # Globals are set with typeset -g, which warncreateglobal does not report
    par_term_emu_decorate_prompt() {
      # Save the raw PS1 without our escape sequences
      typeset -g PAR_TERM_EMU_PRECMD_PS1="$PS1"
      typeset -g PAR_TERM_EMU_SHOULD_DECORATE_PROMPT=""

      # %{ %} is text in a prompt without promptpercent
      local open='' close=''
      if [[ -o promptpercent ]]; then
        open='%{' close='%}'
      fi

      # A custom prompt can hold the marks itself, expanded or through
      # promptsubst
      local PREFIX="" SUFFIX=""
      if [[ $PS1 != *"$(par_term_emu_prompt_mark)"* &&
            $PS1 != *'$(par_term_emu_prompt_mark)'* ]]; then
        PREFIX="$open$(par_term_emu_prompt_mark)$close"
      fi
      if [[ $PS1 != *"$(par_term_emu_prompt_end)"* &&
            $PS1 != *'$(par_term_emu_prompt_end)'* ]]; then
        SUFFIX="$open$(par_term_emu_prompt_end)$close"
      fi

      typeset -g PS1="$PREFIX$PS1$SUFFIX"
      typeset -g PAR_TERM_EMU_DECORATED_PS1="$PS1"
    }

    # emulate: no nested-variable warning and no ksharrays in here
    par_term_emu_run_last() {
      emulate -L zsh
      precmd_functions=(${precmd_functions[@]:#par_term_emu_precmd} par_term_emu_precmd)
    }

    # Called before each prompt display
    par_term_emu_precmd() {
      local STATUS="$?"
      # A DEBUG trap of the user's is for their commands, not for these
      setopt localoptions localtraps
      trap - DEBUG

      # A new shell has run no command: a mark here would finish the one that
      # started it
      if [[ -n "${PAR_TERM_EMU_PROMPTED-}" ]]; then
        if [[ -z "${PAR_TERM_EMU_SHOULD_DECORATE_PROMPT-}" ]]; then
          # You pressed ^C while entering a command
          par_term_emu_before_cmd_executes
          if [[ "$PS1" != "${PAR_TERM_EMU_DECORATED_PS1-}" ]]; then
            # PS1 changed, perhaps in another precmd
            typeset -g PAR_TERM_EMU_SHOULD_DECORATE_PROMPT="1"
          fi
        fi
        par_term_emu_after_cmd_executes "$STATUS"
      fi
      typeset -g PAR_TERM_EMU_PROMPTED="1"

      par_term_emu_print_state_data

      if [[ -n "${PAR_TERM_EMU_SHOULD_DECORATE_PROMPT-}" ]]; then
        par_term_emu_decorate_prompt
      fi

      # A hook added later that sets PS1 would drop the marks: run after it from
      # the next prompt on
      par_term_emu_run_last
    }

    # Restore PS1 to its raw value before command execution. One that a widget
    # or a zle -F handler set during editing is the user's: keep it. Runs ahead
    # of the other preexec and precmd hooks: a script that wraps PS1 too
    # (WezTerm's, iTerm2's) then finds its own text, not ours around it. An empty
    # line or ^C runs no preexec, and precmd also runs before the first prompt.
    par_term_emu_restore_ps1() {
      setopt localoptions localtraps
      trap - DEBUG
      if [[ -n "${PAR_TERM_EMU_PRECMD_PS1+set}" &&
            "$PS1" == "${PAR_TERM_EMU_DECORATED_PS1-}" ]]; then
        typeset -g PS1="$PAR_TERM_EMU_PRECMD_PS1"
      fi
    }

    # Called before each command execution (not run if you press ^C)
    # $1: the full command line (provided by zsh's preexec hook)
    par_term_emu_preexec() {
      setopt localoptions localtraps
      trap - DEBUG
      typeset -g PAR_TERM_EMU_SHOULD_DECORATE_PROMPT="1"
      par_term_emu_before_cmd_executes "$1"
    }

    # A name lookup can be slow, so ask once. macOS asks at each prompt: its
    # name can change and the call is fast.
    if [[ -z "${par_term_emu_hostname-}" && "$(uname 2>/dev/null)" != Darwin ]]; then
      () {
        local REPLY
        par_term_emu_lookup_hostname
        typeset -g par_term_emu_hostname=$REPLY
      }
    fi

    # Register our functions with zsh's hook arrays
    # += keeps every hook under ksharrays, where $array is its first element
    precmd_functions=(par_term_emu_restore_ps1
      ${precmd_functions+"${precmd_functions[@]}"} par_term_emu_precmd)
    preexec_functions=(par_term_emu_restore_ps1
      ${preexec_functions+"${preexec_functions[@]}"} par_term_emu_preexec)

    # Send initial state
    par_term_emu_print_state_data

    # Identify shell integration version
    printf "\033]1337;ShellIntegrationVersion=1;shell=zsh\007"
  fi
fi
