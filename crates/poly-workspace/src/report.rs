//! The whole-project phase as a serializable report: the one type the CLI's `json` / `toon`
//! document and the MCP server's `workspace` result share.

use poly_frontend_api::dto::{WorkspaceReport, WorkspaceToolReport};

use crate::lint::{UNTRUSTED_SKIP, WorkspaceLintOutcome, WorkspaceToolResult};

/// The most bytes of one tool's captured output a report carries. A longer output is cut at a
/// character boundary and ends in a marker naming how much was dropped. The human renderer
/// applies no cap; a machine document is read whole, so it is bounded.
pub const WORKSPACE_OUTPUT_CAP: usize = 64 * 1024;

impl WorkspaceLintOutcome {
    /// This outcome as a [`WorkspaceReport`]: output lossily decoded, ANSI codes stripped and
    /// capped at [`WORKSPACE_OUTPUT_CAP`]. `fix` records whether the tools ran in fix mode. The
    /// `notes` are left empty for the caller to fill.
    #[must_use]
    pub fn to_report(&self, fix: bool) -> WorkspaceReport {
        WorkspaceReport {
            passed: self.passed,
            fixed: fix,
            tools: self.tools.iter().map(tool_report).collect(),
            untrusted: self.untrusted.then(|| UNTRUSTED_SKIP.to_owned()),
            notes: Vec::new(),
        }
    }

    /// The report a document carries: `None` when the phase did not run (no tools, not withheld).
    #[must_use]
    pub fn document_report(&self, fix: bool) -> Option<WorkspaceReport> {
        (self.untrusted || !self.tools.is_empty()).then(|| self.to_report(fix))
    }
}

fn tool_report(tool: &WorkspaceToolResult) -> WorkspaceToolReport {
    let decoded = String::from_utf8_lossy(&tool.output);
    WorkspaceToolReport {
        id: tool.id.clone(),
        failed: tool.failed,
        cached: tool.cached,
        output: cap(console::strip_ansi_codes(&decoded).into_owned()),
        reason: tool.reason.clone(),
    }
}

fn cap(mut text: String) -> String {
    if text.len() <= WORKSPACE_OUTPUT_CAP {
        return text;
    }
    let mut end = WORKSPACE_OUTPUT_CAP;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let omitted = text.len() - end;
    text.truncate(end);
    text.push_str(&format!("\n[output truncated: {omitted} bytes omitted]"));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(output: &[u8], failed: bool, reason: Option<&str>) -> WorkspaceToolResult {
        WorkspaceToolResult {
            id: "cargo-clippy".to_owned(),
            failed,
            cached: false,
            output: output.to_vec(),
            reason: reason.map(str::to_owned),
        }
    }

    fn outcome(tools: Vec<WorkspaceToolResult>, untrusted: bool) -> WorkspaceLintOutcome {
        WorkspaceLintOutcome {
            passed: tools.iter().all(|t| !t.failed),
            tools,
            untrusted,
        }
    }

    #[test]
    fn output_is_ansi_free_and_lossily_decoded() {
        let report = outcome(vec![tool(b"\x1b[31merror\x1b[0m \xff", true, Some("exit 1"))], false).to_report(false);
        assert_eq!(report.tools[0].output, "error \u{fffd}");
        assert_eq!(report.tools[0].reason.as_deref(), Some("exit 1"));
        assert!(!report.passed);
    }

    #[test]
    fn long_output_is_cut_at_a_char_boundary_with_a_marker() {
        let long = "é".repeat(WORKSPACE_OUTPUT_CAP);
        let capped = cap(long);
        let kept = capped.split("\n[output truncated").next().unwrap();
        assert!(kept.len() <= WORKSPACE_OUTPUT_CAP);
        assert!(capped.ends_with(&" bytes omitted]"));
        assert!(capped.contains(&format!("{} bytes omitted", WORKSPACE_OUTPUT_CAP * 2 - kept.len())));
    }

    #[test]
    fn output_at_the_cap_is_unchanged() {
        let text = "a".repeat(WORKSPACE_OUTPUT_CAP);
        assert_eq!(cap(text.clone()), text);
    }

    #[test]
    fn a_phase_that_did_not_run_has_no_document_report() {
        assert!(outcome(Vec::new(), false).document_report(false).is_none());
    }

    #[test]
    fn a_withheld_phase_is_reported_untrusted_with_no_tools() {
        let report = outcome(Vec::new(), true)
            .document_report(false)
            .expect("withheld phase is recorded");
        assert_eq!(report.untrusted.as_deref(), Some(UNTRUSTED_SKIP));
        assert!(report.tools.is_empty());
    }

    #[test]
    fn a_ran_phase_is_reported_with_the_fix_flag() {
        let report = outcome(vec![tool(b"", false, None)], false)
            .document_report(true)
            .unwrap();
        assert!(report.fixed && report.passed && report.untrusted.is_none());
    }
}
