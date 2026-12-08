//! `POST .../projects/{project}/chief/source-hint`: whether Web Chief shows the GitHub card the
//! moment a person presses Send, before Chief's own turn reaches a Source tool.
//!
//! The browser asks in parallel with posting the message and shows nothing when the answer is
//! late, refused or missing; Chief's own Source result places the card as before. The answer
//! comes, in order, from:
//!
//! 1. the project's Source state in the database alone (no GitHub or sandbox access call): a
//!    project that already has repositories never gets an early card;
//! 2. the message's words: no source noun is no card, a setup verb near one is a card;
//! 3. for a source noun without a clear phrase, one Jev yes/no question through the model
//!    broker, under a short limit, failing closed.
//!
//! The answer names no repository, account or installation; it says only whether this
//! installation can create a Built-in Git repository, as the card offers one.
use crate::{
    AppState,
    auth::CurrentUser,
    chat::ambient::{
        decide::{Answer, Question},
        provider::{self, Kind},
        settings,
    },
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    future::Future,
    sync::LazyLock,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The words that name a project's code. The veto and the phrase share them, so a clear phrase
/// is never vetoed.
const SOURCE_NOUNS: &str = r"github|git|repos?|repositor(?:y|ies)|codebase|code";
const SETUP_VERBS: &str = r"(?:connect|link|install|add|import|choose|select|pick|create|change|switch|share|authori[sz]e)(?:s|es|ed|d|ing)?|set(?:s|ting)?[\s-]?up|hook(?:s|ed|ing)?[\s-]?up";
/// Explicit repository-management phrases that still open the card (with the picker expanded)
/// even when the project already has repositories connected. Only determiners/qualifiers of the
/// repository or account itself may sit between the verb and noun, so coding prompts like
/// "add tests to the repo" or "create a PR for this repo" never match.
const MANAGE_VERBS: &str = r"(?:add|change|switch|share|create)(?:s|es|ed|d|ing)?";
const MANAGE_MODIFIERS: &str = r"(?:to|another|more|other|new|my|our|the|a|an|different|existing|github|git|project|connected|selected|which)";
const MANAGE_NOUNS: &str = r"repos?|repositor(?:y|ies)|github[\s-]+(?:org|organization|account)s?";
/// How many words may stand between the setup verb and the source noun, in one sentence.
const NEAR_WORDS: usize = 4;
/// The time the Jev question may take, settings lookup included. Shorter than the shared
/// decision timeout: a late card is no better than Chief's own.
pub(crate) const DECISION_LIMIT: Duration = Duration::from_millis(800);
/// Jev's default engage threshold.
const DECISION_THRESHOLD: f64 = 0.75;
const QUESTION_KEY: &str = "wants_source_setup";
/// The composer's own limit (`CHIEF_MESSAGE_LIMIT_BYTES`).
const TEXT_LIMIT_BYTES: usize = 32_000;
const DECISION_TEXT_CHARS: usize = 2_000;

static NOUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)\b(?:{SOURCE_NOUNS})\b")).expect("static regex"));
static PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    // A gap between words never crosses the end of a sentence or a line.
    Regex::new(&format!(
        r"(?i)\b(?:{SETUP_VERBS})\b(?:[^\w.!?\n]+\w+){{0,{NEAR_WORDS}}}?[^\w.!?\n]+(?:{SOURCE_NOUNS})\b"
    ))
    .expect("static regex")
});
/// Additional natural setup phrases on 0-repo projects that do not fit the generic
/// `SETUP_VERBS ... SOURCE_NOUNS` template without risking false positives on normal coding prompts.
static NATURAL_SETUP_PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)",
        // "new repo", "new repository", "new github repo"
        r"\bnew(?:[^\w.!?\n]+(?:github|git))?[^\w.!?\n]+(?:repos?|repositor(?:y|ies))\b",
        // "start a repo", "start a new repository", "starting a fresh repo"
        r"|\bstart(?:s|ed|ing)?(?:[^\w.!?\n]+(?:a|an|the|my|our|new|fresh|empty|github|git)){1,2}[^\w.!?\n]+(?:repos?|repositor(?:y|ies))\b",
        // "use github", "use my repo", "use our codebase", "use a github repo"
        r"|\b(?:use(?:s|d)?|using)(?:[^\w.!?\n]+(?:a|an|the|my|our|this|that|existing|github|git)){0,2}[^\w.!?\n]+(?:github|repos?|repositor(?:y|ies)|codebase)\b",
        // "let's build X in my repo", "work on our github repository"
        r"|\b(?:build|work|develop|ship)(?:s|ed|ing)?(?:[^\w.!?\n]+\w+){0,4}?[^\w.!?\n]+(?:in|on|from)[^\w.!?\n]+(?:my|our)(?:[^\w.!?\n]+(?:github|git))?[^\w.!?\n]+(?:repos?|repositor(?:y|ies)|codebase)\b",
    ))
    .expect("static regex")
});
static MANAGE_PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?:{MANAGE_VERBS})\b(?:[^\w.!?\n]+{MANAGE_MODIFIERS}){{0,3}}[^\w.!?\n]+(?:{MANAGE_NOUNS})\b"
    ))
    .expect("static regex")
});

