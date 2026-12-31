#!/usr/bin/env fish
# par-term-emu-core-rust Shell Integration for Fish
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
#   Add to your ~/.config/fish/config.fish:
#     set -l _pte_dir (begin; if set -q XDG_CONFIG_HOME; echo $XDG_CONFIG_HOME; else; echo $HOME/.config; end; end)/par-term-emu-core-rust
#     source "$_pte_dir/shell_integration.fish"
#
# Requires: Fish 2.3 or later

if begin; status --is-interactive; and \
          not functions -q -- par_term_emu_status; and \
          not string match -qr '^(screen|tmux)' -- "$ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX$TERM"; and \
          test "$TERM" != dumb; and \
          test "$TERM" != linux; end

  # fish 4 sends OSC 133 A, C and D itself: sending them too reports every
  # command twice
  set -g __par_term_emu_native_marks (string match -qr '^([4-9]|[1-9][0-9])\.' -- $version; and echo 1; or echo 0)

  # OSC 133 ; D ; exit_code - Report command exit status
  function par_term_emu_status
    test $__par_term_emu_native_marks = 1; and return
    printf "\033]133;D;%s\007" $argv
  end

  # OSC 133 ; A - Mark prompt start
  function par_term_emu_prompt_mark
    test $__par_term_emu_native_marks = 1; and return
    printf "\033]133;A\007"
  end

  # fish 4.3 added B: a second one opens an empty command zone
  set -g __par_term_emu_native_prompt_end (string match -qr '^(4\.([3-9]|[1-9][0-9])|([5-9]|[1-9][0-9])\.)' -- $version; and echo 1; or echo 0)

  # OSC 133 ; B - Mark prompt end (command input starts)
  function par_term_emu_prompt_end
    set -g __par_term_emu_saw_end 1
    test $__par_term_emu_native_prompt_end = 1; and return
    printf "\033]133;B\007"
  end

  # Remove control characters (C0, DEL, C1): a raw one would end the OSC early
  function par_term_emu_strip_controls
    # Line breaks and tabs of a multi-line command stay word separators
    string split \n -- $argv[1] | string replace -ra '\t' ' ' | string replace -ra '[\x00-\x1f\x7f-\x9f]' '' | string join ' '
  end

  # OSC 133 ; C - Mark command execution start
  # This runs automatically before each command via fish_preexec event
  # $argv[1]: the command line being executed
  function par_term_emu_preexec --on-event fish_preexec
    test $__par_term_emu_native_marks = 1; and return
    set -g __par_term_emu_ran 1
    set -l text (par_term_emu_strip_controls $argv[1])
    printf "\033]133;C;%s\007" "$text"
  end

  # The command has ended: report it here, not from a prompt. After a syntax
  # error fish draws its cached prompt text again, a mark in it included.
  # A prompt drawn before this event is read asking for input.
  function par_term_emu_postexec --on-event fish_postexec
    set -l code $status
    set -q __par_term_emu_ran; or return
    set -e __par_term_emu_ran
    par_term_emu_status $code
  end

  # Set a user-defined variable
  # Usage: par_term_emu_set_user_var key value
  # Example: par_term_emu_set_user_var git_branch (git branch --show-current 2>/dev/null)
  #
  # These variables can be accessed by the terminal emulator for:
  # - Display in status bars or badges
  # - Custom prompt decorations
  # - Integration with other tools
  function par_term_emu_set_user_var
    set -l key (par_term_emu_strip_controls $argv[1])
    printf "\033]1337;SetUserVar=%s=%s\007" "$key" (printf "%s" $argv[2] | base64 | tr -d "\n")
  end

  # The host name for OSC 7
  function par_term_emu_lookup_hostname
    # Without the program, fish's own hostname function prints a trace
    set -l hostname_value
    if command -s hostname >/dev/null
      set hostname_value (command hostname -f 2>/dev/null; or command hostname 2>/dev/null)
    end
    if test -z "$hostname_value"
      set hostname_value $hostname
    end
    echo $hostname_value[-1]
  end

  # A name lookup can be slow, so ask once. macOS asks at each prompt: its name
  # can change and the call is fast.
  if test -z "$par_term_emu_hostname"
    set -l os
    command -s uname >/dev/null; and set os (command uname 2>/dev/null)
    if test "$os" != Darwin
      set -g par_term_emu_hostname (par_term_emu_lookup_hostname)
    end
  end

  # Send current directory and custom user vars
  function par_term_emu_write_remotehost_currentdir_uservars
    set -l hostname_value $par_term_emu_hostname
    if test -z "$hostname_value"
      set hostname_value (par_term_emu_lookup_hostname)
    end

    # OSC 7 - Set current directory (file:// URL format), percent-encoded so a
    # directory name cannot end the OSC. Fish older than 3.0 cannot encode and
    # sends nothing.
    set -l url_path (string escape --style=url -- $PWD 2>/dev/null)
    if test -n "$url_path"
      printf "\033]7;file://%s%s\007" (string replace -ra '[^a-zA-Z0-9._-]' '' -- $hostname_value) $url_path
    end

    # Users can define a function called par_term_emu_print_user_vars
    # It should call par_term_emu_set_user_var and produce no other output
    # Example:
    #   function par_term_emu_print_user_vars
    #     set -l git_branch (git branch --show-current 2>/dev/null)
    #     # Send it when empty too: that clears the variable
    #     par_term_emu_set_user_var git_branch "$git_branch"
    #   end
    if functions -q -- par_term_emu_print_user_vars
      par_term_emu_print_user_vars
    end
  end

  # Common prompt logic that runs before displaying the prompt
  # The callers run the user's prompt first, so that it sees $pipestatus, which
  # this function would replace.
  function par_term_emu_common_prompt
    set -g __par_term_emu_saw_common 1

    # A command that has not ended is asking for input: this is no new prompt
    if set -q __par_term_emu_ran
      return
    end

    # Send current directory and user vars
    par_term_emu_write_remotehost_currentdir_uservars

    # Add prompt mark if not already in the prompt function
    if not functions $__par_term_emu_prompt_copy | string match -q "*par_term_emu_prompt_mark*"
      par_term_emu_prompt_mark
    end
  end

  # Add the end mark unless the prompt function already has it
  function par_term_emu_mark_prompt_end
    # Our wrapper ran, even when the prompt holds the mark and skips it
    set -g __par_term_emu_saw_end 1
    if not functions $__par_term_emu_prompt_copy | string match -q "*par_term_emu_prompt_end*"
      par_term_emu_prompt_end
    end
  end

  # Print each argument on its own line, with no newline after the last
  function par_term_emu_print_lines
    printf "%s" $argv[1]
    set -e argv[1]
    for line in $argv
      printf "\n%s" $line
    end
  end

  # Check if a function is defined and non-empty
  function par_term_emu_check_function -d "Check if function is defined and non-empty"
    test (functions $argv[1] | grep -cvE '^ *(#|function |end$|$)') != 0
  end

  # Each wrapper replaces the user's function and calls a copy of its own: a
  # user's function can hold a copy of an earlier wrapper, which would call
  # itself through a shared name. A wrapper that runs inside another one only
  # passes the prompt on. switch and set leave $pipestatus for the user's prompt.
  set -g __par_term_emu_wraps 0

  function par_term_emu_wrap_mode_prompt
    # Only override if non-empty (workaround for starship and similar tools)
    par_term_emu_check_function fish_mode_prompt; or return
    set -g __par_term_emu_wraps (math $__par_term_emu_wraps + 1)
    set -l copy par_term_emu_fish_mode_prompt
    functions -q $copy; and set copy {$copy}_$__par_term_emu_wraps
    functions -c fish_mode_prompt $copy

    function fish_mode_prompt --inherit-variable copy --description 'Write out the mode prompt; do not replace this. Instead, change fish_mode_prompt before sourcing par_term_emu_core_rust_shell_integration.fish, or modify par_term_emu_fish_mode_prompt instead.'
      switch "$__par_term_emu_in_mode_prompt"
        case 1
          eval $copy '$argv'
        case '*'
          set -g __par_term_emu_in_mode_prompt 1
          set -l out (eval $copy '$argv')
          set -e __par_term_emu_in_mode_prompt
          par_term_emu_common_prompt
          set -g __par_term_emu_mode_marked 1
          par_term_emu_print_lines $out
      end
    end
  end

  function par_term_emu_wrap_prompt
    functions -q fish_prompt; or return
    set -g __par_term_emu_wraps (math $__par_term_emu_wraps + 1)
    set -l copy par_term_emu_fish_prompt
    functions -q $copy; and set copy {$copy}_$__par_term_emu_wraps
    functions -c fish_prompt $copy
    set -g __par_term_emu_prompt_copy $copy

    function fish_prompt --inherit-variable copy --description 'Write out the prompt; do not replace this. Instead, change fish_prompt before sourcing par_term_emu_core_rust_shell_integration.fish, or modify par_term_emu_fish_prompt instead.'
      switch "$__par_term_emu_in_prompt"
        case 1
          eval $copy '$argv'
        case '*'
          set -l code $status
          set -g __par_term_emu_in_prompt 1
          # Nothing ahead of the user's prompt: it would replace $pipestatus
          set -l out (eval $copy '$argv')
          set -e __par_term_emu_in_prompt
          # fish 3.1 and older run no fish_postexec after a Ctrl-C that ends the
          # job: a prompt that fish draws ends the command then. To the
          # terminal, not into the prompt text, which fish can draw again.
          # (fish before 2.5 needs the dashes)
          if set -q __par_term_emu_ran; and status --is-command-substitution
            set -e __par_term_emu_ran
            set -e __par_term_emu_mode_marked
            par_term_emu_status $code >/dev/tty
          end
          # The mode prompt is drawn first and may have done this already
          if set -q __par_term_emu_mode_marked
            set -e __par_term_emu_mode_marked
          else
            par_term_emu_common_prompt
          end

          # Print the prompt without its trailing newline, as data: prompt text
          # can hold directory names, so no printf format may interpret it
          par_term_emu_print_lines $out

          # Mark end of prompt
          par_term_emu_mark_prompt_end
      end
    end
  end

  # Sourcing config.fish again, or a new prompt function, replaces a wrapper:
  # one that did not run for the last prompt is put back. This event comes once
  # for each new prompt, before it is drawn.
  function par_term_emu_check_wrappers --on-event fish_prompt
    if set -q __par_term_emu_drawn
      set -q __par_term_emu_saw_common; or par_term_emu_wrap_mode_prompt
      set -q __par_term_emu_saw_end; or par_term_emu_wrap_prompt
    end
    set -g __par_term_emu_drawn 1
    set -e __par_term_emu_saw_common
    set -e __par_term_emu_saw_end
    set -e __par_term_emu_mode_marked
    set -e __par_term_emu_in_prompt
    set -e __par_term_emu_in_mode_prompt
  end

  par_term_emu_wrap_mode_prompt
  par_term_emu_wrap_prompt

  # Send initial state
  par_term_emu_write_remotehost_currentdir_uservars

  # Identify shell integration version
  printf "\033]1337;ShellIntegrationVersion=1;shell=fish\007"
end
