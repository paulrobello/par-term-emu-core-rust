//! Terminal compliance testing
//!
//! Provides types and Terminal implementation for VT sequence compliance testing.

use crate::terminal::Terminal;

/// VT sequence support level
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ComplianceLevel {
    /// VT52
    VT52,
    /// VT100
    VT100,
    /// VT220
    VT220,
    /// VT320
    VT320,
    /// VT420
    VT420,
    /// VT520
    VT520,
    /// xterm
    XTerm,
}

/// Compliance test result
#[derive(Debug, Clone)]
pub struct ComplianceTest {
    /// Test name
    pub name: String,
    /// Test category
    pub category: String,
    /// Whether test passed
    pub passed: bool,
    /// Expected result
    pub expected: String,
    /// Actual result
    pub actual: String,
    /// Notes or error message
    pub notes: Option<String>,
}

/// Compliance report
#[derive(Debug, Clone)]
pub struct ComplianceReport {
    /// Terminal name/version
    pub terminal_info: String,
    /// Compliance level tested
    pub level: ComplianceLevel,
    /// All test results
    pub tests: Vec<ComplianceTest>,
    /// Number of passed tests
    pub passed: usize,
    /// Number of failed tests
    pub failed: usize,
    /// Overall compliance percentage
    pub compliance_percent: f64,
}

/// What a check reads back after sending its sequences.
enum Probe {
    /// The replies the terminal sends.
    Reply,
    /// The text of the first screen row, trailing blanks removed.
    Row,
    /// The window title.
    Title,
}

struct Check {
    level: ComplianceLevel,
    name: &'static str,
    category: &'static str,
    send: &'static str,
    probe: Probe,
    expected: &'static str,
}

impl Check {
    fn run(&self) -> ComplianceTest {
        let mut term = Terminal::new(80, 24);
        term.process(self.send.as_bytes());
        let actual = match self.probe {
            Probe::Reply => String::from_utf8_lossy(&term.drain_responses()).into_owned(),
            Probe::Row => term.active_grid().row_text(0).trim_end().to_string(),
            Probe::Title => term.title().to_string(),
        };
        ComplianceTest {
            name: self.name.to_string(),
            category: self.category.to_string(),
            passed: actual == self.expected,
            expected: self.expected.escape_default().to_string(),
            actual: actual.escape_default().to_string(),
            notes: None,
        }
    }
}

macro_rules! check {
    ($level:ident, $category:literal, $name:literal, $send:literal, $probe:ident, $expected:literal) => {
        Check {
            level: ComplianceLevel::$level,
            name: $name,
            category: $category,
            send: $send,
            probe: Probe::$probe,
            expected: $expected,
        }
    };
}

const CHECKS: &[Check] = &[
    check!(
        VT52,
        "Cursor",
        "Direct cursor address",
        "\x1b[?2l\x1bY !x",
        Row,
        " x"
    ),
    check!(
        VT100,
        "Cursor",
        "Cursor Position",
        "\x1b[5;10H\x1b[6n",
        Reply,
        "\x1b[5;10R"
    ),
    check!(
        VT100,
        "Erase",
        "Erase in line",
        "abcdef\x1b[1;4H\x1b[K",
        Row,
        "abc"
    ),
    check!(
        VT100,
        "Margins",
        "Scroll region",
        "\x1b[2;4r\x1b[4;1H\n\x1b[6n",
        Reply,
        "\x1b[4;1R"
    ),
    check!(
        VT220,
        "Editing",
        "Insert characters",
        "abc\r\x1b[2@",
        Row,
        "  abc"
    ),
    check!(
        VT220,
        "Erase",
        "Erase characters",
        "abcdef\r\x1b[2X",
        Row,
        "  cdef"
    ),
    check!(
        VT320,
        "Report",
        "Request scroll region",
        "\x1b[2;4r\x1bP$qr\x1b\\",
        Reply,
        "\x1bP1$r2;4r\x1b\\"
    ),
    check!(
        VT420,
        "Rectangle",
        "Fill rectangle",
        "\x1b[88;1;1;1;3$x",
        Row,
        "XXX"
    ),
    check!(
        VT420,
        "Margins",
        "Return to left margin",
        "\x1b[?69h\x1b[3;6s\x1b[1;5H\rX",
        Row,
        "  X"
    ),
    check!(
        VT520,
        "Report",
        "Request cursor style",
        "\x1b[4 q\x1bP$q q\x1b\\",
        Reply,
        "\x1bP1$r4 q\x1b\\"
    ),
    check!(
        XTerm,
        "OSC",
        "Window title",
        "\x1b]2;probe\x07",
        Title,
        "probe"
    ),
    check!(
        XTerm,
        "Screen",
        "Alternate screen",
        "main\x1b[?1049halt\x1b[?1049l",
        Row,
        "main"
    ),
];

