//! The Slack adapter: Slack's conventions for each stage the chat core runs (see `chat`).
//! Each organization uses its own internal Slack app, made from the manifest below.
pub mod api;
pub mod assistant;
pub mod files;
pub mod markdown;
pub mod update_notice;
pub mod verify;
pub(crate) mod views;

use super::{AppAddress, Connected, Created, Credentials, Inbound, Message, SharedFile};
use crate::chat::status::Status;
use crate::error::{AppError, AppResult};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future::Future,
    hash::Hash,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use studio_core::PRODUCT_NAME;
use tokio::sync::watch;
use uuid::Uuid;

const PRIVATE_CHANNELS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const PRIVATE_CHANNELS_CACHE_STALE_TTL: Duration = Duration::from_secs(30 * 60);
const PRIVATE_CHANNELS_CACHE_MAX_ENTRIES: usize = 512;
const BOT_LOOKUP_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const BOT_LOOKUP_CACHE_MAX_ENTRIES: usize = 10_000;
const CHANNEL_INFO_CACHE_TTL: Duration = Duration::from_secs(20);
const CHANNEL_INFO_CACHE_MAX_ENTRIES: usize = 4_096;
const CONVERSATION_MEMBERS_CACHE_TTL: Duration = Duration::from_secs(20);
const CONVERSATION_MEMBERS_CACHE_MAX_ENTRIES: usize = 2_048;
const USER_NAME_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const USER_NAME_CACHE_MAX_ENTRIES: usize = 10_000;
const PROVEN_MEMBER_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const PROVEN_MEMBER_CACHE_MAX_ENTRIES: usize = 10_000;

struct CacheEntry<V> {
    fetched_at: Instant,
    value: V,
}

struct InFlight<V> {
    generation: u64,
    rx: watch::Receiver<Option<Result<V, String>>>,
}

struct CacheState<K, V> {
    generation: u64,
    entries: HashMap<K, CacheEntry<V>>,
    in_flight: HashMap<K, InFlight<V>>,
}

pub(super) struct TtlSingleFlightCache<K, V> {
    ttl: Duration,
    stale_ttl: Duration,
    max_entries: usize,
    state: Arc<Mutex<CacheState<K, V>>>,
}

struct InFlightGuard<K: Eq + Hash + Clone, V> {
    state: Arc<Mutex<CacheState<K, V>>>,
    key: K,
    generation: u64,
    armed: bool,
}

impl<K: Eq + Hash + Clone, V> Drop for InFlightGuard<K, V> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state
            .in_flight
            .get(&self.key)
            .is_some_and(|flight| flight.generation == self.generation)
        {
            state.in_flight.remove(&self.key);
        }
    }
}

enum LookupOutcome<V> {
    Hit(V),
    StaleAndRefresh(V, u64, watch::Sender<Option<Result<V, String>>>),
    Wait(watch::Receiver<Option<Result<V, String>>>),
    Lead(u64, watch::Sender<Option<Result<V, String>>>),
}

fn finish_in_flight<K: Eq + Hash + Clone, V: Clone>(
    state_lock: &Arc<Mutex<CacheState<K, V>>>,
    key: K,
    generation: u64,
    stale_ttl: Duration,
    max_entries: usize,
    tx: &watch::Sender<Option<Result<V, String>>>,
    mut guard: InFlightGuard<K, V>,
    result: AppResult<V>,
) -> AppResult<V> {
    guard.armed = false;
    {
        let mut state = state_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state
            .in_flight
            .get(&key)
            .is_some_and(|flight| flight.generation == generation)
        {
            state.in_flight.remove(&key);
        }
        if let Ok(value) = &result
            && state.generation == generation
        {
            if state.entries.len() >= max_entries && !state.entries.contains_key(&key) {
                state
                    .entries
                    .retain(|_, entry| entry.fetched_at.elapsed() < stale_ttl);
                if state.entries.len() >= max_entries
                    && let Some(oldest_key) = state
                        .entries
                        .iter()
                        .min_by_key(|(_, entry)| entry.fetched_at)
                        .map(|(k, _)| k.clone())
                {
                    state.entries.remove(&oldest_key);
                }
            }
            state.entries.insert(
                key,
                CacheEntry {
                    fetched_at: Instant::now(),
                    value: value.clone(),
                },
            );
        }
    }
    match result {
        Ok(value) => {
            let _ = tx.send(Some(Ok(value.clone())));
            Ok(value)
        }
        Err(error) => {
            let _ = tx.send(Some(Err(error.to_string())));
            Err(error)
        }
    }
}

impl<K, V> TtlSingleFlightCache<K, V>
where
    K: Eq + Hash + Clone,
    V: Clone,
{
    pub(super) fn new(ttl: Duration, max_entries: usize) -> Self {
        Self::with_stale_ttl(ttl, ttl, max_entries)
    }

    pub(super) fn with_stale_ttl(ttl: Duration, stale_ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            stale_ttl: stale_ttl.max(ttl),
            max_entries: max_entries.max(1),
            state: Arc::new(Mutex::new(CacheState {
                generation: 0,
                entries: HashMap::new(),
                in_flight: HashMap::new(),
            })),
        }
    }

    async fn get_or_try_insert<F, Fut>(&self, key: K, mut fetch: F) -> AppResult<V>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = AppResult<V>>,
    {
        loop {
            let outcome = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(entry) = state.entries.get(&key) {
                    if entry.fetched_at.elapsed() < self.ttl {
                        LookupOutcome::Hit(entry.value.clone())
                    } else {
                        state.entries.remove(&key);
                        Self::join_or_lead(&mut state, &key)
                    }
                } else {
                    Self::join_or_lead(&mut state, &key)
                }
            };

            match outcome {
                LookupOutcome::Hit(value) => return Ok(value),
                LookupOutcome::StaleAndRefresh(value, _, _) => return Ok(value),
                LookupOutcome::Wait(mut rx) => match rx.wait_for(|item| item.is_some()).await {
                    Ok(guard) => match guard.as_ref().expect("wait_for matched Some") {
                        Ok(value) => return Ok(value.clone()),
                        Err(message) => return Err(AppError::Unavailable(message.clone())),
                    },
                    Err(_) => {
                        // Leader was cancelled before completing; retry once.
                        continue;
                    }
                },
                LookupOutcome::Lead(generation, tx) => {
                    let guard = InFlightGuard {
                        state: Arc::clone(&self.state),
                        key: key.clone(),
                        generation,
                        armed: true,
                    };
                    let result = fetch().await;
                    return finish_in_flight(
                        &self.state,
                        key,
                        generation,
                        self.stale_ttl,
                        self.max_entries,
                        &tx,
                        guard,
                        result,
                    );
                }
            }
        }
    }

    pub(super) async fn get_or_try_insert_swr<F, Fut>(&self, key: K, mut fetch: F) -> AppResult<V>
    where
        K: Send + Sync + 'static,
        V: Send + Sync + 'static,
        F: FnMut() -> Fut,
        Fut: Future<Output = AppResult<V>> + Send + 'static,
    {
        loop {
            let outcome = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(entry) = state.entries.get(&key) {
                    let age = entry.fetched_at.elapsed();
                    if age < self.ttl {
                        LookupOutcome::Hit(entry.value.clone())
                    } else if age < self.stale_ttl {
                        let stale = entry.value.clone();
                        if state.in_flight.contains_key(&key) {
                            LookupOutcome::Hit(stale)
                        } else {
                            let (tx, rx) = watch::channel(None);
                            let generation = state.generation;
                            state
                                .in_flight
                                .insert(key.clone(), InFlight { generation, rx });
                            LookupOutcome::StaleAndRefresh(stale, generation, tx)
                        }
                    } else {
                        state.entries.remove(&key);
                        Self::join_or_lead(&mut state, &key)
                    }
                } else {
                    Self::join_or_lead(&mut state, &key)
                }
            };

            match outcome {
                LookupOutcome::Hit(value) => return Ok(value),
                LookupOutcome::StaleAndRefresh(stale, generation, tx) => {
                    let state_lock = Arc::clone(&self.state);
                    let stale_ttl = self.stale_ttl;
                    let max_entries = self.max_entries;
                    let fut = fetch();
                    tokio::spawn(async move {
                        let guard = InFlightGuard {
                            state: Arc::clone(&state_lock),
                            key: key.clone(),
                            generation,
                            armed: true,
                        };
                        let result = fut.await;
                        let _ = finish_in_flight(
                            &state_lock,
                            key,
                            generation,
                            stale_ttl,
                            max_entries,
                            &tx,
                            guard,
                            result,
                        );
                    });
                    return Ok(stale);
                }
                LookupOutcome::Wait(mut rx) => match rx.wait_for(|item| item.is_some()).await {
                    Ok(guard) => match guard.as_ref().expect("wait_for matched Some") {
                        Ok(value) => return Ok(value.clone()),
                        Err(message) => return Err(AppError::Unavailable(message.clone())),
                    },
                    Err(_) => {
                        continue;
                    }
                },
                LookupOutcome::Lead(generation, tx) => {
                    let guard = InFlightGuard {
                        state: Arc::clone(&self.state),
                        key: key.clone(),
                        generation,
                        armed: true,
                    };
                    let result = fetch().await;
                    return finish_in_flight(
                        &self.state,
                        key,
                        generation,
                        self.stale_ttl,
                        self.max_entries,
                        &tx,
                        guard,
                        result,
                    );
                }
            }
        }
    }

    fn join_or_lead(state: &mut CacheState<K, V>, key: &K) -> LookupOutcome<V> {
        if let Some(flight) = state.in_flight.get(key) {
            LookupOutcome::Wait(flight.rx.clone())
        } else {
            let (tx, rx) = watch::channel(None);
            let generation = state.generation;
            state
                .in_flight
                .insert(key.clone(), InFlight { generation, rx });
            LookupOutcome::Lead(generation, tx)
        }
    }

    pub(super) fn invalidate(&self, key: &K) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.generation = state.generation.wrapping_add(1);
        state.entries.remove(key);
        state.in_flight.remove(key);
    }

    pub(super) fn invalidate_where<P: Fn(&K) -> bool>(&self, predicate: P) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.generation = state.generation.wrapping_add(1);
        state.entries.retain(|key, _| !predicate(key));
        state.in_flight.retain(|key, _| !predicate(key));
    }
}

static PRIVATE_CHANNELS_CACHE: LazyLock<TtlSingleFlightCache<Uuid, Vec<(String, String)>>> =
    LazyLock::new(|| {
        TtlSingleFlightCache::with_stale_ttl(
            PRIVATE_CHANNELS_CACHE_TTL,
            PRIVATE_CHANNELS_CACHE_STALE_TTL,
            PRIVATE_CHANNELS_CACHE_MAX_ENTRIES,
        )
    });

static BOT_LOOKUP_CACHE: LazyLock<TtlSingleFlightCache<(Uuid, String), bool>> =
    LazyLock::new(|| TtlSingleFlightCache::new(BOT_LOOKUP_CACHE_TTL, BOT_LOOKUP_CACHE_MAX_ENTRIES));

type TokenKey = [u8; 32];
type ChannelInfoCache = TtlSingleFlightCache<(TokenKey, String), ChannelInfo>;
type ConversationMembersCache =
    TtlSingleFlightCache<(TokenKey, String, usize), Option<Vec<String>>>;
type UserNameCache = TtlSingleFlightCache<(TokenKey, String), Option<String>>;
type ProvenMemberCache = TtlSingleFlightCache<(TokenKey, String, String), bool>;

static CHANNEL_INFO_CACHE: LazyLock<ChannelInfoCache> = LazyLock::new(|| {
    TtlSingleFlightCache::new(CHANNEL_INFO_CACHE_TTL, CHANNEL_INFO_CACHE_MAX_ENTRIES)
});

static CONVERSATION_MEMBERS_CACHE: LazyLock<ConversationMembersCache> = LazyLock::new(|| {
    TtlSingleFlightCache::new(
        CONVERSATION_MEMBERS_CACHE_TTL,
        CONVERSATION_MEMBERS_CACHE_MAX_ENTRIES,
    )
});

static USER_NAME_CACHE: LazyLock<UserNameCache> =
    LazyLock::new(|| TtlSingleFlightCache::new(USER_NAME_CACHE_TTL, USER_NAME_CACHE_MAX_ENTRIES));

static PROVEN_MEMBER_CACHE: LazyLock<ProvenMemberCache> = LazyLock::new(|| {
    TtlSingleFlightCache::new(PROVEN_MEMBER_CACHE_TTL, PROVEN_MEMBER_CACHE_MAX_ENTRIES)
});

fn token_cache_key(token: &str) -> TokenKey {
    let mut hasher = Sha256::new();
    hasher.update(api::base().as_bytes());
    hasher.update(b"\0");
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

/// Invalidates cached channel info and membership lists for `conversation` (e.g. when Slack
/// delivers a membership or channel-sharing change event).
pub(crate) fn invalidate_channel_caches(conversation: &str) {
    crate::integrations::conversations::readers::invalidate_channel(conversation);
    CHANNEL_INFO_CACHE.invalidate_where(|(_, ch)| ch == conversation);
    CONVERSATION_MEMBERS_CACHE.invalidate_where(|(_, ch, _)| ch == conversation);
    super::thread_list::invalidate_channel_notice_for_channel(conversation);
}

/// Invalidates cached user profile and workspace membership status for `user` (e.g. on
/// `user_change` events).
pub(crate) fn invalidate_user_caches(user: &str) {
    USER_NAME_CACHE.invalidate_where(|(_, u)| u == user);
    PROVEN_MEMBER_CACHE.invalidate_where(|(_, u, _)| u == user);
    BOT_LOOKUP_CACHE.invalidate_where(|(_, u)| u == user);
}

/// Invalidates cached private channels for `install_id`.
pub(crate) fn invalidate_private_channels(install_id: Uuid) {
    PRIVATE_CHANNELS_CACHE.invalidate(&install_id);
}

/// Invalidates all process-local Slack API caches associated with `install_id`.
pub(crate) fn invalidate_install_caches(install_id: Uuid) {
    PRIVATE_CHANNELS_CACHE.invalidate(&install_id);
    super::thread_list::invalidate_channel_notices(install_id);
    BOT_LOOKUP_CACHE.invalidate_where(|(id, _)| *id == install_id);
    CHANNEL_INFO_CACHE.invalidate_where(|_| true);
    CONVERSATION_MEMBERS_CACHE.invalidate_where(|_| true);
    USER_NAME_CACHE.invalidate_where(|_| true);
    PROVEN_MEMBER_CACHE.invalidate_where(|_| true);
    assistant::invalidate_install(install_id);
}

/// The manifest's version. Raise it with every change to `manifest`, so apps Studio made are
/// offered the update (`chat::update`).
pub(crate) const MANIFEST_VERSION: i64 = 18;
/// The first manifest without Slack's agent split pane: direct messages use the classic Messages
/// tab again. It drops `features.assistant_view`, `assistant:write`, `assistant_thread_started`,
/// and `assistant_thread_context_changed`, which Slack accepts only together.
const MANIFEST_VERSION_CLASSIC_MESSAGES: i64 = 17;
/// The only manifest with Slack's agent split pane (`features.assistant_view`). An app still on it
/// keeps its split-pane calls and events until an admin takes the update.
pub(crate) const MANIFEST_VERSION_ASSISTANT: i64 = 16;
pub(crate) const MANIFEST_VERSION_HOME: i64 = 15;
/// The first app subscribed to the native Stop button.
pub(crate) const MANIFEST_VERSION_STREAMS: i64 = 14;
/// The first manifest that registers Slack Work Object rich preview types (`features.rich_previews`)
/// alongside `entity_details_requested` so clicking an unfurled Hamster link opens Slack's Flexpane.
pub(crate) const MANIFEST_VERSION_WORK_OBJECTS: i64 = 13;
/// The first manifest that receives `link_shared` events (`links:read`, `links:write`,
/// `unfurl_domains`) to unfurl Hamster links pasted in Slack.
pub(crate) const MANIFEST_VERSION_UNFURL: i64 = 11;
/// The first manifest that receives `reaction_added` events (`reactions:read`) for negative
/// calibration feedback on ambient brainstorm offer cards.
pub(crate) const MANIFEST_VERSION_REACTIONS: i64 = 10;
/// The first manifest that can upload thread videos into private 2-way sync channels
/// (`files:write`). Older apps keep sign-in links.
pub(crate) const MANIFEST_VERSION_FILES_WRITE: i64 = 9;
/// The first manifest that can read a file shared in a channel (`files:read`).
/// An older app is told to add the file on the thread in Studio.
pub(crate) const MANIFEST_VERSION_FILES: i64 = 8;
/// The first manifest version with interactivity: an app made from an older one gets prompts
/// as text, without buttons, until an admin takes the update.
pub(crate) const MANIFEST_VERSION_ACTIONS: i64 = 5;

const BOT_SCOPES: [&str; 18] = [
    "app_mentions:read",
    "chat:write",
    "im:history",
    "im:read",
    "im:write",
    "channels:history",
    "groups:history",
    "users:read",
    "reactions:read",
    "reactions:write",
    "commands",
    // Since version 6: who is in a channel or group DM, for inline media
    // (`private_members`). An older app is refused these calls and keeps media as links.
    "channels:read",
    "groups:read",
    "mpim:read",
    // Since version 8: read a file shared under a thread-list parent and add it
    // to the thread. An older app is refused `files.info` and keeps the private note.
    "files:read",
    // Since version 9: upload thread videos directly into private 2-way sync channels for
    // native inline playback. Older apps keep sign-in links.
    "files:write",
    // Since version 11: unfurl Hamster links pasted in Slack (`link_shared` + `chat.unfurl`).
    "links:read",
    "links:write",
];

/// Whether this install's app was made from a manifest that includes `files:read`.
pub(crate) fn reads_files(app_version: i64) -> bool {
    app_version >= MANIFEST_VERSION_FILES
}

/// Whether this install's app was made from a manifest that includes `files:write`.
pub(crate) fn writes_files(app_version: i64) -> bool {
    app_version >= MANIFEST_VERSION_FILES_WRITE
}

/// What an admin sees before updating a Studio-made Slack app (`chat::setup` → Settings).
pub(crate) fn update_notes(installed: i64, latest: i64) -> Vec<&'static str> {
    if installed >= latest {
        return vec![];
    }
    let mut notes = Vec::new();
    if installed < MANIFEST_VERSION_ACTIONS && latest >= MANIFEST_VERSION_ACTIONS {
        notes.push("Question cards in Slack can include action buttons.");
    }
    if installed < 6 && latest >= 6 {
        notes.push("Channel and group membership for inline media in Slack.");
    }
    if installed < MANIFEST_VERSION_FILES && latest >= MANIFEST_VERSION_FILES {
        notes.push("Image and file replies under a thread list parent become Hamster comments.");
    }
    if installed < MANIFEST_VERSION_FILES_WRITE && latest >= MANIFEST_VERSION_FILES_WRITE {
        notes.push("Videos shared on Hamster threads play inline in the synced Slack channel.");
    }
    if installed < MANIFEST_VERSION_REACTIONS && latest >= MANIFEST_VERSION_REACTIONS {
        notes.push("Negative reactions on brainstorm offer cards record calibration feedback.");
    }
    if installed < MANIFEST_VERSION_UNFURL && latest >= MANIFEST_VERSION_UNFURL {
        notes.push("Hamster links pasted in Slack show live status and context cards.");
    }
    if installed < MANIFEST_VERSION_WORK_OBJECTS && latest >= MANIFEST_VERSION_WORK_OBJECTS {
        notes.push("Clicking an unfurled Hamster link in Slack can open full details in Slack's side panel.");
    }
    if installed < MANIFEST_VERSION_STREAMS && latest >= MANIFEST_VERSION_STREAMS {
        notes.push(concat!(
            studio_core::product_name!(),
            " shows answers as they form. Use Stop to cancel your current question."
        ));
    }
    if installed < MANIFEST_VERSION_HOME && latest >= MANIFEST_VERSION_HOME {
        notes.push("See your work in Slack Home and send requests from shortcuts or messages.");
    }
    if installed == MANIFEST_VERSION_ASSISTANT && latest >= MANIFEST_VERSION_CLASSIC_MESSAGES {
        notes.push(concat!(
            "Direct messages with ",
            studio_core::product_name!(),
            " move back to Slack's Messages tab."
        ));
    }
    if notes.is_empty() {
        notes.push("Slack scopes and event settings stay in sync with Hamster.");
    }
    notes
}

/// Connect by hand: what the admin pastes into Slack ("Create an app" → "From a manifest").
pub(crate) fn setup(app: &AppAddress) -> Value {
    json!({ "manifest": manifest(app) })
}

