//! How much a model reasons for each job, and the output a call needs for it.
//!
//! A reasoning model counts its reasoning as output. A call therefore asks for enough
//! output to hold the reasoning of its level and then the answer or tool call. Chief's level
//! is the Discovery setting in Settings > Models (or Auto per-turn Jev classification when
//! unset); a thread's delivery agent uses medium.
use super::catalog::{EFFORTS, Reasoning as Advertised};
use super::*;
use crate::chat::ambient::decide::{Answer, Answers, Question};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// The level a thread's delivery agent asks for.
const DELIVERY: &str = "medium";
/// The output a call asks for when neither a setting nor the model names a level.
const UNSTATED: &str = "medium";
/// Jev choice question key for classifying a Chief turn's reasoning effort.
const EFFORT_QUESTION: &str = "effort";
/// Maximum user turn characters sent to Jev so large pastes stay within the latency budget.
const TURN_MAX_CHARS: usize = 4_000;
/// End-to-end latency budget for a Jev turn classification call.
const JEV_TIMEOUT: Duration = Duration::from_millis(2_500);
/// How long a classified turn tier stays cached for `(conversation_id, operation_id)`.
const TURN_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
/// How long an unconfigured/failed/timed-out classification stays cached so later steps of the
/// same multi-step turn do not stall again.
const TURN_CACHE_FALLBACK_TTL: Duration = Duration::from_secs(60);
/// Maximum number of `(conversation_id, operation_id)` entries kept in the in-memory cache.
const TURN_CACHE_MAX_ENTRIES: usize = 1_024;

/// Adaptive reasoning tier chosen for a Chief turn when Settings leaves Discovery effort unset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoEffort {
    Low,
    Medium,
    High,
}

impl AutoEffort {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// The active user turn recorded in `backend_operations` for a Chief conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Turn {
    pub operation_id: String,
    pub text: String,
}

type TurnCacheKey = (Uuid, String);

#[derive(Clone, Copy, Debug)]
struct CacheEntry {
    tier: Option<AutoEffort>,
    inserted_at: Instant,
    expires_at: Instant,
}

/// Bounded TTL cache mapping `(conversation_id, operation_id)` to the resolved Jev tier so
/// Jev is called at most once per user turn across all LLM steps of that turn.
pub(crate) struct TurnEffortCache {
    entries: Mutex<HashMap<TurnCacheKey, CacheEntry>>,
    max_entries: usize,
    hit_ttl: Duration,
    fallback_ttl: Duration,
}

impl TurnEffortCache {
    pub(crate) fn new(max_entries: usize, hit_ttl: Duration, fallback_ttl: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(1),
            hit_ttl,
            fallback_ttl,
        }
    }

    /// Returns `Some(tier)` on a live cache hit, or `None` on a miss / expired entry.
    pub(crate) fn get(&self, key: &TurnCacheKey) -> Option<Option<AutoEffort>> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(entry) = map.get(key) {
            if now < entry.expires_at {
                return Some(entry.tier);
            }
            map.remove(key);
        }
        None
    }

    /// Stores `tier` for `key`, pruning expired entries and evicting the oldest entry if full.
    pub(crate) fn insert(&self, key: TurnCacheKey, tier: Option<AutoEffort>) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if !map.contains_key(&key) && map.len() >= self.max_entries {
            map.retain(|_, entry| now < entry.expires_at);
            if map.len() >= self.max_entries
                && let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, entry)| entry.inserted_at)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        let ttl = if tier.is_some() {
            self.hit_ttl
        } else {
            self.fallback_ttl
        };
        map.insert(
            key,
            CacheEntry {
                tier,
                inserted_at: now,
                expires_at: now + ttl,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

fn turn_cache() -> &'static TurnEffortCache {
    static CACHE: OnceLock<TurnEffortCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        TurnEffortCache::new(
            TURN_CACHE_MAX_ENTRIES,
            TURN_CACHE_TTL,
            TURN_CACHE_FALLBACK_TTL,
        )
    })
}

#[cfg(test)]
type TestClassifier = Box<dyn Fn(&str, &[Question]) -> Result<Answers, String> + Send + Sync>;

