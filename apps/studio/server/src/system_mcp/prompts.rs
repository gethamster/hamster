//! MCP prompts: named walkthroughs a person runs from their client (for example
//! `/mcp__<server>__setup` in Claude Code, where `<server>` is the name the person gave this connection). They only point the agent at `read /`, whose
//! `## Connections for coding work` section and `nextStep` already adapt to the person's role, so
//! the prompt cannot drift from the instance's own guidance.
use rmcp::{
    ErrorData,
    model::{GetPromptResult, Prompt, PromptMessage, Role},
};

pub const SETUP: &str = "setup";
pub const AGENT_KIT: &str = "agent-kit";

const SETUP_TEXT: &str = concat!(
    "Set up this ",
    studio_core::product_name!(),
    " instance for me, one step at a time. Call read with path / and follow its rules; while it includes ## Connections for coding work, do what its nextStep says, then read again after each step I finish. Stop when read source says setup is finished, then help me with what I asked for."
);

const AGENT_KIT_TEXT: &str = "Set up the Hamster OSS agent kit on this computer: call read with path agent-kit?client=<your client: claude-code, codex, cursor, antigravity, capy or omp, or grok-bot when you are Grok Bot desktop> and follow its steps, one at a time. Ask me once before anything is written. If I already have the kit, follow its update or doctor steps instead.";

/// `prompts/list`.
pub fn list() -> Vec<Prompt> {
    vec![
        Prompt::new(
            SETUP,
            Some("Set up this instance for you: GitHub and repositories for an admin of this instance, and optionally your own coding subscription, guided by read /."),
            None,
        )
        .with_title("Set up this instance"),
        Prompt::new(
            AGENT_KIT,
            Some("Set up Claude Code or Codex on your computer to work with this instance: the hamster-oss skill and session hooks, guided by read agent-kit."),
            None,
        )
        .with_title("Set up the agent kit"),
    ]
}

/// `prompts/get`.
pub fn get(name: &str) -> Result<GetPromptResult, ErrorData> {
    match name {
        SETUP => Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, SETUP_TEXT)])
                .with_description("Set up this instance, guided by read /."),
        ),
        AGENT_KIT => Ok(GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            AGENT_KIT_TEXT,
        )])
        .with_description("Set up the agent kit, guided by read agent-kit.")),
        other => Err(ErrorData::invalid_params(
            format!("Unknown prompt {other}. The prompts are: {SETUP}, {AGENT_KIT}."),
            None,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_points_at_read_root_and_is_listed() {
        assert_eq!(list()[0].name, SETUP);
        let prompt = get(SETUP).expect("setup");
        let text = serde_json::to_value(&prompt.messages[0]).expect("message")["content"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(
            text.contains("read with path /") && text.contains("## Connections for coding work"),
            "{text}"
        );
        // The heading it names is the one read / really shows.
        assert!(super::super::tools::ONTOLOGY.contains("## Connections for coding work"));
        assert!(get("other").is_err());
    }

    #[test]
    fn agent_kit_points_at_read_agent_kit_and_is_listed() {
        assert_eq!(list()[1].name, AGENT_KIT);
        let prompt = get(AGENT_KIT).expect("agent-kit");
        let text = serde_json::to_value(&prompt.messages[0]).expect("message")["content"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(text.contains("path agent-kit?client="), "{text}");
        assert!(super::super::tools::ONTOLOGY.contains("## agent-kit"));
    }
}