fn manifest(app: &AppAddress) -> Value {
    let (request_url, redirect_url) = (app.request_url.as_str(), app.redirect_url.as_str());
    let (command_url, actions_url) = (app.command_url.as_str(), app.actions_url.as_str());
    // Slack accepts only HTTPS redirect URLs; a local stack without a public origin has none.
    let redirects: Vec<&str> = redirect_url
        .starts_with("https://")
        .then_some(redirect_url)
        .into_iter()
        .collect();
    let mut features = json!({
        "bot_user": {"display_name": app.name, "always_online": true},
        "shortcuts": [
            {"type":"global","name":"Ask Hamster","callback_id":views::GLOBAL,"description":"Ask Chief, start a thread or propose a change"},
            {"type":"message","name":"Send to Hamster","callback_id":views::MESSAGE,"description":"Use this message to ask Chief, start a thread or propose a change"}
        ],
        "app_home": {"home_tab_enabled":true,"messages_tab_enabled": true, "messages_tab_read_only_enabled": false},
        "slash_commands": [{
            "command": "/hamster",
            "url": command_url,
            "description": "See what waits for you, mute the app's replies in a channel, or stop its direct-message updates",
            "usage_hint": "[pending | mute | dm off | help]",
            "should_escape": false
        }]
    });
    let mut bot_events = vec![
        "app_mention",
        "message.im",
        "message.channels",
        "message.groups",
        "reaction_added",
        "agent_session_stopped",
        "app_home_opened",
    ];
    if let Some(host) = app.public_host.as_deref().filter(|h| !h.is_empty()) {
        features["unfurl_domains"] = json!([host]);
        features["rich_previews"] = json!({
            "is_active": true,
            "allow_same_origin": false,
            "domain_allowlist": [host],
            "entity_types": [
                "slack#/entities/task",
                "slack#/entities/content_item",
                "slack#/entities/incident"
            ]
        });
        bot_events.push("link_shared");
        bot_events.push("entity_details_requested");
    }
    json!({
        "display_information": {
            "name": app.name,
            "description": concat!("Ask your team's ", studio_core::product_name!(), " agent from Slack; updates come back in the same thread.")
        },
        "features": features,
        "oauth_config": {"redirect_urls": redirects, "scopes": {"bot": BOT_SCOPES}},
        "settings": {
            "event_subscriptions": {
                "request_url": request_url,
                "bot_events": bot_events
            },
            "interactivity": {"is_enabled": true, "request_url": actions_url},
            "org_deploy_enabled": false,
            "socket_mode_enabled": false,
            "token_rotation_enabled": false
        }
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pasted {
    bot_token: String,
    signing_secret: String,
}

/// Connect: the bot token and signing secret an admin pasted, checked for shape without
/// echoing either value.
pub(crate) fn credentials(input: &Value) -> AppResult<Credentials> {
    let pasted: Pasted = serde_json::from_value(input.clone()).map_err(|_| {
        AppError::Invalid("Paste the Bot User OAuth Token and the Signing Secret.".into())
    })?;
    let token = pasted.bot_token.trim();
    if !token.starts_with("xoxb-") || token.len() > 256 || token.contains(char::is_whitespace) {
        return Err(AppError::Invalid(
            "The bot token must be the Bot User OAuth Token, which starts with xoxb-. Find it under OAuth & Permissions in your Slack app.".into(),
        ));
    }
    let secret = pasted.signing_secret.trim();
    if secret.len() < 16 || secret.len() > 128 || !secret.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(AppError::Invalid(
            "The signing secret is not valid. Copy it from Basic Information → App Credentials in your Slack app.".into(),
        ));
    }
    Ok(Credentials {
        token: token.to_owned(),
        verification: Some(secret.to_owned()),
    })
}

/// Connect: the app configuration token an admin pasted. It is used once and never stored.
fn configuration_token(token: &str) -> AppResult<&str> {
    let token = token.trim();
    if token.starts_with("xoxe-") {
        return Err(AppError::Invalid(
            "That is the refresh token. Paste the Access Token, which starts with xoxe.xoxp-."
                .into(),
        ));
    }
    if !token.starts_with("xoxe.xoxp-") || token.len() > 512 || token.contains(char::is_whitespace)
    {
        return Err(AppError::Invalid(
            "Paste the Access Token from Your App Configuration Tokens in Slack. It starts with xoxe.xoxp-.".into(),
        ));
    }
    Ok(token)
}

/// The app's picture: the Supabuild mark, black on white, 1024 px (Slack takes 512–2000 px).
const ICON: &[u8] = include_bytes!("slack/icon.png");

/// Slack manifests have no icon field, so the picture is set with `apps.icon.set` (a
/// multipart upload with the configuration token). Best effort: the app works without it,
/// so a refusal is logged and setup goes on.
async fn set_icon(config_token: &str, app_id: &str) {
    let boundary = "supabuild-icon-boundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"app_id\"\r\n\r\n{app_id}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"icon.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(ICON);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let sent = reqwest::Client::new()
        .post(format!("{}/apps.icon.set", api::base()))
        .bearer_auth(config_token)
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await;
    let answer: Value = match sent {
        Ok(response) => response.json().await.unwrap_or(Value::Null),
        Err(error) => {
            tracing::warn!(%error, app_id, "could not reach slack to set the app icon");
            return;
        }
    };
    if answer["ok"] != json!(true) {
        tracing::warn!(slack_error = %answer["error"], app_id, "slack apps.icon.set refused");
    }
}

/// Connect: makes the organization's app in Slack with the configuration token.
pub(crate) async fn create_app(config_token: &str, app: &AppAddress) -> AppResult<Created> {
    let token = configuration_token(config_token)?;
    let manifest = manifest(app).to_string();
    let response = api::request(
        token,
        "apps.manifest.create",
        json!({ "manifest": manifest }),
    )
    .await?;
    if response["ok"] != json!(true) {
        let code = response["error"].as_str().unwrap_or("unknown");
        tracing::warn!(slack_error = code, details = %response["errors"], "slack apps.manifest.create refused");
        return Err(AppError::Invalid(match code {
            "token_expired" | "invalid_auth" | "not_authed" => "Slack did not accept the token. Tokens last 12 hours: generate a new one and paste it.".into(),
            _ => format!("Slack did not create the app ({code}). Try again, or set the app up by hand."),
        }));
    }
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let credentials = &response["credentials"];
    match (text(&response["app_id"]), text(&credentials["client_id"]), text(&credentials["client_secret"]), text(&credentials["signing_secret"])) {
        (Some(app_id), Some(client_id), Some(client_secret), Some(signing)) => {
            set_icon(token, &app_id).await;
            Ok(Created {
            app_id, client_id, client_secret, verification: Some(signing),
            })
        }
        _ => Err(AppError::Unavailable("Slack created the app but did not send its credentials. Delete it in Slack and try again.".into())),
    }
}

/// Update: saves the current manifest to the app. Returns whether it added permissions, which
/// the workspace must allow again.
pub(crate) async fn update_app(
    config_token: &str,
    app_id: &str,
    app: &AppAddress,
) -> AppResult<bool> {
    let token = configuration_token(config_token)?;
    let manifest = manifest(app).to_string();
    let response = api::request(
        token,
        "apps.manifest.update",
        json!({ "app_id": app_id, "manifest": manifest }),
    )
    .await?;
    if response["ok"] != json!(true) {
        let code = response["error"].as_str().unwrap_or("unknown");
        tracing::warn!(slack_error = code, details = %response["errors"], app_id, "slack apps.manifest.update refused");
        return Err(AppError::Invalid(match code {
            "token_expired" | "invalid_auth" | "not_authed" => "Slack did not accept the token. Tokens last 12 hours: generate a new one and paste it.".into(),
            "app_not_found" | "invalid_app_id" => "Slack cannot find the app, or the token belongs to someone who cannot change it. Use a token from a collaborator on the app.".into(),
            _ => format!("Slack did not update the app ({code}). Try again."),
        }));
    }
    set_icon(token, app_id).await;
    Ok(response["permissions_updated"] == json!(true))
}

/// Show working: Slack's loading status ("<App> is thinking…" with a shimmer). It clears on
/// the app's reply and after two minutes without one, so a long ask refreshes it.
pub(crate) async fn show_working(
    token: &str,
    channel: &str,
    thread_ts: &str,
    status: &str,
) -> AppResult<()> {
    api::call(
        token,
        "assistant.threads.setStatus",
        json!({"channel_id": channel, "thread_ts": thread_ts, "status": status}),
    )
    .await
    .map(drop)
}

/// Slack opens the app's DM with a user when posted to the user's id.
pub(crate) async fn post_direct(token: &str, user: &str, text: &str) -> AppResult<()> {
    api::post(token, user, None, text).await
}

/// A direct message between the app and one person: Slack's DM conversation ids start with
/// `D`. Group DMs (`G…`, `C…`) and channels hold other people.
pub(crate) fn private_conversation(conversation: &str) -> bool {
    conversation.starts_with('D')
}

/// Channel sharing and privacy classification from `conversations.info`.
/// Backed by a short-TTL (20s) single-flight cache invalidated on membership/sharing events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChannelInfo {
    /// Whether the channel is shared outside this workspace (Slack Connect or org-shared).
    pub(crate) external: bool,
    /// Whether only the channel's explicit members can read it (private channel or group DM,
    /// without a pending external-sharing invitation).
    pub(crate) closed_audience: bool,
}

/// Fetches sharing and closed-audience flags for `conversation` via `conversations.info`,
/// backed by a short-TTL (20s) single-flight cache. Errors are never cached.
pub(crate) async fn channel_info(token: &str, conversation: &str) -> AppResult<ChannelInfo> {
    let key = (token_cache_key(token), conversation.to_owned());
    CHANNEL_INFO_CACHE
        .get_or_try_insert(key, || async {
            let info = api::call(
                token,
                "conversations.info",
                json!({ "channel": conversation }),
            )
            .await?;
            let channel = &info["channel"];
            Ok(ChannelInfo {
                external: is_shared_channel(channel),
                closed_audience: closed_audience(channel),
            })
        })
        .await
}

/// Lists the member user IDs of a channel already verified to be a closed private audience,
/// returning `None` if it has more than `max` members. Backed by a short-TTL (20s) single-flight
/// cache invalidated on membership change events. Errors are never cached.
pub(crate) async fn conversation_members_only(
    token: &str,
    conversation: &str,
    max: usize,
) -> AppResult<Option<Vec<String>>> {
    let key = (token_cache_key(token), conversation.to_owned(), max);
    CONVERSATION_MEMBERS_CACHE
        .get_or_try_insert(key, || async {
            let mut members = Vec::new();
            let mut cursor = String::new();
            loop {
                let mut body = json!({ "channel": conversation, "limit": 200 });
                if !cursor.is_empty() {
                    body["cursor"] = json!(cursor);
                }
                let page = api::call(token, "conversations.members", body).await?;
                members.extend(
                    page["members"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|member| member.as_str().map(str::to_owned)),
                );
                if members.len() > max {
                    return Ok(None);
                }
                cursor = page["response_metadata"]["next_cursor"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if cursor.is_empty() {
                    return Ok(Some(members));
                }
            }
        })
        .await
}

/// The members of a private channel or group DM, app included, or `None` when anyone in the
/// workspace can read it (a public channel) or it has more than `max` members. A private
/// channel shared with another organization lists that organization's members too. Needs `channels:read`, `groups:read` and `mpim:read`.
pub(crate) async fn private_members(
    token: &str,
    conversation: &str,
    max: usize,
) -> AppResult<Option<Vec<String>>> {
    let info = channel_info(token, conversation).await?;
    if !info.closed_audience {
        return Ok(None);
    }
    conversation_members_only(token, conversation, max).await
}

/// Private channels the app is already in, served from a 5-minute TTL / 30-minute SWR
/// single-flight cache keyed by `install_id`. Errors are never cached.
pub(crate) async fn private_channels_cached(
    install_id: Uuid,
    token: &str,
) -> AppResult<Vec<(String, String)>> {
    let token = token.to_owned();
    PRIVATE_CHANNELS_CACHE
        .get_or_try_insert_swr(install_id, move || {
            let token = token.clone();
            async move { private_channels(&token).await }
        })
        .await
}

/// Private channels the app is already in. Public channels, direct messages, group direct
/// messages, archived channels, and channels shared outside this workspace are left out.
pub(crate) async fn private_channels(token: &str) -> AppResult<Vec<(String, String)>> {
    let mut found = Vec::new();
    let mut cursor = String::new();
    for _ in 0..5 {
        let mut body = json!({
            "types": "private_channel",
            "exclude_archived": true,
            "limit": 200
        });
        if !cursor.is_empty() {
            body["cursor"] = json!(cursor);
        }
        let page = api::call(token, "conversations.list", body).await?;
        for channel in page["channels"].as_array().into_iter().flatten() {
            if !private_list_channel(channel) {
                continue;
            }
            let Some(id) = channel["id"].as_str() else {
                continue;
            };
            let name = channel["name"].as_str().unwrap_or(id);
            found.push((id.to_owned(), name.to_owned()));
        }
        cursor = page["response_metadata"]["next_cursor"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if cursor.is_empty() {
            break;
        }
    }
    found.sort_by(|left, right| left.1.cmp(&right.1));
    Ok(found)
}

/// A private channel in this workspace that the thread list can offer.
pub(crate) fn private_list_channel(channel: &Value) -> bool {
    channel["is_private"] == json!(true)
        && channel["is_mpim"] != json!(true)
        && channel["is_archived"] != json!(true)
        && channel["is_member"] != json!(false)
        && in_this_workspace(channel)
}

/// Not a direct message, a group direct message, or a channel shared outside this workspace.
pub(crate) fn in_this_workspace(channel: &Value) -> bool {
    let flag = |name: &str| channel[name] == json!(true);
    !flag("is_im")
        && !flag("is_mpim")
        && !flag("is_shared")
        && !flag("is_ext_shared")
        && !flag("is_org_shared")
        && !flag("is_pending_ext_shared")
}

/// Whether only the conversation's members can read it: a private channel or a group DM. A
/// channel shared with another organization (Slack Connect) counts the same once the invitation
/// is accepted: Slack lists that organization's members too, and each must pass the per-person
/// check. While an invitation is still pending they are not listed yet, so the channel is refused.
fn closed_audience(channel: &Value) -> bool {
    let flag = |name: &str| channel[name] == json!(true);
    (flag("is_private") || flag("is_mpim")) && !flag("is_pending_ext_shared")
}

/// Whether a Slack channel object is shared outside this workspace (Slack Connect or org-shared).
fn is_shared_channel(channel: &Value) -> bool {
    let flag = |name: &str| channel[name] == json!(true);
    flag("is_shared")
        || flag("is_ext_shared")
        || flag("is_org_shared")
        || flag("is_pending_ext_shared")
}

/// Whether `conversation` is shared with another workspace or organization (Slack Connect), by
/// one `conversations.info` call (cached for 20s). `None` when Slack could not say.
pub(crate) async fn shared_with_others(token: &str, conversation: &str) -> Option<bool> {
    match channel_info(token, conversation).await {
        Ok(info) => Some(info.external),
        Err(error) => {
            tracing::info!(%error, "conversation sharing unknown");
            None
        }
    }
}

/// Fast-fail variant of [`shared_with_others`] for latency-sensitive ingress paths (such as
/// Slack Connect button ACKs). Reuses [`CHANNEL_INFO_CACHE`] and, on a cache miss, executes a
/// single `conversations.info` request with no 30s 429 retry sleep so Slack's 3-second ACK
/// window is never blocked.
pub(crate) async fn shared_with_others_fast(token: &str, conversation: &str) -> Option<bool> {
    let key = (token_cache_key(token), conversation.to_owned());
    match CHANNEL_INFO_CACHE
        .get_or_try_insert(key, || async {
            match api::conversation_info_once(token, conversation).await? {
                Ok(channel) => Ok(ChannelInfo {
                    external: is_shared_channel(&channel),
                    closed_audience: closed_audience(&channel),
                }),
                Err(code) => Err(AppError::Unavailable(format!(
                    "Slack refused conversations.info ({code})."
                ))),
            }
        })
        .await
    {
        Ok(info) => Some(info.external),
        Err(error) => {
            tracing::info!(%error, "conversation sharing unknown");
            None
        }
    }
}

/// Channel eligibility for Slack link unfurling, determined by one `conversations.info` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnfurlChannel {
    /// Verified unshared 1:1 direct message with the sharer.
    DirectIm,
    /// Unshared private channel or group DM (requires full member audience check).
    ClosedPrivate,
    /// Unshared, non-external public channel in this workspace (eligible only for org-wide
    /// readable projects).
    OrgPublic,
    /// Slack Connect/shared conversation or mismatched DM — always fail closed.
    Ineligible,
}

/// Classifies `conversation` for unfurling in a single `conversations.info` call.
pub(crate) async fn classify_unfurl_channel(
    token: &str,
    conversation: &str,
    slack_user: &str,
) -> AppResult<UnfurlChannel> {
    let info = api::call(
        token,
        "conversations.info",
        json!({ "channel": conversation }),
    )
    .await?;
    Ok(unfurl_channel_kind(&info["channel"], slack_user))
}

/// [`classify_unfurl_channel`] for an answer Hamster gives in the channel. An archived channel
/// takes none.
pub(crate) async fn classify_answer_channel(
    token: &str,
    conversation: &str,
) -> AppResult<UnfurlChannel> {
    let info = api::call(
        token,
        "conversations.info",
        json!({ "channel": conversation }),
    )
    .await?;
    let channel = &info["channel"];
    Ok(if channel["is_archived"] == json!(true) {
        UnfurlChannel::Ineligible
    } else {
        unfurl_channel_kind(channel, "")
    })
}

/// Which preview channel a `conversations.info` channel is, for a link `slack_user` shared.
pub(crate) fn unfurl_channel_kind(channel: &Value, slack_user: &str) -> UnfurlChannel {
    let flag = |name: &str| channel[name] == json!(true);
    if is_shared_channel(channel) {
        return UnfurlChannel::Ineligible;
    }
    if flag("is_im") {
        return if channel["user"].as_str() == Some(slack_user) {
            UnfurlChannel::DirectIm
        } else {
            UnfurlChannel::Ineligible
        };
    }
    if closed_audience(channel) {
        return UnfurlChannel::ClosedPrivate;
    }
    if !flag("is_private") && !flag("is_mpim") {
        if flag("is_channel") && channel["is_private"] == json!(false) && !flag("is_group") {
            return UnfurlChannel::OrgPublic;
        }
        return UnfurlChannel::Ineligible;
    }
    UnfurlChannel::Ineligible
}

const IMAGE_LABEL_MAX: usize = 2000;

/// Bounds a Slack `image` block's `title` / `alt_text` to Slack's 2000-character limit.
fn bound_image_label(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= IMAGE_LABEL_MAX {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(IMAGE_LABEL_MAX - 1).collect();
    out.push('…');
    out
}

/// One image: the Slack file when it has one, a link line when only a signed-in person can open
/// its URL, and otherwise the picture Slack fetches from its URL.
pub(super) fn image_block(image: &super::media::Image) -> Value {
    if image.slack_file.is_none() && image.url.contains("/api/v1/media/") {
        let link = super::thread_list::slack_media_link(&image.url, &image.caption, "Image");
        return json!({"type": "section", "text": {"type": "mrkdwn", "text": link}});
    }
    let caption = bound_image_label(&image.caption);
    // Slack rejects an image block whose alt text or title text is empty.
    let alt_text = if caption.is_empty() {
        "Image".to_owned()
    } else {
        caption.clone()
    };
    let mut block = json!({
        "type": "image",
        "alt_text": alt_text,
    });
    match &image.slack_file {
        Some(file) => block["slack_file"] = json!({ "id": file }),
        None => block["image_url"] = json!(image.url),
    }
    if !caption.is_empty() {
        block["title"] = json!({"type": "plain_text", "text": caption});
    }
    block
}

/// The blocks for a post of `text` with `images` below it: the text as one `markdown` block
/// (Slack's `markdown_text` cannot sit beside blocks), then one `image` block per image, with
/// its caption as alt text and title. `None` when there are no images or the text is longer
/// than a `markdown` block holds; the post then goes as text alone.
#[cfg(test)]
pub(crate) fn image_blocks(text: &str, images: &[super::media::Image]) -> Option<Vec<Value>> {
    if images.is_empty() || adam_channel_slack::limits::js_length(text) > api::MARKDOWN_TEXT_MAX {
        return None;
    }
    let mut blocks = vec![json!({"type": "markdown", "text": text})];
    blocks.extend(images.iter().map(image_block));
    Some(blocks)
}

/// A primary URL button attached below a Chief ask reply in Slack (for example, opening a
/// project's GitHub Source setup in Hamster).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AskActionButton {
    pub(crate) action_id: &'static str,
    pub(crate) label: String,
    pub(crate) url: String,
}

/// Builds Block Kit blocks for a Chief ask reply: native `markdown` and `table` blocks for the
/// GFM body, optional inline `images`, an optional primary URL `action` button (e.g. GitHub
/// Source setup), an optional subtle `context` footer naming the project in multi-project
/// organizations, and optional quiet thumbs-up/down `feedback_buttons` (`context_actions`).
///
/// Returns `None` when the combined markdown blocks exceed Slack's 12,000-char limit or the
/// resulting payload is empty or exceeds Slack's 50-block cap (in which case callers post plain
/// `mrkdwn` fallback text).
pub(crate) fn ask_reply_blocks(
    text: &str,
    images: &[super::media::Image],
    action: Option<&AskActionButton>,
    project_cue: Option<&str>,
    feedback: Option<super::feedback::FeedbackTarget>,
) -> Option<Vec<Value>> {
    ask_reply_blocks_with_shares(text, images, action, project_cue, feedback, &[])
}

/// Like [`ask_reply_blocks`], optionally attaching compact `Share externally` buttons for Chief
/// HTML prototypes when the organization's external sharing kill-switch is enabled.
pub(crate) fn ask_reply_blocks_with_shares(
    text: &str,
    images: &[super::media::Image],
    action: Option<&AskActionButton>,
    project_cue: Option<&str>,
    feedback: Option<super::feedback::FeedbackTarget>,
    share_prototypes: &[super::media::SharePrototypeButton],
) -> Option<Vec<Value>> {
    let cue = project_cue.map(str::trim).filter(|s| !s.is_empty());
    let action =
        action.filter(|button| !button.label.trim().is_empty() && !button.url.trim().is_empty());
    let mut blocks =
        markdown::render_native_markdown_and_table_blocks(text, api::MARKDOWN_TEXT_MAX)?;
    blocks.extend(images.iter().map(image_block));
    let mut action_elements: Vec<Value> = Vec::new();
    if let Some(button) = action {
        action_elements.push(json!({
            "type": "button",
            "action_id": button.action_id,
            "style": "primary",
            "text": {"type": "plain_text", "text": cut(button.label.trim(), LABEL_MAX)},
            "url": button.url.trim(),
        }));
    }
    let total_shares = share_prototypes.len().min(super::media::MAX_CREATED_MEDIA);
    for (idx, proto) in share_prototypes.iter().take(total_shares).enumerate() {
        action_elements.push(views::prototype_handoff::send_local_button(
            idx,
            total_shares,
            proto.project_id,
            proto.media_id,
            &proto.caption,
        ));
        if proto.share_enabled {
            action_elements.push(views::share::share_button(
                idx,
                total_shares,
                proto.project_id,
                proto.media_id,
                &proto.caption,
            ));
        }
    }
    for (idx, (doc_label, doc_ref)) in super::decision_view::extract_knowledge_links(text)
        .into_iter()
        .enumerate()
    {
        if action_elements.len() >= 10 {
            break;
        }
        let btn_action_id = if idx == 0 {
            super::decision_view::OPEN_DOCUMENT_ACTION_ID.to_owned()
        } else {
            format!("{}:{idx}", super::decision_view::OPEN_DOCUMENT_ACTION_ID)
        };
        action_elements.push(super::decision_view::read_document_button(
            &doc_ref,
            &doc_label,
            &btn_action_id,
        ));
    }
    let trailing_blocks = usize::from(cue.is_some()) + usize::from(feedback.is_some());
    let actions_blocks_needed = action_elements.len().div_ceil(5);
    if actions_blocks_needed > 0
        && blocks.len() + actions_blocks_needed + trailing_blocks <= markdown::MAX_BLOCKS
    {
        for chunk in action_elements.chunks(5) {
            blocks.push(json!({
                "type": "actions",
                "elements": chunk,
            }));
        }
    }
    if let Some(cue) = cue {
        let label = if cue.starts_with("Project: ") || cue.starts_with("Projects: ") {
            escaped(cue)
        } else {
            format!("Project: {}", escaped(cue))
        };
        blocks.push(context(label));
    }
    if let Some(target) = feedback {
        blocks.push(super::feedback::feedback_buttons_block(target));
    }
    if blocks.is_empty() || blocks.len() > markdown::MAX_BLOCKS {
        return None;
    }
    Some(blocks)
}

/// Builds Block Kit blocks for an ambient channel citation note: native `markdown`/`table`
/// blocks plus optional quiet thumbs-up/down `feedback_buttons` for ambient calibration.
pub(crate) fn ambient_note_blocks(
    text: &str,
    decision_id: Uuid,
    with_feedback: bool,
) -> Option<Vec<Value>> {
    let feedback = with_feedback.then_some(super::feedback::FeedbackTarget::AmbientDecision(
        decision_id,
    ));
    ask_reply_blocks(text, &[], None, None, feedback)
}

/// Like [`image_blocks`], but the text is a section `mrkdwn` block so `>` lines quote correctly.
/// Populates `image.title` with the image's caption (rendered by Slack in the muted line directly
/// above the image preview) whenever non-empty, while always keeping Slack's required `alt_text`.
pub(crate) fn transcript_image_blocks(
    text: &str,
    images: &[super::media::Image],
) -> Option<Vec<Value>> {
    if images.is_empty() || adam_channel_slack::limits::js_length(text) > api::MARKDOWN_TEXT_MAX {
        return None;
    }
    let body = api::bounded_section(text);
    let mut blocks = vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": body},
    })];
    blocks.extend(images.iter().map(image_block));
    Some(blocks)
}

/// Replaces a transcript message's blocks with its text section alone (used when the last
/// attached image is removed so Slack drops the old image blocks while preserving comment text).
pub(crate) fn transcript_text_only_blocks(text: &str) -> Vec<Value> {
    let body = api::bounded_section(text);
    vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": body},
    })]
}

/// Maximum `image` blocks in one grouped image-only Slack message (1 header section + 49 images
/// fits within Slack's 50-block limit).
pub(crate) const MAX_GROUPED_IMAGES: usize = 49;

/// Builds Block Kit blocks for a grouped image-only thread reply: 1 `section` (`mrkdwn`) header
/// block followed by up to [`MAX_GROUPED_IMAGES`] `image` blocks. Each `image` block puts its
/// caption in `title` (`plain_text`, rendered by Slack directly above the image preview) when
/// non-empty, and keeps Slack's required `alt_text` (`"Image"` when empty).
pub(crate) fn grouped_image_blocks(
    header: &str,
    images: &[super::media::Image],
) -> Option<Vec<Value>> {
    if images.is_empty()
        || images.len() > MAX_GROUPED_IMAGES
        || adam_channel_slack::limits::js_length(header) > api::MARKDOWN_TEXT_MAX
    {
        return None;
    }
    let body = api::bounded_section(header);
    let mut blocks = vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": body},
    })];
    blocks.extend(images.iter().map(image_block));
    Some(blocks)
}

/// Whether Slack refused a post for its blocks: an image it could not fetch or read
/// (`invalid_blocks`, "downloading image failed") or blocks it does not take. Nothing was
/// posted, so the same text can go without them.
pub(crate) fn refused_blocks(error: &AppError) -> bool {
    let error = error.to_string();
    error.contains("invalid_blocks")
        || error.contains("msg_blocks_too_long")
        || error.contains("downloading image failed")
}

/// Whether `user` is an app or bot user (`users:read`), cached per `(install_id, user)` for
/// 30 minutes with single-flight deduplication. Errors are never cached.
pub(crate) async fn is_bot_cached(install_id: Uuid, token: &str, user: &str) -> AppResult<bool> {
    if user == "USLACKBOT" {
        return Ok(true);
    }
    BOT_LOOKUP_CACHE
        .get_or_try_insert((install_id, user.to_owned()), || is_bot(token, user))
        .await
}

/// Whether `user` is an app or bot user (`users:read`). Slackbot counts as a bot.
pub(crate) async fn is_bot(token: &str, user: &str) -> AppResult<bool> {
    if user == "USLACKBOT" {
        return Ok(true);
    }
    let response = api::call(token, "users.info", json!({ "user": user })).await?;
    Ok(response["user"]["is_bot"] == json!(true))
}

/// Whether Slack itself says `user` is a full member of the install's own workspace `team`
/// (`users:read`): not a guest (single- or multi-channel), not a person from another
/// organization (Slack Connect), not deactivated and not a bot. Only such a person's reply can
/// count as their own instruction to their agent; anything else, or an error, says no.
/// Backed by a 30-minute single-flight cache; API errors are never cached.
pub(crate) async fn proven_member(token: &str, user: &str, team: &str) -> bool {
    if team.is_empty() {
        return false;
    }
    let key = (token_cache_key(token), user.to_owned(), team.to_owned());
    match PROVEN_MEMBER_CACHE
        .get_or_try_insert(key, || async {
            let response = api::call(token, "users.info", json!({ "user": user })).await?;
            Ok(is_proven_member(&response["user"], team))
        })
        .await
    {
        Ok(proven) => proven,
        Err(error) => {
            tracing::warn!(%error, "slack member check failed; the reply stays information");
            false
        }
    }
}

pub(crate) fn is_proven_member(user: &Value, team: &str) -> bool {
    let yes = |field: &str| user[field] == json!(true);
    !team.is_empty()
        && user["team_id"].as_str() == Some(team)
        && !yes("is_restricted")
        && !yes("is_ultra_restricted")
        && !yes("is_stranger")
        && !yes("deleted")
        && !yes("is_bot")
        && !yes("is_app_user")
}

/// Link: the person's display name (`users:read`), or `None` when Slack does not say.
/// Backed by a 30-minute single-flight cache; transport errors are never cached.
pub(crate) async fn user_name(token: &str, user: &str) -> AppResult<Option<String>> {
    let key = (token_cache_key(token), user.to_owned());
    USER_NAME_CACHE
        .get_or_try_insert(key, || async {
            let response = api::request(token, "users.info", json!({ "user": user })).await?;
            let profile = &response["user"]["profile"];
            Ok(["display_name", "real_name"]
                .iter()
                .filter_map(|k| profile[*k].as_str())
                .find(|v| !v.trim().is_empty())
                .map(|v| v.chars().take(128).collect()))
        })
        .await
}

/// Update: the consent page for the app's current permissions.
pub(crate) fn authorize_url(client_id: &str) -> String {
    let mut url = reqwest::Url::parse("https://slack.com/oauth/v2/authorize").expect("static URL");
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("scope", &BOT_SCOPES.join(","));
    url.into()
}

/// Connect: removes an app Studio made when the rest of the setup failed.
pub(crate) async fn delete_app(config_token: &str, app_id: &str) {
    if let Err(error) = api::call(
        config_token.trim(),
        "apps.manifest.delete",
        json!({ "app_id": app_id }),
    )
    .await
    {
        tracing::warn!(%error, app_id, "could not delete the slack app of a failed setup");
    }
}

