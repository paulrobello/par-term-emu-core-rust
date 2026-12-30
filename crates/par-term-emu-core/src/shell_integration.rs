/// Shell integration markers (OSC 133)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellIntegrationMarker {
    /// Start of prompt (A)
    PromptStart,
    /// Start of command input (B)
    CommandStart,
    /// Start of command output (C)
    CommandExecuted,
    /// End of command output, with exit code (D)
    CommandFinished,
}

/// cap: Bytes of the command text kept for shell integration marks and zones.
const MAX_COMMAND_BYTES: usize = 4096;

/// Cut a command text to [`MAX_COMMAND_BYTES`] at a character boundary.
pub(crate) fn cut_command(command: &mut String) {
    if command.len() > MAX_COMMAND_BYTES {
        command.truncate(command.floor_char_boundary(MAX_COMMAND_BYTES));
        command.shrink_to_fit();
    }
}

/// Shell integration state
#[derive(Debug, Clone)]
pub struct ShellIntegration {
    /// Current marker
    current_marker: Option<ShellIntegrationMarker>,
    /// Command that was executed
    current_command: Option<String>,
    /// Whether `current_command` has finished, so later marks must not name
    /// their zones after it
    command_finished: bool,
    /// Exit code of last command
    last_exit_code: Option<i32>,
    /// Current working directory
    cwd: Option<String>,
    /// Hostname from OSC 7 (None if localhost/implicit)
    hostname: Option<String>,
    /// Username from OSC 7 (if provided as user@host)
    username: Option<String>,
}

impl Default for ShellIntegration {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellIntegration {
    /// Create a new shell integration state
    pub fn new() -> Self {
        Self {
            current_marker: None,
            current_command: None,
            command_finished: false,
            last_exit_code: None,
            cwd: None,
            hostname: None,
            username: None,
        }
    }

    /// Set the current marker
    pub fn set_marker(&mut self, marker: ShellIntegrationMarker) {
        self.current_marker = Some(marker);
    }

    /// Get the current marker
    pub fn marker(&self) -> Option<ShellIntegrationMarker> {
        self.current_marker
    }

    /// Set the current command
    pub fn set_command(&mut self, mut command: String) {
        cut_command(&mut command);
        self.current_command = Some(command);
        self.command_finished = false;
    }

    /// Forget the current command
    pub(crate) fn clear_command(&mut self) {
        self.current_command = None;
    }

    pub(crate) fn finish_command(&mut self) {
        self.command_finished = true;
    }

    /// The current command, unless it has already finished
    pub(crate) fn running_command(&self) -> Option<&str> {
        self.command().filter(|_| !self.command_finished)
    }

    /// Get the current command
    pub fn command(&self) -> Option<&str> {
        self.current_command.as_deref()
    }

    /// Set the exit code
    pub fn set_exit_code(&mut self, code: i32) {
        self.last_exit_code = Some(code);
    }

    /// Get the last exit code
    pub fn exit_code(&self) -> Option<i32> {
        self.last_exit_code
    }

    /// Set current working directory
    pub fn set_cwd(&mut self, cwd: String) {
        self.cwd = Some(cwd);
    }

    /// Get current working directory
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// Set hostname from OSC 7
    pub fn set_hostname(&mut self, hostname: Option<String>) {
        self.hostname = hostname;
    }

    /// Get hostname from OSC 7
    /// Returns None if localhost (implicit in file:///path format)
    pub fn hostname(&self) -> Option<&str> {
        self.hostname.as_deref()
    }

    /// Set username from OSC 7
    pub fn set_username(&mut self, username: Option<String>) {
        self.username = username;
    }

    /// Get username from OSC 7
    pub fn username(&self) -> Option<&str> {
        self.username.as_deref()
    }

    /// Check if we're in a prompt
    pub fn in_prompt(&self) -> bool {
        matches!(
            self.current_marker,
            Some(ShellIntegrationMarker::PromptStart)
        )
    }

    /// Check if we're in command input
    pub fn in_command_input(&self) -> bool {
        matches!(
            self.current_marker,
            Some(ShellIntegrationMarker::CommandStart)
        )
    }

    /// Check if we're in command output
    pub fn in_command_output(&self) -> bool {
        matches!(
            self.current_marker,
            Some(ShellIntegrationMarker::CommandExecuted)
        )
    }
}

/// This machine's hostname, or `None` when the OS will not say.
#[cfg(unix)]
pub fn local_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is a live, writable 256-byte buffer and the length
    // passed is its exact size, so gethostname(3) writes only inside it.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    // POSIX leaves a truncated name unterminated; treat that as unknown.
    let end = buf.iter().position(|&b| b == 0)?;
    let name = std::str::from_utf8(&buf[..end]).ok()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// This machine's hostname, or `None` when the OS will not say.
#[cfg(windows)]
pub fn local_hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty())
}

