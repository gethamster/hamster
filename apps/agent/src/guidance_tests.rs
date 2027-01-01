//! Checks the instruction exports that the native runtime actually receives.
use adam::{LinkedManifest, LinkedNode, LinkedResource};

/// Every runtime manifest this binary can start: the main (Discovery) agent and the delivery minion.
fn runtime_manifests() -> [(&'static str, &'static LinkedManifest); 2] {
    [
        ("main", &super::ADAM_MANIFEST),
        ("delivery", &super::delivery_runtime::ADAM_MANIFEST),
    ]
}

fn source(path: &str) -> String {
    std::fs::read_to_string(format!("{}/{path}", env!("CARGO_MANIFEST_DIR")))
        .unwrap_or_else(|error| panic!("{path} must exist: {error}"))
}

/// Standing system instructions a node receives from its own modules.
fn instruction_modules(node: &LinkedNode) -> Vec<std::sync::Arc<adam::InstructionsDefinition>> {
    node.modules
        .iter()
        .filter_map(|module| match (module.export)() {
            adam::Export::Instructions(definition) => Some(definition),
            _ => None,
        })
        .collect()
}

/// Markdown instructions a node receives from its own tree and from every mounted extension.
fn markdown_instructions(node: &LinkedNode) -> Vec<&'static str> {
    let extension_nodes = node
        .extensions
        .iter()
        .flat_map(|extension| extension.package.nodes.iter());
    std::iter::once(node)
        .chain(extension_nodes)
        .flat_map(|node| node.resources.iter())
        .filter_map(|resource| match resource {
            LinkedResource::Markdown {
                logical_path,
                content,
            } if logical_path.starts_with("instructions/") => Some(*content),
            _ => None,
        })
        .collect()
}

#[test]
fn every_runtime_agent_receives_the_operating_principles_and_shared_policy_once() {
    let principles = source("agent/operating-principles.md");
    let policy = source("extensions/system-shared/extension/instructions/policy.md");
    for (runtime, manifest) in runtime_manifests() {
        for node in manifest.nodes {
            let agent = format!("{runtime} agent {:?}", node.logical_path);
            let shared: Vec<_> = instruction_modules(node)
                .into_iter()
                .filter(|definition| definition.content == principles)
                .collect();
            assert_eq!(shared.len(), 1, "{agent} operating principles");
            assert_eq!(
                shared[0].effective_role(),
                adam::InstructionsRole::System,
                "{agent} must receive standing system instructions"
            );
            let policies = markdown_instructions(node)
                .into_iter()
                .filter(|content| content.trim() == policy.trim())
                .count();
            assert_eq!(policies, 1, "{agent} shared policy");
        }
    }
}

#[test]
fn skill_modules_use_canonical_descriptions_and_bodies() {
    for node in super::ADAM_MANIFEST.nodes {
        for module in node.modules {
            let adam::Export::Skill(skill) = (module.export)() else {
                continue;
            };
            let name = std::path::Path::new(module.logical_path)
                .file_stem()
                .expect("skill module has a filename")
                .to_str()
                .expect("skill module names are UTF-8");
            let source = source(&format!("agent/skills/{name}/SKILL.md"));
            let description = source
                .lines()
                .find_map(|line| line.strip_prefix("description: "))
                .expect("canonical skills use a single-line description");
            assert_eq!(skill.description, description, "{name}");
            assert_eq!(
                skill.markdown,
                source.splitn(3, "---").nth(2).unwrap().trim(),
                "{name}"
            );
        }
    }
}