/// Connect: trades the code from Slack's consent page for the bot token.
pub(crate) async fn exchange(
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_url: &str,
) -> AppResult<(Credentials, Connected)> {
    let response = api::oauth_access(client_id, client_secret, code, redirect_url).await?;
    if response["ok"] != json!(true) {
        let code = response["error"].as_str().unwrap_or("unknown");
        tracing::warn!(slack_error = code, "slack oauth.v2.access refused");
        return Err(AppError::Invalid(format!(
            "Slack did not finish the install ({code}). Choose Continue in Slack to try again."
        )));
    }
    let token = response["access_token"].as_str().unwrap_or_default();
    if !token.starts_with("xoxb-") {
        return Err(AppError::Invalid(
            "Slack did not give the app a bot token. Choose Continue in Slack to try again.".into(),
        ));
    }
    Ok((
        Credentials {
            token: token.to_owned(),
            verification: None,
        },
        Connected {
            workspace_id: response["team"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            workspace_name: response["team"]["name"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(256)
                .collect(),
            app_user_id: response["bot_user_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        },
    ))
}

/// Connect: the App Manifest page of an app Studio made. Slack shows its Request URL as not
/// verified, but still sends it events once the app is allowed (confirmed live 2026-11-25), so
/// the first event marks the install verified and the admin does nothing here.
pub(crate) fn verify_url(workspace_id: &str, app_id: &str) -> String {
    format!("https://app.slack.com/app-settings/{workspace_id}/{app_id}/app-manifest")
}

/// Install App page of the organization's app, where Slack issues a new bot token. Without an app
/// id (an app made by hand), the list of the admin's apps.
pub(crate) fn reinstall_url(app_id: Option<&str>) -> String {
    match app_id.filter(|app| !app.is_empty() && app.bytes().all(|b| b.is_ascii_alphanumeric())) {
        Some(app) => format!("https://api.slack.com/apps/{app}/install-on-team"),
        None => "https://api.slack.com/apps".to_owned(),
    }
}

/// Connect: Slack's `auth.test` proves the token works and names its workspace and bot user.
pub(crate) async fn check(credentials: &Credentials) -> AppResult<Connected> {
    let response = api::request(&credentials.token, "auth.test", json!({})).await?;
    if response["ok"] != json!(true) {
        let code = response["error"].as_str().unwrap_or("unknown");
        tracing::warn!(slack_error = code, "slack auth.test refused the bot token");
        return Err(AppError::Invalid(format!(
            "Slack did not accept the bot token ({code}). Install the app to your workspace, then copy its Bot User OAuth Token again."
        )));
    }
    Ok(Connected {
        workspace_id: response["team_id"].as_str().unwrap_or_default().to_owned(),
        workspace_name: response["team"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(256)
            .collect(),
        app_user_id: response["user_id"].as_str().unwrap_or_default().to_owned(),
    })
}

/// Ingress: Slack signs each request with the app's signing secret (`v0=` HMAC, 5-minute window).
pub(crate) fn verify(secret: Option<&str>, headers: &HeaderMap, body: &[u8]) -> bool {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let Some(secret) = secret else {
        return false;
    };
    verify::check(
        secret.as_bytes(),
        header("x-slack-request-timestamp"),
        header("x-slack-signature"),
        body,
        chrono::Utc::now().timestamp(),
    )
    .inspect_err(|refused| tracing::warn!(?refused, "slack request refused"))
    .is_ok()
}

/// Ingress: what a verified Slack request carries. `None` for a request Studio cannot read.
///
/// Adam classifies the body (`parse_slack_webhook_body`). A mention or a direct message
/// comes back without the envelope, so the provider event id — which lives only on the
/// envelope — is still read here. A thread reply in a channel is `Unsupported` there and
/// stays an event; [`message`] decides whether it is an ask.
pub(crate) fn inbound(body: &[u8]) -> Option<Inbound> {
    use adam_channel_slack::chat_adapter_slack::webhook::{
        SlackWebhookParseOptions, SlackWebhookPayload, parse_slack_webhook_body,
    };
    let text = std::str::from_utf8(body).ok()?;
    let parsed = parse_slack_webhook_body(text, &SlackWebhookParseOptions::default()).ok()?;
    if let SlackWebhookPayload::UrlVerification { challenge } = parsed {
        return (!challenge.is_empty())
            .then(|| Inbound::Handshake(json!({ "challenge": challenge })));
    }
    let envelope: Value = serde_json::from_str(text).ok()?;
    match envelope["type"].as_str()? {
        "event_callback" => {
            let event_id = envelope["event_id"].as_str()?.to_owned();
            if event_id.is_empty() || event_id.len() > 128 {
                return None;
            }
            Some(Inbound::Event { event_id, envelope })
        }
        // For example `app_rate_limited`: acknowledged, not queued.
        _ => Some(Inbound::Other),
    }
}

pub(crate) const STOP_ANSWER_ACTION_ID: &str = "chief_stop_answer";
/// Rerun the same request after a long-lasting team-model failure.
pub(crate) const MODEL_FALLBACK_RETRY_ACTION_ID: &str = "model_fallback_retry";
/// Slack `action_id` for per-question radio buttons on a question-set card.
pub(crate) const PROMPT_RADIO_ACTION_ID: &str = "prompt_radio";
/// Slack `action_id` for submitting all radio answers on a question-set card.
pub(crate) const PROMPT_SET_SUBMIT_ACTION_ID: &str = "prompt_set_submit";
/// Slack `block_id` hosting the inline `CardKind::Source` repository checkboxes.
pub(crate) const SOURCE_REPOS_BLOCK_ID: &str = "source_repos_picker";
/// Slack `action_id` for the inline `CardKind::Source` repository checkboxes.
pub(crate) const SOURCE_REPOS_CHECKBOXES_ACTION_ID: &str = "source_repos_select";
/// Slack `action_id` for saving selected repositories on an inline `CardKind::Source` card.
pub(crate) const SOURCE_REPOS_SAVE_ACTION_ID: &str = "source_repos_save";
/// Open the decision from a DM card. Separate from generic link buttons.
pub(crate) const OPEN_DECISION_ACTION_ID: &str = "open_decision";
/// Slack `action_id` for accepting a proposed knowledge document from the Work Object Flexpane.
pub(crate) const FLEXPANE_DECISION_ACCEPT_ACTION_ID: &str = "flexpane_decision_accept";
/// Slack `action_id` for rejecting a proposed knowledge document from the Work Object Flexpane.
pub(crate) const FLEXPANE_DECISION_REJECT_ACTION_ID: &str = "flexpane_decision_reject";
/// Slack `action_id` for approving and merging a pending change from the Work Object Flexpane.
pub(crate) const FLEXPANE_CHANGE_APPROVE_ACTION_ID: &str = "flexpane_change_approve";
/// Slack `action_id` for rejecting a pending or held change from the Work Object Flexpane.
pub(crate) const FLEXPANE_CHANGE_REJECT_ACTION_ID: &str = "flexpane_change_reject";
/// Slack `action_id` for closing a thread from the Work Object Flexpane.
pub(crate) const FLEXPANE_THREAD_CLOSE_ACTION_ID: &str = "flexpane_thread_close";
/// Slack `action_id` for reopening a closed thread from the Work Object Flexpane.
pub(crate) const FLEXPANE_THREAD_REOPEN_ACTION_ID: &str = "flexpane_thread_reopen";
/// Slack `action_id` for opening the Comment modal on a thread from the Work Object Flexpane.
pub(crate) const FLEXPANE_THREAD_COMMENT_ACTION_ID: &str = "flexpane_thread_comment";
/// Slack `action_id` for opening the Close Incident modal from the Work Object Flexpane.
pub(crate) const FLEXPANE_INCIDENT_CLOSE_ACTION_ID: &str = "flexpane_incident_close";
/// Slack `action_id` for accepting a team-wide proposal on an Alignment Channel decision card.
pub(crate) const ALIGNMENT_DECISION_ACCEPT_ACTION_ID: &str = "alignment_decision_accept";
/// Slack `action_id` for rejecting a team-wide proposal on an Alignment Channel decision card.
pub(crate) const ALIGNMENT_DECISION_REJECT_ACTION_ID: &str = "alignment_decision_reject";
/// Slack `action_id` for accepting a proposed decision directly from a Chief reply card.
pub(crate) const CHIEF_CARD_DECISION_ACCEPT_ACTION_ID: &str = "chief_card_decision_accept";
/// Slack `action_id` for rejecting a proposed decision directly from a Chief reply card.
pub(crate) const CHIEF_CARD_DECISION_REJECT_ACTION_ID: &str = "chief_card_decision_reject";
/// Slack `action_id` for approving & merging a pending change directly from a Chief reply card.
pub(crate) const CHIEF_CARD_CHANGE_APPROVE_ACTION_ID: &str = "chief_card_change_approve";
/// Slack `action_id` for requesting changes on a pending change directly from a Chief reply card.
pub(crate) const CHIEF_CARD_CHANGE_REJECT_ACTION_ID: &str = "chief_card_change_reject";
/// Slack `action_id` for acknowledging (`Got it`) a teammate message directly from a Chief reply card.
pub(crate) const CHIEF_CARD_MESSAGE_ACK_ACTION_ID: &str = "chief_card_message_ack";
/// Slack `action_id` for the assistant split-pane status table's `static_select` action menu.
pub(crate) const ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID: &str = "assistant_status_action_select";
/// Maximum byte length of a single Slack checkbox option value.
pub(crate) const SOURCE_VALUE_MAX: usize = VALUE_MAX;

/// Prompt: a button click on a prompt (a verified `block_actions` form body), as the envelope
/// the worker reads (`prompts::Click` or `prompts::SetClick`), with its own id: Slack sends a
/// click no event id, so the message, the click time and the user name it. `None` for anything
/// else (including `radio_buttons` toggle events, which only update Slack's client state until
/// Submit is clicked).
pub(crate) fn action(body: &[u8]) -> Option<(String, Value)> {
    use adam_channel_slack::chat_adapter_slack::webhook::{
        SlackWebhookParseOptions, SlackWebhookPayload, parse_slack_webhook_body,
    };
    let options = SlackWebhookParseOptions {
        content_type: Some("application/x-www-form-urlencoded".into()),
    };
    let click = match parse_slack_webhook_body(std::str::from_utf8(body).ok()?, &options).ok()? {
        SlackWebhookPayload::BlockActions(click) => {
            if let Some(raw) = views::from_table(&Value::Object(click.raw.clone())) {
                return views::interaction(raw);
            }
            if views::handles(&click.actions.first()?.action_id) {
                return views::interaction(Value::Object(click.raw));
            }
            click
        }
        SlackWebhookPayload::Unsupported { raw, .. } => {
            return views::interaction(Value::Object(raw));
        }
        SlackWebhookPayload::ViewSubmission(view) => {
            if view.callback_id == super::notice::review::KIND {
                return super::notice::review::submission(&view);
            }
            return views::interaction(Value::Object(view.raw));
        }
        _ => return None,
    };
    let action = click.actions.first()?;
    let raw_action = click.raw.get("actions")?.get(0)?;
    let action_id = raw_action
        .get("action_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let action_type = raw_action
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // Toggling a radio button or checkbox only updates Slack's client state until Submit/Save is clicked.
    if action_type == "radio_buttons"
        || action_id == PROMPT_RADIO_ACTION_ID
        || action_type == "checkboxes"
        || action_id == SOURCE_REPOS_CHECKBOXES_ACTION_ID
    {
        return None;
    }
    if click.user_id.is_empty() {
        return None;
    }
    let clicked_at = raw_action
        .get("action_ts")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    // Work Object Flexpane actions arrive as `block_actions` without `channel` or `message`.
    if matches!(
        action_id,
        FLEXPANE_DECISION_ACCEPT_ACTION_ID
            | FLEXPANE_DECISION_REJECT_ACTION_ID
            | FLEXPANE_CHANGE_APPROVE_ACTION_ID
            | FLEXPANE_CHANGE_REJECT_ACTION_ID
            | FLEXPANE_THREAD_REOPEN_ACTION_ID
    ) {
        // Fail closed on workspace identity: `ingress::click` checks `envelope["team"]`.
        let top_team = click
            .team_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let user_team = click
            .raw
            .get("user")
            .and_then(|u| u.get("team_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let (Some(a), Some(b)) = (top_team, user_team)
            && a != b
        {
            return None;
        }
        let team = top_team.or(user_team)?;
        let trigger_id = click
            .raw
            .get("trigger_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let value = action.value.as_deref()?.trim();

        if action_id == FLEXPANE_DECISION_ACCEPT_ACTION_ID
            || action_id == FLEXPANE_DECISION_REJECT_ACTION_ID
        {
            let mut parts = value.split(':');
            let project_id = Uuid::parse_str(parts.next()?).ok()?;
            let doc_id = Uuid::parse_str(parts.next()?).ok()?;
            let revision = Uuid::parse_str(parts.next()?).ok()?;
            if parts.next().is_some() {
                return None;
            }
            let id = format!("wo_decision:{doc_id}:{clicked_at}:{}", click.user_id);
            if id.len() > 128 {
                return None;
            }
            let decision_action = if action_id == FLEXPANE_DECISION_ACCEPT_ACTION_ID {
                "accept"
            } else {
                "reject"
            };
            return Some((
                id,
                json!({
                    "kind": super::unfurl::FlexpaneDecisionClick::KIND,
                    "action": decision_action,
                    "user": click.user_id,
                    "triggerId": trigger_id,
                    "projectId": project_id,
                    "docId": doc_id,
                    "revision": revision,
                    "team": team,
                }),
            ));
        }

        if action_id == FLEXPANE_CHANGE_APPROVE_ACTION_ID
            || action_id == FLEXPANE_CHANGE_REJECT_ACTION_ID
        {
            let mut parts = value.splitn(3, ':');
            let project_id = Uuid::parse_str(parts.next()?).ok()?;
            let submission_id = Uuid::parse_str(parts.next()?).ok()?;
            let head_sha = parts.next()?.trim();
            if head_sha.is_empty()
                || head_sha.len() > 64
                || !head_sha.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return None;
            }
            let id = format!("wo_change:{submission_id}:{clicked_at}:{}", click.user_id);
            if id.len() > 128 {
                return None;
            }
            let change_action = if action_id == FLEXPANE_CHANGE_APPROVE_ACTION_ID {
                "approve"
            } else {
                "reject"
            };
            return Some((
                id,
                json!({
                    "kind": super::unfurl::FlexpaneChangeClick::KIND,
                    "action": change_action,
                    "user": click.user_id,
                    "triggerId": trigger_id,
                    "projectId": project_id,
                    "submissionId": submission_id,
                    "headSha": head_sha,
                    "team": team,
                }),
            ));
        }

        let thread_id = Uuid::parse_str(value).ok()?;
        let id = format!("wo_thread:{thread_id}:{clicked_at}:{}", click.user_id);
        if id.len() > 128 {
            return None;
        }
        return Some((
            id,
            json!({
                "kind": super::unfurl::FlexpaneThreadLifecycleClick::KIND,
                "action": "reopen",
                "user": click.user_id,
                "triggerId": trigger_id,
                "threadId": thread_id,
                "team": team,
            }),
        ));
    }
    // `open_decision`, `open_document`, `open_document:<n>`, or a `review:` option chosen in
    // the assistant split-pane status `static_select` open any knowledge document inside Slack.
    let status_select_review_value = if action_id == ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID {
        let raw_selected = action
            .selected_option_value
            .as_deref()
            .or_else(|| {
                raw_action
                    .pointer("/selected_option/value")
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .unwrap_or_default();
        match super::card_render::parse_status_select_value(raw_selected) {
            Some(super::card_render::ParsedStatusSelectAction::ReviewDecision {
                value, ..
            }) => Some(value),
            _ => None,
        }
    } else {
        None
    };
    if super::decision_view::is_open_document_action_id(action_id)
        || status_select_review_value.is_some()
    {
        let team = click
            .team_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                click
                    .raw
                    .get("user")
                    .and_then(|u| u.get("team_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })?;
        let trigger_id = click
            .raw
            .get("trigger_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let raw_value = status_select_review_value
            .as_deref()
            .or(action.value.as_deref())
            .or_else(|| raw_action.get("url").and_then(Value::as_str))?;
        let target = super::decision_view::parse_open_decision_value(raw_value)?;
        let id = format!("open_decision:{clicked_at}:{}", click.user_id);
        if id.len() > 128 {
            return None;
        }
        let source_channel = click
            .channel_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let source_thread_ts = click
            .raw
            .get("message")
            .and_then(|m| m.get("thread_ts").or_else(|| m.get("ts")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                click
                    .message_ts
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let source = source_channel.zip(source_thread_ts);
        return Some((
            id,
            super::decision_view::OpenDecisionClick::to_envelope(
                &click.user_id,
                trigger_id,
                &target,
                team,
                source,
            ),
        ));
    }
    // In-modal decision actions (`Accept`, `Accept & build`, `Reject`) arrive without `channel`
    // or `message`, carrying `view.id` instead.
    if let Some(modal_action) = super::decision_view::DecisionModalAction::from_action_id(action_id)
    {
        let team = click
            .team_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                click
                    .raw
                    .get("user")
                    .and_then(|u| u.get("team_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })?;
        let view_id = click
            .raw
            .get("view")
            .and_then(|v| v.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let source = super::decision_view::parse_modal_source_metadata(
            click
                .raw
                .get("view")
                .and_then(|v| v.get("private_metadata"))
                .and_then(Value::as_str),
        );
        let (project_id, doc_id, revision, thread_id) =
            super::decision_view::parse_modal_action_value(action.value.as_deref()?)?;
        let id = format!("decision_view:{doc_id}:{clicked_at}:{}", click.user_id);
        if id.len() > 128 {
            return None;
        }
        return Some((
            id,
            super::decision_view::DecisionViewActionClick::to_envelope(
                &click.user_id,
                view_id,
                modal_action,
                project_id,
                doc_id,
                revision,
                thread_id,
                team,
                source.as_ref().map(|(c, t)| (c.as_str(), t.as_str())),
            ),
        ));
    }
    let conversation = click.channel_id.as_deref()?;
    let message_ts = click.message_ts.as_deref()?;
    let id = format!("action:{message_ts}:{clicked_at}:{}", click.user_id);
    if id.len() > 128 {
        return None;
    }
    // A verified button press and Slack's session Stop use the same authorization
    // and replay checks. The timestamp comes from Slack's message, never the value.
    if action_id == STOP_ANSWER_ACTION_ID {
        let thread = match action_type {
            "button" => action.value.as_deref()?,
            "static_select" => action.selected_option_value.as_deref()?,
            _ => return None,
        }
        .trim();
        if thread.is_empty() || thread.len() > 64 {
            return None;
        }
        return Some((
            id,
            json!({
                "team": click.team_id.as_deref()?,
                "conversation": conversation,
                "event": {
                    "type": "agent_session_stopped",
                    "channel": conversation,
                    "thread_ts": thread,
                    "user": click.user_id,
                    "streaming_message_ts": [message_ts]
                }
            }),
        ));
    }
    if let Some(envelope) = super::notice::review::click(&click, action_id) {
        return Some((id, envelope));
    }
    if matches!(action_id, MODEL_FALLBACK_RETRY_ACTION_ID) && action_type == "button" {
        let value = action.value.as_deref()?.trim();
        if value.is_empty() || value.len() > 80 {
            return None;
        }
        return Some((
            id,
            json!({
                "kind": "model_fallback_click",
                "user": click.user_id,
                "conversation": conversation,
                "messageTs": message_ts,
                "threadTs": click.thread_ts,
                "actionId": action_id,
                "value": value,
            }),
        ));
    }
    if action_id == ALIGNMENT_DECISION_ACCEPT_ACTION_ID
        || action_id == ALIGNMENT_DECISION_REJECT_ACTION_ID
    {
        let value = action.value.as_deref()?.trim();
        let (card_id, decision_action) = value.split_once(':')?;
        let card_id = Uuid::parse_str(card_id).ok()?;
        let expected_action = if action_id == ALIGNMENT_DECISION_ACCEPT_ACTION_ID {
            "accept"
        } else {
            "reject"
        };
        if decision_action != expected_action {
            return None;
        }
        return Some((
            id,
            json!({
                "kind": super::alignment::AlignmentDecisionClick::KIND,
                "user": click.user_id,
                "conversation": conversation,
                "messageTs": message_ts,
                "cardId": card_id,
                "action": decision_action,
                "team": click.team_id,
            }),
        ));
    }
    if action_id == super::feedback::CHIEF_FEEDBACK_ACTION_ID
        || action_id == super::feedback::AMBIENT_FEEDBACK_ACTION_ID
    {
        let value = action.value.as_deref()?;
        let (target, vote) = super::feedback::parse_action(action_id, value)?;
        let message_blocks = if private_conversation(conversation) {
            click.message_blocks
        } else {
            Vec::new()
        };
        return Some((
            id,
            super::feedback::FeedbackClick::to_envelope(
                &click.user_id,
                conversation,
                message_ts,
                click.thread_ts.as_deref(),
                target,
                vote,
                click.team_id.as_deref(),
                message_blocks,
            ),
        ));
    }
    if action_id == PROMPT_SET_SUBMIT_ACTION_ID {
        let mut answers = Vec::new();
        if let Some(values) = click
            .raw
            .get("state")
            .and_then(|s| s.get("values"))
            .and_then(Value::as_object)
        {
            for (block_id, block_state) in values {
                let Some(val) = block_state
                    .get(PROMPT_RADIO_ACTION_ID)
                    .and_then(|r| r.get("selected_option"))
                    .and_then(|o| o.get("value"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                if val.len() > VALUE_MAX {
                    continue;
                }
                let Some((prompt_id, option_id)) = val.split_once(':') else {
                    continue;
                };
                if prompt_id == block_id && uuid::Uuid::parse_str(prompt_id).is_ok() {
                    answers.push(json!({"prompt": prompt_id, "option": option_id}));
                }
            }
        }
        return Some((
            id,
            json!({
                "kind": super::prompts::SetClick::KIND,
                "action": "submit",
                "user": click.user_id,
                "conversation": conversation,
                "messageTs": message_ts,
                "answers": answers,
                "team": click.team_id,
            }),
        ));
    }
    if action_id == SOURCE_REPOS_SAVE_ACTION_ID {
        let project_id = action
            .value
            .as_deref()
            .and_then(|v| uuid::Uuid::parse_str(v.trim()).ok())?;
        let mut repositories = Vec::new();
        if let Some(selected) = click
            .raw
            .get("state")
            .and_then(|s| s.get("values"))
            .and_then(|v| v.get(SOURCE_REPOS_BLOCK_ID))
            .and_then(|b| b.get(SOURCE_REPOS_CHECKBOXES_ACTION_ID))
            .and_then(|c| c.get("selected_options"))
            .and_then(Value::as_array)
        {
            for option in selected
                .iter()
                .take(super::card_render::SOURCE_INLINE_MAX_REPOS)
            {
                if let Some(repo) = option
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty() && v.len() <= VALUE_MAX && v.contains('/'))
                {
                    repositories.push(repo.to_owned());
                }
            }
        }
        return Some((
            id,
            json!({
                "kind": super::worker::SourceSelectClick::KIND,
                "user": click.user_id,
                "conversation": conversation,
                "messageTs": message_ts,
                "projectId": project_id,
                "repositories": repositories,
                "team": click.team_id,
            }),
        ));
    }
    let base_action_id = action_id.split(':').next().unwrap_or(action_id);
    let resolved_chief_card: Option<(&'static str, String, Option<usize>, Option<String>)> =
        if action_id == ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID {
            let raw_selected = action
                .selected_option_value
                .as_deref()
                .or_else(|| {
                    raw_action
                        .pointer("/selected_option/value")
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|v| !v.is_empty() && v.len() <= VALUE_MAX)?;
            match super::card_render::parse_status_select_value(raw_selected)? {
                super::card_render::ParsedStatusSelectAction::AcceptDecision {
                    row_number,
                    value,
                } => Some((
                    CHIEF_CARD_DECISION_ACCEPT_ACTION_ID,
                    value,
                    Some(row_number),
                    Some(raw_selected.to_owned()),
                )),
                super::card_render::ParsedStatusSelectAction::ApproveChange { .. }
                | super::card_render::ParsedStatusSelectAction::ReviewDecision { .. } => {
                    return None;
                }
            }
        } else {
            let matched = match base_action_id {
                CHIEF_CARD_DECISION_ACCEPT_ACTION_ID => Some(CHIEF_CARD_DECISION_ACCEPT_ACTION_ID),
                CHIEF_CARD_DECISION_REJECT_ACTION_ID => Some(CHIEF_CARD_DECISION_REJECT_ACTION_ID),
                CHIEF_CARD_CHANGE_APPROVE_ACTION_ID => Some(CHIEF_CARD_CHANGE_APPROVE_ACTION_ID),
                CHIEF_CARD_CHANGE_REJECT_ACTION_ID => Some(CHIEF_CARD_CHANGE_REJECT_ACTION_ID),
                CHIEF_CARD_MESSAGE_ACK_ACTION_ID => Some(CHIEF_CARD_MESSAGE_ACK_ACTION_ID),
                _ => None,
            };
            if let Some(canonical_id) = matched {
                let value = action
                    .value
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty() && v.len() <= VALUE_MAX)?;
                let acted_row = raw_action
                    .pointer("/text/text")
                    .and_then(Value::as_str)
                    .and_then(super::card_render::parse_row_number_from_button_label);
                Some((canonical_id, value.to_owned(), acted_row, None))
            } else {
                None
            }
        };
    if let Some((canonical_action_id, value, acted_row, selected_option_value)) =
        resolved_chief_card
    {
        let message_blocks = click
            .raw
            .get("message")
            .and_then(|m| m.get("blocks"))
            .and_then(Value::as_array);
        let card_title = message_blocks
            .and_then(|blocks| {
                blocks.iter().find_map(|b| {
                    let txt = b.pointer("/text/text").and_then(Value::as_str)?;
                    let first_line = txt.lines().next()?;
                    let rest = first_line.strip_prefix('*')?;
                    let end = rest.find('*')?;
                    let heading = rest[..end].trim();
                    (!heading.is_empty()).then(|| heading.to_owned())
                })
            })
            .unwrap_or_default();
        let link_url = message_blocks
            .and_then(|blocks| {
                blocks.iter().find_map(|b| {
                    b.get("elements")
                        .and_then(Value::as_array)?
                        .iter()
                        .find(|el| el["action_id"].as_str() == Some("open_link"))
                        .and_then(|el| el["url"].as_str())
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .map(str::to_owned)
                })
            })
            .unwrap_or_default();
        let block_id = click
            .raw
            .get("actions")
            .and_then(Value::as_array)
            .and_then(|actions| actions.first())
            .and_then(|first| first.get("block_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let mut envelope = json!({
            "kind": super::worker::ChiefCardActionClick::KIND,
            "user": click.user_id,
            "conversation": conversation,
            "messageTs": message_ts,
            "threadTs": click.thread_ts.as_deref().unwrap_or_default(),
            "blockId": block_id,
            "actionId": canonical_action_id,
            "value": value,
            "title": card_title,
            "linkUrl": link_url,
            "team": click.team_id,
        });
        if block_id == super::card_render::ASSISTANT_STATUS_ACTIONS_BLOCK_ID {
            if let Some(row) = acted_row {
                envelope["actedRow"] = json!(row);
            }
            if let Some(sel) = selected_option_value {
                envelope["selectedOptionValue"] = json!(sel);
            }
            if let Some(blocks) = message_blocks {
                envelope["messageBlocks"] = Value::Array(blocks.clone());
            }
        }
        return Some((id, envelope));
    }
    // A button carries its value; a select menu carries the chosen option's.
    let value = action
        .value
        .as_deref()
        .or(action.selected_option_value.as_deref())?;
    if value.len() > 256 {
        return None;
    }
    Some((
        id,
        json!({
            "kind": super::prompts::Click::KIND,
            "user": click.user_id,
            "conversation": conversation,
            "messageTs": message_ts,
            "value": value,
            "team": click.team_id,
        }),
    ))
}

/// Keep Stop behind one secondary menu on installations without a native control.
pub(super) fn stop_menu(
    id: &str,
    label: &str,
    value: &str,
) -> adam_channel_slack::card::ActionsChild {
    use adam_channel_slack::card::{ActionsChild, SelectElement, select_option};
    ActionsChild::Select(SelectElement {
        id: id.into(),
        label: "More actions".into(),
        options: vec![select_option(label, value)],
        initial_option: None,
    })
}

/// A card as Block Kit. An app made before interactivity was on (or by hand) shows link buttons
/// as plain links: Slack marks a button click it cannot deliver as failed.
pub(crate) fn card_blocks(
    card: &adam_channel_slack::card::CardElement,
    app_version: i64,
) -> Vec<Value> {
    use adam_channel_slack::card::{ActionsChild, CardChild};
    use adam_channel_slack::chat_adapter_slack::blocks::card_to_slack_blocks;
    if app_version >= MANIFEST_VERSION_ACTIONS {
        return card_to_slack_blocks(card);
    }
    let mut plain = card.clone();
    plain.children = card
        .children
        .iter()
        .flat_map(|child| match child {
            CardChild::Actions { children } => children
                .iter()
                .filter_map(|action| match action {
                    ActionsChild::LinkButton(link) => Some(CardChild::Link {
                        url: link.url.clone(),
                        label: link.label.clone(),
                    }),
                    _ => None,
                })
                .collect(),
            other => vec![other.clone()],
        })
        .collect();
    card_to_slack_blocks(&plain)
}

/// Slack shows at most this many characters of a button's text and of a select or radio option's text.
const LABEL_MAX: usize = 75;
/// A select menu holds at most this many options; more go as the numbered list only.
const SELECT_MAX: usize = 100;
/// A Slack `radio_buttons` element holds at most this many options.
pub(crate) const RADIO_MAX: usize = 10;
/// Maximum questions grouped into one Slack question-set card (5 × 2 + 4 = 14 blocks, well under 50).
pub(crate) const SET_MAX: usize = 5;
/// Slack refuses a longer button or option value.
const VALUE_MAX: usize = 150;
/// Maximum characters for a single option description line in a question card's mrkdwn section.
const DESCRIPTION_MAX: usize = 250;

pub(crate) fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    text.chars().take(max - 1).collect::<String>() + "…"
}

/// Option indices ordered with `style: "primary"` first, preserving relative order otherwise.
fn ordered_option_indices(options: &[Value]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..options.len()).collect();
    order.sort_by_key(|&index| usize::from(options[index]["style"].as_str() != Some("primary")));
    order
}

/// Formats any option descriptions as a bulleted mrkdwn list (`• *Label*: description`), ordered
/// primary-first to match the buttons or radio options. Returns `None` when no option carries a
/// description.
fn option_descriptions_mrkdwn(options: &[Value]) -> Option<String> {
    let lines: Vec<String> = ordered_option_indices(options)
        .into_iter()
        .filter_map(|index| {
            let option = &options[index];
            let desc = option["description"]
                .as_str()
                .map(str::trim)
                .filter(|d| !d.is_empty())?;
            let label = option["label"]
                .as_str()
                .or_else(|| option["id"].as_str())
                .unwrap_or_default();
            Some(format!(
                "• *{}*: {}",
                escaped(&cut(label, LABEL_MAX)),
                escaped(&cut(desc, DESCRIPTION_MAX))
            ))
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A question shows at most four buttons (matching `ask_question`'s 4-option limit, leaving room
/// for `Open in Hamster` under `MAX_BUTTONS = 5`). Accept, reject, submit, approve, and ask show two.
fn button_cap(options: &[Value]) -> usize {
    let action = options.iter().all(|option| {
        matches!(
            option["id"].as_str(),
            Some("accept" | "reject" | "submit" | "approve" | "ask")
        )
    });
    let cap = if action { 2 } else { 4 };
    cap.min(super::prompts::MAX_BUTTONS)
}

/// Prompt: the text, then one button per option, or one select menu when there are more than
/// the card allows. The primary option is first and is the green button. Each value names the
/// prompt and the option (`<prompt>:<option id>`); the click is still checked against the
/// prompt's own message and member.
pub(crate) fn prompt_blocks(text: &str, prompt: uuid::Uuid, options: &[Value]) -> Vec<Value> {
    let Some(elements) = option_elements(prompt, options).filter(|e| !e.is_empty()) else {
        return Vec::new();
    };
    vec![
        json!({"type": "section", "text": {"type": "mrkdwn", "text": api::bounded_section(text)}}),
        json!({"type": "actions", "elements": elements}),
    ]
}

/// The buttons (or one select menu) for a prompt's options. `None` when Slack cannot show them:
/// too many options, or a value too long.
fn option_elements(prompt: uuid::Uuid, options: &[Value]) -> Option<Vec<Value>> {
    let values: Vec<String> = options
        .iter()
        .map(|o| {
            let action = o["id"].as_str().unwrap_or_default();
            match o["revision"].as_str() {
                Some(revision) => format!("{prompt}:{action}:{revision}"),
                None => format!("{prompt}:{action}"),
            }
        })
        .collect();
    if options.len() > SELECT_MAX || values.iter().any(|v| v.len() > VALUE_MAX) {
        return None;
    }
    if options.is_empty() {
        return Some(Vec::new());
    }
    let order = ordered_option_indices(options);
    // The text above names no numbers when buttons show, so neither do the buttons.
    let labelled = |option: &Value| cut(option["label"].as_str().unwrap_or_default(), LABEL_MAX);
    if options.len() > button_cap(options) {
        let choices: Vec<Value> = order
            .iter()
            .map(|&index| {
                json!({
                    "text": {"type": "plain_text", "text": labelled(&options[index])},
                    "value": &values[index],
                })
            })
            .collect();
        return Some(vec![json!({
            "type": "static_select",
            "action_id": "prompt_select",
            "placeholder": {"type": "plain_text", "text": "Choose an answer"},
            "options": choices,
        })]);
    }
    Some(
        order
            .iter()
            .enumerate()
            .map(|(n, &index)| {
                let option = &options[index];
                let mut button = json!({
                    "type": "button",
                    "action_id": format!("prompt_option_{n}"),
                    "text": {"type": "plain_text", "text": labelled(option)},
                    "value": &values[index],
                });
                if let Some(style) = option["style"]
                    .as_str()
                    .filter(|s| matches!(*s, "primary" | "danger"))
                {
                    button["style"] = json!(style);
                }
                button
            })
            .collect(),
    )
}

/// Slack's own relative time ("5 minutes ago") for `at`, in seconds since 1970.
fn ago(at: i64) -> String {
    let fallback = chrono::DateTime::from_timestamp(at, 0)
        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default();
    format!("<!date^{at}^{{ago}}|{fallback}>")
}

fn context(text: String) -> Value {
    json!({"type": "context", "elements": [{"type": "mrkdwn", "text": text}]})
}

/// A Slack mrkdwn hyperlink with label characters escaped so user text cannot break link syntax
/// or format itself.
fn slack_link(url: &str, label: &str) -> String {
    let label = unmarked(&escaped(label)).replace('|', "∣");
    format!("<{url}|{label}>")
}

/// A `plain_text` element: Slack shows its words exactly as written, never as formatting,
/// mentions or links.
fn plain(text: &str) -> Value {
    json!({"type": "plain_text", "text": text, "emoji": false})
}

/// A card's grey first line: what it is, who and where (with clickable thread link when known),
/// then when. Who and where are people's words, so they are a `plain_text` element of their own.
fn card_context(card: &Value) -> Option<Value> {
    let mut elements = Vec::new();
    // A bold label first, so a code change to merge never reads as a decision proposal.
    if let Some(tag) = super::prompts::card_tag(card) {
        elements.push(json!({"type": "mrkdwn", "text": format!("*{}*", tag.to_uppercase())}));
    }
    if let Some(words) = card["context"]
        .as_str()
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        elements.push(plain(words));
    }
    let mut rest = Vec::new();
    if let Some(thread_title) = card["thread"]["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let short = cut(thread_title, 60);
        rest.push(
            match card["thread"]["url"].as_str().filter(|u| !u.is_empty()) {
                Some(url) => format!("on {}", slack_link(url, &short)),
                None => format!("on “{}”", unmarked(&escaped(&short))),
            },
        );
    }
    if let Some(at) = card["at"].as_i64() {
        rest.push(ago(at));
    }
    if !rest.is_empty() {
        let lead = if elements.is_empty() { "" } else { "· " };
        elements.push(json!({"type": "mrkdwn", "text": format!("{lead}{}", rest.join(" · "))}));
    }
    (!elements.is_empty()).then(|| json!({"type": "context", "elements": elements}))
}

/// Formats a card's lead statement as a single-line Slack bold span (`*...*`), bounded to at most
/// `cap` characters (including the wrapping `*` delimiters). Collapses newlines/whitespace so
/// Slack bold never breaks across lines, strips redundant Markdown `**` markers, replaces any
/// remaining literal `*` with `∗` (U+2217) so outer `*...*` never leaves an unmatched trailing `*`,
/// and truncates span-aware so inline code spans are never cut mid-span.
fn format_bold_statement(statement: &str, cap: usize) -> Option<String> {
    let collapsed = statement.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let esc = escaped(&collapsed);
    // Strip Markdown `**` bold wrappers (the entire statement is already bold) and neutralize any
    // remaining literal `*` so outer `*...*` always pairs cleanly in Slack mrkdwn.
    let no_stars = esc.replace("**", "").replace('*', "∗");
    let inner_cap = cap.saturating_sub(2);
    let bounded = markdown::truncate_mrkdwn(&no_stars, inner_cap);
    let bounded = bounded.trim();
    (!bounded.is_empty()).then(|| format!("*{bounded}*"))
}

/// Shared top blocks for any prompt card (pending, in-progress, and resolved): divider, context
/// header (with clickable thread link and timestamp when present), full bold statement (preferring
/// `body` over truncated `title` so it is shown once without truncation), optional quoted message
/// or reviewer note, optional rationale, and optional grey source/stats line.
fn card_top_blocks(card: &Value) -> Vec<Value> {
    let words = |field: &str| card[field].as_str().filter(|text| !text.trim().is_empty());
    let mut blocks: Vec<Value> = std::iter::once(json!({"type": "divider"}))
        .chain(card_context(card))
        .collect();
    // Prefer `body` over `title` when both exist (e.g. `headline()` truncated `title` at 80 chars
    // and kept the full text in `body`), so the full statement is shown once and never duplicated.
    let statement = words("body").or_else(|| words("title"));
    let decision = card["kind"] == "decision";
    let discovery_input = card["kind"] == "discovery_input";
    let quote = words("quote");
    let why = words("why");
    let mut lines = Vec::new();
    if let Some(statement) = statement {
        let cap = match (quote.is_some(), why.is_some()) {
            (true, _) => 1800,
            (false, true) => 2400,
            (false, false) => 2900,
        };
        if let Some(bold) = format_bold_statement(statement, cap) {
            lines.push(bold);
        }
    }
    if let Some(quote) = quote {
        let body = markdown::gfm_to_slack_mrkdwn_untrusted(quote);
        let used: usize = lines.iter().map(|l| l.chars().count() + 1).sum();
        let reserve = if why.is_some() { 470 } else { 0 };
        let remaining = 3000usize.saturating_sub(used).saturating_sub(reserve);
        if remaining > 0 {
            if discovery_input {
                let prefix = "> *Context:* ";
                let budget = remaining.min(600).saturating_sub(prefix.chars().count());
                if budget > 0 {
                    let snippet = markdown::truncate_mrkdwn(&body, budget);
                    let quoted = snippet
                        .lines()
                        .enumerate()
                        .map(|(idx, line)| {
                            if idx == 0 {
                                format!("{prefix}{line}")
                            } else {
                                format!("> {line}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    lines.push(quoted);
                }
            } else {
                lines.push(markdown::truncate_mrkdwn(&body, remaining));
            }
        }
    }
    if let Some(why) = why {
        let why_text = why.split_whitespace().collect::<Vec<_>>().join(" ");
        let converted = markdown::gfm_to_slack_mrkdwn_untrusted(&why_text);
        let why_cap = if decision { 200 } else { 450 };
        lines.push(markdown::truncate_mrkdwn(&converted, why_cap));
    }
    if !lines.is_empty() {
        let mut text = json!({"type": "mrkdwn", "text": lines.join("\n")});
        // Slack does not turn names, channels or addresses in this card's words into links.
        if card["verbatim"] == true {
            text["verbatim"] = json!(true);
        }
        blocks.push(json!({"type": "section", "text": text}));
    }
    if let Some(source) = words("source") {
        blocks.push(json!({"type": "context", "elements": [plain(source.trim())]}));
    }
    if let Some(warning) = words("linkWarning") {
        blocks.push(json!({"type": "context", "elements": [plain(warning)]}));
    }
    blocks
}

/// Prompt: one item as a card (`prompts::Card` as JSON): a grey context line, the full statement
/// (or quoted message/note), a reason, a grey source line, then the option buttons and a
/// button that opens `link`, and a grey hint on how to reply. Every word a person or an agent
/// wrote is escaped.
/// Empty when Slack cannot show the options, so the caller posts the text instead.
pub(crate) fn prompt_card_blocks(
    card: &Value,
    prompt: uuid::Uuid,
    options: &[Value],
    link: &str,
) -> Vec<Value> {
    let Some(mut elements) = option_elements(prompt, options) else {
        return Vec::new();
    };
    let words = |field: &str| card[field].as_str().filter(|text| !text.trim().is_empty());
    let mut blocks = card_top_blocks(card);
    if let Some(descriptions) = option_descriptions_mrkdwn(options) {
        blocks.push(json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": api::bounded_section(&descriptions)},
        }));
    }
    let has_review_modal = card["kind"] == "decision"
        && options
            .first()
            .and_then(|o| o["revision"].as_str())
            .is_some();
    if let Some(revision) = has_review_modal
        .then(|| options.first().and_then(|o| o["revision"].as_str()))
        .flatten()
    {
        elements.push(views::button(
            "Read proposal",
            views::CARD,
            &format!("{prompt}:{revision}"),
        ));
    }
    if card["kind"] == "comment_mention" {
        elements.push(views::button(
            "Reply on thread",
            views::MENTION_REPLY,
            &prompt.to_string(),
        ));
    }
    let mut secondary_open: Option<String> = None;
    if !link.is_empty() {
        let parsed_doc = super::decision_view::parse_open_decision_value(link);
        if has_review_modal {
            // DM decision cards use the single merged "Read proposal" form button; keep
            // "Open in Hamster" only as a small secondary footer link.
            secondary_open = Some(format!("<{link}|Open in {PRODUCT_NAME}>"));
        } else if card["kind"] == "decision" || parsed_doc.is_some() {
            let value = match parsed_doc {
                Some(ref doc_ref) => super::decision_view::encode_target_value(doc_ref),
                None => prompt.to_string(),
            };
            let (btn_action, btn_label) = if card["kind"] == "decision" {
                (OPEN_DECISION_ACTION_ID, "Read proposal")
            } else {
                (
                    super::decision_view::OPEN_DOCUMENT_ACTION_ID,
                    "Read document",
                )
            };
            elements.push(json!({
                "type": "button",
                "action_id": btn_action,
                "text": {"type": "plain_text", "text": btn_label},
                "value": value,
            }));
            secondary_open = Some(format!("<{link}|Open in {PRODUCT_NAME}>"));
        } else {
            let label = words("open").unwrap_or(concat!("Open in ", studio_core::product_name!()));
            elements.push(json!({
                "type": "button", "action_id": "open_link",
                "text": {"type": "plain_text", "text": label}, "url": link,
            }));
        }
    }
    if !elements.is_empty() {
        blocks.push(json!({"type": "actions", "elements": elements}));
    }
    match (words("hint"), secondary_open) {
        (Some(hint), Some(open)) => blocks.push(context(format!("{} · {open}", escaped(hint)))),
        (Some(hint), None) => blocks.push(context(escaped(hint))),
        (None, Some(open)) => blocks.push(context(open)),
        (None, None) => {}
    }
    // A footer that names a Settings page links to it: `{text, label, url}`.
    let footer = &card["footer"];
    if let (Some(text), Some(label), Some(url)) = (
        footer["text"].as_str(),
        footer["label"].as_str(),
        footer["url"].as_str().filter(|u| u.starts_with("http")),
    ) {
        blocks.push(context(format!(
            "{} {}.",
            escaped(text),
            slack_link(url, label)
        )));
    }
    blocks
}

/// Shared Alignment Channel decision card blocks, reusing [`card_top_blocks`].
/// When `revises` is true (the proposal has an outgoing `REVISES` edge on an accepted document),
/// inline Accept/Reject buttons are omitted and a single `Review diff in <Product>` link is shown.
pub(crate) fn alignment_card_blocks(
    card: &Value,
    card_id: Uuid,
    revises: bool,
    link: &str,
    thread_url: Option<&str>,
) -> Vec<Value> {
    let mut blocks = card_top_blocks(card);
    let mut elements = Vec::new();
    if !revises {
        elements.push(json!({
            "type": "button",
            "action_id": ALIGNMENT_DECISION_ACCEPT_ACTION_ID,
            "style": "primary",
            "text": {"type": "plain_text", "text": "Accept"},
            "value": format!("{card_id}:accept"),
        }));
        elements.push(json!({
            "type": "button",
            "action_id": ALIGNMENT_DECISION_REJECT_ACTION_ID,
            "text": {"type": "plain_text", "text": "Reject"},
            "value": format!("{card_id}:reject"),
        }));
    }
    let mut secondary_open: Option<String> = None;
    if !link.is_empty() {
        if !revises && let Some(doc_ref) = super::decision_view::parse_open_decision_value(link) {
            elements.push(super::decision_view::read_document_button(
                &doc_ref,
                "Read proposal",
                OPEN_DECISION_ACTION_ID,
            ));
            secondary_open = Some(format!("<{link}|Open in {PRODUCT_NAME}>"));
        } else {
            let label = if revises {
                concat!("Review diff in ", studio_core::product_name!())
            } else {
                concat!("Open in ", studio_core::product_name!())
            };
            elements.push(json!({
                "type": "button",
                "action_id": "open_link",
                "text": {"type": "plain_text", "text": label},
                "url": link,
            }));
        }
    }
    if let Some(url) = thread_url.filter(|u| !u.is_empty()) {
        elements.push(json!({
            "type": "button",
            "action_id": "open_thread_link",
            "text": {"type": "plain_text", "text": "Open thread"},
            "url": url,
        }));
    }
    if !elements.is_empty() {
        blocks.push(json!({"type": "actions", "elements": elements}));
    }
    let hint = card["hint"]
        .as_str()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or("Reply in thread to discuss · mention @Hamster to ask");
    match secondary_open {
        Some(open) => blocks.push(context(format!("{} · {open}", escaped(hint)))),
        None => blocks.push(context(escaped(hint))),
    }
    blocks
}

/// Transient progress state shown on an Alignment Channel decision card while an approver's
/// click is being recorded (buttons temporarily removed).
pub(crate) fn alignment_progress_blocks(
    card: &Value,
    action: &str,
    link: &str,
) -> (String, Vec<Value>) {
    let label = match action {
        "accept" => "Accept",
        "reject" => "Reject",
        other => other,
    };
    let status = format!("Recording {label}…");
    let mut blocks = card_top_blocks(card);
    let open = if link.is_empty() {
        String::new()
    } else {
        format!(" · <{link}|Open in {PRODUCT_NAME}>")
    };
    blocks.push(context(
        Status::InProgress.label(&format!("{status}{open}")),
    ));
    (status, blocks)
}

/// One question in a multi-question Slack `radio_buttons` set card.
pub(crate) struct SetQuestion<'a> {
    pub prompt: uuid::Uuid,
    pub question: &'a str,
    pub options: &'a [Value],
    /// Option id to pre-select (used when restoring a failed submit so radio state is not lost;
    /// when `None`, the first `style: "primary"` option is pre-selected if one exists).
    pub selected: Option<&'a str>,
}

/// One settled question in a question-set outcome card.
pub(crate) struct SetQuestionOutcome<'a> {
    pub question: &'a str,
    pub answer: Option<&'a str>,
    /// Who answered it, as the card names them.
    pub by: Option<String>,
}

/// Whether `options` can be rendered as a Slack `radio_buttons` element for `prompt`.
pub(crate) fn can_be_radio_question(prompt: uuid::Uuid, options: &[Value]) -> bool {
    if options.is_empty() || options.len() > RADIO_MAX {
        return false;
    }
    options.iter().all(|o| {
        let Some(id) = o["id"].as_str().filter(|id| !id.is_empty()) else {
            return false;
        };
        format!("{prompt}:{id}").len() <= VALUE_MAX
    })
}

/// Builds one Slack `radio_buttons` option object.
fn radio_option(prompt: uuid::Uuid, option: &Value) -> Option<Value> {
    let id = option["id"].as_str().filter(|id| !id.is_empty())?;
    let value = format!("{prompt}:{id}");
    if value.len() > VALUE_MAX {
        return None;
    }
    let label = option["label"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(id);
    let mut item = json!({
        "text": {"type": "plain_text", "text": cut(label, LABEL_MAX)},
        "value": value,
    });
    if let Some(desc) = option["description"]
        .as_str()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        item["description"] = json!({"type": "plain_text", "text": cut(desc, LABEL_MAX)});
    }
    Some(item)
}

/// Plain-text notification fallback for a question-set card.
pub(crate) fn prompt_set_fallback_text(questions: &[SetQuestion<'_>]) -> String {
    let mut lines = vec![format!(
        "{PRODUCT_NAME} needs your input ({} questions)",
        questions.len()
    )];
    for (idx, q) in questions.iter().enumerate() {
        lines.push(format!("{}. {}", idx + 1, cut(q.question.trim(), 200)));
    }
    lines.join("\n")
}

/// Multi-question Slack card using `radio_buttons` per question and one primary `Submit answers`
/// button (+ `Open in Hamster`). Returns empty when the set exceeds Slack's limits (`SET_MAX`,
/// `RADIO_MAX`, or `VALUE_MAX`).
pub(crate) fn prompt_set_blocks(questions: &[SetQuestion<'_>], link: &str) -> Vec<Value> {
    if questions.is_empty() || questions.len() > SET_MAX {
        return Vec::new();
    }
    if !questions
        .iter()
        .all(|q| can_be_radio_question(q.prompt, q.options))
    {
        return Vec::new();
    }
    let mut blocks = vec![
        json!({"type": "divider"}),
        context(format!(
            "{PRODUCT_NAME} needs your input · {} question{}",
            questions.len(),
            if questions.len() == 1 { "" } else { "s" }
        )),
    ];
    for (idx, q) in questions.iter().enumerate() {
        let order = ordered_option_indices(q.options);
        let q_text = escaped(&cut(q.question.trim(), 600));
        let section = format!("*{}. {}*", idx + 1, q_text);
        blocks.push(json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": api::bounded_section(&section)},
        }));

        let mut radio_options = Vec::with_capacity(order.len());
        let mut initial_option = None;
        for &index in &order {
            let opt = &q.options[index];
            let Some(built) = radio_option(q.prompt, opt) else {
                return Vec::new();
            };
            let opt_id = opt["id"].as_str();
            if initial_option.is_none() {
                match q.selected {
                    Some(selected) if opt_id == Some(selected) => {
                        initial_option = Some(built.clone());
                    }
                    None if opt["style"].as_str() == Some("primary") => {
                        initial_option = Some(built.clone());
                    }
                    _ => {}
                }
            }
            radio_options.push(built);
        }
        let mut radio = json!({
            "type": "radio_buttons",
            "action_id": PROMPT_RADIO_ACTION_ID,
            "options": radio_options,
        });
        if let Some(initial) = initial_option {
            radio["initial_option"] = initial;
        }
        blocks.push(json!({
            "type": "actions",
            "block_id": q.prompt.to_string(),
            "elements": [radio],
        }));
    }

    let mut controls = vec![json!({
        "type": "button",
        "action_id": PROMPT_SET_SUBMIT_ACTION_ID,
        "style": "primary",
        "text": {"type": "plain_text", "text": "Submit answers"},
        "value": "submit",
    })];
    if !link.is_empty() {
        controls.push(json!({
            "type": "button",
            "action_id": "open_link",
            "text": {"type": "plain_text", "text": concat!("Open in ", studio_core::product_name!())},
            "url": link,
        }));
    }
    blocks.push(json!({"type": "actions", "elements": controls}));
    blocks.push(context(
        "Choose an option for each question, then click Submit answers.".to_owned(),
    ));
    blocks
}

/// Transient in-progress state for a question-set card while recording answers or waking Chief's
/// workspace.
pub(crate) fn prompt_set_progress_blocks(
    questions: &[&str],
    link: &str,
    status_line: &str,
) -> (String, Vec<Value>) {
    let open = if link.is_empty() {
        String::new()
    } else {
        format!(" · <{link}|Open in {PRODUCT_NAME}>")
    };
    let status = format!("{status_line}{open}");
    let mut blocks = vec![
        json!({"type": "divider"}),
        context(format!(
            "{PRODUCT_NAME} needs your input · {} question{}",
            questions.len(),
            if questions.len() == 1 { "" } else { "s" }
        )),
    ];
    let mut fallback_lines = Vec::with_capacity(questions.len() + 1);
    for (idx, q) in questions.iter().enumerate() {
        let q_cut = cut(q.trim(), 400);
        fallback_lines.push(format!("{}. {}", idx + 1, q_cut));
        blocks.push(json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": api::bounded_section(&format!("*{}. {}*", idx + 1, escaped(&q_cut)))},
        }));
    }
    blocks.push(context(Status::InProgress.label(&status)));
    fallback_lines.push(api::plain(&status));
    (fallback_lines.join("\n"), blocks)
}

/// Settled question-set card replacing radios and buttons with the chosen answers (or
/// answered-elsewhere summary).
pub(crate) fn prompt_set_outcome_blocks(
    questions: &[SetQuestionOutcome<'_>],
    at: Option<i64>,
    link: &str,
) -> (String, Vec<Value>) {
    let when = at
        .map(|ts| {
            let fallback = chrono::DateTime::from_timestamp(ts, 0)
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_default();
            format!(" · <!date^{ts}^{{date_short_pretty}} at {{time}}|{fallback}>")
        })
        .unwrap_or_default();
    let open = if link.is_empty() {
        String::new()
    } else {
        format!(" · <{link}|Open in {PRODUCT_NAME}>")
    };
    let supabuild = if link.is_empty() {
        PRODUCT_NAME.to_owned()
    } else {
        format!("<{link}|{PRODUCT_NAME}>")
    };
    let mut people: Vec<&str> = Vec::new();
    for by in questions.iter().filter_map(|q| q.by.as_deref()) {
        if !people.contains(&by) {
            people.push(by);
        }
    }
    let footer = if people.is_empty() {
        format!("Answered in {supabuild}{when}")
    } else {
        format!("Answered by {}{when}{open}", people.join(", "))
    };
    let mut blocks = vec![
        json!({"type": "divider"}),
        context(format!(
            "{PRODUCT_NAME} needs your input · {} question{}",
            questions.len(),
            if questions.len() == 1 { "" } else { "s" }
        )),
    ];
    let mut summary_lines = Vec::with_capacity(questions.len());
    let mut fallback_lines = Vec::with_capacity(questions.len() + 1);
    for (idx, q) in questions.iter().enumerate() {
        let q_cut = cut(q.question.trim(), 300);
        let ans_display = q
            .answer
            .map(|a| cut(a.trim(), 200))
            .unwrap_or_else(|| "Answered".to_owned());
        // Questions of one card can be answered by different people.
        let by = match &q.by {
            Some(by) if people.len() > 1 => format!(" · {by}"),
            _ => String::new(),
        };
        summary_lines.push(format!(
            "*{}. {}*\n→ *{}*{by}",
            idx + 1,
            escaped(&q_cut),
            escaped(&ans_display)
        ));
        fallback_lines.push(format!("{}. {} → {}", idx + 1, q_cut, ans_display));
    }
    if !summary_lines.is_empty() {
        blocks.push(json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": api::bounded_section(&summary_lines.join("\n\n"))},
        }));
    }
    blocks.push(context(Status::Done.label(&footer)));
    fallback_lines.push(api::plain(&footer));
    (fallback_lines.join("\n"), blocks)
}

/// `<`, `>` and `&` as Slack's mrkdwn needs them, so typed words cannot mention or link.
pub(crate) fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Words placed inside mrkdwn with Slack's formatting markers swapped for look-alikes
/// (`∗`, `＿`, `∼`, `ˋ`), so a person's words cannot make themselves bold, italic, struck or code.
fn unmarked(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '*' => '∗',
            '_' => '＿',
            '~' => '∼',
            '`' => 'ˋ',
            other => other,
        })
        .collect()
}

/// Plain-text card summary (full statement + optional quote and `Why:`) for Slack notification
/// fallback text.
fn card_fallback_text(question: &str, card: &Value) -> String {
    let words = |field: &str| card[field].as_str().filter(|text| !text.trim().is_empty());
    let mut lines = Vec::new();
    if let Some(statement) = words("body").or_else(|| words("title")) {
        lines.push(cut(statement, 2400));
    }
    if let Some(quote) = words("quote") {
        lines.push(cut(quote, 2400));
    }
    if let Some(why) = words("why") {
        let why_text = why.replace('\n', " ");
        lines.push(cut(&why_text, 450));
    }
    if lines.is_empty() {
        question.to_owned()
    } else {
        lines.join("\n")
    }
}

/// Transient progress state shown on a prompt card immediately after a button click, while
/// Hamster records the answer or wakes Chief's workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptProgress<'a> {
    Recording { choice: &'a str },
    WakingChief { choice: &'a str },
    LoadingItems,
}

/// Prompt: an in-progress prompt card, as (fallback text, blocks): keeps the card's full top
/// content (context, statement/body, quote, rationale, source), removes all action buttons so the
/// person cannot double-click, and shows a transient status line.
pub(crate) fn progress_blocks(
    question: &str,
    detail: &Value,
    progress: PromptProgress<'_>,
) -> (String, Vec<Value>) {
    let link = detail["link"].as_str().unwrap_or_default();
    let open = if link.is_empty() {
        String::new()
    } else {
        format!(" · <{link}|Open in {PRODUCT_NAME}>")
    };
    let status = match progress {
        PromptProgress::Recording { choice } => {
            let label = escaped(&cut(choice.trim(), 120));
            format!("Recording *{label}*…{open}")
        }
        PromptProgress::WakingChief { choice } => {
            let label = escaped(&cut(choice.trim(), 120));
            format!("Waking {PRODUCT_NAME} to deliver *{label}*…{open}")
        }
        PromptProgress::LoadingItems => {
            format!("Loading waiting items…{open}")
        }
    };
    let card = &detail["card"];
    if card.is_object() {
        let text = format!(
            "{}\n{}",
            card_fallback_text(question, card),
            api::plain(&status)
        );
        let mut blocks = card_top_blocks(card);
        blocks.push(context(Status::InProgress.label(&status)));
        return (text, blocks);
    }
    let plain_status = api::plain(&status);
    let mut blocks = vec![json!({"type": "divider"})];
    let text = if question.trim().is_empty() {
        plain_status
    } else {
        blocks.push(json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": api::bounded_section(question)},
        }));
        format!("{question}\n{plain_status}")
    };
    blocks.push(context(Status::InProgress.label(&status)));
    (text, blocks)
}

/// A note with its action button replaced by a transient status line (e.g. "Asking Hamster…").
pub(crate) fn note_progress_blocks(text: &str, status: &str) -> Vec<Value> {
    vec![
        json!({"type": "section", "text": {"type": "mrkdwn", "text": api::bounded_section(text)}}),
        context(status.to_owned()),
    ]
}

/// Plain-text notification fallback for a brainstorm-to-thread offer card.
pub(crate) fn offer_card_fallback(title: &str, brief: &str) -> String {
    format!("Start a {PRODUCT_NAME} thread for \"{title}\"? {brief}")
}

/// Compact list of first names for the "Start & loop in [names]" button label.
fn offer_loop_in_names(suggestions: &[super::ambient::offer::SuggestedTeammate]) -> String {
    let first_names: Vec<String> = suggestions
        .iter()
        .map(|s| {
            s.name
                .split_whitespace()
                .next()
                .unwrap_or(s.name.as_str())
                .to_owned()
        })
        .collect();
    match first_names.as_slice() {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} & {b}"),
        [rest @ .., last] => format!("{} & {last}", rest.join(", ")),
    }
}

/// Block Kit offer card for an ambient Slack brainstorm (b2f9c5f0).
/// Shows draft title, 1–2 sentence brief, optional suggested teammates with 1-line reasons,
/// and simple opt-in buttons.
pub(crate) fn offer_card_blocks(
    offer_id: uuid::Uuid,
    title: &str,
    brief: &str,
    suggestions: &[super::ambient::offer::SuggestedTeammate],
) -> Vec<Value> {
    use super::ambient::offer::{OfferAction, action_value};

    let mut blocks = vec![
        context(format!("New idea from this thread · {PRODUCT_NAME}")),
        json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": api::bounded_section(&format!(
                    "*{}*\n{}",
                    escaped(&cut(title, 200)),
                    escaped(&cut(brief, 1000))
                )),
            }
        }),
    ];
    if !suggestions.is_empty() {
        let lines: Vec<String> = suggestions
            .iter()
            .map(|s| {
                format!(
                    "• *{}* — {}",
                    escaped(&cut(&s.name, 80)),
                    escaped(&cut(&s.reason, 160))
                )
            })
            .collect();
        blocks.push(json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": api::bounded_section(&format!(
                    "*Suggested teammates to loop in:*\n{}",
                    lines.join("\n")
                )),
            }
        }));
    }
    let elements = if suggestions.is_empty() {
        vec![
            json!({
                "type": "button",
                "action_id": "offer_start_only",
                "style": "primary",
                "text": {"type": "plain_text", "text": cut(&format!("Start {PRODUCT_NAME} thread"), LABEL_MAX)},
                "value": action_value(offer_id, OfferAction::StartOnly),
            }),
            json!({
                "type": "button",
                "action_id": "offer_dismiss",
                "text": {"type": "plain_text", "text": "Not now"},
                "value": action_value(offer_id, OfferAction::Dismiss),
            }),
        ]
    } else {
        let loop_label = cut(
            &format!("Start & loop in {}", offer_loop_in_names(suggestions)),
            LABEL_MAX,
        );
        vec![
            json!({
                "type": "button",
                "action_id": "offer_start_loop",
                "style": "primary",
                "text": {"type": "plain_text", "text": loop_label},
                "value": action_value(offer_id, OfferAction::StartLoop),
            }),
            json!({
                "type": "button",
                "action_id": "offer_start_only",
                "text": {"type": "plain_text", "text": "Start thread only"},
                "value": action_value(offer_id, OfferAction::StartOnly),
            }),
            json!({
                "type": "button",
                "action_id": "offer_dismiss",
                "text": {"type": "plain_text", "text": "Not now"},
                "value": action_value(offer_id, OfferAction::Dismiss),
            }),
        ]
    };
    blocks.push(json!({"type": "actions", "elements": elements}));
    blocks
}

/// In-place updated offer card after a participant starts the Hamster thread.
/// Replaces the offer buttons with an **Open in Hamster** link button and shows who was looped in.
pub(crate) fn offer_card_started_blocks(
    title: &str,
    thread_url: &str,
    looped_in_names: &[String],
) -> Vec<Value> {
    let mut body = format!("*{}*", escaped(&cut(title, 200)));
    if !looped_in_names.is_empty() {
        let names = looped_in_names
            .iter()
            .map(|n| escaped(n))
            .collect::<Vec<_>>()
            .join(", ");
        body.push_str(&format!("\nLooped in: {names}"));
    }
    vec![
        context(format!(
            "{} Thread started in {PRODUCT_NAME}",
            Status::Done.icon()
        )),
        json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": api::bounded_section(&body)},
        }),
        json!({
            "type": "actions",
            "elements": [{
                "type": "button",
                "action_id": "open_link",
                "text": {"type": "plain_text", "text": format!("Open in {PRODUCT_NAME}")},
                "url": thread_url,
            }],
        }),
    ]
}

/// In-place updated offer card after a participant clicks **Not now**.
pub(crate) fn offer_card_dismissed_blocks(title: &str) -> Vec<Value> {
    vec![context(format!(
        "{} Not started · {} · Dismissed",
        Status::Ended.icon(),
        escaped(&cut(title, 120))
    ))]
}

/// A Slack `link_shared` event callback payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkSharedEvent {
    pub user: String,
    pub channel: String,
    pub message_ts: String,
    pub links: Vec<String>,
}

/// Maximum raw link URLs extracted from a single `link_shared` event.
const LINK_SHARED_MAX_RAW: usize = 10;

/// Extracts a [`LinkSharedEvent`] from a Slack `link_shared` event callback.
/// Rejects events missing user/channel/message_ts or containing no non-empty URLs.
pub(crate) fn link_shared(envelope: &Value) -> Option<LinkSharedEvent> {
    let event = &envelope["event"];
    if event["type"].as_str() != Some("link_shared") {
        return None;
    }
    // Composer link_shared events have no real channel (channel == "COMPOSER"); ignore them.
    if event["source"].as_str() == Some("composer") {
        return None;
    }
    let user = event["user"].as_str()?.trim();
    let channel = event["channel"].as_str()?.trim();
    let message_ts = event["message_ts"].as_str()?.trim();
    if user.is_empty() || channel.is_empty() || channel == "COMPOSER" || message_ts.is_empty() {
        return None;
    }
    let links: Vec<String> = event["links"]
        .as_array()?
        .iter()
        .filter_map(|entry| entry["url"].as_str().map(str::trim))
        .filter(|url| !url.is_empty())
        .take(LINK_SHARED_MAX_RAW)
        .map(str::to_owned)
        .collect();
    if links.is_empty() {
        return None;
    }
    Some(LinkSharedEvent {
        user: user.to_owned(),
        channel: channel.to_owned(),
        message_ts: message_ts.to_owned(),
        links,
    })
}

/// A Slack `entity_details_requested` event callback payload (Work Objects Flexpane open).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntityDetailsRequestedEvent {
    pub user: String,
    pub trigger_id: String,
    pub external_ref_type: String,
    pub external_ref_id: String,
}

