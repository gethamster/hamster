//! How much a model reasons for each job, and the output a call needs for it.
//!
//! A reasoning model counts its reasoning as output. A call therefore asks for enough
//! output to hold the reasoning of its level and then the answer or tool call. Chief's level
//! is the Discovery setting in Settings → Personal → Inference (Models tab) (or Auto once-per-session Jev classification
//! when unset); a thread's delivery agent uses medium.
use super::catalog::{EFFORTS, Reasoning as Advertised};
use super::*;
use crate::chat::ambient::decide::{Answer, Answers, Question};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// The level a thread's delivery agent asks for.
const DELIVERY: &str = "medium";
/// The output a call asks for when neither a setting nor the model names a level.
const UNSTATED: &str = "medium";
/// Jev choice question key for classifying a Chief session's reasoning effort.
const EFFORT_QUESTION: &str = "effort";
/// Maximum opening user prompt characters sent to Jev so large pastes stay within the latency
/// budget.
const PROMPT_MAX_CHARS: usize = 4_000;
/// End-to-end latency budget for a Jev session classification call.
const JEV_TIMEOUT: Duration = Duration::from_millis(2_500);
/// How long a classified session tier (or fallback) stays cached for `conversation_id`.
const SESSION_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Maximum number of `conversation_id` entries kept in the in-memory session cache.
const SESSION_CACHE_MAX_ENTRIES: usize = 4_096;

/// Adaptive reasoning tier chosen once for a Chief session when Settings leaves Discovery effort
/// unset.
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

#[derive(Clone, Copy, Debug)]
struct CacheEntry {
    tier: Option<AutoEffort>,
    inserted_at: Instant,
    expires_at: Instant,
}

struct InflightEntry {
    lock: Arc<tokio::sync::Mutex<()>>,
    waiters: usize,
}

/// Bounded TTL cache mapping `conversation_id` to the resolved Jev tier, with per-session
/// single-flight deduplication so Jev is called at most once per Chief conversation.
pub(crate) struct SessionEffortCache {
    entries: Mutex<HashMap<Uuid, CacheEntry>>,
    inflight: Mutex<HashMap<Uuid, InflightEntry>>,
    max_entries: usize,
    hit_ttl: Duration,
    fallback_ttl: Duration,
}

struct InflightGuard<'a> {
    cache: &'a SessionEffortCache,
    conversation_id: Uuid,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        let mut inflight = self
            .cache
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = inflight.get_mut(&self.conversation_id)
            && Arc::ptr_eq(&entry.lock, &self.lock)
        {
            entry.waiters = entry.waiters.saturating_sub(1);
            if entry.waiters == 0 {
                inflight.remove(&self.conversation_id);
            }
        }
    }
}

impl SessionEffortCache {
    pub(crate) fn new(max_entries: usize, hit_ttl: Duration, fallback_ttl: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(1),
            hit_ttl,
            fallback_ttl,
        }
    }

    /// Returns `Some(tier)` on a live cache hit, or `None` on a miss / expired entry.
    pub(crate) fn get(&self, conversation_id: Uuid) -> Option<Option<AutoEffort>> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(entry) = map.get(&conversation_id) {
            if now < entry.expires_at {
                return Some(entry.tier);
            }
            map.remove(&conversation_id);
        }
        None
    }

    /// Stores `tier` for `conversation_id`, pruning expired entries and evicting the oldest entry
    /// if full.
    pub(crate) fn insert(&self, conversation_id: Uuid, tier: Option<AutoEffort>) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if !map.contains_key(&conversation_id) && map.len() >= self.max_entries {
            map.retain(|_, entry| now < entry.expires_at);
            if map.len() >= self.max_entries
                && let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, entry)| entry.inserted_at)
                    .map(|(k, _)| *k)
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
            conversation_id,
            CacheEntry {
                tier,
                inserted_at: now,
                expires_at: now + ttl,
            },
        );
    }

    fn acquire_inflight(&self, conversation_id: Uuid) -> InflightGuard<'_> {
        let lock = {
            let mut inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            let entry = inflight
                .entry(conversation_id)
                .or_insert_with(|| InflightEntry {
                    lock: Arc::new(tokio::sync::Mutex::new(())),
                    waiters: 0,
                });
            entry.waiters += 1;
            entry.lock.clone()
        };
        InflightGuard {
            cache: self,
            conversation_id,
            lock,
        }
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
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