/// What the message's words say about connecting code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Intent {
    /// Names no source noun.
    None,
    /// A setup verb near a source noun.
    Clear,
    /// Names a source noun without a clear phrase.
    Unclear,
}

pub(crate) fn intent(text: &str) -> Intent {
    if !NOUN.is_match(text) {
        Intent::None
    } else if PHRASE.is_match(text) || NATURAL_SETUP_PHRASE.is_match(text) {
        Intent::Clear
    } else {
        Intent::Unclear
    }
}

/// Whether the message explicitly asks to add, change, switch, share or create repositories
/// (or add a GitHub account/org), which warrants an early card with the picker open even on a
/// project that already has repositories connected.
pub(crate) fn is_repo_management_phrase(text: &str) -> bool {
    MANAGE_PHRASE.is_match(text)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HintDecision {
    pub reason: &'static str,
    pub open_picker: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Hint {
    text: String,
}

pub(super) async fn hint(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(Hint { text }): Json<Hint>,
) -> AppResult<Json<Value>> {
    if text.len() > TEXT_LIMIT_BYTES {
        return Err(AppError::Invalid(
            "Keep the message to 32,000 bytes or fewer.".into(),
        ));
    }
    let started = Instant::now();
    let decision = card_decision(&state, user.user_id, org, project, &text).await?;
    tracing::info!(target: "studio::timing", phase = "chief_source_hint", %org, %project,
        card = decision.map_or("none", |d| d.reason), elapsed_ms = started.elapsed().as_millis() as u64);
    Ok(Json(json!({
        // Whether the card also offers a Built-in Git repository: installation configuration, not
        // the project's or anyone's GitHub state.
        "card": decision.map(|decision| {
            let mut card = json!({
                "kind": "github",
                "projectId": project,
                "reason": decision.reason,
                "ourGitCreationAvailable": crate::source::agent::creation_available(),
            });
            if decision.open_picker {
                card["openPicker"] = json!(true);
            }
            card
        }),
    })))
}

/// Why the card shows now (`phrase` or `decision`) and whether to open the picker directly,
/// or `None`. Refuses a caller who cannot read the project, as Chief's own `source_readiness` does.
pub(crate) async fn card_decision(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    text: &str,
) -> AppResult<Option<HintDecision>> {
    state.authz.check(actor, org, project, "read").await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project)
            .bind(org)
            .fetch_one(&state.pool)
            .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    Ok(
        match crate::source::readiness::source_kind(&state.pool, org, project).await? {
            // A project on Built-in Git gets no GitHub card: saving a GitHub repository from it
            // would switch the project off Built-in Git, which Chief's own Source tools refuse to do.
            Some(crate::source::Provider::OurGit) => None,
            Some(crate::source::Provider::Github) => {
                is_repo_management_phrase(text).then_some(HintDecision {
                    reason: "phrase",
                    open_picker: true,
                })
            }
            None => match intent(text) {
                Intent::None => None,
                Intent::Clear => Some(HintDecision {
                    reason: "phrase",
                    open_picker: is_repo_management_phrase(text),
                }),
                Intent::Unclear => within_limit(DECISION_LIMIT, ask_jev(state, org, project, text))
                    .await
                    .then_some(HintDecision {
                        reason: "decision",
                        open_picker: false,
                    }),
            },
        },
    )
}

/// Whether `decision` answers yes at or above the threshold before `limit`. A late answer, an
/// error or a low probability are all no.
pub(crate) async fn within_limit(
    limit: Duration,
    decision: impl Future<Output = Result<f64, String>>,
) -> bool {
    let started = Instant::now();
    let outcome = tokio::time::timeout(limit, decision).await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match outcome {
        Ok(Ok(probability)) => {
            tracing::info!(target: "studio::timing", phase = "chief_source_hint_decision", probability, elapsed_ms);
            probability >= DECISION_THRESHOLD
        }
        Ok(Err(message)) => {
            tracing::info!(target: "studio::timing", phase = "chief_source_hint_decision", outcome = "error", %message, elapsed_ms);
            false
        }
        Err(_) => {
            tracing::info!(target: "studio::timing", phase = "chief_source_hint_decision", outcome = "timeout", elapsed_ms);
            false
        }
    }
}

/// Jev's probability that the message asks for the project's code to be connected. Only Jev
/// through the model broker is asked: an organization with a direct decision provider gets no
/// early card for an unclear message.
async fn ask_jev(state: &AppState, org: Uuid, project: Uuid, text: &str) -> Result<f64, String> {
    let resolved = settings::resolve(&state.pool, org, Some(project))
        .await
        .map_err(|failure| failure.message)?;
    if resolved.provider.kind() != Kind::Typesafe {
        return Err("not_configured: the decision provider is not Jev".into());
    }
    let excerpt: String = text.chars().take(DECISION_TEXT_CHARS).collect();
    let decision = provider::decide(
        resolved.provider.as_ref(),
        resolved.key.as_ref().map(|key| key.as_str()),
        &format!(
            "A person wrote this to their team's assistant. The project has no code repository connected yet.\n\nMessage: {excerpt}"
        ),
        &[question()],
        json!({"organization": org, "project": project, "channel": "web_chief", "tier": "source_hint"}),
    )
    .await?;
    match decision.answers.get(QUESTION_KEY) {
        Some(Answer::YesNo(probability)) => Ok(*probability),
        _ => Err("no answer".into()),
    }
}

fn question() -> Question {
    Question::YesNo {
        key: QUESTION_KEY.into(),
        instructions: "Does the message ask to connect GitHub or code, install the GitHub app, choose or create a repository, or ask why the assistant cannot reach the code?".into(),
        criteria: Some((
            "It asks for the project's code or GitHub to be connected or reachable.".into(),
            "It only mentions GitHub, a repository or a link while asking about something else."
                .into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_decide_clear_unclear_or_none() {
        for (text, expected) in [
            ("connect github", Intent::Clear),
            ("Connect my GitHub repo", Intent::Clear),
            ("let's hook up our repo", Intent::Clear),
            (
                "can you set up the repository for this project?",
                Intent::Clear,
            ),
            ("please add the acme/web repository", Intent::Clear),
            ("install the GitHub app", Intent::Clear),
            ("connect our code", Intent::Clear),
            ("I want to pick which repos you work on", Intent::Clear),
            ("new repo", Intent::Clear),
            ("new repository", Intent::Clear),
            ("I need a new github repo", Intent::Clear),
            ("start a repo", Intent::Clear),
            ("start a new repository", Intent::Clear),
            ("let's build X in my repo", Intent::Clear),
            ("let's build a todo app in my repo", Intent::Clear),
            ("work on our github repository", Intent::Clear),
            ("use my repo", Intent::Clear),
            ("use github", Intent::Clear),
            ("using our codebase", Intent::Clear),
            ("what's the GitHub URL for X?", Intent::Unclear),
            ("can you see my repo?", Intent::Unclear),
            ("why can't you read our code", Intent::Unclear),
            ("fix the repo picker test", Intent::Unclear),
            ("why is git failing", Intent::Unclear),
            ("use git blame on this file", Intent::Unclear),
            ("start fixing the repo picker test", Intent::Unclear),
            ("add a new button in the repo", Intent::Unclear),
            // The verb and the noun sit in different sentences.
            ("Connect me with Max. The repo is fine.", Intent::Unclear),
            // Too many words between the verb and the noun.
            (
                "add a note about the release plan for our codebase",
                Intent::Unclear,
            ),
            ("summarize yesterday's decisions", Intent::None),
            // Words that only contain a noun or a verb.
            ("decode the digit address", Intent::None),
            ("send the address to the team", Intent::None),
        ] {
            assert_eq!(intent(text), expected, "{text}");
        }
    }

    #[test]
    fn repo_management_phrases_match_explicit_actions_only() {
        for text in [
            "add another repo",
            "add a github repository",
            "change repos",
            "switch to another repository",
            "share more repositories",
            "create a repo",
            "create a new github repo",
            "add another github account",
        ] {
            assert!(is_repo_management_phrase(text), "expected match: {text}");
        }
        for text in [
            "connect github",
            "can you see my repo?",
            "what's the GitHub URL for X?",
            "add tests to the repo",
            "add a README to the repository",
            "change the config in our repo",
            "create a PR for this repo",
            "add a button to our codebase",
            "change the README in our code",
            "summarize yesterday's decisions",
        ] {
            assert!(!is_repo_management_phrase(text), "unexpected match: {text}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn decision_fails_closed() {
        let limit = Duration::from_millis(800);
        assert!(within_limit(limit, async { Ok(0.9) }).await);
        assert!(within_limit(limit, async { Ok(DECISION_THRESHOLD) }).await);
        assert!(!within_limit(limit, async { Ok(0.74) }).await);
        assert!(
            !within_limit(limit, async {
                Err("not_configured: no broker authority".into())
            })
            .await
        );
        // A decision that answers yes after the limit is no.
        let late = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(1.0)
        };
        assert!(!within_limit(limit, late).await);
    }

    /// The route reads Source state from the database only and refuses a stranger to the
    /// project. A clear phrase shows the card without any decision provider.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_source_hint_is_state_gated() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chief_source_hint", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let (project, stranger) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Hint','hint')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project).bind(org).bind(owner).execute(&pool).await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Fixture stranger')").bind(stranger).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(stranger).execute(&pool).await?;

            let refused = card_decision(&state, stranger, org, project, "connect github").await;
            assert!(matches!(refused, Err(AppError::Forbidden | AppError::NotFound)), "{refused:?}");
            let elsewhere = card_decision(&state, owner, org, Uuid::new_v4(), "connect github").await;
            assert!(matches!(elsewhere, Err(AppError::Forbidden | AppError::NotFound)), "{elsewhere:?}");

            assert_eq!(
                card_decision(&state, owner, org, project, "connect github").await?,
                Some(HintDecision { reason: "phrase", open_picker: false })
            );
            assert_eq!(card_decision(&state, owner, org, project, "summarize yesterday").await?, None);
            // No broker in tests: the unclear band fails closed.
            assert_eq!(card_decision(&state, owner, org, project, "can you see my repo?").await?, None);

            // A connected installation with a chosen repository: generic/ambiguous phrases get no early card,
            // while explicit repo-management phrases get an early card with open_picker = true.
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,42,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,42,7,'acme/web','main')")
                .bind(project).bind(org).execute(&pool).await?;
            assert_eq!(card_decision(&state, owner, org, project, "connect github").await?, None);
            assert_eq!(card_decision(&state, owner, org, project, "can you see my repo?").await?, None);
            assert_eq!(
                card_decision(&state, owner, org, project, "add another repo").await?,
                Some(HintDecision { reason: "phrase", open_picker: true })
            );
            // Disconnecting the installation drops its repositories: the card shows again.
            sqlx::query("DELETE FROM github_installations WHERE org_id=$1").bind(org).execute(&pool).await?;
            assert_eq!(
                card_decision(&state, owner, org, project, "connect github").await?,
                Some(HintDecision { reason: "phrase", open_picker: false })
            );
            // A project on Built-in Git gets no GitHub card, whatever the message asks.
            let built_in = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$4,'organization',$2,$3,'Hint fixture',$1::text,'fixture','{}','active')")
                .bind(built_in).bind(org).bind(owner).bind(format!("source-create-{built_in}")).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/web','main',true)")
                .bind(built_in).bind(project).execute(&pool).await?;
            for ask in ["connect github", "add another repo", "create a new repo"] {
                assert_eq!(card_decision(&state, owner, org, project, ask).await?, None, "{ask}");
            }
            Ok(())
        })
        .await
    }
}