/// Extracts an [`EntityDetailsRequestedEvent`] from a Slack `entity_details_requested` callback.
pub(crate) fn entity_details_requested(envelope: &Value) -> Option<EntityDetailsRequestedEvent> {
    let event = &envelope["event"];
    if event["type"].as_str() != Some("entity_details_requested") {
        return None;
    }
    let user = event["user"].as_str()?.trim();
    let trigger_id = event["trigger_id"].as_str()?.trim();
    let ext = &event["external_ref"];
    let external_ref_type = ext["type"].as_str()?.trim();
    let external_ref_id = ext["id"].as_str()?.trim();
    if user.is_empty()
        || trigger_id.is_empty()
        || external_ref_type.is_empty()
        || external_ref_id.is_empty()
    {
        return None;
    }
    Some(EntityDetailsRequestedEvent {
        user: user.to_owned(),
        trigger_id: trigger_id.to_owned(),
        external_ref_type: external_ref_type.to_owned(),
        external_ref_id: external_ref_id.to_owned(),
    })
}

/// Extracts `(channel_id, message_ts, reaction)` from a Slack `reaction_added` event callback
/// when the reaction targets a message.
pub(crate) fn reaction_added(envelope: &Value) -> Option<(String, String, String)> {
    let event = &envelope["event"];
    if event["type"].as_str() != Some("reaction_added") {
        return None;
    }
    let item = &event["item"];
    if item["type"].as_str() != Some("message") {
        return None;
    }
    let channel = item["channel"].as_str()?.trim();
    let ts = item["ts"].as_str()?.trim();
    let reaction = event["reaction"].as_str()?.trim();
    if channel.is_empty() || ts.is_empty() || reaction.is_empty() {
        return None;
    }
    Some((channel.to_owned(), ts.to_owned(), reaction.to_owned()))
}