/// This machine's hostname, or `None` when the OS will not say.
#[cfg(not(any(unix, windows)))]
pub fn local_hostname() -> Option<String> {
    None
}

/// Whether an OSC 7 hostname names this machine (SEC-128). `None` is local:
/// the parser folds an empty host and `localhost` into it, and shells
/// commonly emit `file://$HOSTNAME/$path` even locally, so an absent host
/// must not reject every local integration. Any other name must match the
/// local hostname, full or short form, case insensitively; an unknown
/// local name trusts nothing.
///
/// The single locality authority for cwd reporting: the mux daemon uses
/// it for respawn targeting, and both streaming send paths (standalone
/// server and mux mirror) use it to stamp `is_local` on the
/// `CwdChanged`/`Connected` messages a streaming client receives (card
/// 01a1ce6a).
pub fn osc7_host_is_local(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return true;
    };
    let Some(local) = local_hostname() else {
        return false;
    };
    let short = |name: &str| name.split('.').next().unwrap_or(name).to_string();
    host.eq_ignore_ascii_case(&local) || short(host).eq_ignore_ascii_case(&short(&local))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEC-128: an OSC 7 host is local only when it is absent (the parser's
    /// fold of empty/`localhost`) or matches this machine's name, full or
    /// short form, in any case.
    #[test]
    fn osc7_host_is_local_matches_only_this_machine() {
        assert!(osc7_host_is_local(None));
        let local = local_hostname().expect("hostname");
        let short = local.split('.').next().unwrap().to_string();
        assert!(osc7_host_is_local(Some(&local)));
        assert!(osc7_host_is_local(Some(&local.to_uppercase())));
        assert!(osc7_host_is_local(Some(&short)));
        assert!(osc7_host_is_local(Some(&format!(
            "{short}.example.invalid"
        ))));
        assert!(!osc7_host_is_local(Some("remote.invalid")));
        assert!(!osc7_host_is_local(Some(&format!("{short}x"))));
    }

    #[test]
    fn test_shell_integration_markers() {
        let mut si = ShellIntegration::new();

        si.set_marker(ShellIntegrationMarker::PromptStart);
        assert!(si.in_prompt());

        si.set_marker(ShellIntegrationMarker::CommandStart);
        assert!(si.in_command_input());

        si.set_marker(ShellIntegrationMarker::CommandExecuted);
        assert!(si.in_command_output());
    }

    #[test]
    fn test_shell_integration_command() {
        let mut si = ShellIntegration::new();

        si.set_command("ls -la".to_string());
        assert_eq!(si.command(), Some("ls -la"));

        si.set_exit_code(0);
        assert_eq!(si.exit_code(), Some(0));
    }

    #[test]
    fn test_shell_integration_cwd() {
        let mut si = ShellIntegration::new();

        si.set_cwd("/home/user".to_string());
        assert_eq!(si.cwd(), Some("/home/user"));
    }

    #[test]
    fn test_shell_integration_default() {
        let si = ShellIntegration::default();
        assert!(si.marker().is_none());
        assert!(si.command().is_none());
        assert!(si.exit_code().is_none());
        assert!(si.cwd().is_none());
        assert!(si.hostname().is_none());
        assert!(si.username().is_none());
    }

    #[test]
    fn test_shell_integration_marker_transitions() {
        let mut si = ShellIntegration::new();

        si.set_marker(ShellIntegrationMarker::PromptStart);
        assert_eq!(si.marker(), Some(ShellIntegrationMarker::PromptStart));

        si.set_marker(ShellIntegrationMarker::CommandStart);
        assert_eq!(si.marker(), Some(ShellIntegrationMarker::CommandStart));

        si.set_marker(ShellIntegrationMarker::CommandExecuted);
        assert_eq!(si.marker(), Some(ShellIntegrationMarker::CommandExecuted));

        si.set_marker(ShellIntegrationMarker::CommandFinished);
        assert_eq!(si.marker(), Some(ShellIntegrationMarker::CommandFinished));
    }

    #[test]
    fn test_shell_integration_exit_codes() {
        let mut si = ShellIntegration::new();

        si.set_exit_code(0);
        assert_eq!(si.exit_code(), Some(0));

        si.set_exit_code(1);
        assert_eq!(si.exit_code(), Some(1));

        si.set_exit_code(127);
        assert_eq!(si.exit_code(), Some(127));

        si.set_exit_code(-1);
        assert_eq!(si.exit_code(), Some(-1));
    }

    #[test]
    fn test_shell_integration_command_updates() {
        let mut si = ShellIntegration::new();

        si.set_command("echo hello".to_string());
        assert_eq!(si.command(), Some("echo hello"));

        si.set_command("ls -la".to_string());
        assert_eq!(si.command(), Some("ls -la"));
    }

    #[test]
    fn test_shell_integration_cwd_updates() {
        let mut si = ShellIntegration::new();

        si.set_cwd("/home/user".to_string());
        assert_eq!(si.cwd(), Some("/home/user"));

        si.set_cwd("/tmp".to_string());
        assert_eq!(si.cwd(), Some("/tmp"));
    }

    #[test]
    fn test_shell_integration_in_prompt_states() {
        let mut si = ShellIntegration::new();

        assert!(!si.in_prompt());

        si.set_marker(ShellIntegrationMarker::PromptStart);
        assert!(si.in_prompt());

        si.set_marker(ShellIntegrationMarker::CommandStart);
        assert!(!si.in_prompt());
    }

    #[test]
    fn test_shell_integration_in_command_input_states() {
        let mut si = ShellIntegration::new();

        assert!(!si.in_command_input());

        si.set_marker(ShellIntegrationMarker::CommandStart);
        assert!(si.in_command_input());

        si.set_marker(ShellIntegrationMarker::CommandExecuted);
        assert!(!si.in_command_input());
    }

    #[test]
    fn test_shell_integration_in_command_output_states() {
        let mut si = ShellIntegration::new();

        assert!(!si.in_command_output());

        si.set_marker(ShellIntegrationMarker::CommandExecuted);
        assert!(si.in_command_output());

        si.set_marker(ShellIntegrationMarker::CommandFinished);
        assert!(!si.in_command_output());
    }

    #[test]
    fn test_shell_integration_full_workflow() {
        let mut si = ShellIntegration::new();

        // Start prompt
        si.set_marker(ShellIntegrationMarker::PromptStart);
        assert!(si.in_prompt());

        // User starts typing command
        si.set_marker(ShellIntegrationMarker::CommandStart);
        si.set_command("echo hello".to_string());
        assert!(si.in_command_input());
        assert_eq!(si.command(), Some("echo hello"));

        // Command executes
        si.set_marker(ShellIntegrationMarker::CommandExecuted);
        assert!(si.in_command_output());

        // Command finishes
        si.set_marker(ShellIntegrationMarker::CommandFinished);
        si.set_exit_code(0);
        assert!(!si.in_command_output());
        assert_eq!(si.exit_code(), Some(0));
    }

    #[test]
    fn test_shell_integration_empty_command() {
        let mut si = ShellIntegration::new();
        si.set_command("".to_string());
        assert_eq!(si.command(), Some(""));
    }

    #[test]
    fn test_shell_integration_marker_equality() {
        assert_eq!(
            ShellIntegrationMarker::PromptStart,
            ShellIntegrationMarker::PromptStart
        );
        assert_ne!(
            ShellIntegrationMarker::PromptStart,
            ShellIntegrationMarker::CommandStart
        );
    }

    #[test]
    fn test_shell_integration_clone() {
        let mut si = ShellIntegration::new();
        si.set_marker(ShellIntegrationMarker::PromptStart);
        si.set_command("test".to_string());
        si.set_exit_code(0);
        si.set_cwd("/home".to_string());
        si.set_hostname(Some("remote-host".to_string()));
        si.set_username(Some("alice".to_string()));

        let cloned = si.clone();
        assert_eq!(cloned.marker(), si.marker());
        assert_eq!(cloned.command(), si.command());
        assert_eq!(cloned.exit_code(), si.exit_code());
        assert_eq!(cloned.cwd(), si.cwd());
        assert_eq!(cloned.hostname(), si.hostname());
        assert_eq!(cloned.username(), si.username());
    }

    #[test]
    fn test_shell_integration_hostname() {
        let mut si = ShellIntegration::new();

        // Initially None
        assert!(si.hostname().is_none());

        // Set hostname
        si.set_hostname(Some("remote-server".to_string()));
        assert_eq!(si.hostname(), Some("remote-server"));

        // Clear hostname
        si.set_hostname(None);
        assert!(si.hostname().is_none());
    }

    #[test]
    fn test_shell_integration_username() {
        let mut si = ShellIntegration::new();

        assert!(si.username().is_none());

        si.set_username(Some("alice".to_string()));
        assert_eq!(si.username(), Some("alice"));

        si.set_username(None);
        assert!(si.username().is_none());
    }

    #[test]
    fn test_shell_integration_hostname_updates() {
        let mut si = ShellIntegration::new();

        si.set_hostname(Some("server1".to_string()));
        assert_eq!(si.hostname(), Some("server1"));

        si.set_hostname(Some("server2".to_string()));
        assert_eq!(si.hostname(), Some("server2"));

        si.set_hostname(None);
        assert!(si.hostname().is_none());
    }
}
