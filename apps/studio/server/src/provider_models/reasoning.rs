//! How much a model reasons for each job, and the output a call needs for it.
//!
//! A reasoning model counts its reasoning as output. A call therefore asks for enough
//! output to hold the reasoning of its level and then the answer or tool call. Chief's level
//! is the Discovery setting in Settings > Models (or Auto per-turn adaptive effort when unset);
//! a thread's delivery agent uses medium.
use super::catalog::{EFFORTS, Reasoning as Advertised};
use super::*;

/// The level a thread's delivery agent asks for.
const DELIVERY: &str = "medium";
/// The output a call asks for when neither a setting nor the model names a level.
const UNSTATED: &str = "medium";

/// Maximum trimmed character length for a turn to qualify as `Low` without complexity cues.
const LOW_MAX_CHARS: usize = 140;
/// Maximum whitespace-separated word count for a turn to qualify as `Low` without complexity cues.
const LOW_MAX_WORDS: usize = 24;
/// Trimmed character length at or above which a turn is always classified as `High`.
const HIGH_MIN_CHARS: usize = 900;
/// Trimmed character length at or above which structural density promotes a turn to `High`.
const HIGH_DENSE_MIN_CHARS: usize = 400;

/// Word-bounded cues indicating deep analysis, architecture, root-cause debugging, or migration work.
const HIGH_CUES: &[&str] = &[
    "architect",
    "architecture",
    "backward compatibility",
    "backwards compatibility",
    "compare and contrast",
    "comprehensive",
    "deadlock",
    "deep dive",
    "deep-dive",
    "design doc",
    "evaluate options",
    "incident",
    "memory leak",
    "migration plan",
    "outage",
    "post-mortem",
    "postmortem",
    "race condition",
    "re-architect",
    "redesign",
    "refactor the",
    "rfc",
    "root cause",
    "root-cause",
    "schema migration",
    "security audit",
    "thorough analysis",
    "threat model",
    "trade-off",
    "trade-offs",
    "tradeoff",
    "tradeoffs",
    "vulnerability",
];

/// Word-bounded cues indicating moderate engineering, planning, or investigation work.
const MEDIUM_CUES: &[&str] = &[
    "audit",
    "build",
    "compare",
    "create a thread",
    "debug",
    "deliver",
    "diagnose",
    "draft",
    "explain why",
    "fix",
    "implement",
    "investigate",
    "plan",
    "propose",
    "review",
    "stack trace",
    "start a thread",
    "trace",
    "traceback",
    "write a",
];

/// Adaptive reasoning tier chosen for a Chief turn when Settings leaves Discovery effort unset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoEffort {
    Low,
    Medium,
    High,
}

/// Output tokens one call asks for at each level. Studio grants at most the policy's
/// `max_output_tokens`.
pub(crate) fn output_tokens(effort: &str) -> u64 {
    match effort {
        "none" | "minimal" => 8_192,
        "low" => 12_288,
        "high" => 32_768,
        "xhigh" => 49_152,
        "max" => 64_000,
        _ => 16_384,
    }
}

/// What one model call of a job sends.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Applied {
    /// The level to name in the call; absent leaves the model on its own default.
    pub effort: Option<String>,
    pub max_output_tokens: u64,
}

/// The level `work` wants: Delivery's fixed level, or the saved Discovery setting.
pub(crate) fn wanted(work: &str, saved: Option<String>) -> Option<String> {
    match work {
        "delivery" => Some(DELIVERY.to_owned()),
        "discovery" => saved,
        _ => None,
    }
}

/// A wanted level is sent only when the model advertises it. The output follows the level in
/// effect: the one sent, else the model's own default.
pub(crate) fn applied(wanted: Option<&str>, advertised: &Advertised) -> Applied {
    let effort = wanted
        .filter(|effort| advertised.efforts.iter().any(|offered| offered == effort))
        .map(str::to_owned);
    let in_effect = effort
        .as_deref()
        .or(advertised.default.as_deref())
        .unwrap_or(UNSTATED);
    Applied {
        max_output_tokens: output_tokens(in_effect),
        effort,
    }
}

