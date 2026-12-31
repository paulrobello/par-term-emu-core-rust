# par-term-emu Shell Integration

Shell integration provides enhanced terminal features by embedding semantic markers in your shell's prompt and command output. This allows the terminal emulator to understand the structure of your shell session.

## Features

- **Prompt Navigation**: Jump between command prompts with keyboard shortcuts
- **Command Status Tracking**: Visual indicators for successful/failed commands
- **Working Directory Tracking**: Terminal knows current directory for tab titles, new tabs, etc.
- **Smart Selection**: Double-click to select a command, triple-click for output
- **Command Duration**: Measure and display how long commands take to execute
- **Custom Variables**: Set user-defined variables accessible to the terminal

## Quick Start

### Automatic Installation

Run the installer to automatically detect and configure your shell:

```bash
cd shell_integration
./install.sh
```

### Manual Installation

#### Bash

Add to `~/.bashrc`. A login shell reads `~/.bash_profile`, `~/.bash_login` or
`~/.profile` instead: add it there too if that file does not read `~/.bashrc`.
(`~/.profile` is also read by `sh`, which has no `source`: the installer uses
`.` behind a `${BASH_VERSION-}` test there.)

```bash
if [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/par-term-emu-core-rust/shell_integration.bash" ]; then
  source "${XDG_CONFIG_HOME:-$HOME/.config}/par-term-emu-core-rust/shell_integration.bash"
fi
```

Then copy the integration script into the XDG config directory:

```bash
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/par-term-emu-core-rust"
mkdir -p "$CONFIG_DIR"
cp par_term_emu_core_rust_shell_integration.bash "$CONFIG_DIR/shell_integration.bash"
source "$CONFIG_DIR/shell_integration.bash"
```

#### Zsh

Add to `~/.zshrc`:

```zsh
if [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/par-term-emu-core-rust/shell_integration.zsh" ]; then
  source "${XDG_CONFIG_HOME:-$HOME/.config}/par-term-emu-core-rust/shell_integration.zsh"
fi
```

Then copy the integration script:

```bash
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/par-term-emu-core-rust"
mkdir -p "$CONFIG_DIR"
cp par_term_emu_core_rust_shell_integration.zsh "$CONFIG_DIR/shell_integration.zsh"
source "$CONFIG_DIR/shell_integration.zsh"
```

#### Fish

Add to `~/.config/fish/config.fish`:

```fish
set -l __par_term_emu_config_dir (begin
    if set -q XDG_CONFIG_HOME
        echo $XDG_CONFIG_HOME
    else
        echo $HOME/.config
    end
end)/par-term-emu-core-rust
if test -f "$__par_term_emu_config_dir/shell_integration.fish"
  source "$__par_term_emu_config_dir/shell_integration.fish"
end
```

Then copy the integration script:

```fish
if set -q XDG_CONFIG_HOME
    set CONFIG_DIR $XDG_CONFIG_HOME/par-term-emu-core-rust
else
    set CONFIG_DIR $HOME/.config/par-term-emu-core-rust
end
mkdir -p "$CONFIG_DIR"
cp par_term_emu_core_rust_shell_integration.fish "$CONFIG_DIR/shell_integration.fish"
source "$CONFIG_DIR/shell_integration.fish"
```

## Advanced Usage

### Custom User Variables

You can define custom variables that the terminal can access. This is useful for displaying information in status bars, badges, or custom prompt decorations.

#### Bash/Zsh

Define a `par_term_emu_print_user_vars` function:

```bash
# Add to your .bashrc or .zshrc
par_term_emu_print_user_vars() {
  # Set git branch
  local git_branch=$(git branch --show-current 2>/dev/null)
  if [ -n "$git_branch" ]; then
    par_term_emu_set_user_var "git_branch" "$git_branch"
  fi

  # Set kubernetes context
  local k8s_context=$(kubectl config current-context 2>/dev/null)
  if [ -n "$k8s_context" ]; then
    par_term_emu_set_user_var "k8s_context" "$k8s_context"
  fi

  # Set Python virtual environment
  if [ -n "$VIRTUAL_ENV" ]; then
    par_term_emu_set_user_var "venv" "$(basename $VIRTUAL_ENV)"
  fi
}
```

#### Fish