fn session_cache() -> &'static SessionEffortCache {
    static CACHE: OnceLock<SessionEffortCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        SessionEffortCache::new(
            SESSION_CACHE_MAX_ENTRIES,
            SESSION_CACHE_TTL,
            SESSION_CACHE_TTL,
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
/// shared session cache so tests run without a live model broker.
#[cfg(test)]
pub(crate) fn set_classifier_for_test(
    classifier: Option<
        impl Fn(&str, &[Question]) -> Result<Answers, String> + Send + Sync + 'static,
    >,
) {
    session_cache().clear();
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
        "high" | "xhigh" => 49_152,
        "max" => 64_000,
        _ => 24_576,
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
/// is clamped to the model's advertised thinking-preserving levels; when `None` (Jev skipped or
/// unavailable), Discovery falls back to `medium` for reasoning-capable models (so models whose
/// own default is `high`, like `particle-1`, do not over-reason on Auto), while non-reasoning
/// models stay on their own default.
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
    let auto = auto_tier
        .or_else(|| supports_auto(advertised).then_some(AutoEffort::Medium))
        .and_then(|tier| clamp_auto(tier, advertised));
    applied(auto.as_deref(), advertised)
}

/// Resolves reasoning effort for a call, invoking `classify` only when `work` is `"discovery"`,
/// no explicit Settings override is saved, the model supports Auto, and `conversation_id` is
/// present.
pub(crate) async fn resolve_for_call<F, Fut>(
    work: &str,
    saved: Option<String>,
    advertised: &Advertised,
    conversation_id: Option<Uuid>,
    classify: F,
) -> AppResult<Applied>
where
    F: FnOnce(Uuid) -> Fut,
    Fut: Future<Output = AppResult<Option<AutoEffort>>>,
{
    let auto_tier = if work == "discovery"
        && saved.is_none()
        && supports_auto(advertised)
        && let Some(conversation_id) = conversation_id
    {
        classify(conversation_id).await?
    } else {
        None
    };
    Ok(resolve_with_tier(work, saved, auto_tier, advertised))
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

/// Builds the state text sent to Jev for once-per-session Chief effort classification, grounded
/// in Chief's actual capability catalog.
pub(crate) fn classification_state(prompt_text: &str, capabilities: &[String]) -> String {
    let prompt = truncate_chars(prompt_text.trim(), PROMPT_MAX_CHARS);
    let caps = format_capabilities(capabilities);
    if caps.is_empty() {
        format!(
            "Chief is the project's Discovery assistant. Classify how much reasoning effort Chief needs for this session based on its opening user message and how many capability and tool steps Chief is likely to take.\n\n\
             User message:\n\
             {prompt}"
        )
    } else {
        format!(
            "Chief is the project's Discovery assistant. Classify how much reasoning effort Chief needs for this session based on its opening user message and how many capability and tool steps Chief is likely to take.\n\n\
             Chief's available capabilities:\n\
             {caps}\n\n\
             User message:\n\
             {prompt}"
        )
    }
}

/// Builds the single Jev choice question classifying a Chief session into `low`, `medium`, or
/// `high`.
pub(crate) fn classification_questions() -> Vec<Question> {
    vec![Question::Choice {
        key: EFFORT_QUESTION.into(),
        instructions: "How much reasoning effort does Chief need for this session, based on how many capabilities and tool steps Chief is likely to need?".into(),
        options: vec![
            (
                "low".into(),
                "0-1 simple read or lookup capability, or a direct conversational reply (greeting, acknowledgement, quick status check, setup help).".into(),
            ),
            (
                "medium".into(),
                "2-4 capabilities, interactive HTML prototypes, UI mockups, or single-file demos and games, or moderate synthesis, drafting, scoping, or focused debugging across workspace context.".into(),
            ),
            (
                "high".into(),
                "Multi-step investigation, research, or planning across many capabilities, complex debugging, root-cause analysis, or architecture and trade-off evaluation (not standalone HTML prototypes or UI mockups).".into(),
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

/// Classifies a Chief session once through `ask`, using `cache` keyed by `conversation_id`
/// with per-session single-flight deduplication and enforcing `timeout`.
///
/// On a cache hit, both `load_prompt` and `ask` are skipped completely so subsequent turns do
/// zero DB queries and zero model calls. Never returns an error from Jev: unconfigured, failed,
/// or timed-out calls log and return `Ok(None)` (safe fallback to model default), caching `None`
/// for the session so later turns do not retry Jev.
pub(crate) async fn classify_session_with<L, LFut, F, Fut>(
    cache: &SessionEffortCache,
    conversation_id: Uuid,
    capabilities: &[String],
    timeout: Duration,
    load_prompt: L,
    ask: F,
) -> AppResult<Option<AutoEffort>>
where
    L: FnOnce() -> LFut,
    LFut: Future<Output = AppResult<Option<String>>>,
    F: FnOnce(String, Vec<Question>) -> Fut,
    Fut: Future<Output = Result<Answers, String>>,
{
    if let Some(cached) = cache.get(conversation_id) {
        return Ok(cached);
    }
    let inflight = cache.acquire_inflight(conversation_id);
    let _guard = inflight.lock.lock().await;
    if let Some(cached) = cache.get(conversation_id) {
        return Ok(cached);
    }
    let Some(prompt_text) = load_prompt().await? else {
        return Ok(None);
    };
    let prompt_text = prompt_text.trim();
    if prompt_text.is_empty() {
        return Ok(None);
    }
    let prompt_state = classification_state(prompt_text, capabilities);
    let questions = classification_questions();
    let tier = match tokio::time::timeout(timeout, ask(prompt_state, questions)).await {
        Ok(Ok(answers)) => {
            let parsed = parse_jev_effort(&answers);
            match parsed {
                Some(tier) => tracing::debug!(
                    %conversation_id,
                    tier = tier.as_str(),
                    "chief reasoning effort: classified session"
                ),
                None => tracing::debug!(
                    %conversation_id,
                    "chief reasoning effort: decision model returned no usable tier; using model default"
                ),
            }
            parsed
        }
        Ok(Err(error)) => {
            if error.starts_with("not_configured") {
                tracing::debug!(
                    %conversation_id,
                    %error,
                    "chief reasoning effort: decision model not configured; using model default"
                );
            } else {
                tracing::info!(
                    %conversation_id,
                    %error,
                    "chief reasoning effort: decision model failed; using model default"
                );
            }
            None
        }
        Err(_) => {
            tracing::info!(
                %conversation_id,
                timeout_ms = timeout.as_millis() as u64,
                "chief reasoning effort: decision model timed out; using model default"
            );
            None
        }
    };
    cache.insert(conversation_id, tier);
    Ok(tier)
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

/// Classifies a Chief session once using the instance's configured Decisions model (Jev) with
/// session caching keyed by `conversation_id`. On a cache hit, neither `backend_operations` nor
/// Jev is queried.
pub(crate) async fn classify_session(
    state: &AppState,
    context: &ExecutionContext,
    conversation_id: Uuid,
) -> AppResult<Option<AutoEffort>> {
    let fallback_caps;
    let capabilities: &[String] = if context.capabilities.is_empty() {
        fallback_caps = crate::intelligence::discovery_capabilities();
        &fallback_caps
    } else {
        &context.capabilities
    };
    let attribution = decision_attribution(context.organization_id, context.project_id);
    let prompt_pool = state.pool.clone();
    let jev_pool = state.pool.clone();
    let org = context.organization_id;
    let project = context.project_id;
    classify_session_with(
        session_cache(),
        conversation_id,
        capabilities,
        JEV_TIMEOUT,
        move || async move {
            let mut conn = prompt_pool.acquire().await?;
            opening_prompt(&mut conn, org, conversation_id).await
        },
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
                &jev_pool,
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

/// The opening dispatched or completed user message recorded for `conversation` in `org`.
/// Excludes `pending` (queued follow-up), `rejected`, and blank rows.
pub(crate) async fn opening_prompt(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    conversation: Uuid,
) -> AppResult<Option<String>> {
    let text: Option<String> = sqlx::query_scalar(
        "SELECT request->>'text' AS text \
         FROM backend_operations \
         WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' \
           AND state IN ('dispatching', 'unknown', 'complete') \
           AND NULLIF(BTRIM(request->>'text'), '') IS NOT NULL \
         ORDER BY updated_at ASC, operation_id ASC \
         LIMIT 1",
    )
    .bind(org)
    .bind(conversation)
    .fetch_optional(conn)
    .await?;
    Ok(text.and_then(|text| {
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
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
                max_output_tokens: 24_576
            }
        );
        assert_eq!(
            applied(Some("medium"), &Advertised::default()),
            Applied {
                effort: None,
                max_output_tokens: 24_576
            }
        );
    }

    #[test]
    fn output_follows_the_level_in_effect() {
        let particle = model(&EFFORTS, Some("high"));
        // No setting: the model reasons at its own default, so the call needs that much room.
        assert_eq!(applied(None, &particle).max_output_tokens, 49_152);
        assert_eq!(output_tokens("medium"), 24_576);
        assert_eq!(output_tokens("high"), 49_152);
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
                let medium_desc = &options[1].1;
                assert!(
                    medium_desc.contains("HTML prototypes")
                        && medium_desc.contains("UI mockups")
                        && medium_desc.contains("single-file demos"),
                    "medium Jev option must guide prototypes/mockups/demos to medium: {medium_desc}"
                );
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

        // Explicit Settings override always wins over Auto (including explicit `high` -> 49,152).
        assert_eq!(
            resolve_with_tier(
                "discovery",
                Some("high".into()),
                Some(AutoEffort::Low),
                &frontier,
            ),
            Applied {
                effort: Some("high".into()),
                max_output_tokens: 49_152,
            }
        );
        assert_eq!(
            resolve_with_tier("discovery", Some("high".into()), None, &frontier),
            Applied {
                effort: Some("high".into()),
                max_output_tokens: 49_152,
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
                max_output_tokens: 24_576,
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
                max_output_tokens: 24_576,
            }
        );
        assert_eq!(
            resolve_with_tier("delivery", None, Some(AutoEffort::High), &frontier),
            Applied {
                effort: Some("medium".into()),
                max_output_tokens: 24_576,
            }
        );

        // Auto tiers scale `max_output_tokens` via `output_tokens`.
        for (tier, expected_effort, expected_tokens) in [
            (AutoEffort::Low, "low", 12_288),
            (AutoEffort::Medium, "medium", 24_576),
            (AutoEffort::High, "high", 49_152),
        ] {
            assert_eq!(
                resolve_with_tier("discovery", None, Some(tier), &frontier),
                Applied {
                    effort: Some(expected_effort.into()),
                    max_output_tokens: expected_tokens,
                }
            );
        }

        // Absent Auto tier (Jev skipped / unconfigured / error / timeout) falls back to `medium`
        // for reasoning-capable models (even when the model's own default is `high`, like
        // `particle-1`).
        assert_eq!(
            resolve_with_tier("discovery", None, None, &frontier),
            Applied {
                effort: Some("medium".into()),
                max_output_tokens: 24_576,
            }
        );

        // System work is untouched by Auto.
        assert_eq!(
            resolve_with_tier("system", None, Some(AutoEffort::Low), &frontier),
            Applied {
                effort: None,
                max_output_tokens: 49_152,
            }
        );
    }

    #[tokio::test]
    async fn caches_jev_tier_once_per_session_and_skips_prompt_load_on_later_turns() {
        let cache = SessionEffortCache::new(16, Duration::from_secs(60), Duration::from_secs(60));
        let conv_a = Uuid::new_v4();
        let conv_b = Uuid::new_v4();
        let caps = crate::intelligence::discovery_capabilities();
        let jev_calls = Arc::new(AtomicUsize::new(0));
        let prompt_loads = Arc::new(AtomicUsize::new(0));

        // Turn 1 of conv_a loads the opening prompt and calls Jev once.
        let jc = jev_calls.clone();
        let pl = prompt_loads.clone();
        let turn_1 = classify_session_with(
            &cache,
            conv_a,
            &caps,
            Duration::from_secs(1),
            move || {
                pl.fetch_add(1, Ordering::SeqCst);
                async { Ok(Some("List open threads".into())) }
            },
            move |_state, _q| {
                jc.fetch_add(1, Ordering::SeqCst);
                async { Ok(choice_answers(0.9, 0.08, 0.02)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(turn_1, Some(AutoEffort::Low));
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);
        assert_eq!(prompt_loads.load(Ordering::SeqCst), 1);

        // Turns 2, 3, ... with new prompts on the same conversation reuse the session's effort
        // and invoke neither prompt_load (0 DB queries) nor Jev (0 model calls).
        for next_prompt in [
            "Investigate the auth race condition across Studio and Signals",
            "Design a zero-downtime migration plan for the entire database",
            "thanks!",
        ] {
            let jc = jev_calls.clone();
            let pl = prompt_loads.clone();
            let prompt = next_prompt.to_owned();
            let cached = classify_session_with(
                &cache,
                conv_a,
                &caps,
                Duration::from_secs(1),
                move || {
                    pl.fetch_add(1, Ordering::SeqCst);
                    async move { Ok(Some(prompt)) }
                },
                move |_state, _q| {
                    jc.fetch_add(1, Ordering::SeqCst);
                    async { Ok(choice_answers(0.0, 0.0, 1.0)) }
                },
            )
            .await
            .unwrap();
            assert_eq!(cached, Some(AutoEffort::Low));
        }
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);
        assert_eq!(prompt_loads.load(Ordering::SeqCst), 1);

        // A different conversation gets its own independent once-per-session classification.
        let jc = jev_calls.clone();
        let pl = prompt_loads.clone();
        let other_conv = classify_session_with(
            &cache,
            conv_b,
            &caps,
            Duration::from_secs(1),
            move || {
                pl.fetch_add(1, Ordering::SeqCst);
                async { Ok(Some("Investigate the checkout 500s in Signals".into())) }
            },
            move |_state, _q| {
                jc.fetch_add(1, Ordering::SeqCst);
                async { Ok(choice_answers(0.05, 0.15, 0.80)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(other_conv, Some(AutoEffort::High));
        assert_eq!(jev_calls.load(Ordering::SeqCst), 2);
        assert_eq!(prompt_loads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_requests_for_same_session_call_jev_only_once() {
        let cache = Arc::new(SessionEffortCache::new(
            16,
            Duration::from_secs(60),
            Duration::from_secs(60),
        ));
        let conv = Uuid::new_v4();
        let caps = Arc::new(crate::intelligence::discovery_capabilities());
        let jev_calls = Arc::new(AtomicUsize::new(0));
        let prompt_loads = Arc::new(AtomicUsize::new(0));

        let run = || {
            let cache = cache.clone();
            let caps = caps.clone();
            let jc = jev_calls.clone();
            let pl = prompt_loads.clone();
            async move {
                classify_session_with(
                    &cache,
                    conv,
                    &caps,
                    Duration::from_secs(1),
                    move || {
                        pl.fetch_add(1, Ordering::SeqCst);
                        async { Ok(Some("Plan the architecture migration".into())) }
                    },
                    move |_state, _q| {
                        jc.fetch_add(1, Ordering::SeqCst);
                        async {
                            tokio::time::sleep(Duration::from_millis(30)).await;
                            Ok(choice_answers(0.05, 0.15, 0.80))
                        }
                    },
                )
                .await
                .unwrap()
            }
        };

        let (first, second, third) = tokio::join!(run(), run(), run());
        assert_eq!(first, Some(AutoEffort::High));
        assert_eq!(second, Some(AutoEffort::High));
        assert_eq!(third, Some(AutoEffort::High));
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);
        assert_eq!(prompt_loads.load(Ordering::SeqCst), 1);
        assert!(cache.inflight.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn multithreaded_contention_and_leader_cancellation_leave_no_inflight_leaks() {
        let cache = Arc::new(SessionEffortCache::new(
            64,
            Duration::from_secs(60),
            Duration::from_secs(60),
        ));
        let caps = Arc::new(crate::intelligence::discovery_capabilities());

        // 1. Heavy multi-threaded contention across many conversations: each conversation calls
        // Jev once and leaves 0 leaked entries in `cache.inflight`.
        for _ in 0..32 {
            let conv = Uuid::new_v4();
            let jev_calls = Arc::new(AtomicUsize::new(0));
            let prompt_loads = Arc::new(AtomicUsize::new(0));
            let barrier = Arc::new(tokio::sync::Barrier::new(8));
            let mut handles = Vec::with_capacity(8);
            for _ in 0..8 {
                let cache = cache.clone();
                let caps = caps.clone();
                let jc = jev_calls.clone();
                let pl = prompt_loads.clone();
                let barrier = barrier.clone();
                handles.push(tokio::spawn(async move {
                    barrier.wait().await;
                    classify_session_with(
                        &cache,
                        conv,
                        &caps,
                        Duration::from_secs(1),
                        move || {
                            pl.fetch_add(1, Ordering::SeqCst);
                            async { Ok(Some("Plan the architecture migration".into())) }
                        },
                        move |_state, _q| {
                            jc.fetch_add(1, Ordering::SeqCst);
                            async {
                                tokio::time::sleep(Duration::from_millis(5)).await;
                                Ok(choice_answers(0.05, 0.15, 0.80))
                            }
                        },
                    )
                    .await
                    .unwrap()
                }));
            }
            for handle in handles {
                assert_eq!(handle.await.unwrap(), Some(AutoEffort::High));
            }
            assert_eq!(jev_calls.load(Ordering::SeqCst), 1);
            assert_eq!(prompt_loads.load(Ordering::SeqCst), 1);
        }
        assert!(cache.inflight.lock().unwrap().is_empty());

        // 2. Leader cancellation while holding the single-flight lock: follower wakes up,
        // classifies cleanly, populates the cache, and leaves `cache.inflight` empty.
        let conv = Uuid::new_v4();
        let leader_entered = Arc::new(tokio::sync::Notify::new());
        let leader_entered_tx = leader_entered.clone();
        let jev_calls = Arc::new(AtomicUsize::new(0));

        let cache_leader = cache.clone();
        let caps_leader = caps.clone();
        let jc_leader = jev_calls.clone();
        let leader = tokio::spawn(async move {
            classify_session_with(
                &cache_leader,
                conv,
                &caps_leader,
                Duration::from_secs(5),
                || async { Ok(Some("Investigate production latency".into())) },
                move |_state, _q| {
                    jc_leader.fetch_add(1, Ordering::SeqCst);
                    leader_entered_tx.notify_one();
                    async { std::future::pending::<Result<Answers, String>>().await }
                },
            )
            .await
        });

        // Wait until leader holds the single-flight lock inside `ask`.
        leader_entered.notified().await;

        let cache_follower = cache.clone();
        let caps_follower = caps.clone();
        let jc_follower = jev_calls.clone();
        let follower = tokio::spawn(async move {
            classify_session_with(
                &cache_follower,
                conv,
                &caps_follower,
                Duration::from_secs(1),
                || async { Ok(Some("Investigate production latency".into())) },
                move |_state, _q| {
                    jc_follower.fetch_add(1, Ordering::SeqCst);
                    async { Ok(choice_answers(0.10, 0.75, 0.15)) }
                },
            )
            .await
            .unwrap()
        });

        // Give follower time to queue on the single-flight lock, then cancel leader.
        tokio::time::sleep(Duration::from_millis(20)).await;
        leader.abort();
        let _ = leader.await;

        assert_eq!(follower.await.unwrap(), Some(AutoEffort::Medium));
        assert_eq!(jev_calls.load(Ordering::SeqCst), 2);
        assert_eq!(cache.get(conv), Some(Some(AutoEffort::Medium)));
        assert!(cache.inflight.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn timeout_and_error_fallbacks_are_cached_for_the_session() {
        let cache = SessionEffortCache::new(8, Duration::from_secs(60), Duration::from_secs(60));
        let caps = crate::intelligence::discovery_capabilities();

        // 1. Timeout returns None without stalling and caches None for the whole session.
        let conv_timeout = Uuid::new_v4();
        let timeout_calls = Arc::new(AtomicUsize::new(0));
        let tc = timeout_calls.clone();
        let timed_out = classify_session_with(
            &cache,
            conv_timeout,
            &caps,
            Duration::from_millis(25),
            || async { Ok(Some("Plan the migration".into())) },
            move |_state, _q| {
                tc.fetch_add(1, Ordering::SeqCst);
                async {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    Ok(choice_answers(0.0, 0.0, 1.0))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(timed_out, None);
        assert_eq!(timeout_calls.load(Ordering::SeqCst), 1);

        // Later turns in the same session hit the cached fallback without calling Jev again.
        for next_prompt in ["Follow-up question", "Another turn with a different prompt"] {
            let tc = timeout_calls.clone();
            let prompt = next_prompt.to_owned();
            let cached = classify_session_with(
                &cache,
                conv_timeout,
                &caps,
                Duration::from_millis(25),
                move || async move { Ok(Some(prompt)) },
                move |_state, _q| {
                    tc.fetch_add(1, Ordering::SeqCst);
                    async { Ok(choice_answers(0.0, 0.0, 1.0)) }
                },
            )
            .await
            .unwrap();
            assert_eq!(cached, None);
        }
        assert_eq!(timeout_calls.load(Ordering::SeqCst), 1);

        // 2. `not_configured` / error returns None safely and caches None for the session.
        let conv_err = Uuid::new_v4();
        let err_calls = Arc::new(AtomicUsize::new(0));
        let ec = err_calls.clone();
        let unconfigured = classify_session_with(
            &cache,
            conv_err,
            &caps,
            Duration::from_secs(1),
            || async { Ok(Some("Hello Chief".into())) },
            move |_state, _q| {
                ec.fetch_add(1, Ordering::SeqCst);
                async { Err("not_configured: no broker authority".to_owned()) }
            },
        )
        .await
        .unwrap();
        assert_eq!(unconfigured, None);
        assert_eq!(err_calls.load(Ordering::SeqCst), 1);

        let ec = err_calls.clone();
        let turn_2 = classify_session_with(
            &cache,
            conv_err,
            &caps,
            Duration::from_secs(1),
            || async { Ok(Some("Second turn after error".into())) },
            move |_state, _q| {
                ec.fetch_add(1, Ordering::SeqCst);
                async { Ok(choice_answers(0.0, 0.0, 1.0)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(turn_2, None);
        assert_eq!(err_calls.load(Ordering::SeqCst), 1);

        // 3. Missing/empty initial prompt returns None without poisoning the cache.
        let conv_empty = Uuid::new_v4();
        let empty_calls = Arc::new(AtomicUsize::new(0));
        let ec = empty_calls.clone();
        assert_eq!(
            classify_session_with(
                &cache,
                conv_empty,
                &caps,
                Duration::from_secs(1),
                || async { Ok(None) },
                move |_state, _q| {
                    ec.fetch_add(1, Ordering::SeqCst);
                    async { Ok(choice_answers(0.0, 0.0, 1.0)) }
                },
            )
            .await
            .unwrap(),
            None
        );
        assert_eq!(empty_calls.load(Ordering::SeqCst), 0);
        // Once the first prompt arrives, it classifies normally.
        let ec = empty_calls.clone();
        assert_eq!(
            classify_session_with(
                &cache,
                conv_empty,
                &caps,
                Duration::from_secs(1),
                || async { Ok(Some("Summarize the open threads".into())) },
                move |_state, _q| {
                    ec.fetch_add(1, Ordering::SeqCst);
                    async { Ok(choice_answers(0.1, 0.8, 0.1)) }
                },
            )
            .await
            .unwrap(),
            Some(AutoEffort::Medium)
        );
        assert_eq!(empty_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn explicit_override_delivery_and_non_reasoning_models_never_call_jev() {
        let frontier = model(&EFFORTS, Some("high"));
        let non_reasoning = Advertised::default();
        let conv = Uuid::new_v4();
        let jev_calls = Arc::new(AtomicUsize::new(0));

        // Explicit Settings override wins and makes 0 Jev calls.
        let jc = jev_calls.clone();
        let explicit = resolve_for_call(
            "discovery",
            Some("low".into()),
            &frontier,
            Some(conv),
            move |_id| {
                jc.fetch_add(1, Ordering::SeqCst);
                async { Ok(Some(AutoEffort::High)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(
            explicit,
            Applied {
                effort: Some("low".into()),
                max_output_tokens: 12_288,
            }
        );

        // Delivery stays fixed at medium and makes 0 Jev calls.
        let jc = jev_calls.clone();
        let delivery = resolve_for_call("delivery", None, &frontier, Some(conv), move |_id| {
            jc.fetch_add(1, Ordering::SeqCst);
            async { Ok(Some(AutoEffort::High)) }
        })
        .await
        .unwrap();
        assert_eq!(
            delivery,
            Applied {
                effort: Some("medium".into()),
                max_output_tokens: 24_576,
            }
        );

        // Non-reasoning model (`efforts: []`) gets no effort override and makes 0 Jev calls.
        let jc = jev_calls.clone();
        let plain = resolve_for_call("discovery", None, &non_reasoning, Some(conv), move |_id| {
            jc.fetch_add(1, Ordering::SeqCst);
            async { Ok(Some(AutoEffort::High)) }
        })
        .await
        .unwrap();
        assert_eq!(
            plain,
            Applied {
                effort: None,
                max_output_tokens: 24_576,
            }
        );

        // Discovery Auto without conversation_id skips Jev and falls back to `medium` (24,576)
        // on `particle-1` (whose own default is `high`), while explicit `high` preserves 49,152.
        let jc = jev_calls.clone();
        let skipped = resolve_for_call("discovery", None, &frontier, None, move |_id| {
            jc.fetch_add(1, Ordering::SeqCst);
            async { Ok(Some(AutoEffort::High)) }
        })
        .await
        .unwrap();
        assert_eq!(
            skipped,
            Applied {
                effort: Some("medium".into()),
                max_output_tokens: 24_576,
            }
        );

        let jc = jev_calls.clone();
        let explicit_high = resolve_for_call(
            "discovery",
            Some("high".into()),
            &frontier,
            Some(conv),
            move |_id| {
                jc.fetch_add(1, Ordering::SeqCst);
                async { Ok(Some(AutoEffort::Low)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(
            explicit_high,
            Applied {
                effort: Some("high".into()),
                max_output_tokens: 49_152,
            }
        );

        assert_eq!(jev_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn session_cache_enforces_bounded_size_and_ttl() {
        let cache = SessionEffortCache::new(2, Duration::from_secs(60), Duration::from_secs(60));
        let conv_1 = Uuid::new_v4();
        let conv_2 = Uuid::new_v4();
        let conv_3 = Uuid::new_v4();
        cache.insert(conv_1, Some(AutoEffort::Low));
        cache.insert(conv_2, Some(AutoEffort::Medium));
        assert_eq!(cache.len(), 2);
        // Inserting a 3rd entry evicts the oldest (`conv_1`).
        cache.insert(conv_3, Some(AutoEffort::High));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(conv_1), None);
        assert_eq!(cache.get(conv_2), Some(Some(AutoEffort::Medium)));
        assert_eq!(cache.get(conv_3), Some(Some(AutoEffort::High)));

        // Expired entries are dropped on read.
        let short_ttl = SessionEffortCache::new(4, Duration::ZERO, Duration::ZERO);
        short_ttl.insert(conv_1, Some(AutoEffort::Low));
        assert_eq!(short_ttl.get(conv_1), None);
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
                let s = v
                    .as_str()
                    .unwrap_or_else(|| panic!("tag {k} must be a string"));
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