#[cfg(test)]
fn test_classifier_slot() -> &'static Mutex<Option<TestClassifier>> {
    static SLOT: OnceLock<Mutex<Option<TestClassifier>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Installs (or clears when `None`) a deterministic Jev classifier for tests and clears the
/// shared turn cache so tests run without a live model broker.
#[cfg(test)]
pub(crate) fn set_classifier_for_test(
    classifier: Option<impl Fn(&str, &[Question]) -> Result<Answers, String> + Send + Sync + 'static>,
) {
    turn_cache().clear();
    let mut slot = test_classifier_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *slot = classifier.map(|f| Box::new(f) as TestClassifier);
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

/// Whether `advertised` supports at least one thinking-preserving Auto tier (`low`, `medium`,
/// or `high`). Models that advertise none skip Jev completely.
pub(crate) fn supports_auto(advertised: &Advertised) -> bool {
    advertised
        .efforts
        .iter()
        .any(|effort| matches!(effort.as_str(), "low" | "medium" | "high"))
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

/// Resolves the reasoning level and output token allowance for one model call from an
/// already-classified `auto_tier`.
///
/// Explicit Settings overrides (`saved == Some(...)`) always win for Discovery. Delivery always
/// asks for `medium`. When Discovery has no saved override and `auto_tier` is `Some`, the tier
/// is clamped to the model's advertised thinking-preserving levels; when `None`, the model stays
/// on its own default.
pub(crate) fn resolve_with_tier(
    work: &str,
    saved: Option<String>,
    auto_tier: Option<AutoEffort>,
    advertised: &Advertised,
) -> Applied {
    let explicit = wanted(work, saved);
    if explicit.is_some() || work != "discovery" {
        return applied(explicit.as_deref(), advertised);
    }
    let auto = auto_tier.and_then(|tier| clamp_auto(tier, advertised));
    applied(auto.as_deref(), advertised)
}

/// Groups Chief's live capability names by namespace prefix so Jev sees a concise, accurate
/// summary of what Chief can actually do without a stale hardcoded list.
pub(crate) fn format_capabilities(capabilities: &[String]) -> String {
    let mut groups: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for cap in capabilities {
        let cap = cap.trim();
        if cap.is_empty() {
            continue;
        }
        match cap.split_once('.') {
            Some((prefix, action)) => {
                groups.entry(prefix).or_default().insert(action);
            }
            None => {
                groups.entry(cap).or_default();
            }
        }
    }
    groups
        .into_iter()
        .map(|(group, actions)| {
            if actions.is_empty() {
                format!("- {group}")
            } else {
                let joined = actions.into_iter().collect::<Vec<_>>().join(", ");
                format!("- {group}: {joined}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Builds the state text sent to Jev for Chief turn effort classification, grounded in Chief's
/// actual capability catalog.
pub(crate) fn classification_state(turn_text: &str, capabilities: &[String]) -> String {
    let turn = truncate_chars(turn_text.trim(), TURN_MAX_CHARS);
    let caps = format_capabilities(capabilities);
    if caps.is_empty() {
        format!(
            "Chief is the project's Discovery assistant. Classify how much reasoning effort Chief needs for this user message based on how many capability and tool steps Chief is likely to take.\n\n\
             User message:\n\
             {turn}"
        )
    } else {
        format!(
            "Chief is the project's Discovery assistant. Classify how much reasoning effort Chief needs for this user message based on how many capability and tool steps Chief is likely to take.\n\n\
             Chief's available capabilities:\n\
             {caps}\n\n\
             User message:\n\
             {turn}"
        )
    }
}

/// Builds the single Jev choice question classifying a Chief turn into `low`, `medium`, or `high`.
pub(crate) fn classification_questions() -> Vec<Question> {
    vec![Question::Choice {
        key: EFFORT_QUESTION.into(),
        instructions: "How much reasoning effort does Chief need for this user message, based on how many capabilities and tool steps Chief is likely to need?".into(),
        options: vec![
            (
                "low".into(),
                "0-1 simple read or lookup capability, or a direct conversational reply (greeting, acknowledgement, quick status check, setup help).".into(),
            ),
            (
                "medium".into(),
                "2-4 capabilities, or moderate synthesis, drafting, scoping, or focused debugging across workspace context.".into(),
            ),
            (
                "high".into(),
                "Multi-step investigation, research, or planning across many capabilities, complex debugging, root-cause analysis, or architecture and trade-off evaluation.".into(),
            ),
        ],
    }]
}

/// Parses Jev's probability distribution for the `effort` choice question into an `AutoEffort`.
/// Returns `None` when the answer is missing, malformed, or assigns no positive probability to
/// any valid tier, letting the caller fall back safely to the model's own default.
pub(crate) fn parse_jev_effort(answers: &Answers) -> Option<AutoEffort> {
    let probs = match answers.get(EFFORT_QUESTION) {
        Some(Answer::Choice(map)) => map,
        _ => return None,
    };
    let candidates = [
        (AutoEffort::Low, "low"),
        (AutoEffort::Medium, "medium"),
        (AutoEffort::High, "high"),
    ];
    let best = candidates
        .into_iter()
        .filter_map(|(tier, key)| {
            let p = probs.get(key).copied()?;
            (p.is_finite() && p >= 0.0).then_some((tier, p))
        })
        // `max_by` keeps the later element on an exact tie, preferring higher effort over under-thinking.
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    (best.1 > 0.0).then_some(best.0)
}

/// Classifies `turn` through `ask`, using `cache` keyed by `(conversation_id, turn.operation_id)`
/// and enforcing `timeout`. Never returns an error: unconfigured/failed/timed-out calls log and
/// return `None` (safe fallback to model default), and cache `None` briefly so later steps of the
/// same multi-step turn do not stall again.
pub(crate) async fn classify_turn_with<F, Fut>(
    cache: &TurnEffortCache,
    conversation_id: Uuid,
    turn: &Turn,
    capabilities: &[String],
    timeout: Duration,
    ask: F,
) -> Option<AutoEffort>
where
    F: FnOnce(String, Vec<Question>) -> Fut,
    Fut: Future<Output = Result<Answers, String>>,
{
    if turn.text.trim().is_empty() {
        return None;
    }
    let key = (conversation_id, turn.operation_id.clone());
    if let Some(cached) = cache.get(&key) {
        return cached;
    }
    let prompt_state = classification_state(&turn.text, capabilities);
    let questions = classification_questions();
    let tier = match tokio::time::timeout(timeout, ask(prompt_state, questions)).await {
        Ok(Ok(answers)) => {
            let parsed = parse_jev_effort(&answers);
            match parsed {
                Some(tier) => tracing::debug!(
                    %conversation_id,
                    operation_id = %turn.operation_id,
                    tier = tier.as_str(),
                    "chief reasoning effort: classified turn"
                ),
                None => tracing::debug!(
                    %conversation_id,
                    operation_id = %turn.operation_id,
                    "chief reasoning effort: decision model returned no usable tier; using model default"
                ),
            }
            parsed
        }
        Ok(Err(error)) => {
            if error.starts_with("not_configured") {
                tracing::debug!(
                    %conversation_id,
                    operation_id = %turn.operation_id,
                    %error,
                    "chief reasoning effort: decision model not configured; using model default"
                );
            } else {
                tracing::info!(
                    %conversation_id,
                    operation_id = %turn.operation_id,
                    %error,
                    "chief reasoning effort: decision model failed; using model default"
                );
            }
            None
        }
        Err(_) => {
            tracing::info!(
                %conversation_id,
                operation_id = %turn.operation_id,
                timeout_ms = timeout.as_millis() as u64,
                "chief reasoning effort: decision model timed out; using model default"
            );
            None
        }
    };
    cache.insert(key, tier);
    tier
}

/// Builds the model-broker decision attribution payload using only broker-permitted tags
/// (`organization`, `project`, `channel`, `tier`).
pub(crate) fn decision_attribution(org: Uuid, project: Option<Uuid>) -> Value {
    let mut attribution = json!({
        "organization": org,
        "tier": "chief_reasoning_effort",
    });
    if let Some(project) = project {
        attribution["project"] = json!(project);
    }
    attribution
}

/// Classifies `turn` for Chief using the instance's configured Decisions model (Jev) with
/// per-turn caching keyed by `(conversation_id, turn.operation_id)`.
pub(crate) async fn classify_turn(
    state: &AppState,
    context: &ExecutionContext,
    conversation_id: Uuid,
    turn: &Turn,
) -> Option<AutoEffort> {
    let fallback_caps;
    let capabilities: &[String] = if context.capabilities.is_empty() {
        fallback_caps = crate::intelligence::discovery_capabilities();
        &fallback_caps
    } else {
        &context.capabilities
    };
    let attribution = decision_attribution(context.organization_id, context.project_id);
    let pool = state.pool.clone();
    let org = context.organization_id;
    let project = context.project_id;
    classify_turn_with(
        turn_cache(),
        conversation_id,
        turn,
        capabilities,
        JEV_TIMEOUT,
        move |prompt_state, questions| async move {
            #[cfg(test)]
            {
                let maybe_result = {
                    let guard = test_classifier_slot()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    guard.as_ref().map(|f| f(&prompt_state, &questions))
                };
                if let Some(result) = maybe_result {
                    return result;
                }
            }
            crate::chat::ambient::ask_decision_model(
                &pool,
                org,
                project,
                &prompt_state,
                &questions,
                attribution,
            )
            .await
        },
    )
    .await
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max_chars - 1).collect();
    match chars.next() {
        None => out,
        Some(last) if chars.next().is_none() => {
            out.push(last);
            out
        }
        Some(_) => {
            out.push('…');
            out
        }
    }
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

/// The latest dispatched or completed user turn `(operation_id, text)` recorded for
/// `conversation` in `org`. Excludes `pending` (queued follow-up) and `rejected` rows so a
/// queued message cannot alter an in-flight turn's reasoning effort mid-turn.
pub(crate) async fn latest_turn(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    conversation: Uuid,
) -> AppResult<Option<Turn>> {
    let row = sqlx::query(
        "SELECT operation_id, request->>'text' AS text \
         FROM backend_operations \
         WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' \
           AND state IN ('dispatching', 'unknown', 'complete') \
         ORDER BY updated_at DESC, operation_id DESC \
         LIMIT 1",
    )
    .bind(org)
    .bind(conversation)
    .fetch_optional(conn)
    .await?;
    Ok(row.and_then(|row| {
        let operation_id: String = row.get("operation_id");
        let text: Option<String> = row.get("text");
        let text = text?.trim().to_owned();
        if text.is_empty() {
            None
        } else {
            Some(Turn { operation_id, text })
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn model(efforts: &[&str], default: Option<&str>) -> Advertised {
        Advertised {
            efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
            default: default.map(str::to_owned),
        }
    }

    fn choice_answers(low: f64, medium: f64, high: f64) -> Answers {
        Answers::from([(
            EFFORT_QUESTION.into(),
            Answer::Choice(BTreeMap::from([
                ("low".into(), low),
                ("medium".into(), medium),
                ("high".into(), high),
            ])),
        )])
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
    fn prompt_is_grounded_in_chiefs_actual_discovery_capabilities() {
        let caps = crate::intelligence::discovery_capabilities();
        let state = classification_state("Investigate the checkout 500s in Signals", &caps);
        assert!(state.contains("Chief's available capabilities:"));
        assert!(state.contains("- signals: inspect, investigate, lookup_error"));
        assert!(state.contains("- knowledge:"));
        assert!(state.contains("- workspace:"));
        assert!(state.contains("- source:"));
        assert!(state.contains("Investigate the checkout 500s in Signals"));
        // Thread-only delivery capabilities are excluded from Chief's Discovery catalog.
        assert!(!state.contains("team.coding"));
        assert!(!state.contains("team.source.submit"));

        let questions = classification_questions();
        assert_eq!(questions.len(), 1);
        match &questions[0] {
            Question::Choice { key, options, .. } => {
                assert_eq!(key, EFFORT_QUESTION);
                let keys: Vec<&str> = options.iter().map(|(k, _)| k.as_str()).collect();
                assert_eq!(keys, vec!["low", "medium", "high"]);
            }
            other => panic!("expected Choice question, got {other:?}"),
        }
    }

    #[test]
    fn parses_jev_effort_answers_and_falls_back_on_missing_or_invalid() {
        assert_eq!(
            parse_jev_effort(&choice_answers(0.85, 0.10, 0.05)),
            Some(AutoEffort::Low)
        );
        assert_eq!(
            parse_jev_effort(&choice_answers(0.10, 0.70, 0.20)),
            Some(AutoEffort::Medium)
        );
        assert_eq!(
            parse_jev_effort(&choice_answers(0.05, 0.15, 0.80)),
            Some(AutoEffort::High)
        );
        // Exact tie prefers higher effort over under-thinking.
        assert_eq!(
            parse_jev_effort(&choice_answers(0.50, 0.50, 0.0)),
            Some(AutoEffort::Medium)
        );
        assert_eq!(
            parse_jev_effort(&choice_answers(0.0, 0.50, 0.50)),
            Some(AutoEffort::High)
        );
        // Missing question, wrong answer type, unknown keys, NaN, or all-zero fall back to None.
        assert_eq!(parse_jev_effort(&Answers::new()), None);
        assert_eq!(
            parse_jev_effort(&Answers::from([(
                EFFORT_QUESTION.into(),
                Answer::YesNo(0.9),
            )])),
            None
        );
        assert_eq!(
            parse_jev_effort(&Answers::from([(
                EFFORT_QUESTION.into(),
                Answer::Choice(BTreeMap::from([("turbo".into(), 1.0)])),
            )])),
            None
        );
        assert_eq!(parse_jev_effort(&choice_answers(0.0, 0.0, 0.0)), None);
        assert_eq!(
            parse_jev_effort(&choice_answers(f64::NAN, f64::INFINITY, -0.5)),
            None
        );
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

        // Non-thinking or unadvertised models never receive `none` or `minimal` and skip Auto.
        let non_thinking = model(&["none", "minimal"], Some("none"));
        assert!(!supports_auto(&non_thinking));
        assert_eq!(clamp_auto(AutoEffort::Low, &non_thinking), None);
        assert_eq!(clamp_auto(AutoEffort::High, &non_thinking), None);
        assert!(!supports_auto(&Advertised::default()));
        assert_eq!(clamp_auto(AutoEffort::Low, &Advertised::default()), None);
    }

    #[test]
    fn resolve_preserves_explicit_overrides_delivery_invariance_and_auto_tiers() {
        let frontier = model(&EFFORTS, Some("high"));

        // Explicit Settings override always wins over Auto.
        assert_eq!(
            resolve_with_tier(
                "discovery",
                Some("high".into()),
                Some(AutoEffort::Low),
                &frontier,
            ),
            Applied {
                effort: Some("high".into()),
                max_output_tokens: 32_768,
            }
        );
        assert_eq!(
            resolve_with_tier(
                "discovery",
                Some("low".into()),
                Some(AutoEffort::High),
                &frontier,
            ),
            Applied {
                effort: Some("low".into()),
                max_output_tokens: 12_288,
            }
        );

        // Unsupported explicit saved override returns `effort: None` (model default) and never
        // falls through to Auto.
        let argon = model(&["low", "medium", "high"], Some("medium"));
        assert_eq!(
            resolve_with_tier(
                "discovery",
                Some("xhigh".into()),
                Some(AutoEffort::Low),
                &argon,
            ),
            Applied {
                effort: None,
                max_output_tokens: 16_384,
            }
        );

        // Delivery always stays fixed at medium regardless of saved setting or auto tier.
        assert_eq!(
            resolve_with_tier(
                "delivery",
                Some("high".into()),
                Some(AutoEffort::Low),
                &frontier,
            ),
            Applied {
                effort: Some("medium".into()),
                max_output_tokens: 16_384,
            }
        );
        assert_eq!(
            resolve_with_tier("delivery", None, Some(AutoEffort::High), &frontier),
            Applied {
                effort: Some("medium".into()),
                max_output_tokens: 16_384,
            }
        );

        // Auto tiers scale `max_output_tokens` via `output_tokens`.
        for (tier, expected_effort, expected_tokens) in [
            (AutoEffort::Low, "low", 12_288),
            (AutoEffort::Medium, "medium", 16_384),
            (AutoEffort::High, "high", 32_768),
        ] {
            assert_eq!(
                resolve_with_tier("discovery", None, Some(tier), &frontier),
                Applied {
                    effort: Some(expected_effort.into()),
                    max_output_tokens: expected_tokens,
                }
            );
        }

        // Absent Auto tier (unconfigured / error / timeout) leaves the model on its own default.
        assert_eq!(
            resolve_with_tier("discovery", None, None, &frontier),
            Applied {
                effort: None,
                max_output_tokens: 32_768,
            }
        );

        // System work is untouched by Auto.
        assert_eq!(
            resolve_with_tier("system", None, Some(AutoEffort::Low), &frontier),
            Applied {
                effort: None,
                max_output_tokens: 32_768,
            }
        );
    }

    #[tokio::test]
    async fn caches_jev_tier_per_conversation_and_operation_id() {
        let cache = TurnEffortCache::new(16, Duration::from_secs(60), Duration::from_secs(30));
        let conv_a = Uuid::new_v4();
        let conv_b = Uuid::new_v4();
        let caps = crate::intelligence::discovery_capabilities();
        let calls = Arc::new(AtomicUsize::new(0));

        let turn_1 = Turn {
            operation_id: "op-1".into(),
            text: "List open threads".into(),
        };

        // Step 1 of turn 1 calls Jev once.
        let calls_ref = calls.clone();
        let first = classify_turn_with(
            &cache,
            conv_a,
            &turn_1,
            &caps,
            Duration::from_secs(1),
            move |_state, _q| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(choice_answers(0.9, 0.08, 0.02)) }
            },
        )
        .await;
        assert_eq!(first, Some(AutoEffort::Low));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Steps 2 & 3 of the same turn hit the cache and never invoke Jev again.
        for _ in 0..2 {
            let calls_ref = calls.clone();
            let cached = classify_turn_with(
                &cache,
                conv_a,
                &turn_1,
                &caps,
                Duration::from_secs(1),
                move |_state, _q| {
                    calls_ref.fetch_add(1, Ordering::SeqCst);
                    async { Ok(choice_answers(0.0, 0.0, 1.0)) }
                },
            )
            .await;
            assert_eq!(cached, Some(AutoEffort::Low));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // A new operation_id on the same conversation re-evaluates Jev.
        let turn_2 = Turn {
            operation_id: "op-2".into(),
            text: "Investigate the auth race condition across Studio and Signals".into(),
        };
        let calls_ref = calls.clone();
        let second = classify_turn_with(
            &cache,
            conv_a,
            &turn_2,
            &caps,
            Duration::from_secs(1),
            move |_state, _q| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(choice_answers(0.05, 0.15, 0.80)) }
            },
        )
        .await;
        assert_eq!(second, Some(AutoEffort::High));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // A different conversation with the same operation_id gets its own cache entry.
        let calls_ref = calls.clone();
        let other_conv = classify_turn_with(
            &cache,
            conv_b,
            &turn_1,
            &caps,
            Duration::from_secs(1),
            move |_state, _q| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(choice_answers(0.10, 0.80, 0.10)) }
            },
        )
        .await;
        assert_eq!(other_conv, Some(AutoEffort::Medium));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn timeout_and_unconfigured_jev_fall_back_safely_and_cache_per_turn() {
        let cache = TurnEffortCache::new(8, Duration::from_secs(60), Duration::from_secs(30));
        let conv = Uuid::new_v4();
        let caps = crate::intelligence::discovery_capabilities();

        // 1. Timeout returns None without stalling and caches None for subsequent steps.
        let timeout_turn = Turn {
            operation_id: "op-timeout".into(),
            text: "Plan the migration".into(),
        };
        let timeout_calls = Arc::new(AtomicUsize::new(0));
        let tc = timeout_calls.clone();
        let timed_out = classify_turn_with(
            &cache,
            conv,
            &timeout_turn,
            &caps,
            Duration::from_millis(25),
            move |_state, _q| {
                tc.fetch_add(1, Ordering::SeqCst);
                async {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    Ok(choice_answers(0.0, 0.0, 1.0))
                }
            },
        )
        .await;
        assert_eq!(timed_out, None);
        assert_eq!(timeout_calls.load(Ordering::SeqCst), 1);

        // Step 2 of the timed-out turn immediately hits cache without calling Jev again.
        let tc = timeout_calls.clone();
        let step_2 = classify_turn_with(
            &cache,
            conv,
            &timeout_turn,
            &caps,
            Duration::from_millis(25),
            move |_state, _q| {
                tc.fetch_add(1, Ordering::SeqCst);
                async { Ok(choice_answers(0.0, 0.0, 1.0)) }
            },
        )
        .await;
        assert_eq!(step_2, None);
        assert_eq!(timeout_calls.load(Ordering::SeqCst), 1);

        // 2. `not_configured` error returns None safely.
        let unconfigured_turn = Turn {
            operation_id: "op-unconfigured".into(),
            text: "Hello Chief".into(),
        };
        let unconfigured = classify_turn_with(
            &cache,
            conv,
            &unconfigured_turn,
            &caps,
            Duration::from_secs(1),
            |_state, _q| async { Err("not_configured: no broker authority".to_owned()) },
        )
        .await;
        assert_eq!(unconfigured, None);
    }

    #[test]
    fn turn_cache_enforces_bounded_size_and_ttl() {
        let cache = TurnEffortCache::new(2, Duration::from_secs(60), Duration::from_secs(60));
        let conv = Uuid::new_v4();
        cache.insert((conv, "op-1".into()), Some(AutoEffort::Low));
        cache.insert((conv, "op-2".into()), Some(AutoEffort::Medium));
        assert_eq!(cache.len(), 2);
        // Inserting a 3rd entry evicts the oldest (`op-1`).
        cache.insert((conv, "op-3".into()), Some(AutoEffort::High));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&(conv, "op-1".into())), None);
        assert_eq!(
            cache.get(&(conv, "op-2".into())),
            Some(Some(AutoEffort::Medium))
        );
        assert_eq!(
            cache.get(&(conv, "op-3".into())),
            Some(Some(AutoEffort::High))
        );

        // Expired entries are dropped on read.
        let short_ttl = TurnEffortCache::new(4, Duration::ZERO, Duration::ZERO);
        short_ttl.insert((conv, "op-exp".into()), Some(AutoEffort::Low));
        assert_eq!(short_ttl.get(&(conv, "op-exp".into())), None);
    }

    #[test]
    fn decision_attribution_only_emits_broker_allowed_tags() {
        const ALLOWED: [&str; 4] = ["organization", "project", "channel", "tier"];
        let org = Uuid::new_v4();
        let project = Uuid::new_v4();

        for attr in [
            decision_attribution(org, None),
            decision_attribution(org, Some(project)),
        ] {
            let map = attr.as_object().expect("attribution must be a JSON object");
            assert!(
                map.keys().all(|k| ALLOWED.contains(&k.as_str())),
                "unexpected attribution keys: {:?}",
                map.keys().collect::<Vec<_>>()
            );
            for (k, v) in map {
                let s = v.as_str().unwrap_or_else(|| panic!("tag {k} must be a string"));
                assert!((1..=512).contains(&s.len()), "tag {k} length out of range");
            }
            assert_eq!(map["organization"], org.to_string());
            assert_eq!(map["tier"], "chief_reasoning_effort");
        }
        assert!(decision_attribution(org, None).get("project").is_none());
        assert_eq!(
            decision_attribution(org, Some(project))["project"],
            project.to_string()
        );
    }

    #[test]
    fn truncate_chars_bounds_input_without_overreading() {
        assert_eq!(truncate_chars("hello", 0), "");
        assert_eq!(truncate_chars("hello", 5), "hello");
        assert_eq!(truncate_chars("hello", 10), "hello");
        assert_eq!(truncate_chars("hello world", 5), "hell…");
        assert_eq!(truncate_chars("a", 1), "a");
        assert_eq!(truncate_chars("ab", 1), "…");
    }
}
