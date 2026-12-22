//! Named tool sets for a risk profile's `allowed_tools`, as granted by
//! `examples/two-agents.toml`.
//!
//! Reading the web and acting on the owner's behalf are split on purpose.
//! Page text can carry instructions aimed at the model, so an agent that
//! reads pages gets no tool that sends, schedules, writes or runs anything.

/// Looks things up. Safe to expose to untrusted page text.
pub const RESEARCH: &[&str] = &["web_read", "web_search_tool", "memory_recall", "calculator"];

/// Talks to the owner, remembers and schedules. Never reads pages itself; it
/// asks a research agent through `delegate`.
pub const OPERATOR: &[&str] = &[
    "delegate",
    "ask_user",
    "escalate_to_human",
    "memory_recall",
    "memory_store",
    "file_read",
    "cron_add",
    "cron_list",
    "cron_remove",
    "cron_runs",
    "cron_update",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn research_cannot_act() {
        for tool in [
            "browser",
            "shell",
            "file_write",
            "file_edit",
            "http_request",
            "memory_store",
            "cron_add",
            "delegate",
            "send_message_to_peer",
            "ask_user",
        ] {
            assert!(
                !RESEARCH.contains(&tool),
                "{tool} must stay out of RESEARCH"
            );
        }
    }

    #[test]
    fn operator_does_not_read_pages_or_run_commands() {
        for tool in [
            "web_read",
            "web_fetch",
            "browser",
            "text_browser",
            "web_search_tool",
            "shell",
        ] {
            assert!(
                !OPERATOR.contains(&tool),
                "{tool} must stay out of OPERATOR"
            );
        }
    }
}