/// A source file with each run of white space as one space, so a phrase matches across the
/// file's line breaks.
fn flat(path: &str) -> String {
    source(path)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn delivery_has_no_walkthrough_or_preview_step() {
    // Foundry, 12 November 2026: a thread's change was committed, pushed and validated in its
    // first run. The minion then spent 150 model calls in three runs on a walkthrough, never
    // completed, and its model budget ran out. Nothing consumed the walkthrough, so delivery
    // has no such step until it is built again; completion follows validation.
    let instructions = flat("delivery/instructions.md");
    assert!(instructions.contains("Take no screenshots and open no preview"));
    for text in [instructions, flat("delivery/session.md")] {
        for gone in [
            "walkthrough",
            "thread_screenshot",
            "preview_open",
            "agent-browser --session",
        ] {
            assert!(!text.contains(gone), "{gone}");
        }
    }
    let tools = source("src/capabilities.rs");
    for gone in ["\"thread_screenshot\"", "\"walkthrough_base\""] {
        assert!(!tools.contains(gone), "{gone}");
    }
}

#[test]
fn a_blocked_question_is_about_the_work_and_asks_nothing_the_thread_has() {
    // Foundry, 17 December 2026, thread 76462f95: started from a Slack conversation, the
    // session asked its owner which "original Slack conversation" to use, with a sandbox file
    // path in the background shown to him.
    let guide = flat("delivery/session.md");
    for needle in [
        "never a path in this sandbox, an id or a detail of it",
        "System returns a question that names one for you to write again",
        "Never ask for what the thread already has",
        "the conversation it started from",
        "make test data of your own",
    ] {
        assert!(guide.contains(needle), "{needle}");
    }
}

#[test]
fn delivery_never_asks_members_about_missing_platform_capabilities() {
    // Staging, 16 November 2026, thread 0373500b: asked to start a live preview, the minion
    // asked the member "can the platform start the preview for port 8000?" and the thread
    // waited more than three hours on a question no member can answer.
    let instructions = flat("delivery/instructions.md");
    for needle in [
        "Never ask whether the platform can provide a tool or capability",
        "complete or fail the thread instead of waiting on a question",
    ] {
        assert!(instructions.contains(needle), "{needle}");
    }
}

#[test]
fn chief_checks_conflicts_asks_real_questions_and_speaks_plainly() {
    // Staging, 16 November 2026, Todo App: Chief delegated a backend with passwords while an
    // open Brief left login to the team, asked a clarifying question only in prose, and
    // answered with file paths and revision IDs.
    let chief = flat("agent/instructions.md");
    for needle in [
        "Before create_thread, check the request against work in flight",
        "ask with ask_question and give two to four concrete options",
        "Before calling ask_question, write what you found so far in your reply text, because the member sees it with the question.",
        "leave file paths, document or revision IDs and timestamps out of replies",
        "call `workspace_setup_help` with topic `invite` to share the link where an admin can invite someone to review it first",
        "Do not decide your own proposal for the member.",
    ] {
        assert!(chief.contains(needle), "{needle}");
    }
}

#[test]
fn chief_instructions_cover_workspace_setup_help_and_omit_stale_rules() {
    let chief = flat("agent/instructions.md");
    for required in [
        "workspace_setup_help",
        "connect Slack, connect Claude Code, Codex, Cursor, Antigravity, Capy or OMP, invite teammates",
        "It is OpenTelemetry, never an SDK. Never ask for, repeat or store a token.",
        "send the guide's `answer` as your whole reply, word for word with its links and env lines; add nothing before or after it, and no steps, settings, explanations or offers of your own. If it asks a question, your reply ends as it does.",
        "Offer a thread only when the guide's `offerThread` is true;",
        "whether Signals is connected or receiving telemetry, call `workspace_setup_help` with topic `telemetry` each time (never answer from an earlier reply)",
        "call `incidents_list` when the person asks what is broken, failing or wrong in their running app now",
        "call `incident_get` when they ask what happened, what is wrong or what an error is under an incident message",
        "Call the tool each time, never answer from an earlier reply, and send its `answer` as your whole reply, word for word with its links. This holds for one incident, a list of incidents and a refusal alike, also when the person asks for a summary or the most urgent one: add nothing before or after it, and no bold, summary, dates, advice, question or offer of your own. The `answer` already has every link the person needs. When it says that you cannot show, reach or know something, Studio wrote the true reason, so never give another one.",
        "Answer any other question under an incident message as usual.",
        "When the person named the repository their app runs from, also pass it as `repository`: its `owner/name`, or the name alone if that is all they gave. From a link, take only its `owner/name`, without `.git`. The name of an app is not the name of a repository; never guess one.",
        "When they ask to add or create an application, also pass `newApplication` with the `name` and `environment` they gave, and leave out what they did not give.",
        "A yes typed to the question whether to add another application adds nothing. Reply only with this fixed sentence, whoever asks: \"Press the button under the question to add it, or open its link if there is no button.\"",
        "tell the member right away to connect GitHub in Settings → Personal → Source",
        "awaits acceptance in Hamster",
    ] {
        assert!(chief.contains(required), "missing: {required}");
    }
    for removed in [
        "team_progress",
        "team_question",
        "Enable only the capability groups the next step needs",
        "awaits acceptance in Studio",
        "(in Studio, on a proposal's card",
        "In Slack or another chat where no card renders",
    ] {
        assert!(
            !chief.contains(removed),
            "stale rule still present: {removed}"
        );
    }
}

#[test]
fn chief_instructions_embed_settings_links_inline() {
    let chief = flat("agent/instructions.md");
    assert!(
        chief.contains(
            "embedding each link inline as `[Settings → …](url)` instead of repeating the Settings path in plain text before the link"
        ),
        "Chief instructions must require inline Settings links without repeating the plain-text path"
    );
}

#[test]
fn chief_asks_one_short_line_and_does_not_relay_a_session_to_its_own_member() {
    // Foundry, 24 to 25 November 2026: local sessions asked Chief to "ask Max for his
    // feedback", and Chief put several-hundred-word reports to Max as questions that piled up
    // as "Needs you".
    let chief = flat("agent/instructions.md");
    for needle in [
        "its prompt names the one choice in at most 140 characters",
        "Never paste a report, a list of screenshots or an agent's message into a question",
        "its only purpose is to put a question, a request for feedback or a report to that same member, do not call ask_question",
        "ask the member in its own session, share progress and screenshots as a comment on the thread",
    ] {
        assert!(chief.contains(needle), "{needle}");
    }
}

#[test]
fn chief_comments_on_record_threads_and_messages_only_running_deliveries() {
    // Foundry, 1 December 2026: Chief posted on a record thread with message_thread, which has
    // no delivery to steer, and Studio answered with a server error.
    let chief = flat("agent/instructions.md");
    for needle in [
        "A record thread has no delivery, so comment on it; use message_thread only to steer a thread whose delivery is running, or to ask for one more adjustment when its delivery finished and its change is still in review.",
        "If message_thread says the thread has no delivery to steer, post the same words with comment_thread.",
    ] {
        assert!(chief.contains(needle), "{needle}");
    }
    let tools = source("src/capabilities.rs");
    assert!(tools.contains("\"comment_thread\",\n            \"threads.comment\","));
    // Foundry, 27 December 2026: the tool promised "any thread", and four comments on threads
    // of another project were not found.
    assert!(!tools.contains("people on any thread"));
    for needle in [
        "or this conversation opened it in another project; any other thread is not found",
        "Media on a thread in another project is not found here",
    ] {
        assert!(tools.contains(needle), "{needle}");
    }
}

#[test]
fn chief_knows_who_pushes_and_that_a_delivered_message_is_not_delivered_work() {
    // 19 November 2026: two threads on a repository the starter's GitHub account could only
    // read did the work, then GitHub refused the push. Chief explained it with a server-side
    // delivery step that does not exist, reading a delivered message as delivered work.
    let chief = flat("agent/instructions.md");
    assert!(chief.contains(
        "In a project whose repositories are on GitHub, the thread's delivery sandbox pushes the branch and opens the pull request as the GitHub account of the member who started the thread."
    ));
    assert!(!chief.contains("nothing in Studio pushes for it"));
    assert!(source("src/capabilities.rs").contains(
        "A thread's deliveries are messages to its delivery sandbox: delivered means the delivery sandbox received the message. Pushed or completed work shows in the thread's status."
    ));
}

#[test]
fn a_push_github_refuses_for_want_of_write_access_is_reported_blocked() {
    // 19 November 2026: GitHub refused a push from a linked account that could only read the
    // repository. The guide covered only an unlinked account, so the refusal had no rule.
    let guide = flat("delivery/session.md");
    for needle in [
        "cannot write to the repository",
        "report that as blocked with GitHub's exact error",
        "do not try to push it another way",
    ] {
        assert!(guide.contains(needle), "{needle}");
    }
}

#[test]
fn captured_screenshots_go_to_the_thread_with_or_without_a_pull_request() {
    // Foundry, 12 November 2026, thread 78749e9f: the coding session captured Before and
    // After screenshots of a change to a repository on Studio's own Git, then wrote "there
    // is no pull request and they are not attached". Its guide named no way to hand them
    // over, so the thread showed none.
    let session = flat("delivery/session.md");
    for needle in [
        "list it in the report's `screenshots`",
        "System attaches them to the thread",
        "whether or not the repository has pull requests",
        "Never leave a final screenshot out of the report because there is no pull request",
        "\"side\": \"before\"",
        "List at most 8",
    ] {
        assert!(session.contains(needle), "{needle}");
    }
    // How a caption reads is the shared thread-writing rule the guide carries.
    let guide = system_agent::delivery_run::GUIDE
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(guide.contains("A caption is one line of plain text of at most 200 characters"));
    for skip in ["not attached", "skip the screenshots", "only on GitHub"] {
        assert!(!session.contains(skip), "{skip}");
    }
    let instructions = flat("delivery/instructions.md");
    assert!(
        instructions.contains("screenshots that were not attached"),
        "the minion says plainly which screenshots did not reach the thread"
    );
}

#[test]
fn the_minion_delivers_through_delivery_run_and_the_session_gets_the_rules_of_the_work() {
    // Foundry, 12 November 2026: a thread that cherry-picked one prepared commit took 26
    // model calls and 823,000 input tokens. 18 of the calls were the minion's own shell:
    // other deliveries' scopes, the repository's documents, this binary's help text and
    // its environment, all against its instructions. The fixed steps now run in one tool
    // call, and the rules of the work on the code are in the session's guide, which only
    // the session reads, not in a prompt that every model call carries.
    let instructions = flat("delivery/instructions.md");
    for needle in [
        "call delivery_run with a new stable operationId and `message` set to that text, word for word",
        "do not read team_status, the knowledge tree or the code before it",
        "Never take over the session's work",
        "You do not read, write or test code",
    ] {
        assert!(instructions.contains(needle), "{needle}");
    }
    // What only the session needs is not in the minion's prompt.
    for moved in [
        "gh pr create",
        "npm ci",
        "AGENT_BROWSER_ARGS",
        "threads/<thread-id>",
    ] {
        assert!(!instructions.contains(moved), "{moved}");
    }
    let guide = flat("delivery/session.md");
    for needle in [
        "Do not run `gh pr create` yourself",
        "System opens (or updates) the pull request targeting the thread's base branch",
        "threads/<thread-id>",
        "merge, never force-push",
        "$AGENT_BROWSER_ARGS",
        "/sandbox/.coding/report.json",
        "never a command you wrote only so that it passes",
    ] {
        assert!(guide.contains(needle), "{needle}");
    }
    // The session reads the guide this binary carries: its own part, then the agent kit's
    // thread-writing rules, which local sessions follow too. One file, never a copy.
    let guide = system_agent::delivery_run::GUIDE;
    assert!(guide.starts_with(&source("delivery/session.md")));
    let kit = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../studio/agent-kit/skills/hamster-oss/references/thread-writing.md"),
    )
    .unwrap();
    assert!(
        guide.ends_with(&kit),
        "the kit's thread-writing rules close the guide"
    );
    // The model cannot run a check or write evidence itself: delivery_run runs the checks
    // the session names, in code. Foundry, 12 November 2026: a minion validated its work
    // with a command it wrote for the purpose (`sh -c 'test "$(git rev-parse HEAD)" = …'`).
    let tools = source("src/capabilities.rs");
    assert!(
        !tools.contains("\"validation_run\","),
        "validation_run is not a tool"
    );
    assert!(tools.contains("\"delivery_run\","));
    assert!(instructions.contains("You have no shell"));
    // Studio's message on a new subscription says "Retry the coding session"; it does not
    // choose the built-in one (chow, 22 December 2026).
    assert!(
        flat("delivery/instructions.md")
            .contains("When a subscription just connected, leave `harness` out")
    );
    assert!(tools.contains("leave it out when a subscription just connected"));
    assert!(
        source("delivery/instructions.md").lines().count() <= 80,
        "the minion's prompt is paid on every model call"
    );
}