/// Prompt: a settled prompt's message, as (fallback text, blocks): keeps the card's full top
/// content (context header, full statement/body, quoted message/note, rationale, source), then one
/// line with the answer, who gave it and when. No actions block, so buttons are gone.
pub(crate) fn outcome_blocks(question: &str, detail: &Value) -> (String, Vec<Value>) {
    let outcome = &detail["outcome"];
    let note = outcome["note"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let answer = outcome["answer"]
        .as_str()
        .map(|a| format!("*{}*", escaped(&cut(a.trim(), 300))));
    let when = outcome["at"].as_i64().map(|at| {
        let fallback = chrono::DateTime::from_timestamp(at, 0)
            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default();
        format!(" · <!date^{at}^{{date_short_pretty}} at {{time}}|{fallback}>")
    });
    let link = detail["link"].as_str().unwrap_or_default();
    let supabuild = if link.is_empty() {
        studio_core::PRODUCT_NAME.to_owned()
    } else {
        format!("<{link}|{PRODUCT_NAME}>")
    };
    let when = when.unwrap_or_default();
    let open = if link.is_empty() {
        String::new()
    } else {
        format!(" · <{link}|Open in {PRODUCT_NAME}>")
    };
    let said = outcome["answer"].as_str().map(str::trim);
    let (status, line) = if let Some(note) = note {
        (None, format!("{}{when}{open}", escaped(&cut(note, 300))))
    } else if detail["decide"] == true {
        // Normalize Decision footer actor display consistently across Slack and Studio outcomes:
        // prefer the member's display name (`name`, matching Studio-settled decisions and the
        // card header's `proposed by <name>`), falling back to `<@user>` only for legacy rows
        // recorded without `name`.
        let who = match (
            outcome["name"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty()),
            outcome["by"]
                .as_str()
                .map(str::trim)
                .filter(|user| !user.is_empty()),
        ) {
            (Some(name), _) => format!(" by {}", escaped(name)),
            (None, Some(user)) => format!(" by <@{user}>"),
            (None, None) => String::new(),
        };
        // "Reject: two queues are clearer" reads as "Rejected by … — two queues are clearer".
        let (action, reason) = said
            .unwrap_or_default()
            .split_once(": ")
            .unwrap_or((said.unwrap_or_default(), ""));
        let (mark, done) = match action {
            "Accept" | "Accepted" => (Status::Done, "Accepted"),
            "Reject" | "Rejected" => (Status::Ended, "Rejected"),
            "retire" | "Retire" | "Retired" => (Status::Ended, "Retired"),
            _ => (Status::Ended, "Withdrawn"),
        };
        let reason = if reason.is_empty() {
            String::new()
        } else {
            format!(" — {}", escaped(&cut(reason, 300)))
        };
        let build = outcome["buildStatus"]
            .as_str()
            .map(|s| format!(" · {}", escaped(s)))
            .unwrap_or_default();
        let sync_url = outcome["syncLink"]["url"]
            .as_str()
            .map(str::trim)
            .filter(|u| !u.is_empty());
        let sync_studio_url = outcome["syncLink"]["studioUrl"]
            .as_str()
            .map(str::trim)
            .filter(|u| !u.is_empty());
        let (sync_links, trailing_open) = match sync_url {
            Some(url) => {
                let mut part = format!(" · <{url}|Follow in Slack>");
                let open_target = match sync_studio_url {
                    Some(studio_url) => {
                        part.push_str(&format!(" · <{studio_url}|Open in {PRODUCT_NAME}>"));
                        String::new()
                    }
                    None => open,
                };
                (part, open_target)
            }
            None => (String::new(), open),
        };
        (
            Some(mark),
            format!("*{done}*{who}{when}{reason}{build}{sync_links}{trailing_open}"),
        )
    } else if detail["card"]["kind"] == "approval" {
        let done = said.unwrap_or("Settled");
        let label = format!("*{}*{when}{open}", escaped(done));
        let status = if done.starts_with("Approved") {
            Some(Status::Done)
        } else if done.starts_with("Rejected") {
            Some(Status::Ended)
        } else {
            None
        };
        (status, label)
    } else if detail["from"].is_string() && outcome["by"].is_null() {
        // A teammate's message (or several on one card) settled away from this card: what the
        // member did, and where, when no reply was recorded here.
        let line = match answer {
            Some(answer) => format!("{answer}{when}"),
            None => format!("Answered in {supabuild}{when}"),
        };
        (Some(Status::Done), line)
    } else if detail["card"]["kind"] == "discovery_input" {
        let thread_url = detail["card"]["thread"]["url"]
            .as_str()
            .filter(|u| !u.is_empty());
        let open_target = match thread_url {
            Some(url) => format!(" · <{url}|Open thread>"),
            None => open.clone(),
        };
        let line = match (answer, outcome["by"].as_str(), outcome["name"].as_str()) {
            (Some(answer), Some(user), _) => {
                format!("{answer} — answered by <@{user}>{when}{open_target}")
            }
            (Some(answer), None, Some(name)) => {
                let extra = thread_url
                    .filter(|url| *url != link)
                    .map(|url| format!(" · <{url}|Open thread>"))
                    .unwrap_or_default();
                format!(
                    "Answered: {answer} by {} in {supabuild}{when}{extra}",
                    escaped(name)
                )
            }
            (Some(answer), None, None) => {
                if open_target.is_empty() {
                    format!("Answered: {answer} in {supabuild}{when}")
                } else {
                    format!("Answered: {answer}{when}{open_target}")
                }
            }
            (None, Some(user), _) => {
                format!("Answered by <@{user}>{when}{open_target}")
            }
            (None, None, _) => {
                let extra = thread_url
                    .filter(|url| *url != link)
                    .map(|url| format!(" · <{url}|Open thread>"))
                    .unwrap_or_default();
                format!("Answered in {supabuild}{when}{extra}")
            }
        };
        (Some(Status::Done), line)
    } else {
        let line = match (answer, outcome["by"].as_str(), outcome["name"].as_str()) {
            (Some(answer), Some(user), _) => {
                format!("{answer} — answered by <@{user}>{when}")
            }
            (Some(answer), None, Some(name)) => {
                format!("{answer} by {} in {supabuild}{when}", escaped(name))
            }
            (Some(answer), None, None) => {
                format!("{answer} in {supabuild}{when}")
            }
            (None, Some(user), _) => format!("Answered by <@{user}>{when}"),
            (None, None, _) => format!("Answered in {supabuild}{when}"),
        };
        (Some(Status::Done), line)
    };
    let notice = api::plain(&line);
    let line = match status {
        Some(status) => status.label(&line),
        None => line,
    };
    let card = &detail["card"];
    if card.is_object() {
        let text = format!("{}\n{notice}", card_fallback_text(question, card));
        // It is decided: the warning beside the buttons goes with them.
        let mut card = card.clone();
        card["linkWarning"] = Value::Null;
        let mut blocks = card_top_blocks(&card);
        blocks.push(context(line));
        return (text, blocks);
    }
    let text = format!("{question}\n{notice}");
    // Legacy prompt row with no card object (or teammate message fallback when unreadable):
    // keeps its question/lead line.
    let blocks = vec![
        json!({"type": "divider"}),
        json!({"type": "section", "text": {"type": "mrkdwn", "text": api::bounded_section(question)}}),
        context(line),
    ];
    (text, blocks)
}

/// A note with an optional link button below it: the summary of what waits. `show` is the
/// value of a "Show them here" button that posts what waits as cards (`prompts::show_here`).
pub(crate) fn note_blocks(
    text: &str,
    button: Option<(&str, &str)>,
    show: Option<&str>,
) -> Vec<Value> {
    let mut blocks = vec![
        json!({"type": "section", "text": {"type": "mrkdwn", "text": api::bounded_section(text)}}),
    ];
    let mut elements = Vec::new();
    if let Some((label, url)) = button {
        elements.push(json!({
            "type": "button", "action_id": "open_link",
            "text": {"type": "plain_text", "text": label}, "url": url,
        }));
    }
    if let Some(value) = show {
        elements.push(json!({
            "type": "button", "action_id": "prompt_show",
            "text": {"type": "plain_text", "text": "Show them here"}, "value": value,
        }));
    }
    if !elements.is_empty() {
        blocks.push(json!({"type": "actions", "elements": elements}));
    }
    blocks
}

/// A note with one button below it. A link button opens its URL; an action button sends its
/// value back as a click (`action`).
pub(crate) fn button_blocks(text: &str, button: &super::Button<'_>) -> Vec<Value> {
    let element = match button {
        super::Button::Link { label, url } => json!({
            "type": "button", "action_id": "open_link", "style": "primary",
            "text": {"type": "plain_text", "text": label}, "url": url,
        }),
        super::Button::Action { label, value } => json!({
            "type": "button", "action_id": "ask_action", "style": "primary",
            "text": {"type": "plain_text", "text": label}, "value": value,
        }),
    };
    vec![
        json!({"type": "section", "text": {"type": "mrkdwn", "text": api::bounded_section(text)}}),
        json!({"type": "actions", "elements": [element]}),
    ]
}

/// Command: a verified slash-command request (a form body). `None` for anything else.
pub(crate) fn command(body: &[u8]) -> Option<super::CommandCall> {
    use adam_channel_slack::chat_adapter_slack::webhook::{
        SlackWebhookParseOptions, SlackWebhookPayload, parse_slack_webhook_body,
    };
    let options = SlackWebhookParseOptions {
        content_type: Some("application/x-www-form-urlencoded".into()),
    };
    let SlackWebhookPayload::SlashCommand(call) =
        parse_slack_webhook_body(std::str::from_utf8(body).ok()?, &options).ok()?
    else {
        return None;
    };
    if call.user_id.is_empty() {
        return None;
    }
    // A channel always carries `channel_id`. A private DM with the app is Slack's `im`:
    // `channel_name` is `directmessage`, and `channel_id` is sometimes empty. Refusing that
    // form is an empty 400, which Slack shows as `dispatch_unknown_error` and leaves the
    // command in the composer. `dm off` and `dm on` then never reach the profile write.
    // The stand-in id starts with `D`, so mute, quiet and ambient stay channel-scoped.
    let conversation = if !call.channel_id.is_empty() {
        call.channel_id
    } else if call.channel_name.as_deref() == Some("directmessage") {
        "D".to_owned()
    } else {
        return None;
    };
    Some(super::CommandCall {
        user: call.user_id,
        conversation,
        text: call.text.trim().to_owned(),
        workspace: call.team_id,
        // Only Slack's own address is ever called back (or the exact configured loopback
        // STUDIO_SLACK_API_URL stub in local/eval runs).
        later: call.response_url.filter(|url| allowed_response_url(url)),
    })
}

fn allowed_response_url(raw: &str) -> bool {
    if raw.starts_with("https://hooks.slack.com/") {
        return true;
    }
    let Ok(api_base) = studio_core::env::var("STUDIO_SLACK_API_URL") else {
        return false;
    };
    let (Ok(url), Ok(base)) = (reqwest::Url::parse(raw), reqwest::Url::parse(&api_base)) else {
        return false;
    };
    url.username().is_empty()
        && url.password().is_none()
        && base.scheme() == "http"
        && matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default()
}

/// Strips both `<@BOT>` and `<@BOT|label>` mentions of `bot_user` from `raw`, returning the
/// cleaned string and whether at least one bot mention was present.
fn strip_bot_mention(raw: &str, bot_user: &str) -> (String, bool) {
    if bot_user.is_empty() {
        return (raw.to_owned(), false);
    }
    let prefix = format!("<@{bot_user}");
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut found = false;
    while let Some(idx) = rest.find(&prefix) {
        let after_prefix = &rest[idx + prefix.len()..];
        let matched_len = if after_prefix.starts_with('>') {
            Some(prefix.len() + 1)
        } else if after_prefix.starts_with('|') {
            after_prefix.find('>').map(|end| prefix.len() + end + 1)
        } else {
            None
        };
        if let Some(len) = matched_len {
            out.push_str(&rest[..idx]);
            rest = &rest[idx + len..];
            found = true;
        } else {
            out.push_str(&rest[..idx + prefix.len()]);
            rest = after_prefix;
        }
    }
    out.push_str(rest);
    (out, found)
}

/// Asks: the message in a Slack event, or `None` for events the app ignores: its own and other
/// bots' messages, edits and other subtypes, and channel messages that are not a mention or a
/// thread reply (a thread reply that mentions the app also comes as `app_mention`, the one
/// acted on). An edit or a deletion is a subtype, so it is ignored: a comment already on the
/// thread stays as it was.
pub(crate) fn message(envelope: &Value, bot_user: &str) -> Option<Message> {
    let e = &envelope["event"];
    let kind = e["type"].as_str()?;
    // An edit or a deletion stays ignored. A file with no words is `file_share`. The list
    // still answers it: with `files:read` the file is added to the thread.
    let subtype = e["subtype"].as_str();
    if e.get("bot_id").is_some_and(|v| !v.is_null())
        || subtype.is_some_and(|subtype| subtype != "file_share")
    {
        return None;
    }
    let user = e["user"]
        .as_str()
        .filter(|u| !u.is_empty() && *u != bot_user)?;
    let raw = strip_footer(e["text"].as_str().unwrap_or_default());
    let (stripped, mentions_bot) = strip_bot_mention(raw, bot_user);
    let direct = kind == "message" && e["channel_type"] == "im";
    let mention = kind == "app_mention" || (direct && mentions_bot);
    let ts = e["ts"].as_str()?;
    let thread_ts = e["thread_ts"].as_str();
    let in_thread = thread_ts.is_some_and(|t| t != ts);
    let threaded_reply = kind == "message" && !direct && in_thread && !mentions_bot;
    if !(direct || mention || threaded_reply) {
        return None;
    }
    let mentions_other = stripped.contains("<@");
    Some(Message {
        mentions_other,
        user: user.to_owned(),
        conversation: e["channel"].as_str()?.to_owned(),
        thread: thread_ts.unwrap_or(ts).to_owned(),
        in_thread,
        text: unescape(&stripped).trim().to_owned(),
        direct,
        mention,
        files: shared_files(e),
    })
}

/// File ids on a Slack event. At most ten, in order, with empty and repeated ids left out.
pub(crate) fn shared_files(event: &Value) -> Vec<SharedFile> {
    shared_files_from_value(event.get("files"))
}

/// File ids from a Slack `files` JSON array. At most ten, in order, with empty and repeated ids
/// left out.
pub(crate) fn shared_files_from_value(files_value: Option<&Value>) -> Vec<SharedFile> {
    let Some(files) = files_value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for file in files {
        let Some(id) = file["id"].as_str().filter(|id| {
            (1..=32).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
        }) else {
            continue;
        };
        if out.iter().any(|kept: &SharedFile| kept.id == id) {
            continue;
        }
        let name: String = file["name"]
            .as_str()
            .unwrap_or("File")
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        out.push(SharedFile {
            id: id.to_owned(),
            name,
        });
        if out.len() == 10 {
            break;
        }
    }
    out
}

/// The channel the bot itself just entered, or `None`. Slack reports that as a
/// `channel_join` / `group_join` message, or as `member_joined_channel` when that event is
/// subscribed. Other members joining, mentions and ordinary messages are left out.
pub(crate) fn bot_joined_channel<'a>(envelope: &'a Value, bot_user: &str) -> Option<&'a str> {
    let event = &envelope["event"];
    let kind = event["type"].as_str()?;
    if kind == "member_joined_channel" {
        return (event["user"].as_str() == Some(bot_user))
            .then(|| event["channel"].as_str())
            .flatten()
            .filter(|channel| !channel.is_empty());
    }
    if kind != "message" {
        return None;
    }
    if !matches!(
        event["subtype"].as_str(),
        Some("channel_join" | "group_join")
    ) {
        return None;
    }
    if event["user"].as_str() != Some(bot_user) {
        return None;
    }
    event["channel"]
        .as_str()
        .filter(|channel| !channel.is_empty())
}

/// Ambient: a person's channel message that does not address the app, with its own `ts`, or
/// `None`. DMs, mentions (Slack also sends a `message` copy of each mention), bots, the app
/// itself and edits are left out, so a message is either acted on or buffered, never both.
/// Accepts `file_share` events alongside plain messages so uploaded images in ambient
/// brainstorms are captured and persisted for offer-to-thread ingestion.
pub(crate) fn ambient_message(envelope: &Value, bot_user: &str) -> Option<(Message, String)> {
    let e = &envelope["event"];
    let subtype = e["subtype"].as_str();
    if e["type"] != "message"
        || !matches!(e["channel_type"].as_str(), Some("channel" | "group"))
        || e.get("bot_id").is_some_and(|v| !v.is_null())
        || (e.get("subtype").is_some_and(|v| !v.is_null()) && subtype != Some("file_share"))
    {
        return None;
    }
    let user = e["user"]
        .as_str()
        .filter(|u| !u.is_empty() && *u != bot_user)?;
    let raw = strip_footer(e["text"].as_str().unwrap_or_default());
    if strip_bot_mention(raw, bot_user).1 {
        return None;
    }
    let ts = e["ts"].as_str()?;
    let thread_ts = e["thread_ts"].as_str();
    Some((
        Message {
            user: user.to_owned(),
            conversation: e["channel"].as_str()?.to_owned(),
            thread: thread_ts.unwrap_or(ts).to_owned(),
            in_thread: thread_ts.is_some_and(|t| t != ts),
            text: unescape(raw).trim().to_owned(),
            direct: false,
            mention: false,
            mentions_other: raw.contains("<@"),
            files: shared_files(e),
        },
        ts.to_owned(),
    ))
}

/// Whether an app posted this message, also one it posted in a person's name. Any mark of an app
/// counts: a message wrongly taken for an app's only does not extend the person's link.
pub(crate) fn posted_by_app(event: &Value) -> bool {
    ["bot_id", "app_id", "bot_profile"]
        .iter()
        .any(|mark| !event[*mark].is_null())
        || ["text", "blocks"]
            .iter()
            .any(|part| event[*part].to_string().contains("Sent using"))
}

/// Drops the footer an app adds when it posts for a person ("*Sent using* <@app>", maybe
/// with the person's name after it). Its mention names the app, not someone being handed off to.
pub(crate) fn strip_footer(raw: &str) -> &str {
    match raw.rfind("*Sent using* <@") {
        Some(at) if !raw[at..].contains('\n') => raw[..at].trim_end(),
        _ => raw,
    }
}