/// Classifies an incoming Chief user turn deterministically into `low`, `medium`, or `high`.
pub(crate) fn classify_turn(text: &str) -> AutoEffort {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return AutoEffort::Low;
    }

    let lower = trimmed.to_ascii_lowercase();
    if HIGH_CUES.iter().any(|cue| contains_phrase(&lower, cue)) {
        return AutoEffort::High;
    }

    let char_len = trimmed.chars().count();
    let code_blocks = trimmed.matches("```").count() / 2;
    let list_lines = trimmed
        .lines()
        .filter(|line| is_list_line(line.trim_start()))
        .count();
    let question_marks = trimmed.bytes().filter(|&b| b == b'?').count();

    if char_len >= HIGH_MIN_CHARS
        || code_blocks >= 2
        || (char_len >= HIGH_DENSE_MIN_CHARS
            && (code_blocks >= 1 || question_marks >= 3 || list_lines >= 5))
    {
        return AutoEffort::High;
    }

    if code_blocks >= 1
        || list_lines >= 2
        || trimmed.contains("\n\n")
        || lower.contains("panicked at")
        || lower.contains("error[")
        || MEDIUM_CUES.iter().any(|cue| contains_phrase(&lower, cue))
    {
        return AutoEffort::Medium;
    }

    let words = trimmed.split_whitespace().count();
    if char_len <= LOW_MAX_CHARS && words <= LOW_MAX_WORDS {
        AutoEffort::Low
    } else {
        AutoEffort::Medium
    }
}

/// Clamps an Auto tier to the model's advertised thinking-preserving levels (`low`, `medium`,
/// `high`). Never selects `none` or `minimal`, so extended-thinking providers keep
/// thinking-block continuity across turns.
pub(crate) fn clamp_auto(tier: AutoEffort, advertised: &Advertised) -> Option<String> {
    let preference: [&str; 3] = match tier {
        AutoEffort::Low => ["low", "medium", "high"],
        AutoEffort::Medium => ["medium", "high", "low"],
        AutoEffort::High => ["high", "medium", "low"],
    };
    preference
        .into_iter()
        .find(|level| advertised.efforts.iter().any(|offered| offered == level))
        .map(str::to_owned)
}

/// Resolves the reasoning level and output token allowance for one model call.
///
/// Explicit Settings overrides (`saved == Some(...)`) always win for Discovery. When Discovery
/// has no saved override and a non-empty user turn is present, Auto classifies the turn into
/// `low`, `medium`, or `high` and clamps to the model's advertised thinking-preserving levels.
/// Delivery always asks for `medium`.
pub(crate) fn resolve(
    work: &str,
    saved: Option<String>,
    turn_text: Option<&str>,
    advertised: &Advertised,
) -> Applied {
    let explicit = wanted(work, saved);
    if explicit.is_some() || work != "discovery" {
        return applied(explicit.as_deref(), advertised);
    }
    let auto = turn_text
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .and_then(|text| clamp_auto(classify_turn(text), advertised));
    applied(auto.as_deref(), advertised)
}