#[test]
fn delivery_works_from_and_targets_the_base_branch_the_thread_cloned() {
    // The thread clones Studio's base branch and points origin/HEAD at it. System opens the
    // pull request targeting the thread's base branch after checks and evidence pass.
    let guide = flat("delivery/session.md");
    assert!(guide.contains("origin/HEAD"));
    assert!(guide.contains("targeting the thread's base branch"));
    assert!(!guide.contains("from the default branch"));
}

#[test]
fn a_private_git_dependency_can_come_from_the_projects_own_checkout() {
    // Foundry, 12 November 2026: prepared dependencies were missing, `cargo fetch` could not
    // log in to the private repository `apps/agent` pins, and the session reported itself
    // blocked. The project had that repository. A local stack on 13 November showed the
    // same with the dependency's checkout beside the application; with this guide and
    // Cargo on the `git` command the session fetched from the checkout and delivered.
    // Each half is useless alone: Cargo's built-in client ignores `url.<base>.insteadOf`.
    let guide = flat("delivery/session.md");
    assert!(guide.contains("cat-file -e <commit>^{commit}"));
    assert!(guide.contains("git config --global url.\"/sandbox/repos/<repository>\".insteadOf"));
    assert!(
        system_agent::sandbox_env::DEFAULTS.contains(&("CARGO_NET_GIT_FETCH_WITH_CLI", "true"))
    );
}

