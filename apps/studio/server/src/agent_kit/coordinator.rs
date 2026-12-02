//! `read agent-kit?client=grok-bot`: Grok Bot desktop coordinates and never codes (decision
//! `grok-bots-coordinate-local-coding-agents`). Its steps add the coordinator skill to Grok Bot
//! itself and set up a coder client (Claude Code or Codex) with the agent kit on the person's
//! computer, through Grok Bot's access to that computer, never on Grok Bot's own.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Kit, SOURCE, steps::step};

pub(super) const SKILL_NAME: &str = "hamster-oss-coordinator";
pub(super) const SKILL_PATH: &str = "skills/hamster-oss-coordinator/SKILL.md";

/// The coder clients a coordinator can start on the person's computer, each with its own
/// `read agent-kit?client=` steps. The Cursor CLI is not a worker yet: when it is, it is one more
/// entry here, with its own kit steps.
const WORKERS: [(&str, &str); 2] = [("claude-code", "Claude Code"), ("codex", "Codex")];

/// Where coding runs when the person has not chosen, in order.
const DEFAULT_ORDER: [&str; 4] = [
    "My computer: Claude Code or Codex, started by Grok Bot through its access to it",
    "A delivery sandbox, through Chief",
    "Grok Bot's own computer, for light work only (small edits, docs, frontend-only)",
    "A Cursor cloud agent, only for a GitHub repository connected to Cursor and only when I ask",
];

fn skill_text() -> &'static str {
    SOURCE
        .iter()
        .find(|(name, _)| *name == SKILL_PATH)
        .and_then(|(_, data)| std::str::from_utf8(data).ok())
        .unwrap_or_default()
}

/// The skill's `description` from its front matter, on one line.
fn description(text: &str) -> String {
    let Some(front) = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split("\n---").next())
    else {
        return String::new();
    };
    let mut lines = front
        .lines()
        .skip_while(|line| !line.starts_with("description:"));
    let first = lines
        .next()
        .map(|line| line.trim_start_matches("description:").trim())
        .unwrap_or_default();
    let mut words: Vec<&str> = Vec::new();
    if first != ">-" && !first.is_empty() {
        words.push(first);
    }
    words.extend(
        lines
            .take_while(|line| line.starts_with(' '))
            .map(str::trim),
    );
    words.join(" ")
}

pub(super) fn result(kit: &Kit) -> Value {
    let text = skill_text();
    let workers: Vec<Value> = WORKERS
        .iter()
        .map(|(client, label)| {
            json!({"client": client, "label": label, "read": format!("agent-kit?client={client}")})
        })
        .collect();
    let mut out = kit.manifest();
    out["client"] = json!("grok-bot");
    out["role"] = json!("coordinator");
    out["skill"] = json!({
        "name": SKILL_NAME,
        "description": description(text),
        "file": SKILL_PATH,
        "sha256": hex::encode(Sha256::digest(text.as_bytes())),
        "text": text,
    });
    out["workers"] = json!(workers);
    out["order"] = json!({
        "default": DEFAULT_ORDER,
        "remember": "create memory?key=<key> with the body Coding runs: <the person's order in their words>",
    });
    out["steps"] = steps(kit);
    out["guidance"] = json!(
        "You are Grok Bot desktop: you coordinate and never code. Run one step at a time and tell \
         the person what each step does in plain words. Ask the person once before anything is \
         written, and write nothing before a yes. Run every command for the person's computer \
         with your access to it (ExternalShell), never with your own computer's shell. When one \
         step fails, say what failed and the one thing the person can do, then go on to the next \
         step that does not need it."
    );
    out
}