fn contains_phrase(haystack: &str, phrase: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(phrase) {
        let start = offset + pos;
        let end = start + phrase.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn is_list_line(trimmed_start: &str) -> bool {
    if trimmed_start.starts_with("- ") || trimmed_start.starts_with("* ") {
        return true;
    }
    let digits = trimmed_start.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && trimmed_start
            .as_bytes()
            .get(digits..)
            .is_some_and(|rest| rest.starts_with(b". ") || rest.starts_with(b") "))
}

pub(super) fn valid(effort: &str) -> bool {
    EFFORTS.contains(&effort)
}

/// The Discovery level saved for `actor`: their own when `personal` choices apply to this
/// work, else the instance's.
pub(crate) async fn saved(
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    personal: bool,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar("SELECT effort FROM provider_model_reasoning WHERE tenant_id=$1 AND role='discovery' AND ((scope='personal' AND owner_user_id=$2 AND $3) OR scope='instance') ORDER BY scope='personal' DESC LIMIT 1")
        .bind(tenant()?).bind(actor).bind(personal).fetch_optional(conn).await?)
}

/// The latest dispatched or completed user turn text recorded for `conversation` in `org`.
/// Excludes `pending` (queued follow-up) and `rejected` rows so a queued message cannot
/// alter an in-flight turn's reasoning effort mid-turn.
pub(crate) async fn latest_turn_text(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    conversation: Uuid,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar::<_, Option<String>>(
        "SELECT request->>'text' \
         FROM backend_operations \
         WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' \
           AND state IN ('dispatching', 'unknown', 'complete') \
         ORDER BY updated_at DESC, operation_id DESC \
         LIMIT 1",
    )
    .bind(org)
    .bind(conversation)
    .fetch_optional(conn)
    .await?
    .flatten())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(efforts: &[&str], default: Option<&str>) -> Advertised {
        Advertised {
            efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
            default: default.map(str::to_owned),
        }
    }

    #[test]
    fn a_level_is_sent_only_to_a_model_that_advertises_it() {
        let particle = model(&EFFORTS, Some("high"));
        assert_eq!(
            applied(Some("low"), &particle),
            Applied {
                effort: Some("low".into()),
                max_output_tokens: 12_288
            }
        );
        let argon = model(&["low", "medium", "high"], Some("medium"));
        assert_eq!(
            applied(Some("max"), &argon),
            Applied {
                effort: None,
                max_output_tokens: 16_384
            }
        );
        assert_eq!(
            applied(Some("medium"), &Advertised::default()),
            Applied {
                effort: None,
                max_output_tokens: 16_384
            }
        );
    }

    #[test]
    fn output_follows_the_level_in_effect() {
        let particle = model(&EFFORTS, Some("high"));
        // No setting: the model reasons at its own default, so the call needs that much room.
        assert_eq!(applied(None, &particle).max_output_tokens, 32_768);
        let tokens: Vec<u64> = EFFORTS.iter().map(|effort| output_tokens(effort)).collect();
        assert!(tokens.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(tokens.last(), Some(&64_000));
    }

    #[test]
    fn delivery_asks_for_medium_and_discovery_for_its_setting() {
        assert_eq!(
            wanted("delivery", Some("max".into())).as_deref(),
            Some("medium")
        );
        assert_eq!(
            wanted("discovery", Some("low".into())).as_deref(),
            Some("low")
        );
        assert_eq!(wanted("discovery", None), None);
        assert_eq!(wanted("system", Some("low".into())), None);
    }

    #[test]
    fn classifies_chief_turns_into_low_medium_and_high() {
        for low in [
            "hi",
            "hey chief",
            "thanks!",
            "what threads are open?",
            "how do I connect GitHub?",
            "list recent decisions",
            // Word-boundary safety: substrings of cues must not escalate.
            "what is the prefix for this route?",
            "show me the contract file",
            "what does this explanation mean?",
        ] {
            assert_eq!(classify_turn(low), AutoEffort::Low, "expected Low: {low}");
        }

        for medium in [
            "Fix the login redirect bug",
            "Start a thread to add dark mode to Settings",
            "Explain why the webhook retry loop dropped events",
            "Can you investigate why the build took 8 minutes?",
            "Debug this:\n```\npanicked at src/main.rs:42\n```",
            "First question about threads.\n\nSecond paragraph with more context.",
            "- item one\n- item two",
            &"a ".repeat(80), // > 140 chars, < 900 chars
        ] {
            assert_eq!(
                classify_turn(medium),
                AutoEffort::Medium,
                "expected Medium: {medium}"
            );
        }

        let long_dense_bullets = format!(
            "{}\n- req 1\n- req 2\n- req 3\n- req 4\n- req 5",
            "context ".repeat(55)
        );
        let two_code_blocks = "Compare these:\n```\nfn a() {}\n```\nand\n```\nfn b() {}\n```";
        let very_long = "word ".repeat(200);
        for high in [
            "Do a root cause analysis of the race condition in session recovery",
            "Evaluate the architecture trade-offs between per-session and per-turn effort",
            "Draft a schema migration plan with backward compatibility guarantees",
            "We have a production outage and deadlock in the worker pool",
            "Run a security audit and threat model for the OAuth callback flow",
            long_dense_bullets.as_str(),
            two_code_blocks,
            very_long.as_str(),
        ] {
            assert_eq!(
                classify_turn(high),
                AutoEffort::High,
                "expected High: {high}"
            );
        }
    }

    #[test]
    fn auto_clamps_to_supported_thinking_preserving_efforts() {
        let full = model(&EFFORTS, Some("high"));
        assert_eq!(clamp_auto(AutoEffort::Low, &full).as_deref(), Some("low"));
        assert_eq!(
            clamp_auto(AutoEffort::Medium, &full).as_deref(),
            Some("medium")
        );
        assert_eq!(clamp_auto(AutoEffort::High, &full).as_deref(), Some("high"));

        // Model without `low` steps Low up to `medium` (never `none` or `minimal`).
        let no_low = model(&["none", "minimal", "medium", "high"], Some("high"));
        assert_eq!(
            clamp_auto(AutoEffort::Low, &no_low).as_deref(),
            Some("medium")
        );
        assert_eq!(
            clamp_auto(AutoEffort::High, &no_low).as_deref(),
            Some("high")
        );

        // Model without `high` clamps High down to `medium`.
        let no_high = model(&["low", "medium"], Some("medium"));
        assert_eq!(
            clamp_auto(AutoEffort::High, &no_high).as_deref(),
            Some("medium")
        );

        // Model with only `low` and `high` steps Medium to `high`.
        let low_high = model(&["low", "high"], Some("high"));
        assert_eq!(
            clamp_auto(AutoEffort::Medium, &low_high).as_deref(),
            Some("high")
        );

        // Non-thinking or unadvertised models never receive `none` or `minimal`.
        let non_thinking = model(&["none", "minimal"], Some("none"));
        assert_eq!(clamp_auto(AutoEffort::Low, &non_thinking), None);
        assert_eq!(clamp_auto(AutoEffort::High, &non_thinking), None);
        assert_eq!(clamp_auto(AutoEffort::Low, &Advertised::default()), None);
    }

    #[test]
    fn resolve_preserves_explicit_overrides_delivery_invariance_and_per_turn_auto() {
        let frontier = model(&EFFORTS, Some("high"));

        // Explicit Settings override always wins over Auto, regardless of turn text.
        assert_eq!(
            resolve("discovery", Some("high".into()), Some("hi"), &frontier,),
            Applied {
                effort: Some("high".into()),
                max_output_tokens: 32_768,
            }
        );
        assert_eq!(
            resolve(
                "discovery",
                Some("low".into()),
                Some("Do a root cause analysis of the architecture race condition"),
                &frontier,
            ),
            Applied {
                effort: Some("low".into()),
                max_output_tokens: 12_288,
            }
        );

        // An unsupported explicit saved override returns `effort: None` (model default)
        // and never falls through to Auto.
        let argon = model(&["low", "medium", "high"], Some("medium"));
        assert_eq!(
            resolve("discovery", Some("xhigh".into()), Some("hi"), &argon),
            Applied {
                effort: None,
                max_output_tokens: 16_384,
            }
        );

        // Delivery always stays fixed at medium regardless of saved setting or turn text.
        assert_eq!(
            resolve("delivery", Some("high".into()), Some("hi"), &frontier,),
            Applied {
                effort: Some("medium".into()),
                max_output_tokens: 16_384,
            }
        );
        assert_eq!(
            resolve(
                "delivery",
                None,
                Some("Do a root cause analysis of the architecture race condition"),
                &frontier,
            ),
            Applied {
                effort: Some("medium".into()),
                max_output_tokens: 16_384,
            }
        );

        // Auto per-turn resolution across turns of the same Chief conversation.
        let turns = [
            ("hi", "low", 12_288),
            ("Fix the webhook retry bug", "medium", 16_384),
            (
                "Do a root cause analysis of the deadlock and propose a migration plan",
                "high",
                32_768,
            ),
            ("thanks!", "low", 12_288),
        ];
        for (text, expected_effort, expected_tokens) in turns {
            assert_eq!(
                resolve("discovery", None, Some(text), &frontier),
                Applied {
                    effort: Some(expected_effort.into()),
                    max_output_tokens: expected_tokens,
                },
                "turn: {text}"
            );
        }

        // Absent or whitespace-only turn text falls back to model default.
        assert_eq!(
            resolve("discovery", None, None, &frontier),
            Applied {
                effort: None,
                max_output_tokens: 32_768,
            }
        );
        assert_eq!(
            resolve("discovery", None, Some("   "), &frontier),
            Applied {
                effort: None,
                max_output_tokens: 32_768,
            }
        );

        // System work is untouched by Auto.
        assert_eq!(
            resolve("system", None, Some("hi"), &frontier),
            Applied {
                effort: None,
                max_output_tokens: 32_768,
            }
        );
    }
}