```fish
# Add to your config.fish
function par_term_emu_print_user_vars
  # Set git branch
  set -l git_branch (git branch --show-current 2>/dev/null)
  if test -n "$git_branch"
    par_term_emu_set_user_var git_branch $git_branch
  end

  # Set kubernetes context
  set -l k8s_context (kubectl config current-context 2>/dev/null)
  if test -n "$k8s_context"
    par_term_emu_set_user_var k8s_context $k8s_context
  end

  # Set Python virtual environment
  if set -q VIRTUAL_ENV
    par_term_emu_set_user_var venv (basename $VIRTUAL_ENV)
  end
end
```

### Dynamic PS1 Generation (Bash)

For complex prompts that need to be generated dynamically. `$?` holds the status
of the last command:

```bash
par_term_emu_generate_ps1() {
  # Your custom PS1 generation logic
  PS1='\u@\h:\w$ '
}
```

### Pipeline Status in Bash

Read `BP_PIPESTATUS` in `PROMPT_COMMAND` entries and `precmd` hooks to get every
status of the last pipeline. On Bash 5.1 and later `PIPESTATUS` is right too.
Older versions run `PROMPT_COMMAND` as one string, where `PIPESTATUS` holds the
status of the integration's own command. Bash 3.2 keeps only the last status in
both.

### Embedding Markers in Custom Prompts

If you have a custom prompt theme that doesn't work well with automatic injection, you can manually embed the markers:

#### Bash

```bash
# In your PS1:
PS1='\[$(par_term_emu_prompt_mark)\]\u@\h:\w\[$(par_term_emu_prompt_suffix)\]$ '
```

#### Zsh

```zsh
# After the source line:
setopt promptsubst
PS1='%{$(par_term_emu_prompt_mark)%}%n@%m:%~%{$(par_term_emu_prompt_end)%}$ '
```

#### Fish

```fish
# In your fish_prompt function:
function fish_prompt
    par_term_emu_prompt_mark
    echo -n (whoami)@(hostname):
    echo -n (prompt_pwd)
    par_term_emu_prompt_end
    echo -n '$ '
end
```

## Technical Details

### OSC 133 Protocol

Shell integration uses the OSC (Operating System Command) 133 protocol, which is a de facto standard also used by iTerm2, VSCode terminal, and others.

The protocol defines these semantic markers:

- `OSC 133 ; A ST` - **Prompt Start**: Marks the beginning of the prompt
- `OSC 133 ; B ST` - **Prompt End / Command Start**: Marks where user input begins
- `OSC 133 ; C ST` - **Command Executed**: Marks when command execution starts
- `OSC 133 ; D ; [exit_code] ST` - **Command Finished**: Marks command completion with exit code

Where `OSC` is `\033]` (or `\x1b]`) and `ST` is `\007` (or `\x1b\\`).

### Additional Sequences

- `OSC 7 ; file://host/path ST` - Sets current working directory
- `OSC 1337 ; SetUserVar=key=value ST` - Sets custom user variable (value is base64 encoded)
- `OSC 1337 ; ShellIntegrationVersion=N;shell=name ST` - Reports integration version

### Session Flow

Here's what happens during a typical shell session with integration:

```
[Prompt Start - OSC 133;A]
user@host:~/project$
[Prompt End - OSC 133;B]
ls -la
[Command Executed - OSC 133;C]
total 48
drwxr-xr-x  5 user user 4096 Nov 13 10:00 .
drwxr-xr-x 10 user user 4096 Nov 13 09:00 ..
-rw-r--r--  1 user user  123 Nov 13 10:00 file.txt
[Command Finished with code 0 - OSC 133;D;0]
[Directory update - OSC 7;file://hostname/home/user/project]
```

## Compatibility

### Shell Compatibility

- **Bash**: 3.2+ (tested on 4.0+, 5.0+)
- **Zsh**: 5.0+ (uses native precmd/preexec)
- **Fish**: 2.3+ (uses event system). Fish 4 and newer sends the `A`, `C` and `D`
  marks itself, and fish 4.3 and newer sends `B` too. On 4.0 to 4.2 the script
  adds `B`, the directory and the user variables; from 4.3 on, only the directory
  and the user variables.

### Terminal Compatibility

Shell integration scripts work with:
- **par-term-emu** (this terminal emulator)
- **iTerm2** (macOS)
- **VSCode** integrated terminal
- **WezTerm**
- Any terminal that supports OSC 133 protocol