impl Terminal {
    // === Feature 29: Terminal Compliance Testing ===

    /// Run compliance tests for a specific VT level
    ///
    /// Each check sends its sequences to a new 80x24 terminal, so this one is
    /// not changed. A level runs its own checks and those of the levels below
    /// it (VT52 mode only at the VT52 level). The set is a smoke test of
    /// representative sequences, not a full conformance suite.
    pub fn test_compliance(&mut self, level: ComplianceLevel) -> ComplianceReport {
        let tests: Vec<ComplianceTest> = CHECKS
            .iter()
            .filter(|check| {
                if check.level == ComplianceLevel::VT52 {
                    level == ComplianceLevel::VT52
                } else {
                    check.level <= level
                }
            })
            .map(Check::run)
            .collect();

        let passed = tests.iter().filter(|t| t.passed).count();
        let failed = tests.len() - passed;
        let compliance_percent = if tests.is_empty() {
            0.0
        } else {
            (passed as f64 / tests.len() as f64) * 100.0
        };

        ComplianceReport {
            terminal_info: "par-term-emu-core-rust".to_string(),
            level,
            tests,
            passed,
            failed,
            compliance_percent,
        }
    }

    /// Format a compliance report as a human-readable string
    pub fn format_compliance_report(report: &ComplianceReport) -> String {
        let mut output = format!(
            "Compliance Report for {}
",
            report.terminal_info
        );
        output.push_str(&format!(
            "Level: {:?}
",
            report.level
        ));
        output.push_str(&format!(
            "Score: {:.1}% ({} passed, {} failed)
",
            report.compliance_percent, report.passed, report.failed
        ));
        output.push_str(
            "
Results:
",
        );

        for test in &report.tests {
            let status = if test.passed { "PASS" } else { "FAIL" };
            output.push_str(&format!(
                "[{}] {}: {}
",
                status, test.category, test.name
            ));
        }

        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::Terminal;

    #[test]
    fn test_compliance_reports_each_check() {
        let mut term = Terminal::new(80, 24);
        let report = term.test_compliance(ComplianceLevel::VT100);

        assert_eq!(report.terminal_info, "par-term-emu-core-rust");
        assert_eq!(report.level, ComplianceLevel::VT100);
        assert!(!report.tests.is_empty());
        assert_eq!(report.passed + report.failed, report.tests.len());
        for test in &report.tests {
            assert!(
                test.passed,
                "{}: {} != {}",
                test.name, test.actual, test.expected
            );
        }
    }

    #[test]
    fn test_compliance_runs_for_every_level() {
        let mut term = Terminal::new(80, 24);
        let levels = [
            ComplianceLevel::VT52,
            ComplianceLevel::VT100,
            ComplianceLevel::VT220,
            ComplianceLevel::VT320,
            ComplianceLevel::VT420,
            ComplianceLevel::VT520,
            ComplianceLevel::XTerm,
        ];
        for level in levels {
            let report = term.test_compliance(level);
            assert_eq!(report.level, level);
            assert!(report.compliance_percent >= 0.0 && report.compliance_percent <= 100.0);
        }
    }

    #[test]
    fn format_compliance_report_renders_expected_sections() {
        let mut term = Terminal::new(80, 24);
        let report = term.test_compliance(ComplianceLevel::VT220);
        let text = Terminal::format_compliance_report(&report);

        assert!(text.contains("Compliance Report for par-term-emu-core-rust"));
        assert!(text.contains("Level: VT220"));
        assert!(text.contains("Score:"));
        assert!(text.contains("[PASS]"));
        assert!(text.contains("Cursor Position"));
    }
}