#[test]
fn a_hand_made_clone_of_a_project_repository_is_asked_for_as_a_checkout() {
    // Foundry, 29 November 2026: thread e39655f4 cloned a project repository by hand, Git
    // stopped with "could not read Username", and the session reported a credential gap in
    // Docker sandboxes. The guide names that error and the report field that gets the
    // checkout (`delivery_run::requested_checkout`).
    let guide = flat("delivery/session.md");
    assert!(guide.contains("could not read Username"));
    assert!(guide.contains(r#""checkout":"<the repository's address>""#));
}

#[test]
fn an_unreachable_dependency_download_does_not_stop_the_work() {
    // A hosted team, 17 November 2026: a GitHub dependency and an install script's GitHub
    // Release download were unreachable; the session reported blocked and the thread
    // waited 20 minutes, though the installed dependencies built and checked the change.
    let guide = flat("delivery/session.md");
    assert!(guide.contains("Do not stop for these."));
    assert!(guide.contains("install again with scripts off (`--ignore-scripts`)"));
    assert!(guide.contains(
        "Report blocked only when the change cannot be built or checked without the missing dependency."
    ));
}

#[test]
fn an_install_that_cannot_reach_its_index_is_reported_blocked() {
    // Grok Tenant Run, 14 November 2026: the hosted policy did not allow the npm registry,
    // and the guide said package indexes were reachable. The session retried `pnpm install`
    // for about 18 minutes before it asked the member anything.
    let guide = flat("delivery/session.md");
    assert!(guide.contains("Package indexes are meant to be reachable read-only."));
    assert!(guide.contains(
        "If an install cannot reach its index after two tries, report that as blocked with the exact error."
    ));
    assert!(!guide.contains("Package indexes are reachable read-only."));
}

#[test]
fn a_delivery_sandbox_writes_on_its_thread_under_the_kits_rules() {
    // Accepted decision "A delivery sandbox reports on its thread first-hand": the coding
    // session writes comments, lessons and proposals itself through its outbox, under the same
    // rules as a local session, and names what it did not check.
    let guide = system_agent::delivery_run::GUIDE
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for needle in [
        "/sandbox/.coding/outbox/",
        "\"kind\": \"comment\"",
        "\"kind\": \"proposal\"",
        "carry on with your recommended option",
        "`notChecked`",
        "# Writing on a thread",
        "One line of at most 140 characters that names the choice.",
        "More coming, because X",
        "No filler such as \"still working\"",
    ] {
        assert!(guide.contains(needle), "{needle}");
    }
    // Rules the shared reference holds are not written twice in the sandbox's own part.
    let session = flat("delivery/session.md");
    for twice in [
        "in at most 80 characters",
        "two to four short lines a teammate can read",
    ] {
        assert!(!session.contains(twice), "{twice}");
    }
    // The kit's skill links to the same file and stays off inside a sandbox.
    let skill = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../studio/agent-kit/skills/hamster-oss/SKILL.md"),
    )
    .unwrap();
    assert!(skill.contains("(references/thread-writing.md)"));
    assert!(skill.contains("IS_SANDBOX=1"));
}

#[test]
fn chief_searches_shared_knowledge_and_writes_only_private_drafts() {
    for text in [
        flat("agent/instructions.md"),
        flat("agent/skills/knowledge-authoring/SKILL.md"),
    ] {
        assert!(text.contains("action search") && text.contains("action read"));
        assert!(text.contains("/workspace/knowledge/drafts/"));
        assert!(!text.contains("knowledge/published/"));
    }
}

#[test]
fn no_runtime_agent_is_told_to_plan_before_delivery() {
    // Max, 30 November 2026: no process enforces a plan or writes one by default. Chief's
    // instructions said "resolve technical decisions and plan", and threads gained
    // pre-code "Plan" notes. Standing instructions name no planning stage; skills that
    // split work say no plan is written.
    let plans = |text: &str| {
        text.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| ["plan", "plans", "planning"].contains(&word.to_ascii_lowercase().as_str()))
    };
    for path in [
        "agent/instructions.md",
        "agent/operating-principles.md",
        "delivery/instructions.md",
        "delivery/session.md",
    ] {
        assert!(!plans(&source(path)), "{path} asks for a plan");
    }
    for (runtime, manifest) in runtime_manifests() {
        for node in manifest.nodes {
            let agent = format!("{runtime} agent {:?}", node.logical_path);
            for definition in instruction_modules(node) {
                assert!(
                    !plans(&definition.content),
                    "{agent} instructions ask for a plan"
                );
            }
            for content in markdown_instructions(node) {
                assert!(
                    !plans(content),
                    "{agent} markdown instructions ask for a plan"
                );
            }
        }
    }
    assert!(
        !std::path::Path::new(&format!(
            "{}/agent/skills/dependency-planning",
            env!("CARGO_MANIFEST_DIR")
        ))
        .exists()
    );
}

#[test]
fn chief_instructions_cover_wave2_workspace_tools_without_auto_merge() {
    let chief = flat("agent/instructions.md");
    for tool in [
        "close_thread",
        "reopen_thread",
        "retry_thread",
        "answer_thread_question",
        "source_changes_list",
        "source_change_get",
        "source_change_comment",
        "organization_list",
        "organization_create_project",
        "goals_list",
        "goals_get",
    ] {
        assert!(chief.contains(tool), "missing {tool} in Chief instructions");
    }
    assert!(chief.contains("Chief never approves or merges changes"));
}

#[test]
fn chief_never_asks_which_coding_agent_to_use() {
    let chief = flat("agent/instructions.md");
    assert!(
        chief.contains("Strictly omit `codingAgent` unless the member's message explicitly names Claude Code, Codex, or Cursor"),
        "{chief}"
    );
    assert!(
        chief.contains("Never ask the member which coding agent to use"),
        "{chief}"
    );
    assert!(
        chief.contains("never claim any or multiple coding agents are connected"),
        "{chief}"
    );
    assert!(
        chief.contains("pass it as `codingAgent` (`claude`, `codex` or `cursor`)"),
        "{chief}"
    );
}
