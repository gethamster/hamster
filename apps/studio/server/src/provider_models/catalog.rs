//! Model limits come from what the provider advertises. OpenRouter's public model list
//! advertises a context window for every model Studio can select, without a credential.
use super::endpoints::Unread;
use super::*;
use std::{
    collections::BTreeSet,
    future::Future,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::watch;
const FRESH: Duration = Duration::from_secs(300);
/// Cached OpenRouter models stay usable for up to 24 hours while a background refresh updates them.
const STALE: Duration = Duration::from_secs(24 * 60 * 60);
/// A failed fetch is remembered briefly so model steps do not each wait on the network.
const RETRY: Duration = Duration::from_secs(60);
/// ChatGPT's model list does not advertise a window. Every Codex model advertises at least
/// 272k on its backend; this matches the agent compiler's ChatGPT default below that.
pub(super) const CHATGPT_WINDOW: u64 = 200_000;
/// Reasoning levels from least to most, as OpenRouter's index and the agent harness name them.
pub(crate) const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
/// What a model advertises about its reasoning: the levels it accepts, least first, and the
/// one it uses when a call names none. Both are empty for a model that advertises neither.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reasoning {
    pub efforts: Vec<String>,
    pub default: Option<String>,
}
type InFlightResult = Option<Result<Arc<Vec<Value>>, ()>>;
struct CatalogState {
    models: Option<(Instant, Arc<Vec<Value>>)>,
    failed_at: Option<Instant>,
    refreshing: bool,
    in_flight: Option<watch::Receiver<InFlightResult>>,
}
struct CatalogCache {
    fresh: Duration,
    stale: Duration,
    retry: Duration,
    state: Arc<Mutex<CatalogState>>,
}
struct RefreshGuard {
    state: Arc<Mutex<CatalogState>>,
    tx: Option<watch::Sender<InFlightResult>>,
    armed: bool,
}
impl Drop for RefreshGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.refreshing = false;
        if self.tx.is_some() {
            state.in_flight = None;
        }
        drop(state);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(Err(())));
        }
    }
}
impl CatalogCache {
    fn new(fresh: Duration, stale: Duration, retry: Duration) -> Self {
        Self {
            fresh,
            stale,
            retry,
            state: Arc::new(Mutex::new(CatalogState {
                models: None,
                failed_at: None,
                refreshing: false,
                in_flight: None,
            })),
        }
    }

    async fn get_or_fetch<F, Fut>(&self, fetch: F) -> AppResult<Arc<Vec<Value>>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = AppResult<Vec<Value>>> + Send + 'static,
    {
        enum Action {
            Return(Arc<Vec<Value>>),
            ReturnStaleAndRefresh(Arc<Vec<Value>>),
            FailFast,
            Wait(watch::Receiver<InFlightResult>),
            Lead(watch::Sender<InFlightResult>),
        }

        let action = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((at, models)) = &state.models {
                let age = at.elapsed();
                if age < self.fresh {
                    Action::Return(Arc::clone(models))
                } else if age < self.stale {
                    let stale_models = Arc::clone(models);
                    let can_refresh = !state.refreshing
                        && state
                            .failed_at
                            .is_none_or(|failed_at| failed_at.elapsed() >= self.retry);
                    if can_refresh {
                        state.refreshing = true;
                        Action::ReturnStaleAndRefresh(stale_models)
                    } else {
                        Action::Return(stale_models)
                    }
                } else if let Some(rx) = state.in_flight.clone() {
                    Action::Wait(rx)
                } else if state
                    .failed_at
                    .is_some_and(|failed_at| failed_at.elapsed() < self.retry)
                {
                    Action::FailFast
                } else {
                    state.refreshing = true;
                    let (tx, rx) = watch::channel(None);
                    state.in_flight = Some(rx);
                    Action::Lead(tx)
                }
            } else if let Some(rx) = state.in_flight.clone() {
                Action::Wait(rx)
            } else if state
                .failed_at
                .is_some_and(|failed_at| failed_at.elapsed() < self.retry)
            {
                Action::FailFast
            } else {
                state.refreshing = true;
                let (tx, rx) = watch::channel(None);
                state.in_flight = Some(rx);
                Action::Lead(tx)
            }
        };