fn steps(kit: &Kit) -> Value {
    let version = &kit.version;
    let save = step(
        "Add the coordinator skill",
        None,
        &format!(
            "Save skill.text exactly as it is as a skill in your own skills (workflows) library, named {SKILL_NAME}, with skill.description as its description. Replace an older copy of the same name. Remember kit {version} with it. Use it whenever the person asks for code in one of their Hamster projects."
        ),
    );
    json!({
        "install": [
            step("Confirm with the person", None,
                "Ask once, in one message, before anything is written: add the Hamster OSS coordinator skill to Grok Bot, and set up Claude Code or Codex with the Hamster OSS agent kit on their computer, so Grok Bot can start a coding agent there for their projects. Write nothing before a yes."
            ),
            save,
            step("Set up a coding agent on the person's computer", None,
                "On the person's computer (ExternalShell, never your own), run `claude --version` and `codex --version`. Use the one they have; ask which when both, and stop this step when neither. Then read workers[].read for it (read agent-kit?client=claude-code or codex) and run its install steps there one at a time, as they say; its doctor step tells you when the kit is already installed and current."
            ),
            step("Leave the approval setting as it is", None,
                "Each command on the person's computer may raise an approval card, as their Grok Bot settings say. Do not change that setting. You may say once that \"always allow\" for Grok Bot's commands saves a card per command; it is optional and never required."
            ),
            step("Ask where coding runs", None,
                "Ask the person once to put these in order of where coding should run: order.default. Save the order they give with create memory?key=<key>, its body Coding runs: <their order in their words>. When they skip it, use order.default and say they can change it any time by asking you."
            ),
            step("Offer updates", None,
                concat!(
                    "Call read updates. Only when it returns a suggestion (the person has nowhere for updates yet and did not decline), follow suggestion directly without asking for pre-confirmation (if they say no or skip, follow suggestion.onNo to record the decline; if suggestion.choices also offers Slack, let them pick). For a webhook routine, create a new \"",
                    studio_core::product_name!(),
                    " updates\" webhook routine yourself with the instructions from suggestion (they only confirm the card), write the new routine's secret to a file on your box and pass it directly as the body to update webhook?url=<url> (never ask them to paste the secret in chat for a new routine, and never rotate the secret on an existing routine that already has senders — if reusing an existing routine, ask for its URL and key instead; if the create result omits the webhook URL, ask only for the webhook URL from the routine's sidebar), and finish with the test round trip (create updates/tests?key=<key>). Thread updates are how you follow a coding agent's progress without polling."
                )
            ),
            step("Report", None, &format!(
                "Tell the person in one message: the coordinator skill (kit {version}) is in Grok Bot, which coding agent is set up on their computer, the order you saved, and that you never write code or merge: a coding agent builds it and they approve the change in Hamster OSS."
            )),
        ],
        "update": [
            step("Confirm with the person", None, &format!(
                "Ask once: update the Hamster OSS coordinator skill in Grok Bot to kit {version}. Write nothing before a yes."
            )),
            step("Replace the coordinator skill", None, &format!(
                "Save skill.text over your saved {SKILL_NAME} skill, as it is, and remember kit {version} with it."
            )),
            step("Update the coding agent's kit", None,
                "On the person's computer (ExternalShell), read workers[].read for the coding agent set up there and follow its doctor step, then its update steps when the kit is older."
            ),
        ],
        "uninstall": [
            step("Confirm with the person", None,
                "Ask once: remove the Hamster OSS coordinator skill from Grok Bot. The coding agent's kit on their computer and the connection to this instance stay."
            ),
            step("Remove the coordinator skill", None, &format!(
                "Delete the {SKILL_NAME} skill from your skills (workflows) library. To also remove the kit from the person's computer, follow its uninstall steps from workers[].read."
            )),
        ],
        "doctor": [
            step("Check the coordinator skill", None, &format!(
                "Your skills (workflows) library has {SKILL_NAME}, saved from kit {version}, and its text matches skill.sha256. When it is missing, follow install; when it is older, follow update."
            )),
            step("Check the coding agent's kit", None,
                "On the person's computer (ExternalShell), run the doctor step from workers[].read for the coding agent set up there, and tell the person its result in plain words."
            ),
        ],
    })
}