### tmux/screen

By default, shell integration is disabled inside tmux or screen sessions (`TERM` starting with `screen` or `tmux`) to avoid conflicts. To enable it there:

```bash
export ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX=1
```

In bash the integration removes the export attribute from `PROMPT_COMMAND` and
`PS0`, which hold the names of its functions. A nested shell (tmux, `screen`,
`bash --norc`) therefore does not inherit your own `PROMPT_COMMAND` or `PS0` text
and takes it from its startup files.

## Troubleshooting

### Integration not working

1. **Check if sourced**: Run `type par_term_emu_prompt_mark` - should output a function definition
2. **Check the marked prompt**: The output should contain `]133;A` and `]133;B`
   (in fish, the function text should name `par_term_emu_fish_prompt`):
   - bash: `printf '%q\n' "$PAR_TERM_EMU_PREV_PS1"`
   - zsh: `print -r -- ${(V)PAR_TERM_EMU_DECORATED_PS1}`
   - fish: `functions fish_prompt`

   `$PS1` itself shows only your own prompt while a command runs, so
   `echo "$PS1"` shows no marks on a working setup.
3. **Check terminal**: Verify your terminal emulator supports OSC 133

### Prompt looks wrong

If your prompt appears corrupted:

1. **Incompatible prompt theme**: Some themes don't work with automatic PS1 modification
2. **Solution**: Manually embed markers (see "Embedding Markers in Custom Prompts" above)

### bash-preexec conflicts

If you already use bash-preexec or have custom DEBUG traps:

1. Source shell integration **after** other prompt customizations. In zsh, and
   in bash beside bash-preexec, a `precmd` hook added later that sets `PS1`
   leaves the first prompt unmarked.
2. Other scripts that mark `PS1` (WezTerm's, iTerm2's, VS Code's) can be
   sourced before or after this one. The integration takes its marks off `PS1`
   ahead of the other hooks. A hook that is later put at the front of
   `preexec_functions` or `precmd_functions` still sees them, and the prompt can
   then grow.
3. Add to `precmd_functions` or `preexec_functions` arrays instead of overwriting
4. In bash, your `DEBUG` trap does not run for the script's own commands, the
   last `PROMPT_COMMAND` entry included, so a trap that waits for that entry to
   find the prompt does not see it. liquidprompt is handled.

### Performance issues

If shell integration causes slowdown:

1. **Optimize user vars**: Avoid expensive commands in `par_term_emu_print_user_vars`
2. **Cache values**: Only update user vars when needed (e.g., on directory change)
3. **Host name**: Off macOS it is looked up once, when the shell starts, so a
   slow lookup delays the start only and a renamed host shows in a new shell.
   Set `par_term_emu_hostname` before the script is sourced to skip the lookup.
   macOS asks at each prompt, because its name can change and the call is fast.

## Uninstallation

Run the installer with the `--uninstall` flag:

```bash
./install.sh --uninstall
```

This removes the integration scripts but leaves source lines in your RC files. Remove those manually:

Remove the block that starts with `# par-term-emu-core-rust shell integration`
from `~/.bashrc` (and `~/.bash_profile`, `~/.bash_login` or `~/.profile`), `~/.zshrc` or
`${XDG_CONFIG_HOME:-~/.config}/fish/config.fish`.

## Examples

See `../examples/shell_integration.py` for a demonstration of how the terminal emulator processes these markers.

## References

- [OSC 133 Protocol Specification](https://gitlab.freedesktop.org/Per_Bothner/specifications/blob/master/proposals/semantic-prompts.md)
- [iTerm2 Shell Integration](https://iterm2.com/documentation-shell-integration.html)
- [bash-preexec](https://github.com/rcaloras/bash-preexec)
- [Fish Event System](https://fishshell.com/docs/current/cmds/emit.html)

## License

The shell integration scripts and the installer are licensed under
GPL-2.0-or-later (the text is in [LICENSE](LICENSE)), because they derive from
iTerm2's shell integration. The bash script also contains code from
[bash-preexec](https://github.com/rcaloras/bash-preexec) (MIT, Copyright (c) 2017
Ryan Caloras and contributors). The rest of the par-term-emu-core-rust project is
licensed under MIT.