        match action {
            Action::Return(models) => Ok(models),
            Action::ReturnStaleAndRefresh(stale_models) => {
                let state = Arc::clone(&self.state);
                let fut = fetch();
                tokio::spawn(async move {
                    let mut guard = RefreshGuard {
                        state: Arc::clone(&state),
                        tx: None,
                        armed: true,
                    };
                    let fetched = fut.await;
                    guard.armed = false;
                    let mut locked = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match fetched {
                        Ok(models) => {
                            locked.models = Some((Instant::now(), Arc::new(models)));
                            locked.failed_at = None;
                        }
                        Err(_) => {
                            locked.failed_at = Some(Instant::now());
                        }
                    }
                    locked.refreshing = false;
                });
                Ok(stale_models)
            }
            Action::FailFast => Err(unavailable()),
            Action::Wait(mut rx) => match rx.wait_for(|item| item.is_some()).await {
                Ok(guard) => match guard.as_ref().expect("wait_for matched Some") {
                    Ok(models) => Ok(Arc::clone(models)),
                    Err(()) => Err(unavailable()),
                },
                Err(_) => Err(unavailable()),
            },
            Action::Lead(tx) => {
                let mut guard = RefreshGuard {
                    state: Arc::clone(&self.state),
                    tx: Some(tx),
                    armed: true,
                };
                let fetched = fetch().await;
                guard.armed = false;
                let tx = guard.tx.take();
                let outcome = {
                    let mut locked = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    locked.refreshing = false;
                    locked.in_flight = None;
                    match fetched {
                        Ok(models) => {
                            let models = Arc::new(models);
                            locked.models = Some((Instant::now(), Arc::clone(&models)));
                            locked.failed_at = None;
                            Ok(models)
                        }
                        Err(error) => {
                            locked.failed_at = Some(Instant::now());
                            Err(error)
                        }
                    }
                };
                if let Some(tx) = tx {
                    let _ = tx.send(Some(outcome.as_ref().map(Arc::clone).map_err(|_| ())));
                }
                outcome
            }
        }
    }
}
static CACHE: OnceLock<CatalogCache> = OnceLock::new();
fn cache() -> &'static CatalogCache {
    CACHE.get_or_init(|| CatalogCache::new(FRESH, STALE, RETRY))
}
fn unavailable() -> AppError {
    AppError::Unavailable("Could not load OpenRouter models. Enter a model ID or try again.".into())
}
pub(super) async fn openrouter() -> AppResult<Arc<Vec<Value>>> {
    cache().get_or_fetch(fetch).await
}
/// Warms the OpenRouter model catalog in the background on server startup so the first
/// Settings → Inference request never blocks on a cold network fetch.
pub(crate) fn warm() {
    tokio::spawn(async {
        if let Err(error) = openrouter().await {
            tracing::debug!(%error, "Background OpenRouter catalog warm deferred");
        }
    });
}
async fn fetch() -> AppResult<Vec<Value>> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| unavailable())?;
    let mut response = client
        .get("https://openrouter.ai/api/v1/models")
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk)
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    parse(&value).ok_or_else(unavailable)
}
fn parse(value: &Value) -> Option<Vec<Value>> {
    Some(
        value["data"]
            .as_array()?
            .iter()
            .take(5000)
            .filter_map(|item| {
                let id = item["id"].as_str().filter(|id| valid_model(id))?;
                let name = item["name"]
                    .as_str()
                    .filter(|name| name.len() <= 256)
                    .unwrap_or(id);
                let mut model = json!({"id":id,"name":name});
                if let Some(context) = item["context_length"].as_u64() {
                    model["contextWindowTokens"] = json!(context.clamp(4096, 2_000_000));
                }
                // Kept only when the index says it: a model it says nothing about may call tools.
                if let Some(parameters) = item["supported_parameters"]
                    .as_array()
                    .filter(|parameters| !parameters.is_empty())
                {
                    model["tools"] = json!(parameters.iter().any(|name| name == "tools"));
                }
                let supported: Vec<&str> = item["reasoning"]["supported_efforts"]
                    .as_array()
                    .map(|efforts| efforts.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let efforts: Vec<&str> = EFFORTS
                    .into_iter()
                    .filter(|effort| supported.contains(effort))
                    .collect();
                if !efforts.is_empty() {
                    model["reasoningEfforts"] = json!(efforts);
                }
                if let Some(default) = item["reasoning"]["default_effort"]
                    .as_str()
                    .filter(|effort| EFFORTS.contains(effort))
                {
                    model["defaultReasoningEffort"] = json!(default);
                }
                Some(model)
            })
            .collect(),
    )
}
/// The models a server on this installation's own computer lists (Ollama, LM Studio), so a
/// person picks one instead of typing its name. Studio shares that computer and such a list
/// needs no key. For any other endpoint, or a server that does not answer, it says why, and
/// the person enters a model ID.
pub(super) async fn local_compatible(endpoint: &str) -> Result<Vec<Value>, Unread> {
    let reach = crate::providers::endpoint_reach().map_err(|_| Unread::Unsupported)?;
    let base =
        system_provider_library::local_endpoint(endpoint, reach).ok_or(Unread::Unsupported)?;
    let url = format!("{}/models", base.as_str().trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| Unread::Unsupported)?;
    let response = client.get(&url).send().await.map_err(Unread::from)?;
    if !response.status().is_success() {
        return Err(Unread::Status(response.status().as_u16()));
    }
    let bytes = response.bytes().await.map_err(Unread::from)?;
    if bytes.len() > 1024 * 1024 {
        return Err(Unread::Malformed);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| Unread::Malformed)?;
    Ok(compatible_models(&value))
}
/// The model ids an OpenAI-compatible `/models` answer lists.
fn compatible_models(value: &Value) -> Vec<Value> {
    value["data"]
        .as_array()
        .into_iter()
        .flatten()
        .take(500)
        .filter_map(|item| {
            let id = item["id"]
                .as_str()
                .filter(|id| super::selection::model_for_library("openai-compatible", id))?;
            let mut model = json!({"id":id,"name":id});
            if let Some(tokens) = super::endpoints::context_window(item) {
                model["contextWindowTokens"] = json!(tokens);
            }
            Some(model)
        })
        .collect()
}
/// The list's entry for an agent provider's model, under any name the list gives it.
fn entry_in<'a>(models: &'a [Value], provider: &str, model: &str) -> Option<&'a Value> {
    super::advertised_names::candidates(provider, model)
        .iter()
        .find_map(|id| models.iter().find(|entry| entry["id"] == id.as_str()))
}
fn window_in(models: &[Value], provider: &str, model: &str) -> Option<u64> {
    entry_in(models, provider, model)?["contextWindowTokens"].as_u64()
}
fn reasoning_in(models: &[Value], provider: &str, model: &str) -> Reasoning {
    let Some(model) = entry_in(models, provider, model) else {
        return Reasoning::default();
    };
    Reasoning {
        efforts: model["reasoningEfforts"]
            .as_array()
            .map(|efforts| {
                efforts
                    .iter()
                    .filter_map(|effort| effort.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        default: model["defaultReasoningEffort"].as_str().map(str::to_owned),
    }
}
/// The reasoning the model advertises, for an agent provider name and model id. Empty when
/// the index is unavailable or lists nothing for the model.
pub(crate) async fn advertised_reasoning(provider: &str, model: &str) -> Reasoning {
    if !listed_provider(provider) {
        return Reasoning::default();
    }
    match openrouter().await {
        Ok(models) => reasoning_in(&models, provider, model),
        Err(_) => Reasoning::default(),
    }
}
/// Whether the list covers this provider's models. A person's own server is never looked up
/// there: it states its own size (`endpoints::window`).
fn listed_provider(provider: &str) -> bool {
    !super::advertised_names::candidates(provider, "model").is_empty()
}
/// Replaces the index with `models`, as OpenRouter's list would give them, so a test reads no network.
#[cfg(test)]
pub(crate) async fn set_for_test(models: Value) {
    let mut state = cache()
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.models = parse(&json!({"data": models})).map(|parsed| (Instant::now(), Arc::new(parsed)));
    state.failed_at = None;
    state.refreshing = false;
    state.in_flight = None;
}
/// Makes the index unreadable, as when OpenRouter does not answer and no earlier list is kept.
#[cfg(test)]
pub(crate) fn set_unreadable_for_test() {
    let mut state = cache()
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.models = None;
    state.failed_at = Some(Instant::now());
    state.refreshing = false;
    state.in_flight = None;
}
/// The display name Settings shows for a model, for an agent provider name and model id:
/// ChatGPT's own list for `chatgpt`, else OpenRouter's index under the model's advertised id
/// (`bedrock`, `us.anthropic.claude-sonnet-4-6` is `Anthropic: Claude Sonnet 4.6`). `None`
/// when the index is unavailable or lists no name of its own for the model.
pub(crate) async fn advertised_name(provider: &str, model: &str) -> Option<String> {
    if provider == "chatgpt" {
        let models = crate::providers::codex_models();
        return name_of(models.iter().find(|entry| entry["id"] == model)?);
    }
    if !listed_provider(provider) {
        return None;
    }
    name_of(entry_in(&openrouter().await.ok()?, provider, model)?)
}
/// An entry's own name; its id is no name.
fn name_of(entry: &Value) -> Option<String> {
    entry["name"]
        .as_str()
        .filter(|name| entry["id"] != *name)
        .map(str::to_owned)
}
/// What is known of a model's context window. The agent shortens a conversation at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    Tokens(u64),
    /// Nothing advertises a limit for this model.
    Unlisted,
    /// The list could not be read, so the model may well have a limit.
    Unreadable,
}
impl Window {
    pub(crate) fn tokens(self) -> Option<u64> {
        match self {
            Self::Tokens(tokens) => Some(tokens),
            Self::Unlisted | Self::Unreadable => None,
        }
    }
    pub(crate) fn unreadable(self) -> bool {
        self == Self::Unreadable
    }
}
/// The context window the model advertises, for an agent provider name and model id.
pub(crate) async fn advertised_window(provider: &str, model: &str) -> Window {
    if provider == "chatgpt" {
        return Window::Tokens(CHATGPT_WINDOW);
    }
    if !listed_provider(provider) {
        return Window::Unlisted;
    }
    if let Some(tokens) = super::advertised_names::makers_limit(provider, model) {
        return Window::Tokens(tokens);
    }
    let Ok(models) = openrouter().await else {
        return Window::Unreadable;
    };
    match window_in(&models, provider, model) {
        Some(tokens) => Window::Tokens(tokens),
        None => {
            static REPORTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
            if first_time(&REPORTED, &format!("{provider}/{model}")) {
                tracing::warn!(
                    provider,
                    model,
                    "The model list has no context limit for this model, so its conversations are shortened at the agent's small default"
                );
            }
            Window::Unlisted
        }
    }
}
/// True once for each `name`. It stops adding names at a bound a real installation never meets.
fn first_time(seen: &Mutex<BTreeSet<String>>, name: &str) -> bool {
    let mut seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    seen.len() < 1000 && seen.insert(name.to_owned())
}
/// Whether the model advertises tool calls; `None` when the index does not say.
pub(crate) async fn advertised_tools(provider: &str, model: &str) -> Option<bool> {
    if !listed_provider(provider) {
        return None;
    }
    tools_in(&openrouter().await.ok()?, provider, model)
}
fn tools_in(models: &[Value], provider: &str, model: &str) -> Option<bool> {
    entry_in(models, provider, model)?["tools"].as_bool()
}
#[cfg(test)]
mod advertised_tests {
    use super::*;
    #[test]
    fn provider_models_map_to_their_advertised_limits() {
        let models = parse(&json!({"data":[
            {"id":"google/gemini-4-argon","name":"Argon","context_length":1_048_576},
            {"id":"anthropic/claude-sonnet-5","context_length":1_000_000},
            {"id":"anthropic/claude-sonnet-4.6","context_length":200_000},
            {"id":"openai/unadvertised"}
        ]}))
        .unwrap();
        let window = |provider, model| window_in(&models, provider, model);
        assert_eq!(window("vertex", "gemini-4-argon"), Some(1_048_576));
        assert_eq!(window("tuara", "google/gemini-4-argon"), Some(1_048_576));
        assert_eq!(window("anthropic", "claude-sonnet-5"), Some(1_000_000));
        assert_eq!(
            window("bedrock", "us.anthropic.claude-sonnet-4-6"),
            Some(200_000)
        );
        assert_eq!(
            window("bedrock", "anthropic.claude-sonnet-5"),
            Some(1_000_000)
        );
        assert_eq!(window("openai", "unadvertised"), None);
        assert!(!listed_provider("chatgpt") && !listed_provider("openai-compatible"));
    }
    #[test]
    fn a_model_without_a_limit_is_reported_once() {
        let seen = Mutex::new(BTreeSet::new());
        assert!(first_time(&seen, "anthropic/new"));
        assert!(!first_time(&seen, "anthropic/new"));
        assert!(first_time(&seen, "openai/new"));
    }
    #[test]
    fn a_model_is_named_as_its_advertised_entry_names_it() {
        let models = parse(&json!({"data":[
            {"id":"anthropic/claude-sonnet-4.6","name":"Anthropic: Claude Sonnet 4.6"},
            {"id":"particle-ai/particle-1"},
        ]}))
        .unwrap();
        for (provider, model) in [
            ("bedrock", "us.anthropic.claude-sonnet-4-6"),
            ("anthropic", "us.anthropic.claude-sonnet-4-6"),
            ("anthropic", "claude-sonnet-4-6"),
            ("anthropic", "claude-sonnet-4.6"),
        ] {
            assert_eq!(
                entry_in(&models, provider, model)
                    .and_then(name_of)
                    .as_deref(),
                Some("Anthropic: Claude Sonnet 4.6"),
                "{provider}/{model}"
            );
        }
        // An entry without a name of its own (its id) is no name.
        let particle = entry_in(&models, "openrouter", "particle-ai/particle-1").unwrap();
        assert_eq!(name_of(particle), None);
        assert_eq!(entry_in(&models, "openrouter", "other/model"), None);
    }
    #[test]
    fn a_model_says_whether_it_calls_tools_or_says_nothing() {
        let models = parse(&json!({"data":[
            {"id":"particle-ai/particle-1","supported_parameters":["temperature","tools"]},
            {"id":"vendor/talker","supported_parameters":["temperature"]},
            {"id":"vendor/empty","supported_parameters":[]},
            {"id":"vendor/unsaid"}
        ]}))
        .unwrap();
        assert_eq!(
            tools_in(&models, "openrouter", "particle-ai/particle-1"),
            Some(true)
        );
        assert_eq!(
            tools_in(&models, "openrouter", "vendor/talker"),
            Some(false)
        );
        assert_eq!(tools_in(&models, "openrouter", "vendor/empty"), None);
        assert_eq!(tools_in(&models, "openrouter", "vendor/unsaid"), None);
        assert_eq!(tools_in(&models, "openrouter", "vendor/missing"), None);
    }
    #[test]
    fn a_model_advertises_its_reasoning_levels_least_first() {
        let models = parse(&json!({"data":[
            {"id":"particle-ai/particle-1","reasoning":{"supported_efforts":["max","xhigh","high","medium","low","minimal","none","turbo"],"default_effort":"high"}},
            {"id":"google/gemini-4-argon","reasoning":{"mandatory":true,"supported_efforts":["high","medium","low"],"default_effort":"medium"}},
            {"id":"openai/plain","reasoning":null}
        ]}))
        .unwrap();
        let particle = reasoning_in(&models, "openrouter", "particle-ai/particle-1");
        assert_eq!(particle.efforts, EFFORTS);
        assert_eq!(particle.default.as_deref(), Some("high"));
        let argon = reasoning_in(&models, "vertex", "gemini-4-argon");
        assert_eq!(argon.efforts, ["low", "medium", "high"]);
        assert_eq!(argon.default.as_deref(), Some("medium"));
        assert_eq!(
            reasoning_in(&models, "openrouter", "openai/plain"),
            Reasoning::default()
        );
        assert_eq!(
            reasoning_in(&models, "openrouter", "openai/unlisted"),
            Reasoning::default()
        );
    }

    /// Makes what `cache` holds older than its fresh time.
    fn expire(cache: &CatalogCache) {
        let mut state = cache.state.lock().unwrap();
        let (at, _) = state.models.as_mut().expect("a cached list");
        *at -= cache.fresh;
    }

    /// Waits until the background refresh has ended.
    async fn refreshed(cache: &CatalogCache) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while cache.state.lock().unwrap().refreshing {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a background refresh clears its flag when it ends");
    }

    #[tokio::test]
    async fn swr_returns_stale_immediately_and_deduplicates_background_refresh() {
        use futures::FutureExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        const AT_ONCE: &str = "a stale hit must not wait for anything";
        // Long enough that nothing expires unless the test says so (`expire`).
        let cache = CatalogCache::new(
            Duration::from_secs(60),
            Duration::from_secs(60 * 60),
            Duration::from_secs(60),
        );
        let calls = Arc::new(AtomicUsize::new(0));

        // 1. Cold miss populates v1.
        let v1 = cache
            .get_or_fetch({
                let calls = Arc::clone(&calls);
                move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![json!({"id": "openrouter/v1", "name": "v1"})])
                }
            })
            .await
            .unwrap();
        assert_eq!(v1[0]["id"], "openrouter/v1");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 2. Five callers hit the stale list while the provider has not answered the refresh:
        //    each gets v1 without a single wait (no lock held across network I/O).
        expire(&cache);
        let answer = Arc::new(tokio::sync::Notify::new());
        for _ in 0..5 {
            let (calls, answer) = (Arc::clone(&calls), Arc::clone(&answer));
            let stale = cache
                .get_or_fetch(move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    answer.notified().await;
                    Ok(vec![json!({"id": "openrouter/v2", "name": "v2"})])
                })
                .now_or_never()
                .expect(AT_ONCE)
                .unwrap();
            assert_eq!(stale[0]["id"], "openrouter/v1");
            // Lets a refresh this caller started reach the provider.
            tokio::task::yield_now().await;
        }

        // 3. The provider answers: there was one refresh, and v2 is there and fresh.
        answer.notify_one();
        refreshed(&cache).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "concurrent stale reads must trigger exactly one background refresh"
        );
        let v2 = cache
            .get_or_fetch(|| async { Ok(vec![json!({"id": "openrouter/v3", "name": "v3"})]) })
            .await
            .unwrap();
        assert_eq!(v2[0]["id"], "openrouter/v2");

        // 4. Failed background refresh preserves stale data and clears refreshing flag.
        expire(&cache);
        for _ in 0..2 {
            let still_v2 = cache
                .get_or_fetch(|| async { Err(unavailable()) })
                .now_or_never()
                .expect(AT_ONCE)
                .unwrap();
            assert_eq!(still_v2[0]["id"], "openrouter/v2");
            refreshed(&cache).await;
        }
    }
}