/// Slack escapes `&`, `<` and `>` in message text; the ask gets what the person typed.
pub(crate) fn unescape(text: &str) -> String {
    adam_channel_slack::chat_adapter_slack::format::unescape_slack_text(text)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_full_member_of_the_install_workspace_is_proven() {
        use serde_json::json;
        let member = json!({"team_id": "T1", "is_restricted": false, "is_ultra_restricted": false, "deleted": false, "is_bot": false});
        assert!(super::is_proven_member(&member, "T1"));
        assert!(!super::is_proven_member(&member, "T2"), "another workspace");
        assert!(
            !super::is_proven_member(&member, ""),
            "no install workspace known"
        );
        for flag in [
            "is_restricted",
            "is_ultra_restricted",
            "is_stranger",
            "deleted",
            "is_bot",
            "is_app_user",
        ] {
            let mut user = member.clone();
            user[flag] = json!(true);
            assert!(!super::is_proven_member(&user, "T1"), "{flag}");
        }
        assert!(!super::is_proven_member(&json!({}), "T1"), "no answer");
    }

    #[test]
    fn an_image_without_a_caption_still_has_alt_text() {
        let images = [super::super::media::Image {
            media_id: None,
            url: "https://studio.example/m/preview".into(),
            caption: "  ".into(),
            slack_file: None,
        }];
        let blocks = image_blocks("Edwin added an image", &images).unwrap();
        assert_eq!(blocks[1]["alt_text"], "Image");
        assert!(blocks[1].get("title").is_none());
        let captioned = [super::super::media::Image {
            media_id: None,
            url: "https://studio.example/m/preview".into(),
            caption: "The minutes field".into(),
            slack_file: None,
        }];
        let blocks = image_blocks("Edwin commented", &captioned).unwrap();
        assert_eq!(blocks[1]["alt_text"], "The minutes field");
        assert_eq!(blocks[1]["title"]["text"], "The minutes field");
    }

    #[test]
    fn transcript_image_blocks_sets_title_and_truncates_long_captions() {
        let images = [super::super::media::Image {
            media_id: None,
            url: "https://studio.example/m/preview".into(),
            caption: "A & B < C".into(),
            slack_file: None,
        }];
        let blocks = transcript_image_blocks("Max added an image to the thread", &images).unwrap();
        assert_eq!(blocks[1]["alt_text"], "A & B < C");
        assert_eq!(
            blocks[1]["title"],
            json!({"type": "plain_text", "text": "A & B < C"})
        );

        // Even when a real message body mentions the caption text, image.title stays populated.
        let mentioned = transcript_image_blocks(
            "_Max commented on the thread with an image_\n> See A &amp; B &lt; C",
            &images,
        )
        .unwrap();
        assert_eq!(mentioned[1]["alt_text"], "A & B < C");
        assert_eq!(
            mentioned[1]["title"],
            json!({"type": "plain_text", "text": "A & B < C"})
        );

        // Captions longer than Slack's 2000-character limit truncate cleanly with an ellipsis.
        let long_caption = "x".repeat(2500);
        let long_images = [super::super::media::Image {
            media_id: None,
            url: "https://studio.example/m/long".into(),
            caption: long_caption,
            slack_file: None,
        }];
        let bounded =
            transcript_image_blocks("Max added an image to the thread", &long_images).unwrap();
        let title_text = bounded[1]["title"]["text"].as_str().unwrap();
        assert_eq!(title_text.chars().count(), 2000);
        assert!(title_text.ends_with('…'));
        assert_eq!(bounded[1]["alt_text"], title_text);
    }

    #[test]
    fn an_apps_sent_using_footer_is_not_a_hand_off() {
        assert_eq!(
            super::strip_footer("is it merged? *Sent using* <@U000TEST>"),
            "is it merged?"
        );
        assert_eq!(
            super::strip_footer("hi *Sent using* <@U0A|Claude> [Edwin <mailto:e@x|e@x>]"),
            "hi"
        );
        assert_eq!(super::strip_footer("ask <@U9> please"), "ask <@U9> please");
    }

    use super::*;

    fn read(event: Value) -> Option<Message> {
        message(&json!({ "event": event }), "UBOT")
    }

    #[test]
    fn acts_on_dms_mentions_and_thread_replies_only() {
        let dm = read(json!({"type":"message","channel_type":"im","user":"U1","channel":"D1","ts":"1.1","text":"hi"})).unwrap();
        assert!(dm.direct && !dm.mention && dm.thread == "1.1" && !dm.in_thread && dm.text == "hi");
        let dm_mention = read(json!({"type":"message","channel_type":"im","user":"U1","channel":"D1","ts":"1.2","thread_ts":"1.1","text":"<@UBOT> check this"})).unwrap();
        assert!(
            dm_mention.direct
                && dm_mention.mention
                && dm_mention.in_thread
                && dm_mention.text == "check this"
        );
        let dm_labeled_mention = read(json!({"type":"message","channel_type":"im","user":"U1","channel":"D1","ts":"1.3","thread_ts":"1.1","text":"<@UBOT|hamster> check this too"})).unwrap();
        assert!(
            dm_labeled_mention.direct
                && dm_labeled_mention.mention
                && dm_labeled_mention.text == "check this too"
        );
        let mention = read(json!({"type":"app_mention","user":"U1","channel":"C1","ts":"2.2","text":"<@UBOT> what is X?"})).unwrap();
        assert!(mention.mention && !mention.in_thread && mention.text == "what is X?");
        let mention_root_thread = read(json!({"type":"app_mention","user":"U1","channel":"C1","ts":"2.3","thread_ts":"2.3","text":"<@UBOT> what happened here?"})).unwrap();
        assert!(
            mention_root_thread.mention
                && !mention_root_thread.in_thread
                && mention_root_thread.thread == "2.3"
        );
        let mention_in_thread = read(json!({"type":"app_mention","user":"U1","channel":"C1","ts":"2.4","thread_ts":"2.2","text":"<@UBOT> follow up"})).unwrap();
        assert!(
            mention_in_thread.mention
                && mention_in_thread.in_thread
                && mention_in_thread.thread == "2.2"
        );
        let quoted = read(json!({"type":"message","channel_type":"im","user":"U1","channel":"D1","ts":"9.9","text":"&gt; a &amp; b &lt;3"})).unwrap();
        assert_eq!(quoted.text, "> a & b <3");
        let reply = read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"3.3","thread_ts":"2.2","text":"more"})).unwrap();
        assert!(reply.in_thread && reply.thread == "2.2" && !reply.mentions_other);
        let handoff = read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"3.4","thread_ts":"2.2","text":"<@U2> over to you"})).unwrap();
        assert!(handoff.mentions_other);
        // Channel chatter, the reply copy of a mention, bots, the app itself and edits are ignored.
        assert!(read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"4.4","text":"chatter"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"5.5","thread_ts":"2.2","text":"<@UBOT> again"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"im","user":"U1","bot_id":"B1","channel":"D1","ts":"6.6","text":"x"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"im","user":"UBOT","channel":"D1","ts":"7.7","text":"x"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"im","subtype":"message_changed","user":"U1","channel":"D1","ts":"8.8"})).is_none());
    }

    #[test]
    fn a_file_without_words_is_still_a_thread_reply() {
        let file = read(json!({
            "type":"message","subtype":"file_share","channel_type":"group","user":"U1",
            "channel":"C1","ts":"3.3","thread_ts":"2.2","text":"",
            "files":[
                {"id":"F123","name":"crop.png"},
                {"id":"","name":"skip"},
                {"id":"F123","name":"again"},
                {"id":"not a file","name":"no"},
            ]
        }))
        .unwrap();
        assert!(file.in_thread && file.text.is_empty());
        assert_eq!(file.files.len(), 1);
        assert_eq!(file.files[0].id, "F123");
        assert_eq!(file.files[0].name, "crop.png");
        assert!(read(json!({"type":"message","subtype":"message_deleted","channel_type":"group","user":"U1","channel":"C1","ts":"3.4","thread_ts":"2.2"})).is_none());
    }

    #[test]
    fn ambient_reads_only_unaddressed_channel_messages() {
        let read = |event: Value| ambient_message(&json!({ "event": event }), "UBOT");
        let (top, ts) = read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"4.4","text":"a &amp; b"})).unwrap();
        assert!(top.thread == "4.4" && !top.in_thread && top.text == "a & b" && ts == "4.4");
        let (reply, ts) = read(json!({"type":"message","channel_type":"group","user":"U1","channel":"G1","ts":"5.5","thread_ts":"4.4","text":"more"})).unwrap();
        assert!(reply.in_thread && reply.thread == "4.4" && ts == "5.5");
        // Mentions (and their message copy), DMs, bots, the app and edits are not ambient.
        assert!(read(json!({"type":"app_mention","user":"U1","channel":"C1","ts":"6.6","text":"<@UBOT> hi"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"6.6","text":"<@UBOT> hi"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"im","user":"U1","channel":"D1","ts":"7.7","text":"x"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"channel","user":"U1","bot_id":"B1","channel":"C1","ts":"8.8","text":"x"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"channel","user":"UBOT","channel":"C1","ts":"9.9","text":"x"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"channel","subtype":"message_changed","user":"U1","channel":"C1","ts":"1.0"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"channel","subtype":"message_deleted","user":"U1","channel":"C1","ts":"1.1"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"channel","subtype":"channel_join","user":"U1","channel":"C1","ts":"1.2"})).is_none());
    }

    #[test]
    fn bot_join_is_the_channel_the_app_itself_entered() {
        let bot_channel = json!({"event":{"type":"message","subtype":"channel_join","user":"UBOT","channel":"C1","channel_type":"channel","ts":"1.0"}});
        let bot_group = json!({"event":{"type":"message","subtype":"group_join","user":"UBOT","channel":"G1","channel_type":"group","ts":"1.1"}});
        let bot_member =
            json!({"event":{"type":"member_joined_channel","user":"UBOT","channel":"C2"}});
        let other_member = json!({"event":{"type":"message","subtype":"channel_join","user":"U1","channel":"C1","ts":"1.2"}});
        let mention = json!({"event":{"type":"app_mention","user":"U1","channel":"C1","ts":"1.3","text":"<@UBOT> hi"}});
        let dm = json!({"event":{"type":"message","channel_type":"im","user":"U1","channel":"D1","ts":"1.4","text":"hi"}});
        assert_eq!(bot_joined_channel(&bot_channel, "UBOT"), Some("C1"));
        assert_eq!(bot_joined_channel(&bot_group, "UBOT"), Some("G1"));
        assert_eq!(bot_joined_channel(&bot_member, "UBOT"), Some("C2"));
        assert_eq!(bot_joined_channel(&other_member, "UBOT"), None);
        assert_eq!(bot_joined_channel(&mention, "UBOT"), None);
        assert_eq!(bot_joined_channel(&dm, "UBOT"), None);
    }

    #[test]
    fn bot_join_posts_the_intro_and_a_mention_does_not() {
        let join = json!({"event":{"type":"member_joined_channel","user":"UBOT","channel":"C1"}});
        let mention = json!({"event":{"type":"app_mention","user":"U1","channel":"C1","ts":"1.3","text":"<@UBOT> hi"}});
        let mention_copy = json!({"event":{"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"1.3","text":"<@UBOT> hi"}});
        assert_eq!(bot_joined_channel(&join, "UBOT"), Some("C1"));
        assert_eq!(bot_joined_channel(&mention, "UBOT"), None);
        assert!(ambient_message(&mention, "UBOT").is_none());
        assert!(ambient_message(&mention_copy, "UBOT").is_none());
    }

    #[test]
    fn ambient_captures_file_share_events_including_image_only_messages() {
        let read = |event: Value| ambient_message(&json!({ "event": event }), "UBOT");

        // file_share with text + files in a channel thread
        let (with_text, ts) = read(json!({
            "type": "message",
            "subtype": "file_share",
            "channel_type": "channel",
            "user": "U1",
            "channel": "C1",
            "ts": "10.2",
            "thread_ts": "10.1",
            "text": "Here is the architecture diagram",
            "files": [
                {"id": "F01ABC", "name": "diagram.png"},
                {"id": "F01ABC", "name": "duplicate.png"},
                {"id": "bad id!", "name": "skip.png"},
                {"id": "F02DEF", "name": "notes.pdf"}
            ]
        }))
        .expect("file_share with text must be accepted");
        assert_eq!(ts, "10.2");
        assert!(with_text.in_thread && with_text.thread == "10.1");
        assert_eq!(with_text.text, "Here is the architecture diagram");
        assert_eq!(
            with_text.files,
            vec![
                SharedFile {
                    id: "F01ABC".into(),
                    name: "diagram.png".into(),
                },
                SharedFile {
                    id: "F02DEF".into(),
                    name: "notes.pdf".into(),
                },
            ]
        );

        // Image-only file_share (empty/whitespace text) in a private group
        let (image_only, ts) = read(json!({
            "type": "message",
            "subtype": "file_share",
            "channel_type": "group",
            "user": "U2",
            "channel": "G1",
            "ts": "11.1",
            "text": "   ",
            "files": [{"id": "F03IMG", "name": "mockup.png"}]
        }))
        .expect("image-only file_share must be accepted");
        assert_eq!(ts, "11.1");
        assert!(!image_only.in_thread && image_only.thread == "11.1");
        assert!(image_only.text.is_empty());
        assert_eq!(image_only.files.len(), 1);
        assert_eq!(image_only.files[0].id, "F03IMG");
        assert_eq!(image_only.files[0].name, "mockup.png");

        // file_share mentioning the bot is still excluded from ambient (handled as direct mention)
        assert!(
            read(json!({
                "type": "message",
                "subtype": "file_share",
                "channel_type": "channel",
                "user": "U1",
                "channel": "C1",
                "ts": "12.1",
                "text": "<@UBOT> check this screenshot",
                "files": [{"id": "F04IMG", "name": "s.png"}]
            }))
            .is_none()
        );
    }

    #[test]
    fn only_a_private_channel_or_group_dm_has_a_closed_audience() {
        assert!(closed_audience(&json!({"is_private": true})));
        assert!(closed_audience(
            &json!({"is_mpim": true, "is_private": true})
        ));
        assert!(
            !closed_audience(&json!({"is_channel": true, "is_private": false})),
            "public"
        );
        assert!(!closed_audience(&json!({})), "unknown");
        assert!(
            closed_audience(&json!({"is_private": true, "is_ext_shared": true})),
            "a private Slack Connect channel, like any private channel"
        );
        assert!(
            !closed_audience(&json!({"is_private": false, "is_ext_shared": true})),
            "a public Slack Connect channel, like any public channel"
        );
        assert!(
            !closed_audience(&json!({"is_private": true, "is_pending_ext_shared": true})),
            "a pending Slack Connect invite, with members Slack does not list yet"
        );
    }

    #[test]
    fn the_thread_list_lists_private_channels_only() {
        let public = json!({"is_channel": true, "is_private": false, "is_member": true});
        let private = json!({"is_channel": true, "is_private": true, "is_member": true});
        assert!(private_list_channel(&private));
        assert!(
            !private_list_channel(&public),
            "a public channel is not offered"
        );
        assert!(!private_list_channel(
            &json!({"is_im": true, "is_member": true})
        ));
        assert!(!private_list_channel(
            &json!({"is_mpim": true, "is_private": true, "is_member": true})
        ));
        assert!(!private_list_channel(
            &json!({"is_private": true, "is_ext_shared": true, "is_member": true})
        ));
        assert!(!private_list_channel(
            &json!({"is_private": true, "is_org_shared": true, "is_member": true})
        ));
        assert!(!private_list_channel(
            &json!({"is_private": true, "is_member": true, "is_archived": true})
        ));
        assert!(!private_list_channel(
            &json!({"is_private": true, "is_member": false})
        ));
    }

    #[test]
    fn only_a_direct_message_is_private() {
        assert!(private_conversation("D0123ABC"));
        for shared in ["C0123ABC", "G0123ABC", ""] {
            assert!(!private_conversation(shared));
        }
    }

    #[test]
    fn reads_slack_requests() {
        assert_eq!(
            inbound(br#"{"type":"url_verification","challenge":"abc","token":"x"}"#),
            Some(Inbound::Handshake(json!({"challenge":"abc"})))
        );
        match inbound(
            br#"{"type":"event_callback","event_id":"Ev123","event":{"type":"app_mention"}}"#,
        ) {
            Some(Inbound::Event { event_id, envelope }) => {
                assert_eq!(event_id, "Ev123");
                assert_eq!(envelope["event"]["type"], "app_mention");
            }
            other => panic!("expected an event, got {other:?}"),
        }
        assert_eq!(
            inbound(br#"{"type":"app_rate_limited"}"#),
            Some(Inbound::Other)
        );
        assert_eq!(inbound(br#"{"type":"event_callback"}"#), None);
        assert_eq!(inbound(br#"{"type":"event_callback","event_id":""}"#), None);
        assert_eq!(inbound(b"not json"), None);
    }

    #[test]
    fn reads_a_slash_command_request() {
        let body = b"token=x&team_id=T1&channel_id=C1&user_id=U1&command=%2Fhamster&text=mute+for+1d&response_url=https%3A%2F%2Fhooks";
        assert_eq!(
            command(body),
            Some(super::super::CommandCall {
                user: "U1".into(),
                conversation: "C1".into(),
                text: "mute for 1d".into(),
                workspace: Some("T1".into()),
                later: None,
            })
        );
        // A late answer goes only to Slack's own address.
        let slack = b"team_id=T1&channel_id=C1&user_id=U1&command=%2Fhamster&text=pending&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1%2F1%2Fx";
        assert_eq!(
            command(slack).unwrap().later.as_deref(),
            Some("https://hooks.slack.com/commands/T1/1/x")
        );
        // Another host, a look-alike host, plain HTTP or a userinfo trick is never called back.
        for other in [
            "https%3A%2F%2Fhooks.slack.com.evil.example%2Fcommands",
            "https%3A%2F%2Fevil.example%2Fhooks.slack.com%2F",
            "http%3A%2F%2Fhooks.slack.com%2Fcommands",
            "https%3A%2F%2Fhooks.slack.com%40evil.example%2Fcommands",
            "https%3A%2F%2Fhooks.slack.com%3A8443%2Fcommands",
        ] {
            let body = format!(
                "team_id=T1&channel_id=C1&user_id=U1&command=%2Fhamster&text=pending&response_url={other}"
            );
            assert_eq!(command(body.as_bytes()).unwrap().later, None, "{other}");
        }
        assert_eq!(command(br#"{"type":"event_callback"}"#), None);
        assert_eq!(command(b"command=%2Fhamster&text=x"), None);
    }

    #[test]
    fn an_app_dm_slash_command_is_read_when_slack_omits_the_channel_id() {
        // The form Slack posts for `/hamster` in the app DM (`channel_name=directmessage`).
        // An empty `channel_id` used to be dropped, and Slack showed dispatch_unknown_error.
        let off = b"team_id=T1&channel_id=&channel_name=directmessage&user_id=U1&command=%2Fhamster&text=dm+off&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1%2F1%2Fx";
        let call = command(off).expect("app DM dm off");
        assert_eq!(call.user, "U1");
        assert_eq!(call.text, "dm off");
        assert_eq!(call.workspace.as_deref(), Some("T1"));
        assert!(private_conversation(&call.conversation));
        let on = b"team_id=T1&channel_id=D0123ABC&channel_name=directmessage&user_id=U1&command=%2Fhamster&text=dm+on";
        let call = command(on).expect("app DM dm on");
        assert_eq!(call.conversation, "D0123ABC");
        assert_eq!(call.text, "dm on");
    }

    #[test]
    fn refuses_pasted_values_of_the_wrong_kind() {
        let ok = json!({"botToken":"xoxb-1-2-abc","signingSecret":concat!("8f742231b10e8888", "abcd99yyyzzz85a5")});
        assert!(credentials(&ok).is_ok());
        assert!(
            credentials(
                &json!({"botToken":"xoxp-1-2","signingSecret":concat!("8f742231b10e8888", "abcd99yyyzzz85a5")})
            )
            .is_err()
        );
        assert!(credentials(&json!({"botToken":"xoxb-1","signingSecret":"abc"})).is_err());
        assert!(credentials(&json!({"botToken":"xoxb-1"})).is_err());
    }

    #[test]
    fn the_app_icon_is_a_square_png_slack_accepts() {
        let size = image::load_from_memory(super::ICON).unwrap();
        assert_eq!((size.width(), size.height()), (1024, 1024));
    }

    #[test]
    fn manifest_points_slack_at_this_instance() {
        let address = |request: &str, redirect: &str, host: Option<&str>| AppAddress {
            name: super::super::app_name("https://team-b.tryhamster.dev"),
            request_url: request.into(),
            command_url: request.replace("/events/", "/commands/"),
            actions_url: request.replace("/events/", "/actions/"),
            redirect_url: redirect.into(),
            public_host: host.map(str::to_owned),
        };
        let m = setup(&address(
            "https://team.example.dev/api/v1/chat/slack/events/x",
            "https://team.example.dev/api/v1/chat/slack/authorized",
            Some("team.example.dev"),
        ))["manifest"]
            .clone();
        // Named after its instance, so several instances' apps in one workspace are told apart.
        assert_eq!(
            m["display_information"]["name"],
            concat!(studio_core::product_name!(), " Team-b")
        );
        assert_eq!(
            m["features"]["bot_user"]["display_name"],
            concat!(studio_core::product_name!(), " Team-b")
        );
        assert_eq!(m["features"]["unfurl_domains"], json!(["team.example.dev"]));
        // Local stacks without a public HTTPS host omit `unfurl_domains`.
        let local_m = setup(&address(
            "http://localhost:8080/api/v1/chat/slack/events/x",
            "http://localhost:8080/api/v1/chat/slack/authorized",
            None,
        ))["manifest"]
            .clone();
        assert!(local_m["features"].get("unfurl_domains").is_none());
        assert_eq!(
            m["settings"]["event_subscriptions"]["request_url"],
            "https://team.example.dev/api/v1/chat/slack/events/x"
        );
        assert_eq!(m["settings"]["socket_mode_enabled"], false);
        // Buttons on prompts post their clicks to their own signed route; no new scope.
        assert_eq!(m["settings"]["interactivity"]["is_enabled"], true);
        assert_eq!(
            m["settings"]["interactivity"]["request_url"],
            "https://team.example.dev/api/v1/chat/slack/actions/x"
        );
        // Version 17 drops Slack's agent split pane (`assistant_view` + `assistant:write` +
        // `assistant_thread_*`): direct messages use the classic Messages tab.
        assert_eq!(MANIFEST_VERSION, 18);
        assert_eq!(m["features"]["app_home"]["home_tab_enabled"], true);
        assert_eq!(m["features"]["app_home"]["messages_tab_enabled"], true);
        assert_eq!(
            m["features"]["app_home"]["messages_tab_read_only_enabled"],
            false
        );
        assert!(m["features"].get("assistant_view").is_none());
        let events = m["settings"]["event_subscriptions"]["bot_events"]
            .as_array()
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.as_str() == Some("app_home_opened"))
                .count(),
            1
        );
        assert!(events.contains(&json!("agent_session_stopped")));
        assert_eq!(m["features"]["shortcuts"][0]["type"], "global");
        assert_eq!(m["features"]["shortcuts"][1]["type"], "message");
        assert_eq!(m["features"]["rich_previews"]["is_active"], json!(true));
        assert_eq!(
            m["features"]["rich_previews"]["domain_allowlist"],
            json!(["team.example.dev"])
        );
        assert!(
            m["features"]["rich_previews"]["entity_types"]
                .as_array()
                .unwrap()
                .contains(&json!("slack#/entities/task"))
        );
        assert!(local_m["features"].get("rich_previews").is_none());
        assert_eq!(BOT_SCOPES.len(), 18);
        assert!(
            !m["oauth_config"]["scopes"]["bot"]
                .as_array()
                .unwrap()
                .contains(&json!("assistant:write"))
        );
        assert!(!events.contains(&json!("assistant_thread_started")));
        assert!(!events.contains(&json!("assistant_thread_context_changed")));
        assert!(
            m["oauth_config"]["scopes"]["bot"]
                .as_array()
                .unwrap()
                .contains(&json!("links:read"))
        );
        assert!(
            m["oauth_config"]["scopes"]["bot"]
                .as_array()
                .unwrap()
                .contains(&json!("links:write"))
        );
        assert!(
            m["settings"]["event_subscriptions"]["bot_events"]
                .as_array()
                .unwrap()
                .contains(&json!("link_shared"))
        );
        assert!(
            m["settings"]["event_subscriptions"]["bot_events"]
                .as_array()
                .unwrap()
                .contains(&json!("entity_details_requested"))
        );
        assert!(
            m["oauth_config"]["scopes"]["bot"]
                .as_array()
                .unwrap()
                .contains(&json!("reactions:read"))
        );
        assert!(
            m["settings"]["event_subscriptions"]["bot_events"]
                .as_array()
                .unwrap()
                .contains(&json!("reaction_added"))
        );
        assert!(
            m["oauth_config"]["scopes"]["bot"]
                .as_array()
                .unwrap()
                .contains(&json!("files:read"))
        );
        assert!(
            m["oauth_config"]["scopes"]["bot"]
                .as_array()
                .unwrap()
                .contains(&json!("files:write"))
        );
        assert!(reads_files(MANIFEST_VERSION));
        assert!(!reads_files(MANIFEST_VERSION_FILES - 1));
        assert!(!reads_files(0));
        assert!(writes_files(MANIFEST_VERSION));
        assert!(writes_files(MANIFEST_VERSION_FILES_WRITE));
        assert!(!writes_files(MANIFEST_VERSION_FILES_WRITE - 1));
        assert!(!writes_files(0));
        let v7_to_v12 = super::update_notes(7, MANIFEST_VERSION);
        assert!(v7_to_v12.iter().any(|n| n.contains("thread list")));
        assert!(v7_to_v12.iter().any(|n| n.contains("Videos")));
        assert!(v7_to_v12.iter().any(|n| n.contains("reactions")));
        assert!(v7_to_v12.iter().any(|n| n.contains("Hamster links")));
        assert!(v7_to_v12.iter().any(|n| n.contains("side panel")));
        let from_v11 = super::update_notes(11, MANIFEST_VERSION);
        assert_eq!(from_v11.len(), 3);
        assert!(from_v11[0].contains("side panel"));
        assert!(from_v11[1].contains("Stop"));
        assert!(from_v11[2].contains("Slack Home"));
        // An app on v15 never had the split pane: nothing to tell beyond the sync line.
        let v15_to_v18 = super::update_notes(15, MANIFEST_VERSION);
        assert_eq!(v15_to_v18.len(), 1);
        assert!(v15_to_v18[0].contains("stay in sync"));
        let v16_to_v18 = super::update_notes(16, MANIFEST_VERSION);
        assert!(v16_to_v18[0].contains("Messages tab"));
        assert!(super::update_notes(MANIFEST_VERSION, MANIFEST_VERSION).is_empty());
        // The `/hamster` command goes to its own route and needs the `commands` scope.
        assert_eq!(m["features"]["slash_commands"][0]["command"], "/hamster");
        assert_eq!(
            m["features"]["slash_commands"][0]["url"],
            "https://team.example.dev/api/v1/chat/slack/commands/x"
        );
        assert_eq!(
            m["features"]["slash_commands"][0]["usage_hint"],
            "[pending | mute | dm off | help]"
        );
        assert_eq!(
            m["features"]["slash_commands"][0]["description"],
            "See what waits for you, mute the app's replies in a channel, or stop its direct-message updates"
        );
        assert!(
            m["oauth_config"]["scopes"]["bot"]
                .as_array()
                .unwrap()
                .contains(&json!("commands"))
        );
        assert_eq!(
            m["oauth_config"]["redirect_urls"],
            json!(["https://team.example.dev/api/v1/chat/slack/authorized"])
        );
        // Slack refuses a plain-HTTP redirect URL, so a local stack leaves it out.
        let local =
            setup(&address("http://localhost/e", "http://localhost/a", None))["manifest"].clone();
        assert_eq!(local["oauth_config"]["redirect_urls"], json!([]));
        assert!(local["features"].get("unfurl_domains").is_none());
        assert!(
            !local["settings"]["event_subscriptions"]["bot_events"]
                .as_array()
                .unwrap()
                .contains(&json!("link_shared"))
        );
        assert!(
            !local["settings"]["event_subscriptions"]["bot_events"]
                .as_array()
                .unwrap()
                .contains(&json!("entity_details_requested"))
        );
    }

    #[test]
    fn manifest_update_notes_never_mention_chief() {
        let all_notes = super::update_notes(0, MANIFEST_VERSION);
        assert!(
            all_notes.contains(&concat!(
                studio_core::product_name!(),
                " shows answers as they form. Use Stop to cancel your current question."
            )),
            "expected streaming note with product name: {all_notes:?}"
        );
        assert_eq!(
            super::update_notes(MANIFEST_VERSION_ASSISTANT, MANIFEST_VERSION),
            vec![concat!(
                "Direct messages with ",
                studio_core::product_name!(),
                " move back to Slack's Messages tab."
            )]
        );
        assert!(
            !all_notes.iter().any(|n| n.contains("split pane")),
            "an app that never had the split pane is not told about it: {all_notes:?}"
        );

        for installed in 0..=MANIFEST_VERSION {
            for latest in installed..=MANIFEST_VERSION {
                for note in super::update_notes(installed, latest) {
                    assert!(
                        !note.to_ascii_lowercase().contains("chief"),
                        "customer-facing Slack manifest update note ({installed} -> {latest}) must not mention Chief: {note:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn entity_details_requested_extracts_valid_events_and_rejects_malformed() {
        let valid = json!({
            "type": "event_callback",
            "event": {
                "type": "entity_details_requested",
                "user": "U123",
                "trigger_id": "TRIG_99",
                "external_ref": {
                    "type": "thread",
                    "id": "11111111-2222-4333-8444-555555555551"
                },
                "entity_url": "https://foundry.tryhamster.com/threads/11111111-2222-4333-8444-555555555551"
            }
        });
        assert_eq!(
            super::entity_details_requested(&valid),
            Some(super::EntityDetailsRequestedEvent {
                user: "U123".into(),
                trigger_id: "TRIG_99".into(),
                external_ref_type: "thread".into(),
                external_ref_id: "11111111-2222-4333-8444-555555555551".into(),
            })
        );
        let missing_trigger = json!({
            "type": "event_callback",
            "event": {
                "type": "entity_details_requested",
                "user": "U123",
                "external_ref": {"type": "thread", "id": "1"}
            }
        });
        assert!(super::entity_details_requested(&missing_trigger).is_none());
    }

    #[test]
    fn link_shared_extracts_valid_events_and_rejects_empty_or_malformed() {
        let valid = json!({
            "type": "event_callback",
            "event": {
                "type": "link_shared",
                "user": "U123",
                "channel": "C456",
                "message_ts": "1700000000.000100",
                "links": [
                    {"domain": "foundry.tryhamster.com", "url": "https://foundry.tryhamster.com/threads/1"},
                    {"domain": "foundry.tryhamster.com", "url": ""}
                ]
            }
        });
        assert_eq!(
            super::link_shared(&valid),
            Some(super::LinkSharedEvent {
                user: "U123".into(),
                channel: "C456".into(),
                message_ts: "1700000000.000100".into(),
                links: vec!["https://foundry.tryhamster.com/threads/1".into()],
            })
        );
        let no_user = json!({
            "type": "event_callback",
            "event": {
                "type": "link_shared",
                "channel": "C456",
                "message_ts": "1700000000.000100",
                "links": [{"domain": "foundry.tryhamster.com", "url": "https://foundry.tryhamster.com/threads/1"}]
            }
        });
        assert!(super::link_shared(&no_user).is_none());
        let empty_links = json!({
            "type": "event_callback",
            "event": {
                "type": "link_shared",
                "user": "U123",
                "channel": "C456",
                "message_ts": "1700000000.000100",
                "links": []
            }
        });
        assert!(super::link_shared(&empty_links).is_none());
        let composer = json!({
            "type": "event_callback",
            "event": {
                "type": "link_shared",
                "source": "composer",
                "user": "U123",
                "channel": "COMPOSER",
                "message_ts": "1700000000.000100",
                "links": [{"domain": "foundry.tryhamster.com", "url": "https://foundry.tryhamster.com/threads/1"}]
            }
        });
        assert!(super::link_shared(&composer).is_none());
    }

    #[test]
    fn configuration_token_is_told_apart_from_its_refresh_token() {
        assert!(configuration_token("xoxe.xoxp-1-abc").is_ok());
        assert!(
            matches!(configuration_token("xoxe-1-abc"), Err(AppError::Invalid(m)) if m.contains("refresh"))
        );
        assert!(configuration_token("xoxb-1").is_err());
    }

    #[test]
    fn grouped_image_blocks_set_title_and_alt_text_and_enforce_limit() {
        let single = vec![super::super::media::Image {
            media_id: None,
            url: "https://foundry.tryhamster.com/m/11111111-1111-1111-1111-111111111111/preview/999/sig".into(),
            caption: "Before: two separate Slack replies".into(), slack_file: None,
        }];
        let blocks = grouped_image_blocks("Edwin Chow shared an image", &single).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "section");
        assert_eq!(blocks[0]["text"]["type"], "mrkdwn");
        assert_eq!(blocks[0]["text"]["text"], "Edwin Chow shared an image");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["image_url"], single[0].url);
        assert_eq!(blocks[1]["alt_text"], "Before: two separate Slack replies");
        assert_eq!(
            blocks[1]["title"],
            json!({"type": "plain_text", "text": "Before: two separate Slack replies"})
        );

        let multi = vec![
            single[0].clone(),
            super::super::media::Image {
                media_id: None,
                url: "https://foundry.tryhamster.com/m/22222222-2222-2222-2222-222222222222/preview/999/sig".into(),
                caption: "   ".into(), slack_file: None,
            },
            super::super::media::Image {
                media_id: None,
                url: "https://foundry.tryhamster.com/m/33333333-3333-3333-3333-333333333333/preview/999/sig".into(),
                caption: "z".repeat(2500), slack_file: None,
            },
        ];
        let multi_blocks = grouped_image_blocks("Edwin Chow shared 3 images", &multi).unwrap();
        assert_eq!(multi_blocks.len(), 4);
        assert_eq!(
            multi_blocks[0]["text"]["text"],
            "Edwin Chow shared 3 images"
        );
        assert_eq!(
            multi_blocks[1]["alt_text"],
            "Before: two separate Slack replies"
        );
        assert_eq!(
            multi_blocks[1]["title"],
            json!({"type": "plain_text", "text": "Before: two separate Slack replies"})
        );
        assert_eq!(multi_blocks[2]["alt_text"], "Image");
        assert!(multi_blocks[2].get("title").is_none());
        let truncated = multi_blocks[3]["title"]["text"].as_str().unwrap();
        assert_eq!(truncated.chars().count(), 2000);
        assert!(truncated.ends_with('…'));
        assert_eq!(multi_blocks[3]["alt_text"], truncated);

        assert!(grouped_image_blocks("Edwin Chow shared an image", &[]).is_none());

        let max_images: Vec<super::super::media::Image> = (0..MAX_GROUPED_IMAGES)
            .map(|i| super::super::media::Image {
                media_id: None,
                url: format!("https://foundry.tryhamster.com/m/{i}/preview"),
                caption: format!("Shot {i}"),
                slack_file: None,
            })
            .collect();
        let max_blocks = grouped_image_blocks("Edwin Chow shared 49 images", &max_images).unwrap();
        assert_eq!(max_blocks.len(), 50);
        assert_eq!(
            max_blocks[1]["title"],
            json!({"type": "plain_text", "text": "Shot 0"})
        );
        assert_eq!(
            max_blocks[49]["title"],
            json!({"type": "plain_text", "text": "Shot 48"})
        );

        let mut too_many = max_images;
        too_many.push(super::super::media::Image {
            media_id: None,
            url: "https://foundry.tryhamster.com/m/50/preview".into(),
            caption: "Shot 50".into(),
            slack_file: None,
        });
        assert!(grouped_image_blocks("Edwin Chow shared 50 images", &too_many).is_none());
    }

    #[test]
    fn offer_card_renders_with_and_without_suggestions_and_in_place_updates() {
        use super::super::ambient::offer::SuggestedTeammate;

        let offer_id = uuid::Uuid::new_v4();
        let suggestions = vec![
            SuggestedTeammate {
                member_id: uuid::Uuid::new_v4(),
                name: "Max Tuzzolino".into(),
                reason: "authored the Slack ambient spec".into(),
            },
            SuggestedTeammate {
                member_id: uuid::Uuid::new_v4(),
                name: "Andrew Somervell".into(),
                reason: "owns related thread on webhook routing".into(),
            },
        ];

        // With suggestions: shows suggestion section + 3 buttons.
        let with_sug = offer_card_blocks(
            offer_id,
            "Webhook dead-letter replay queue",
            "Persist failed billing webhooks with exponential backoff and a manual replay trigger.",
            &suggestions,
        );
        assert_eq!(with_sug.len(), 4);
        let rendered = json!(with_sug).to_string();
        assert!(rendered.contains("New idea from this thread · Hamster"));
        assert!(rendered.contains("Webhook dead-letter replay queue"));
        assert!(rendered.contains("Max Tuzzolino"));
        assert!(rendered.contains("authored the Slack ambient spec"));
        assert!(rendered.contains("Start & loop in Max & Andrew"));
        assert!(rendered.contains("Start thread only"));
        assert!(rendered.contains("Not now"));
        assert!(rendered.contains(&format!("offer:{offer_id}:start_loop")));
        assert!(rendered.contains(&format!("offer:{offer_id}:start_only")));
        assert!(rendered.contains(&format!("offer:{offer_id}:dismiss")));

        // Without suggestions: omits suggestion section and shows 2 buttons.
        let without_sug = offer_card_blocks(
            offer_id,
            "Webhook dead-letter replay queue",
            "Persist failed billing webhooks with exponential backoff.",
            &[],
        );
        assert_eq!(without_sug.len(), 3);
        let rendered_no = json!(without_sug).to_string();
        assert!(!rendered_no.contains("Suggested teammates"));
        assert!(rendered_no.contains("Start Hamster thread"));
        assert!(rendered_no.contains("Not now"));
        assert!(!rendered_no.contains("start_loop"));

        // Started state: shows Open in Hamster link and looped-in names, no offer buttons.
        let started = offer_card_started_blocks(
            "Webhook dead-letter replay queue",
            "https://foundry.tryhamster.com/#thread=123",
            &["Max Tuzzolino".into(), "Andrew Somervell".into()],
        );
        let started_json = json!(started).to_string();
        assert!(started_json.contains("Open in Hamster"));
        assert!(started_json.contains("https://foundry.tryhamster.com/#thread=123"));
        assert!(started_json.contains("Looped in: Max Tuzzolino, Andrew Somervell"));
        assert!(!started_json.contains("offer_start_"));

        // Dismissed state: compact muted context, no buttons.
        let dismissed = offer_card_dismissed_blocks("Webhook dead-letter replay queue");
        assert_eq!(dismissed.len(), 1);
        assert_eq!(dismissed[0]["type"], "context");
        assert!(json!(dismissed).to_string().contains("Dismissed"));
    }

    #[test]
    fn reaction_added_extracts_message_reactions_only() {
        let valid = json!({
            "event": {
                "type": "reaction_added",
                "reaction": "thumbsdown",
                "item": {"type": "message", "channel": "C123", "ts": "1700.1"}
            }
        });
        assert_eq!(
            reaction_added(&valid),
            Some(("C123".into(), "1700.1".into(), "thumbsdown".into()))
        );
        let file_item = json!({
            "event": {
                "type": "reaction_added",
                "reaction": "thumbsdown",
                "item": {"type": "file", "file": "F1"}
            }
        });
        assert!(reaction_added(&file_item).is_none());
    }

    #[test]
    fn ask_reply_blocks_renders_native_markdown_tables_action_and_feedback() {
        let plain_blocks = ask_reply_blocks("No card here.", &[], None, None, None)
            .expect("plain prose renders as native markdown block");
        assert_eq!(plain_blocks.len(), 1);
        assert_eq!(plain_blocks[0]["type"], "markdown");
        assert_eq!(plain_blocks[0]["text"], "No card here.");

        let url = "https://foundry.tryhamster.com/#settings/projects/11111111-1111-1111-1111-111111111111/source";
        let action = AskActionButton {
            action_id: "open_link",
            label: format!("Connect GitHub in {PRODUCT_NAME}"),
            url: url.to_owned(),
        };
        let invocation = uuid::Uuid::new_v4();
        let blocks = ask_reply_blocks(
            "Connect GitHub to choose repositories for this project.",
            &[],
            Some(&action),
            Some("System"),
            Some(super::super::feedback::FeedbackTarget::ChiefAnswer(
                invocation,
            )),
        )
        .expect("reply with action and feedback builds Block Kit payload");

        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0]["type"], "markdown");
        assert_eq!(
            blocks[0]["text"],
            "Connect GitHub to choose repositories for this project."
        );
        assert_eq!(blocks[1]["type"], "actions");
        assert_eq!(
            blocks[1]["elements"],
            json!([{
                "type": "button",
                "action_id": "open_link",
                "style": "primary",
                "text": {"type": "plain_text", "text": format!("Connect GitHub in {PRODUCT_NAME}")},
                "url": url,
            }])
        );
        assert_eq!(blocks[2]["type"], "context");
        assert_eq!(blocks[2]["elements"][0]["text"], "Project: System");
        assert_eq!(blocks[3]["type"], "context_actions");
        assert_eq!(blocks[3]["elements"][0]["type"], "feedback_buttons");
        assert_eq!(
            blocks[3]["elements"][0]["action_id"],
            super::super::feedback::CHIEF_FEEDBACK_ACTION_ID
        );

        // Blank action fields do not emit an invalid empty button block.
        let blank = AskActionButton {
            action_id: "open_link",
            label: "   ".into(),
            url: url.to_owned(),
        };
        let blank_blocks = ask_reply_blocks("Plain.", &[], Some(&blank), None, None)
            .expect("markdown block still renders without invalid empty button");
        assert_eq!(blank_blocks.len(), 1);
        assert_eq!(blank_blocks[0]["type"], "markdown");

        // GFM pipe tables split into native markdown + table + markdown blocks; a second table
        // falls back cleanly to Markdown bullets inside prose (Slack allows max 1 table block).
        let with_tables = "## Summary\n\n| Check | Result |\n| :--- | ---: |\n| Build | **Pass** |\n| Smoke | `OK` |\n\nSecond table:\n\n| A | B |\n|---|---|\n| x | y |";
        let table_blocks = ask_reply_blocks(
            with_tables,
            &[],
            None,
            None,
            Some(super::super::feedback::FeedbackTarget::ChiefAnswer(
                invocation,
            )),
        )
        .expect("reply with GFM tables builds native table block");
        assert_eq!(table_blocks[0]["type"], "markdown");
        assert_eq!(table_blocks[0]["text"], "## Summary");
        assert_eq!(table_blocks[1]["type"], "table");
        assert_eq!(table_blocks[1]["rows"].as_array().unwrap().len(), 3);
        assert_eq!(table_blocks[2]["type"], "markdown");
        assert!(
            table_blocks[2]["text"]
                .as_str()
                .unwrap()
                .contains("- **x** — B: y")
        );
        assert_eq!(table_blocks[3]["type"], "context_actions");

        // Oversized markdown falls back to None so the caller sends plain fallback text.
        let huge = "x".repeat(api::MARKDOWN_TEXT_MAX + 1);
        assert!(ask_reply_blocks(&huge, &[], Some(&action), None, None).is_none());
    }

    #[test]
    fn action_parses_feedback_buttons_clicks() {
        let invocation = uuid::Uuid::new_v4();
        let payload = json!({
            "type": "block_actions",
            "user": {"id": "U1"},
            "team": {"id": "T1"},
            "channel": {"id": "D1"},
            "message": {"ts": "1700.2", "thread_ts": "1700.1"},
            "actions": [{
                "type": "feedback_buttons",
                "action_id": super::super::feedback::CHIEF_FEEDBACK_ACTION_ID,
                "value": format!("down:{invocation}"),
                "action_ts": "1700.3"
            }]
        });
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &payload.to_string())
            .finish();
        let (id, env) = action(encoded.as_bytes()).expect("feedback click parses");
        assert_eq!(id, "action:1700.2:1700.3:U1");
        let parsed = super::super::feedback::FeedbackClick::of(&env).expect("envelope parses");
        assert_eq!(parsed.user, "U1");
        assert_eq!(parsed.conversation, "D1");
        assert_eq!(parsed.message_ts, "1700.2");
        assert_eq!(parsed.thread_ts.as_deref(), Some("1700.1"));
        assert_eq!(
            parsed.target,
            super::super::feedback::FeedbackTarget::ChiefAnswer(invocation)
        );
        assert_eq!(parsed.vote, super::super::feedback::FeedbackVote::Down);
    }

    #[test]
    fn action_ignores_source_checkbox_toggles_and_parses_source_save_clicks() {
        let project_id = uuid::Uuid::new_v4();
        let form = |payload: Value| {
            let encoded = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("payload", &payload.to_string())
                .finish();
            encoded.into_bytes()
        };

        // Checkbox toggle alone must not trigger a save.
        let toggle = json!({
            "type": "block_actions",
            "user": {"id": "U1"},
            "team": {"id": "T1"},
            "channel": {"id": "D1"},
            "message": {"ts": "1700.1"},
            "actions": [{
                "type": "checkboxes",
                "action_id": SOURCE_REPOS_CHECKBOXES_ACTION_ID,
                "action_ts": "1700.2",
                "selected_options": [{"value": "acme/api"}]
            }]
        });
        assert!(action(&form(toggle)).is_none());

        // Clicking Save repositories extracts projectId + selected repos into SourceSelectClick.
        let save = json!({
            "type": "block_actions",
            "user": {"id": "U1"},
            "team": {"id": "T1"},
            "channel": {"id": "D1"},
            "message": {"ts": "1700.1"},
            "actions": [{
                "type": "button",
                "action_id": SOURCE_REPOS_SAVE_ACTION_ID,
                "value": project_id.to_string(),
                "action_ts": "1700.3"
            }],
            "state": {
                "values": {
                    SOURCE_REPOS_BLOCK_ID: {
                        SOURCE_REPOS_CHECKBOXES_ACTION_ID: {
                            "type": "checkboxes",
                            "selected_options": [
                                {"value": "acme/api"},
                                {"value": "acme/web"},
                                {"value": "not-a-repo"}
                            ]
                        }
                    }
                }
            }
        });
        let (_, envelope) = action(&form(save)).expect("save click parsed");
        let parsed = crate::chat::worker::SourceSelectClick::of(&envelope)
            .expect("SourceSelectClick parsed");
        assert_eq!(parsed.user, "U1");
        assert_eq!(parsed.conversation, "D1");
        assert_eq!(parsed.message_ts, "1700.1");
        assert_eq!(parsed.project_id, project_id);
        assert_eq!(parsed.repositories, vec!["acme/api", "acme/web"]);

        // Non-UUID projectId is rejected.
        let bad = json!({
            "type": "block_actions",
            "user": {"id": "U1"},
            "team": {"id": "T1"},
            "channel": {"id": "D1"},
            "message": {"ts": "1700.1"},
            "actions": [{
                "type": "button",
                "action_id": SOURCE_REPOS_SAVE_ACTION_ID,
                "value": "not-a-uuid",
                "action_ts": "1700.4"
            }]
        });
        assert!(action(&form(bad)).is_none());
    }

    #[test]
    fn action_parses_flexpane_decision_clicks_and_fails_closed_without_team_id() {
        let project_id = uuid::Uuid::new_v4();
        let doc_id = uuid::Uuid::new_v4();
        let revision = uuid::Uuid::new_v4();
        let value = format!("{project_id}:{doc_id}:{revision}");
        let form = |payload: Value| {
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("payload", &payload.to_string())
                .finish()
                .into_bytes()
        };

        // Accept click from Flexpane has no `channel` and no `message`.
        let accept = json!({
            "type": "block_actions",
            "user": {"id": "U1"},
            "team": {"id": "T1"},
            "trigger_id": "TRIG_ACCEPT",
            "actions": [{
                "type": "button",
                "action_id": FLEXPANE_DECISION_ACCEPT_ACTION_ID,
                "value": value,
                "action_ts": "1700.10"
            }]
        });
        let (id, envelope) = action(&form(accept)).expect("accept flexpane click parsed");
        assert_eq!(id, format!("wo_decision:{doc_id}:1700.10:U1"));
        assert_eq!(envelope["team"], "T1");
        let parsed = crate::chat::unfurl::FlexpaneDecisionClick::of(&envelope)
            .expect("FlexpaneDecisionClick parsed");
        assert_eq!(parsed.action, "accept");
        assert_eq!(parsed.user, "U1");
        assert_eq!(parsed.trigger_id, "TRIG_ACCEPT");
        assert_eq!(parsed.project_id, project_id);
        assert_eq!(parsed.doc_id, doc_id);
        assert_eq!(parsed.revision, revision);

        // Reject click falling back to `user.team_id` when top-level `team` is absent.
        let reject = json!({
            "type": "block_actions",
            "user": {"id": "U2", "team_id": "T_USER"},
            "trigger_id": "TRIG_REJECT",
            "actions": [{
                "type": "button",
                "action_id": FLEXPANE_DECISION_REJECT_ACTION_ID,
                "value": value,
                "action_ts": "1700.11"
            }]
        });
        let (id, envelope) = action(&form(reject)).expect("reject flexpane click parsed");
        assert_eq!(id, format!("wo_decision:{doc_id}:1700.11:U2"));
        assert_eq!(envelope["team"], "T_USER");
        let parsed = crate::chat::unfurl::FlexpaneDecisionClick::of(&envelope)
            .expect("FlexpaneDecisionClick parsed");
        assert_eq!(parsed.action, "reject");

        // Missing both `team.id` and `user.team_id` MUST fail closed (return None).
        let no_team = json!({
            "type": "block_actions",
            "user": {"id": "U1"},
            "trigger_id": "TRIG_NO_TEAM",
            "actions": [{
                "type": "button",
                "action_id": FLEXPANE_DECISION_ACCEPT_ACTION_ID,
                "value": value,
                "action_ts": "1700.12"
            }]
        });
        assert!(action(&form(no_team)).is_none());

        // Missing trigger_id is rejected.
        let no_trigger = json!({
            "type": "block_actions",
            "user": {"id": "U1"},
            "team": {"id": "T1"},
            "actions": [{
                "type": "button",
                "action_id": FLEXPANE_DECISION_ACCEPT_ACTION_ID,
                "value": value,
                "action_ts": "1700.13"
            }]
        });
        assert!(action(&form(no_trigger)).is_none());

        // Malformed values (wrong segment count or non-UUID) are rejected.
        for bad_val in [
            format!("{project_id}:{doc_id}"),
            format!("{project_id}:{doc_id}:{revision}:extra"),
            "not:a:uuid".to_owned(),
        ] {
            let bad = json!({
                "type": "block_actions",
                "user": {"id": "U1"},
                "team": {"id": "T1"},
                "trigger_id": "TRIG_BAD",
                "actions": [{
                    "type": "button",
                    "action_id": FLEXPANE_DECISION_ACCEPT_ACTION_ID,
                    "value": bad_val,
                    "action_ts": "1700.14"
                }]
            });
            assert!(
                action(&form(bad)).is_none(),
                "value {bad_val} must be rejected"
            );
        }

        // Both team.id and user.team_id present and differing must fail closed.
        let mismatched_team = json!({
            "type": "block_actions",
            "user": {"id": "U1", "team_id": "T2"},
            "team": {"id": "T1"},
            "trigger_id": "TRIG_MISMATCH",
            "actions": [{
                "type": "button",
                "action_id": FLEXPANE_DECISION_ACCEPT_ACTION_ID,
                "value": value,
                "action_ts": "1700.15"
            }]
        });
        assert!(action(&form(mismatched_team)).is_none());
    }

    #[test]
    fn action_parses_flexpane_change_and_thread_lifecycle_clicks() {
        let project_id = uuid::Uuid::new_v4();
        let submission_id = uuid::Uuid::new_v4();
        let thread_id = uuid::Uuid::new_v4();
        let head_sha = "0123456789abcdef0123456789abcdef01234567";
        let form = |payload: Value| {
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("payload", &payload.to_string())
                .finish()
                .into_bytes()
        };

        // Change approve with only user.team_id (no top-level team.id) succeeds.
        let approve = json!({
            "type": "block_actions",
            "user": {"id": "U1", "team_id": "T1"},
            "trigger_id": "TRIG_CH_APP",
            "actions": [{
                "type": "button",
                "action_id": FLEXPANE_CHANGE_APPROVE_ACTION_ID,
                "value": format!("{project_id}:{submission_id}:{head_sha}"),
                "action_ts": "1700.20"
            }]
        });
        let (id, env) = action(&form(approve)).expect("change approve parsed");
        assert_eq!(id, format!("wo_change:{submission_id}:1700.20:U1"));
        assert_eq!(env["team"], "T1");
        let parsed =
            crate::chat::unfurl::FlexpaneChangeClick::of(&env).expect("FlexpaneChangeClick");
        assert_eq!(parsed.action, "approve");
        assert_eq!(parsed.project_id, project_id);
        assert_eq!(parsed.submission_id, submission_id);
        assert_eq!(parsed.head_sha, head_sha);

        // Change reject with both team.id and user.team_id matching succeeds.
        let reject = json!({
            "type": "block_actions",
            "user": {"id": "U2", "team_id": "T1"},
            "team": {"id": "T1"},
            "trigger_id": "TRIG_CH_REJ",
            "actions": [{
                "type": "button",
                "action_id": FLEXPANE_CHANGE_REJECT_ACTION_ID,
                "value": format!("{project_id}:{submission_id}:{head_sha}"),
                "action_ts": "1700.21"
            }]
        });
        let (_, env) = action(&form(reject)).expect("change reject parsed");
        let parsed =
            crate::chat::unfurl::FlexpaneChangeClick::of(&env).expect("FlexpaneChangeClick");
        assert_eq!(parsed.action, "reject");

        // Non-hex or >64-char head_sha fails closed.
        for bad_sha in ["not-hex!", "", &"a".repeat(65)] {
            let bad = json!({
                "type": "block_actions",
                "user": {"id": "U1", "team_id": "T1"},
                "trigger_id": "TRIG_BAD",
                "actions": [{
                    "type": "button",
                    "action_id": FLEXPANE_CHANGE_APPROVE_ACTION_ID,
                    "value": format!("{project_id}:{submission_id}:{bad_sha}"),
                    "action_ts": "1700.22"
                }]
            });
            assert!(
                action(&form(bad)).is_none(),
                "bad sha '{bad_sha}' must fail closed"
            );
        }

        // Reopen is saved from the click; Close opens a form that asks for the reason.
        let click = |aid: &str| {
            json!({
                "type": "block_actions",
                "user": {"id": "U1", "team_id": "T1"},
                "trigger_id": "TRIG_TH",
                "actions": [{
                    "type": "button",
                    "action_id": aid,
                    "value": thread_id.to_string(),
                    "action_ts": "1700.30"
                }]
            })
        };
        let (id, env) = action(&form(click(FLEXPANE_THREAD_REOPEN_ACTION_ID))).unwrap();
        assert_eq!(id, format!("wo_thread:{thread_id}:1700.30:U1"));
        let parsed = crate::chat::unfurl::FlexpaneThreadLifecycleClick::of(&env)
            .expect("FlexpaneThreadLifecycleClick");
        assert_eq!(parsed.thread_id, thread_id);
        let (id, env) = action(&form(click(FLEXPANE_THREAD_CLOSE_ACTION_ID))).unwrap();
        assert_eq!(id, views::INTERACTION);
        assert_eq!(env["action"], FLEXPANE_THREAD_CLOSE_ACTION_ID);
    }

    #[tokio::test]
    async fn ttl_cache_hit_expiry_and_invalidation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache =
            TtlSingleFlightCache::<Uuid, Vec<(String, String)>>::new(Duration::from_millis(40), 16);
        let install_a = Uuid::new_v4();
        let install_b = Uuid::new_v4();
        let calls = AtomicUsize::new(0);

        // First fetch populates cache; second hits cache without calling fetcher.
        let first = cache
            .get_or_try_insert(install_a, || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(vec![(format!("C{n}"), format!("chan-{n}"))])
            })
            .await
            .unwrap();
        let second = cache
            .get_or_try_insert(install_a, || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(vec![(format!("C{n}"), format!("chan-{n}"))])
            })
            .await
            .unwrap();
        assert_eq!(first, vec![("C1".to_owned(), "chan-1".to_owned())]);
        assert_eq!(second, first);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Populate install_b, then invalidate only install_a.
        let b_first = cache
            .get_or_try_insert(install_b, || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(vec![(format!("C{n}"), format!("chan-{n}"))])
            })
            .await
            .unwrap();
        assert_eq!(b_first, vec![("C2".to_owned(), "chan-2".to_owned())]);

        cache.invalidate(&install_a);
        let a_after_inv = cache
            .get_or_try_insert(install_a, || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(vec![(format!("C{n}"), format!("chan-{n}"))])
            })
            .await
            .unwrap();
        assert_eq!(a_after_inv, vec![("C3".to_owned(), "chan-3".to_owned())]);

        // install_b is still cached.
        let b_still_cached = cache
            .get_or_try_insert(install_b, || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![("CX".to_owned(), "unexpected".to_owned())])
            })
            .await
            .unwrap();
        assert_eq!(b_still_cached, b_first);
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // After TTL expires, install_a fetches again.
        tokio::time::sleep(Duration::from_millis(55)).await;
        let a_expired = cache
            .get_or_try_insert(install_a, || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(vec![(format!("C{n}"), format!("chan-{n}"))])
            })
            .await
            .unwrap();
        assert_eq!(a_expired, vec![("C4".to_owned(), "chan-4".to_owned())]);
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn ttl_cache_single_flight_deduplicates_concurrent_fetches() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::sync::Notify;

        let cache = Arc::new(TtlSingleFlightCache::<Uuid, Vec<(String, String)>>::new(
            Duration::from_secs(60),
            16,
        ));
        let install_id = Uuid::new_v4();
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Notify::new());
        let started = Arc::new(Notify::new());

        let mut tasks = Vec::new();
        for _ in 0..4 {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            let gate = Arc::clone(&gate);
            let started = Arc::clone(&started);
            tasks.push(tokio::spawn(async move {
                cache
                    .get_or_try_insert(install_id, || {
                        let calls = Arc::clone(&calls);
                        let gate = Arc::clone(&gate);
                        let started = Arc::clone(&started);
                        async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            started.notify_one();
                            gate.notified().await;
                            Ok(vec![("C1".to_owned(), "general-private".to_owned())])
                        }
                    })
                    .await
            }));
        }

        started.notified().await;
        // Let the other three tasks enqueue behind the leader.
        tokio::time::sleep(Duration::from_millis(15)).await;
        gate.notify_waiters();

        for task in tasks {
            let value = task.await.unwrap().unwrap();
            assert_eq!(value, vec![("C1".to_owned(), "general-private".to_owned())]);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn ttl_cache_does_not_cache_errors() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache =
            TtlSingleFlightCache::<Uuid, Vec<(String, String)>>::new(Duration::from_secs(60), 16);
        let install_id = Uuid::new_v4();
        let calls = AtomicUsize::new(0);

        let err = cache
            .get_or_try_insert(install_id, || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(AppError::Unavailable("Slack rate limited".into()))
            })
            .await
            .expect_err("error must propagate");
        assert!(err.to_string().contains("Slack rate limited"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Next call must retry instead of serving a cached error.
        let ok = cache
            .get_or_try_insert(install_id, || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![("C1".to_owned(), "recovered".to_owned())])
            })
            .await
            .unwrap();
        assert_eq!(ok, vec![("C1".to_owned(), "recovered".to_owned())]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn ttl_cache_invalidation_while_in_flight_does_not_poison_cache() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::sync::Notify;

        let cache = Arc::new(TtlSingleFlightCache::<Uuid, String>::new(
            Duration::from_secs(60),
            16,
        ));
        let install_id = Uuid::new_v4();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));

        let c1 = Arc::clone(&cache);
        let s1 = Arc::clone(&started);
        let r1 = Arc::clone(&release);
        let calls1 = Arc::clone(&calls);
        let stale_task = tokio::spawn(async move {
            c1.get_or_try_insert(install_id, || {
                let s1 = Arc::clone(&s1);
                let r1 = Arc::clone(&r1);
                let calls1 = Arc::clone(&calls1);
                async move {
                    calls1.fetch_add(1, Ordering::SeqCst);
                    s1.notify_one();
                    r1.notified().await;
                    Ok("stale".to_owned())
                }
            })
            .await
        });

        started.notified().await;
        // Invalidate while the first fetch is still in flight.
        cache.invalidate(&install_id);
        release.notify_one();
        assert_eq!(stale_task.await.unwrap().unwrap(), "stale");

        // Subsequent lookup must fetch fresh data instead of seeing "stale".
        let fresh = cache
            .get_or_try_insert(install_id, || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok("fresh".to_owned())
            })
            .await
            .unwrap();
        assert_eq!(fresh, "fresh");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn ttl_cache_evicts_oldest_when_at_capacity() {
        let cache = TtlSingleFlightCache::<u32, u32>::new(Duration::from_secs(60), 2);
        assert_eq!(
            cache
                .get_or_try_insert(1, || async { Ok(10) })
                .await
                .unwrap(),
            10
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(
            cache
                .get_or_try_insert(2, || async { Ok(20) })
                .await
                .unwrap(),
            20
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(
            cache
                .get_or_try_insert(3, || async { Ok(30) })
                .await
                .unwrap(),
            30
        );

        // Key 1 was oldest and should have been evicted; keys 2 and 3 remain cached.
        assert_eq!(
            cache
                .get_or_try_insert(1, || async { Ok(100) })
                .await
                .unwrap(),
            100
        );
        assert_eq!(
            cache
                .get_or_try_insert(3, || async { Ok(300) })
                .await
                .unwrap(),
            30
        );
    }

    #[tokio::test]
    async fn bot_lookup_cache_concurrent_fetch_and_install_invalidation() {
        use futures::stream::{self, StreamExt, TryStreamExt};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let cache = Arc::new(TtlSingleFlightCache::<(Uuid, String), bool>::new(
            Duration::from_secs(60),
            64,
        ));
        let install_a = Uuid::new_v4();
        let install_b = Uuid::new_v4();
        let calls = Arc::new(AtomicUsize::new(0));

        // Concurrent batch lookup with duplicates and bots vs humans.
        let users = vec!["U1", "U2", "UBOT1", "U1", "U3", "UBOT1"];
        let results: Vec<bool> = stream::iter(users)
            .map(|uid| {
                let cache = Arc::clone(&cache);
                let calls = Arc::clone(&calls);
                async move {
                    cache
                        .get_or_try_insert((install_a, uid.to_owned()), || {
                            let calls = Arc::clone(&calls);
                            async move {
                                calls.fetch_add(1, Ordering::SeqCst);
                                tokio::time::sleep(Duration::from_millis(5)).await;
                                Ok(uid.starts_with("UBOT"))
                            }
                        })
                        .await
                }
            })
            .buffer_unordered(8)
            .try_collect()
            .await
            .unwrap();
        let humans = results.iter().filter(|is_bot| !**is_bot).count();
        assert_eq!(humans, 4); // U1 (x2), U2, U3
        // Only 4 unique users fetched despite 6 lookups.
        assert_eq!(calls.load(Ordering::SeqCst), 4);

        // Populate install_b, then invalidate only install_a.
        assert!(
            !cache
                .get_or_try_insert((install_b, "U1".to_owned()), || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(false)
                })
                .await
                .unwrap()
        );
        cache.invalidate_where(|(id, _)| *id == install_a);

        // install_b stays cached; install_a refetches.
        assert!(
            !cache
                .get_or_try_insert((install_b, "U1".to_owned()), || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(true)
                })
                .await
                .unwrap()
        );
        assert!(
            cache
                .get_or_try_insert((install_a, "U1".to_owned()), || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(true)
                })
                .await
                .unwrap()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn prompt_set_and_waking_copy_uses_product_name_and_omits_empty_link_button() {
        let q1_opts = vec![
            json!({"id": "a", "label": "Option A", "style": "primary"}),
            json!({"id": "b", "label": "Option B"}),
        ];
        let q2_opts = vec![
            json!({"id": "x", "label": "Option X"}),
            json!({"id": "y", "label": "Option Y"}),
        ];
        let set_questions = vec![
            SetQuestion {
                prompt: Uuid::nil(),
                question: "Which queue?",
                options: &q1_opts,
                selected: None,
            },
            SetQuestion {
                prompt: Uuid::nil(),
                question: "Which region?",
                options: &q2_opts,
                selected: None,
            },
        ];

        let fallback = prompt_set_fallback_text(&set_questions);
        assert!(
            fallback.contains(&format!("{PRODUCT_NAME} needs your input (2 questions)")),
            "{fallback}"
        );
        assert!(!fallback.contains("Chief"), "{fallback}");

        let blocks = prompt_set_blocks(&set_questions, "");
        let rendered = serde_json::to_string(&blocks).unwrap();
        assert!(
            rendered.contains(&format!("{PRODUCT_NAME} needs your input · 2 questions")),
            "{rendered}"
        );
        assert!(!rendered.contains("Chief"), "{rendered}");
        assert!(
            !rendered.contains(&format!("Open in {PRODUCT_NAME}"))
                && !rendered.contains("\"open_link\""),
            "in-thread set card with empty link must omit Open in {PRODUCT_NAME}: {rendered}"
        );
        assert!(rendered.contains("Submit answers"), "{rendered}");

        let (_, prog_blocks) = prompt_set_progress_blocks(
            &["Which queue?", "Which region?"],
            "",
            &format!("Waking {PRODUCT_NAME} to deliver your answers…"),
        );
        let prog_rendered = serde_json::to_string(&prog_blocks).unwrap();
        assert!(
            prog_rendered.contains(&format!("{PRODUCT_NAME} needs your input · 2 questions"))
                && !prog_rendered.contains("Chief")
                && !prog_rendered.contains(&format!("Open in {PRODUCT_NAME}")),
            "{prog_rendered}"
        );

        let (_, out_blocks) = prompt_set_outcome_blocks(
            &[
                SetQuestionOutcome {
                    question: "Which queue?",
                    answer: Some("Option A"),
                    by: Some("<@U123>".into()),
                },
                SetQuestionOutcome {
                    question: "Which region?",
                    answer: Some("Option X"),
                    by: Some("<@U123>".into()),
                },
            ],
            Some(1_795_653_908),
            "",
        );
        let out_rendered = serde_json::to_string(&out_blocks).unwrap();
        assert!(
            out_rendered.contains(&format!("{PRODUCT_NAME} needs your input · 2 questions"))
                && !out_rendered.contains("Chief")
                && !out_rendered.contains(&format!("Open in {PRODUCT_NAME}")),
            "{out_rendered}"
        );

        let detail = json!({
            "link": "",
            "card": {
                "context": format!("{PRODUCT_NAME} needs your input"),
                "title": "Which queue?",
            }
        });
        let (_, wake_blocks) = progress_blocks(
            "Which queue?",
            &detail,
            PromptProgress::WakingChief { choice: "Option A" },
        );
        let wake_rendered = serde_json::to_string(&wake_blocks).unwrap();
        assert!(
            wake_rendered.contains(&format!("Waking {PRODUCT_NAME} to deliver *Option A*…"))
                && !wake_rendered.contains("Chief")
                && !wake_rendered.contains(&format!("Open in {PRODUCT_NAME}")),
            "{wake_rendered}"
        );
    }

    #[test]
    fn action_parses_open_decision_and_modal_decision_buttons() {
        let project_id = Uuid::new_v4();
        let doc_id = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let thread_id = Uuid::new_v4();

        let open_payload = json!({
            "type": "block_actions",
            "team": {"id": "T123"},
            "user": {"id": "U999"},
            "trigger_id": "12345.trig",
            "actions": [{
                "type": "button",
                "action_id": OPEN_DECISION_ACTION_ID,
                "value": format!("{project_id}:{doc_id}"),
                "action_ts": "1700000001.000100",
            }],
        });
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &open_payload.to_string())
            .finish();
        let (id, env) = action(form.as_bytes()).expect("open_decision parsed");
        assert!(id.starts_with("open_decision:"));
        let parsed = super::super::decision_view::OpenDecisionClick::of(&env).expect("click");
        assert_eq!(parsed.user, "U999");
        assert_eq!(parsed.trigger_id, "12345.trig");
        assert_eq!(
            parsed.target,
            super::super::decision_view::DecisionRef::ProjectDoc { project_id, doc_id }
        );

        let open_url_payload = json!({
            "type": "block_actions",
            "team": {"id": "T123"},
            "user": {"id": "U999"},
            "trigger_id": "12345.trig.url",
            "actions": [{
                "type": "button",
                "action_id": OPEN_DECISION_ACTION_ID,
                "url": format!("https://foundry.tryhamster.com/projects/{project_id}/knowledge/{doc_id}"),
                "action_ts": "1700000001.000150",
            }],
        });
        let form_url = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &open_url_payload.to_string())
            .finish();
        let (_, env_url) = action(form_url.as_bytes()).expect("url-based open_decision parsed");
        let parsed_url =
            super::super::decision_view::OpenDecisionClick::of(&env_url).expect("url click");
        assert_eq!(
            parsed_url.target,
            super::super::decision_view::DecisionRef::ProjectDoc { project_id, doc_id }
        );

        let open_doc_payload = json!({
            "type": "block_actions",
            "team": {"id": "T123"},
            "user": {"id": "U999"},
            "trigger_id": "12345.trig.doc",
            "actions": [{
                "type": "button",
                "action_id": "open_document:1",
                "value": format!("{project_id}:{doc_id}"),
                "action_ts": "1700000001.000180",
            }],
        });
        let form_doc = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &open_doc_payload.to_string())
            .finish();
        let (_, env_doc) = action(form_doc.as_bytes()).expect("open_document parsed");
        let parsed_doc =
            super::super::decision_view::OpenDecisionClick::of(&env_doc).expect("doc click");
        assert_eq!(
            parsed_doc.target,
            super::super::decision_view::DecisionRef::ProjectDoc { project_id, doc_id }
        );

        let modal_payload = json!({
            "type": "block_actions",
            "team": {"id": "T123"},
            "user": {"id": "U999"},
            "view": {"id": "V_MODAL_1"},
            "actions": [{
                "type": "button",
                "action_id": super::super::decision_view::DECISION_VIEW_ACCEPT_BUILD_ACTION_ID,
                "value": format!("{project_id}:{doc_id}:{revision}:{thread_id}"),
                "action_ts": "1700000002.000200",
            }],
        });
        let form2 = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &modal_payload.to_string())
            .finish();
        let (id2, env2) = action(form2.as_bytes()).expect("modal action parsed");
        assert!(id2.starts_with("decision_view:"));
        let modal_click =
            super::super::decision_view::DecisionViewActionClick::of(&env2).expect("modal click");
        assert_eq!(modal_click.view_id, "V_MODAL_1");
        assert_eq!(
            modal_click.action,
            super::super::decision_view::DecisionModalAction::AcceptAndBuild
        );
        assert_eq!(modal_click.thread_id, Some(thread_id));
    }

    #[test]
    fn all_hamster_slack_payloads_have_no_quote_indents() {
        let invocation = Uuid::new_v4();
        let decision_id = Uuid::new_v4();
        let project_id = Uuid::new_v4();
        let thread_id = Uuid::new_v4();

        // 1. Chief native markdown/table reply containing a quoted requirement and two knowledge doc links.
        let doc_url_1 =
            format!("https://foundry.tryhamster.com/projects/{project_id}/knowledge/{decision_id}");
        let doc_url_2 =
            format!("https://foundry.tryhamster.com/projects/{project_id}/knowledge/{thread_id}");
        let chief_blocks = ask_reply_blocks(
            &format!("Demo teammate wrote:\n> Please add a delay.\n\nSee [Latency guide]({doc_url_1}) and [Rollout notes]({doc_url_2}).\n\n| Step | Status |\n| --- | --- |\n| Build | Ready |"),
            &[],
            None,
            Some("oss-system"),
            Some(super::super::feedback::FeedbackTarget::ChiefAnswer(invocation)),
        )
        .expect("chief blocks");
        let actions_block = chief_blocks
            .iter()
            .find(|b| b["type"] == "actions")
            .expect("Chief answer citing knowledge documents must attach in-Slack Read buttons");
        let els = actions_block["elements"].as_array().unwrap();
        assert_eq!(els.len(), 2);
        assert_eq!(els[0]["action_id"], "open_document");
        assert_eq!(els[0]["text"]["text"], "Read: Latency guide");
        assert_eq!(els[1]["action_id"], "open_document:1");
        assert_eq!(els[1]["text"]["text"], "Read: Rollout notes");
        assert_eq!(
            markdown::find_quote_indent(&json!({"channel": "C1", "blocks": chief_blocks})),
            None
        );

        // 2. Ambient channel citation note with feedback buttons.
        let ambient_blocks = ambient_note_blocks(
            "Earlier decision:\n> Keep Slack payloads free of quote indents.",
            decision_id,
            true,
        )
        .expect("ambient blocks");
        assert_eq!(
            markdown::find_quote_indent(&json!({"channel": "C1", "blocks": ambient_blocks})),
            None
        );

        // 3. Mirrored thread comment with table & quoted input.
        let comment = markdown::format_comment_for_slack(
            Some("Demo teammate commented on the thread"),
            "> Please add a delay.\n\n| Metric | Value |\n| --- | --- |\n| Delay | 500ms |",
            &[],
            "",
        );
        assert_eq!(
            markdown::find_quote_indent(&json!({"channel": "C1", "text": comment.fallback_mrkdwn})),
            None
        );
        if let Some(blocks) = comment.blocks {
            assert_eq!(
                markdown::find_quote_indent(&json!({"channel": "C1", "blocks": blocks})),
                None
            );
        }

        // 4. Origin media comment.
        let media = super::super::origin_mirror::media_text(
            &json!({"by": {"name": "Demo teammate"}, "body": "> Please add a delay."}),
            1,
            "",
        );
        assert_eq!(
            markdown::find_quote_indent(&json!({"channel": "C1", "text": media})),
            None
        );

        // 5. Delivery question notice card & lightweight thread prompt.
        let question_data = json!({"change": "question", "questions": [{"id": "q1", "question": "> Keep the old export?"}]});
        let notice_card = super::super::notice::card(
            super::super::Provider::Slack,
            "question",
            &question_data,
            &super::super::notice::CardState::default(),
            None,
            false,
        );
        let notice_blocks = card_blocks(&notice_card, MANIFEST_VERSION);
        assert_eq!(
            markdown::find_quote_indent(&json!({"channel": "C1", "blocks": notice_blocks})),
            None
        );
        let prompt_card =
            super::super::notice::question_prompt(super::super::Provider::Slack, &question_data);
        let prompt_blocks = card_blocks(&prompt_card, MANIFEST_VERSION);
        assert_eq!(
            markdown::find_quote_indent(&json!({"channel": "C1", "blocks": prompt_blocks})),
            None
        );

        // 6. Thread list transcript line & question reply.
        let tr_line = super::super::thread_list::transcript_line(&json!({
            "line": "Demo teammate wrote",
            "body": "> Please add a delay."
        }))
        .expect("transcript line");
        assert_eq!(
            markdown::find_quote_indent(&json!({"channel": "C1", "text": tr_line})),
            None
        );
        let q_reply = super::super::thread_list::format_question_reply(
            "Add delay?\n\n> Context line",
            &["Yes".into(), "No".into()],
            Some("Max"),
            "https://foundry.tryhamster.com/threads/1",
            thread_id,
        )
        .expect("question reply");
        assert_eq!(
            markdown::find_quote_indent(&json!({"channel": "C1", "text": q_reply})),
            None
        );

        // 7. In-Slack Decision Read Modal.
        let modal = super::super::decision_view::render_decision_modal(
            &super::super::decision_view::DecisionModalData {
                project_id,
                doc_id: decision_id,
                revision: Uuid::new_v4(),
                project_name: "oss-system".into(),
                title: "No quote indents".into(),
                kind_label: "Decision".into(),
                state_label: "Proposed".into(),
                is_proposed: true,
                is_revision: false,
                applies_to: Vec::new(),
                summary: Some("> Summary quote".into()),
                body: "> Body quote".into(),
                versions: vec!["v1 · 2026-12-15".into()],
                reviewers: vec!["Max".into()],
                receipts: vec!["Accepted by Max — > ok".into()],
                can_approve: true,
                link_warning: Some("1 link in this document does not open: notes/gone.md.".into()),
                build_thread: None,
                canonical_url: "https://foundry.tryhamster.com/projects/p/knowledge/d".into(),
                status_note: Some("> Settled".into()),
                sync_link: None,
                source_channel: None,
                source_thread_ts: None,
            },
        );
        assert_eq!(markdown::find_quote_indent(&json!({"view": modal})), None);

        // 8. Chief reply native Block Kit cards (Decision, Thread, Change, Message, Guidance)
        // with `>` quoted text in their inputs must never emit quote indents.
        let doc_uuid = Uuid::new_v4();
        let rev_uuid = Uuid::new_v4();
        let msg_uuid = Uuid::new_v4();
        let cards = [
            json!({
                "kind": "decision",
                "title": "> Quoted decision title",
                "status": {"label": "Proposed", "tone": "attention"},
                "summary": "> Quoted rationale line\n> Second line",
                "link": {"url": "https://foundry.tryhamster.com/projects/p/knowledge/d", "label": "Open in Hamster"},
                "data": {
                    "id": doc_uuid.to_string(),
                    "revision": rev_uuid.to_string(),
                    "projectId": project_id.to_string(),
                    "projectName": "oss-system",
                    "path": "decisions/test.md",
                    "standing": "proposed",
                    "rationale": "> Quoted why"
                },
                "actions": [
                    {"id": "accept", "label": "Accept", "allowed": true},
                    {"id": "reject", "label": "Reject", "allowed": true}
                ]
            }),
            json!({
                "kind": "thread",
                "title": "> Quoted thread",
                "status": {"label": "Running", "tone": "info"},
                "summary": "> Working on delivery",
                "link": {"url": "https://foundry.tryhamster.com/threads/t-1", "label": "Open in Hamster"},
                "data": {"id": Uuid::new_v4().to_string(), "state": "running", "phase": "delivery", "progress": "> Step 1"}
            }),
            json!({
                "kind": "change",
                "title": "> Quoted change",
                "status": {"label": "Awaiting review", "tone": "attention"},
                "summary": "> Diff summary",
                "link": {"url": "https://foundry.tryhamster.com/threads/t-1", "label": "Open in Hamster"},
                "data": {
                    "changeId": "chg-1",
                    "headSha": "ade6b6b1234",
                    "branch": "chowed/test",
                    "fileCount": 3,
                    "additions": 42,
                    "deletions": 7,
                    "mergeStatus": "Merge clean",
                    "evidenceCount": 2,
                    "canApprove": true,
                    "files": [{"path": "apps/studio/server/src/chat/card_render.rs"}]
                }
            }),
            json!({
                "kind": "message",
                "title": "Teammate message",
                "status": {"label": "Message", "tone": "info"},
                "summary": "> Please take #2 and #3",
                "link": {"url": "https://foundry.tryhamster.com/#messages", "label": "Open in Hamster"},
                "data": {"messageId": msg_uuid.to_string(), "recipient": "Max", "body": "> Please take #2 and #3"},
                "actions": [{"id": "ack", "label": "Got it", "allowed": true}]
            }),
            json!({
                "kind": "guidance",
                "title": "Project guidance",
                "status": {"label": "1 decision · 1 method", "tone": "info"},
                "summary": "> Applies before building",
                "link": {"url": "https://foundry.tryhamster.com/#knowledge", "label": "Open in Hamster"},
                "data": {
                    "decisions": [{"title": "> Rule 1", "why": "> Reason 1"}],
                    "methods": [{"title": "> Method 1", "why": "> Reason 2"}],
                    "openProposals": [{"title": "> Proposal 1"}],
                    "openQuestionsCount": 1,
                    "gapsCount": 2
                }
            }),
        ];
        for card in &cards {
            let blocks = super::super::card_render::chief_reply_card_blocks(card, Some(project_id))
                .expect("native Chief reply card blocks");
            assert_eq!(
                markdown::find_quote_indent(&json!({"channel": "C1", "blocks": blocks})),
                None,
                "quote indent found in Chief reply card kind={}",
                card["kind"]
            );
        }
    }

    #[tokio::test]
    async fn swr_channel_cache_returns_stale_immediately_and_isolates_installs() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache: TtlSingleFlightCache<Uuid, Vec<(String, String)>> =
            TtlSingleFlightCache::with_stale_ttl(
                Duration::from_millis(20),
                Duration::from_secs(60),
                64,
            );
        let install_a = Uuid::new_v4();
        let install_b = Uuid::new_v4();
        let calls_a = Arc::new(AtomicUsize::new(0));
        let calls_b = Arc::new(AtomicUsize::new(0));

        // 1. Seed two separate installs (tenant isolation).
        let a1 = cache
            .get_or_try_insert_swr(install_a, {
                let calls_a = Arc::clone(&calls_a);
                move || {
                    let calls_a = Arc::clone(&calls_a);
                    async move {
                        calls_a.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![("CA1".into(), "eng-a".into())])
                    }
                }
            })
            .await
            .unwrap();
        let b1 = cache
            .get_or_try_insert_swr(install_b, {
                let calls_b = Arc::clone(&calls_b);
                move || {
                    let calls_b = Arc::clone(&calls_b);
                    async move {
                        calls_b.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![("CB1".into(), "eng-b".into())])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(a1, vec![("CA1".into(), "eng-a".into())]);
        assert_eq!(b1, vec![("CB1".into(), "eng-b".into())]);

        // 2. Let fresh TTL expire while staying within stale window.
        tokio::time::sleep(Duration::from_millis(35)).await;

        // 3. Multiple stale reads for install_a return stale immediately (<20ms) and trigger
        //    only one singleflight 80ms background refresh.
        let started = Instant::now();
        for _ in 0..4 {
            let calls_a = Arc::clone(&calls_a);
            let stale = cache
                .get_or_try_insert_swr(install_a, move || {
                    let calls_a = Arc::clone(&calls_a);
                    async move {
                        calls_a.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        Ok(vec![("CA2".into(), "eng-a-v2".into())])
                    }
                })
                .await
                .unwrap();
            assert_eq!(stale, vec![("CA1".into(), "eng-a".into())]);
        }
        assert!(
            started.elapsed() < Duration::from_millis(25),
            "stale Slack channel hit must return immediately"
        );

        // 4. Wait for background refresh; install_a now serves v2 while install_b is untouched.
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            calls_a.load(Ordering::SeqCst),
            2,
            "singleflight deduplicates refresh"
        );
        let a2 = cache
            .get_or_try_insert_swr(install_a, || async {
                Ok(vec![("CA99".into(), "unused".into())])
            })
            .await
            .unwrap();
        assert_eq!(a2, vec![("CA2".into(), "eng-a-v2".into())]);

        // 5. Invalidating install_a clears only install_a and forces a fresh blocking read.
        cache.invalidate(&install_a);
        let a3 = cache
            .get_or_try_insert_swr(install_a, {
                let calls_a = Arc::clone(&calls_a);
                move || {
                    let calls_a = Arc::clone(&calls_a);
                    async move {
                        calls_a.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![("CA3".into(), "eng-a-v3".into())])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(a3, vec![("CA3".into(), "eng-a-v3".into())]);
        assert_eq!(calls_a.load(Ordering::SeqCst), 3);

        // install_b still serves its own isolated entry.
        let b_still = cache
            .get_or_try_insert_swr(install_b, {
                let calls_b = Arc::clone(&calls_b);
                move || {
                    let calls_b = Arc::clone(&calls_b);
                    async move {
                        calls_b.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![("CB2".into(), "eng-b-v2".into())])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(b_still, vec![("CB1".into(), "eng-b".into())]);
    }

    #[test]
    fn action_routes_assistant_status_static_select_and_single_button_clicks() {
        use crate::chat::{card_render, decision_view, worker};
        let project = Uuid::new_v4();
        let doc = Uuid::new_v4();
        let rev = Uuid::new_v4();
        let form_encode = |payload: &Value| {
            let encoded = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("payload", &payload.to_string())
                .finish();
            encoded.into_bytes()
        };

        // 1. static_select accept option routes to ChiefCardActionClick with inner payload + messageBlocks.
        let accept_opt = format!("accept:1:{project}:{doc}:{rev}");
        let sample_blocks = json!([
            {"type": "section", "text": {"type": "mrkdwn", "text": "*Waiting on you (2)*"}},
            {"type": "actions", "block_id": card_render::ASSISTANT_STATUS_ACTIONS_BLOCK_ID, "elements": []}
        ]);
        let accept_payload = json!({
            "type": "block_actions",
            "team": {"id": "T1"},
            "user": {"id": "U1"},
            "channel": {"id": "D1"},
            "message": {"ts": "1700000001.000100", "thread_ts": "1700000000.000100", "blocks": sample_blocks},
            "actions": [{
                "type": "static_select",
                "block_id": card_render::ASSISTANT_STATUS_ACTIONS_BLOCK_ID,
                "action_id": ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID,
                "action_ts": "1700000002.000200",
                "selected_option": {
                    "text": {"type": "plain_text", "text": "#1 · Proposal A"},
                    "value": accept_opt
                }
            }]
        });
        let (_, env) = action(&form_encode(&accept_payload)).expect("accept select parses");
        let click = worker::ChiefCardActionClick::of(&env).expect("ChiefCardActionClick");
        assert_eq!(click.action_id, CHIEF_CARD_DECISION_ACCEPT_ACTION_ID);
        assert_eq!(click.value, format!("{project}:{doc}:{rev}"));
        assert_eq!(click.acted_row, Some(1));
        assert_eq!(
            click.selected_option_value.as_deref(),
            Some(accept_opt.as_str())
        );
        assert_eq!(click.message_blocks.len(), 2);

        // 2. An approve option opens the approval form, with the change's whole id.
        let change = format!("submission:{doc}");
        let approve_opt = format!("approve:2:{project}:{change}:deadbeef");
        let approve_payload = json!({
            "type": "block_actions",
            "team": {"id": "T1"},
            "user": {"id": "U1"},
            "channel": {"id": "D1"},
            "message": {"ts": "1700000001.000100", "blocks": sample_blocks},
            "actions": [{
                "type": "static_select",
                "block_id": card_render::ASSISTANT_STATUS_ACTIONS_BLOCK_ID,
                "action_id": ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID,
                "action_ts": "1700000003.000200",
                "selected_option": {
                    "text": {"type": "plain_text", "text": "#2 · Fix retry"},
                    "value": approve_opt
                }
            }]
        });
        let (_, env_chg) = action(&form_encode(&approve_payload)).expect("approve select parses");
        assert_eq!(env_chg["kind"], views::INTERACTION);
        assert_eq!(
            env_chg["raw"]["actions"][0]["selected_option"]["value"],
            format!("approve:deadbeef:c:{change}")
        );

        // The lone button does the same, for a GitHub change too. The single change card's
        // button, in another block, keeps its own route.
        for (block, opens) in [
            (card_render::ASSISTANT_STATUS_ACTIONS_BLOCK_ID, true),
            ("chief_card_actions", false),
        ] {
            let mut button = approve_payload.clone();
            button["actions"] = json!([{
                "type": "button",
                "block_id": block,
                "action_id": CHIEF_CARD_CHANGE_APPROVE_ACTION_ID,
                "action_ts": "1700000003.000300",
                "text": {"type": "plain_text", "text": "Approve #2"},
                "value": format!("{project}:github:1268946705:174:deadbeef")
            }]);
            let (_, env) = action(&form_encode(&button)).expect("approve button parses");
            if opens {
                assert_eq!(env["kind"], views::INTERACTION);
                assert_eq!(
                    env["raw"]["actions"][0]["selected_option"]["value"],
                    "approve:deadbeef:c:github:1268946705:174"
                );
            } else {
                assert!(worker::ChiefCardActionClick::of(&env).is_some());
            }
        }

        // 3. static_select review option routes to OpenDecisionClick with trigger_id.
        let review_opt = format!("review:3:{project}:{doc}:{rev}");
        let review_payload = json!({
            "type": "block_actions",
            "team": {"id": "T1"},
            "user": {"id": "U1"},
            "trigger_id": "trig-123",
            "channel": {"id": "D1"},
            "message": {"ts": "1700000001.000100", "blocks": sample_blocks},
            "actions": [{
                "type": "static_select",
                "block_id": card_render::ASSISTANT_STATUS_ACTIONS_BLOCK_ID,
                "action_id": ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID,
                "action_ts": "1700000004.000200",
                "selected_option": {
                    "text": {"type": "plain_text", "text": "#3 · Diff proposal"},
                    "value": review_opt
                }
            }]
        });
        let (_, env_rev) = action(&form_encode(&review_payload)).expect("review select parses");
        assert_eq!(env_rev["kind"], decision_view::OpenDecisionClick::KIND);
        assert_eq!(env_rev["triggerId"], "trig-123");

        // 4. Single-button `[Accept #1]` on assistant_status_actions carries actedRow + messageBlocks.
        let btn_payload = json!({
            "type": "block_actions",
            "team": {"id": "T1"},
            "user": {"id": "U1"},
            "channel": {"id": "D1"},
            "message": {"ts": "1700000001.000100", "blocks": sample_blocks},
            "actions": [{
                "type": "button",
                "block_id": card_render::ASSISTANT_STATUS_ACTIONS_BLOCK_ID,
                "action_id": CHIEF_CARD_DECISION_ACCEPT_ACTION_ID,
                "action_ts": "1700000005.000200",
                "text": {"type": "plain_text", "text": "Accept #1"},
                "value": format!("{project}:{doc}:{rev}")
            }]
        });
        let (_, env_btn) = action(&form_encode(&btn_payload)).expect("single button parses");
        let click_btn = worker::ChiefCardActionClick::of(&env_btn).expect("ChiefCardActionClick");
        assert_eq!(click_btn.action_id, CHIEF_CARD_DECISION_ACCEPT_ACTION_ID);
        assert_eq!(click_btn.acted_row, Some(1));
        assert_eq!(click_btn.message_blocks.len(), 2);
    }

    /// A name, repository or thread title with Slack formatting characters reads literally: the
    /// card's people's words are `plain_text` elements, which Slack never formats, and a title
    /// inside a link gets look-alike markers.
    #[test]
    fn card_context_and_source_show_formatting_characters_literally() {
        let card = json!({"kind": "approval", "title": "Fix login", "at": 1_797_634_032,
            "context": "*Mallory* _x_ ~y~ `z` <!here> · repo",
            "thread": {"title": "*Big* _plan_", "url": "https://studio.example/threads/t"},
            "source": "*2 files* · _Evidence_"});
        let blocks = card_top_blocks(&card);
        let contexts: Vec<&Value> = blocks
            .iter()
            .filter(|block| block["type"] == "context")
            .collect();
        let [first, source] = contexts[..] else {
            panic!("{blocks:?}")
        };
        let elements = first["elements"].as_array().unwrap();
        assert_eq!(
            elements[0],
            json!({"type": "mrkdwn", "text": "*CODE CHANGE*"})
        );
        assert_eq!(
            elements[1],
            json!({"type": "plain_text", "text": "*Mallory* _x_ ~y~ `z` <!here> · repo", "emoji": false})
        );
        let rest = elements[2]["text"].as_str().unwrap();
        assert_eq!(elements[2]["type"], "mrkdwn");
        assert!(
            rest.starts_with("· on <https://studio.example/threads/t|∗Big∗ ＿plan＿>"),
            "{rest}"
        );
        assert_eq!(
            source["elements"],
            json!([{"type": "plain_text", "text": "*2 files* · _Evidence_", "emoji": false}])
        );
    }

    #[test]
    fn prompt_outcome_renders_sync_link_without_escaping_duplication_or_quote_indents() {
        let thread_url =
            "https://foundry.tryhamster.com/threads/00000000-0000-0000-0000-000000000123";
        let sync_url = "https://slack.com/archives/CSYNC/p1700000001000100";
        let detail = json!({
            "decide": true,
            "link": thread_url,
            "card": {
                "kind": "decision",
                "title": "Ship synced Slack thread link"
            },
            "outcome": {
                "answer": "Accept",
                "name": "Edwin Chow",
                "at": 1700000000,
                "buildStatus": "Cloud delivery queued on this thread.",
                "syncLink": {
                    "url": sync_url,
                    "channel": "CSYNC",
                    "studioUrl": thread_url
                }
            }
        });
        let (_fallback, blocks) = outcome_blocks("Ship synced Slack thread link", &detail);
        let serialized = json!({"blocks": blocks}).to_string();
        assert!(
            serialized.contains(&format!("<{sync_url}|Follow in Slack>")),
            "{serialized}"
        );
        assert_eq!(
            serialized
                .matches(&format!("<{thread_url}|Open in "))
                .count(),
            1,
            "Studio thread link must not be duplicated: {serialized}"
        );
        assert!(
            !serialized.contains("&lt;") && !serialized.contains("&gt;"),
            "must not HTML-escape link angle brackets: {serialized}"
        );
        assert_eq!(
            markdown::find_quote_indent(&json!({"blocks": blocks})),
            None
        );

        // Without syncLink (e.g. Slack Connect external channel suppression), Follow in Slack is omitted.
        let mut external_detail = detail.clone();
        external_detail["outcome"]
            .as_object_mut()
            .unwrap()
            .remove("syncLink");
        // Nor does a decided card keep the warning about its links.
        external_detail["card"]["linkWarning"] = json!("1 link does not open: a.md.");
        let (_, ext_blocks) = outcome_blocks("Ship synced Slack thread link", &external_detail);
        let ext_serialized = json!({"blocks": ext_blocks}).to_string();
        assert!(!ext_serialized.contains("a.md"), "{ext_serialized}");
        assert!(
            !ext_serialized.contains("Follow in Slack"),
            "{ext_serialized}"
        );
        assert_eq!(
            markdown::find_quote_indent(&json!({"blocks": ext_blocks})),
            None
        );
    }

    #[test]
    fn prototype_reply_buttons_respect_sharing_toggle_chunk_multi_prototype_and_max_blocks() {
        let project = Uuid::new_v4();
        let m1 = Uuid::new_v4();
        let m2 = Uuid::new_v4();
        let m3 = Uuid::new_v4();

        // 1. Sharing disabled still renders "Build prototype" and omits "Share externally".
        let disabled = [crate::chat::media::SharePrototypeButton {
            project_id: project,
            media_id: m1,
            caption: "Pricing Simulator".into(),
            share_enabled: false,
            outside_readers: false,
        }];
        let blocks =
            ask_reply_blocks_with_shares("Prototype ready.", &[], None, None, None, &disabled)
                .expect("blocks");
        let actions: Vec<&Value> = blocks.iter().filter(|b| b["type"] == "actions").collect();
        assert_eq!(actions.len(), 1);
        let elems = actions[0]["elements"].as_array().unwrap();
        assert_eq!(elems.len(), 1);
        assert_eq!(
            elems[0]["action_id"],
            views::prototype_handoff::SEND_PROTOTYPE_LOCAL
        );
        assert_eq!(elems[0]["text"]["text"], "Build prototype");

        // 2. Three prototypes with sharing enabled produce 6 buttons split across 2 actions blocks
        // with unique action_ids.
        let three = [
            crate::chat::media::SharePrototypeButton {
                project_id: project,
                media_id: m1,
                caption: "One".into(),
                share_enabled: true,
                outside_readers: false,
            },
            crate::chat::media::SharePrototypeButton {
                project_id: project,
                media_id: m2,
                caption: "Two".into(),
                share_enabled: true,
                outside_readers: false,
            },
            crate::chat::media::SharePrototypeButton {
                project_id: project,
                media_id: m3,
                caption: "Three".into(),
                share_enabled: true,
                outside_readers: false,
            },
        ];
        let blocks =
            ask_reply_blocks_with_shares("Three prototypes.", &[], None, None, None, &three)
                .expect("blocks");
        let actions: Vec<&Value> = blocks.iter().filter(|b| b["type"] == "actions").collect();
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0]["elements"].as_array().unwrap().len(), 5);
        assert_eq!(actions[1]["elements"].as_array().unwrap().len(), 1);
        let mut ids: Vec<&str> = actions
            .iter()
            .flat_map(|b| b["elements"].as_array().unwrap())
            .map(|e| e["action_id"].as_str().unwrap())
            .collect();
        let total_ids = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), total_ids, "all button action_ids must be unique");

        // 3. MAX_BLOCKS guard accounts for 2 actions blocks + project cue + feedback buttons so
        // the returned payload never exceeds Slack's 50-block cap.
        let images: Vec<crate::chat::media::Image> = (0..47)
            .map(|i| crate::chat::media::Image {
                media_id: None,
                url: format!("https://example.com/{i}.png"),
                caption: format!("Shot {i}"),
                slack_file: None,
            })
            .collect();
        let feedback = Some(crate::chat::feedback::FeedbackTarget::ChiefAnswer(
            Uuid::new_v4(),
        ));
        // 1 markdown + 47 images = 48 blocks; + 2 actions + 1 cue + 1 feedback = 52 > 50,
        // so the actions blocks are omitted cleanly and total blocks == 50 (never overflows).
        let capped = ask_reply_blocks_with_shares(
            "Near limit.",
            &images,
            None,
            Some("Core"),
            feedback,
            &three,
        )
        .expect("blocks within 50-block limit");
        assert!(
            capped.len() <= markdown::MAX_BLOCKS,
            "got {} blocks",
            capped.len()
        );
        assert_eq!(
            capped.iter().filter(|b| b["type"] == "actions").count(),
            0,
            "2 actions blocks would overflow 50-block cap when cue and feedback are present"
        );
    }
}
