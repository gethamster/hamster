//! Hosted endpoint exposure requires the operator's complete-runtime rollout and the broker.
use super::*;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub(crate) fn enabled() -> bool {
    studio_core::env::var("STUDIO_OPENAI_COMPATIBLE_ENDPOINTS").as_deref() == Ok("1")
}

pub(crate) async fn available() -> bool {
    if !hosted_transport().unwrap_or(true) {
        return true;
    }
    if !enabled() || !credential_source::available() {
        return false;
    }
    let Ok(request) = crate::model_access::sessions::broker("/capabilities") else {
        return false;
    };
    let Ok(response) = request
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
    else {
        return false;
    };
    if !response.status().is_success() {
        return false;
    }
    let Ok(value) = response.json::<Value>().await else {
        return false;
    };
    value["openaiCompatible"]["transports"]
        .as_array()
        .is_some_and(|items| items.contains(&json!("chat")) && items.contains(&json!("responses")))
}

pub(crate) async fn require() -> AppResult<()> {
    if available().await {
        Ok(())
    } else {
        Err(invalid(
            "This instance cannot use compatible endpoints yet. Choose another provider.",
        ))
    }
}

pub(crate) fn transport(config: &Value) -> AppResult<&str> {
    match config["transport"].as_str().unwrap_or("chat") {
        "chat" => Ok("chat"),
        "responses" => Ok("responses"),
        _ => Err(invalid("Choose Chat Completions or Responses.")),
    }
}

pub(crate) fn configured_models(config: &Value) -> AppResult<Vec<Value>> {
    let text = config["models"].as_str().unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = text.split(',').map(str::trim).collect();
    if ids.len() > 500 || ids.iter().any(|id| !valid_model(id)) {
        return Err(invalid(
            "Enter up to 500 exact model IDs, separated by commas.",
        ));
    }
    Ok(ids
        .into_iter()
        .map(|id| json!({"id":id,"name":id}))
        .collect())
}

pub(super) async fn models(state: &AppState, user: Uuid, row: &PgRow) -> AppResult<Vec<Value>> {
    require().await?;
    let config: Value = row.get("public_config");
    let configured = configured_models(&config)?;
    if !configured.is_empty() {
        return Ok(configured);
    }
    match listed(state, user, row).await {
        Ok(models) => Ok(models),
        // Without the hosted transport a model ID can still be entered by hand.
        Err(why) if !hosted_transport()? => {
            why.log("the local model server listed no models; a model ID can be entered");
            Ok(Vec::new())
        }
        Err(why) => {
            why.log("a compatible model server's models could not be read");
            Err(if why == Unread::Key {
                credentials::unavailable()
            } else {
                unavailable()
            })
        }
    }
}

/// Why a server's model list could not be read. The log names it, and never the server's
/// address, key or words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Unread {
    /// This Studio cannot read this server itself: it is neither on this computer nor behind
    /// the broker.
    Unsupported,
    /// The connection is gone, replaced or not this person's.
    Connection,
    /// Its key could not be read.
    Key,
    /// The server, or the broker on its behalf, answered with this status.
    Status(u16),
    TimedOut,
    NoConnection,
    /// The answer was not a model list.
    Malformed,
    /// The answer listed no models.
    Empty,
}

impl Unread {
    fn reason(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Connection => "connection_unavailable",
            Self::Key => "key_unavailable",
            Self::Status(_) => "status",
            Self::TimedOut => "timeout",
            Self::NoConnection => "no_connection",
            Self::Malformed => "malformed_answer",
            Self::Empty => "no_models",
        }
    }

    fn log(self, message: &'static str) {
        let status = match self {
            Self::Status(status) => Some(status),
            _ => None,
        };
        if self == Self::Unsupported {
            // Nothing failed: this holds for as long as the server is where it is.
            tracing::info!(reason = self.reason(), "{message}");
        } else {
            tracing::warn!(reason = self.reason(), status, "{message}");
        }
    }
}

impl From<reqwest::Error> for Unread {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::TimedOut
        } else if error.is_decode() {
            Self::Malformed
        } else {
            Self::NoConnection
        }
    }
}

/// What the server itself lists, whatever model ids the connection names.
async fn listed(state: &AppState, user: Uuid, row: &PgRow) -> Result<Vec<Value>, Unread> {
    let config: Value = row.get("public_config");
    let endpoint = config["endpoint"].as_str().unwrap_or_default();
    if !hosted_transport().map_err(|_| Unread::Unsupported)? {
        return catalog::local_compatible(endpoint).await;
    }
    let key = credentials::for_catalog(state, user, row)
        .await
        .map_err(|_| Unread::Key)?;
    let response = crate::model_access::sessions::broker("/endpoints/models")
        .map_err(|_| Unread::Unsupported)?
        .json(&json!({"base_url":endpoint,"api_key":key.as_str()}))
        .send()
        .await
        .map_err(Unread::from)?;
    if !response.status().is_success() {
        return Err(Unread::Status(response.status().as_u16()));
    }
    let value: Value = response.json().await.map_err(Unread::from)?;
    value["models"].as_array().cloned().ok_or(Unread::Malformed)
}

/// The tokens one request may fill, prompt and answer together, from one entry of a server's
/// `/models`. Only two fields say that: llama.cpp's `meta.n_ctx` is the context of one slot
/// (its server divides the whole context among the slots and caps it at the size the model was
/// trained with), and vLLM's `max_model_len` is per request. A missing, zero or absurd value
/// says nothing. The broker reads a hosted server by the same rule
/// (`packages/model-broker/src/endpoints.rs`).
pub(super) fn context_window(entry: &Value) -> Option<u64> {
    entry["meta"]["n_ctx"]
        .as_u64()
        .or_else(|| entry["max_model_len"].as_u64())
        .filter(|tokens| (4_096..=2_000_000).contains(tokens))
}

/// How long a server's stated sizes hold before they are read again.
const SIZES_HOLD: Duration = Duration::from_secs(300);
/// How long a failed read is not repeated, so a server that does not answer delays few calls.
const FAILURE_HOLDS: Duration = Duration::from_secs(60);
/// The most a conversation waits for the sizes. The call it is about takes longer than this.
const SIZES_WAIT: Duration = Duration::from_secs(5);
/// More connections than an installation has. Past it the sizes are read on every call.
const REMEMBERED: usize = 256;

/// The sizes one revision of a connection stated: each model that has one.
type Sizes = HashMap<String, u64>;

#[derive(Clone, Default)]
struct Read {
    sizes: Sizes,
    again_at: Option<Instant>,
}

static READ: LazyLock<Mutex<HashMap<(Uuid, i64), Read>>> = LazyLock::new(Default::default);

/// The context window a compatible server states for the selected model. It is read from the
/// server when a conversation needs it, so a connection saved before this has its size too.
/// A server that states none, or that does not answer and never did, is `Unlisted`, and the
/// agent assumes its small default. When a later read fails, the sizes read before hold.
pub(super) async fn window(state: &AppState, user: Uuid, selection: &Selection) -> catalog::Window {
    let key = (selection.connection_id, selection.connection_revision);
    let known = remembered(|read| read.get(&key).cloned()).unwrap_or_default();
    let sizes = if known.again_at.is_some_and(|at| Instant::now() < at) {
        known.sizes
    } else {
        let fresh = tokio::time::timeout(SIZES_WAIT, async {
            let row = connection(state, user, selection.connection_id)
                .await
                .map_err(|_| Unread::Connection)?;
            listed(state, user, &row).await
        })
        .await
        .unwrap_or(Err(Unread::TimedOut));
        let answered = fresh.as_ref().is_ok_and(|models| !models.is_empty());
        let read = after(known.sizes, fresh, Instant::now());
        if answered && !read.sizes.contains_key(&selection.model_id) {
            tracing::info!(
                models_with_a_size = read.sizes.len(),
                "a compatible model server states no usable size for the selected model; the agent assumes its default"
            );
        }
        remembered(|all| {
            all.retain(|(id, _), _| *id != key.0);
            if all.len() < REMEMBERED {
                all.insert(key, read.clone());
            }
        });
        read.sizes
    };
    sizes
        .get(&selection.model_id)
        .map_or(catalog::Window::Unlisted, |tokens| {
            catalog::Window::Tokens(*tokens)
        })
}

fn remembered<T>(with: impl FnOnce(&mut HashMap<(Uuid, i64), Read>) -> T) -> T {
    with(
        &mut READ
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// What holds after a read: the server's answer, or what it said before when it gave none.
fn after(before: Sizes, answer: Result<Vec<Value>, Unread>, now: Instant) -> Read {
    let answer = answer.and_then(|models| {
        if models.is_empty() {
            Err(Unread::Empty)
        } else {
            Ok(models)
        }
    });
    let models = match answer {
        Ok(models) => models,
        Err(why) => {
            why.log(
                "the size a compatible model server states could not be read; the last sizes hold",
            );
            return Read {
                sizes: before,
                again_at: Some(
                    now + if why == Unread::Unsupported {
                        SIZES_HOLD
                    } else {
                        FAILURE_HOLDS
                    },
                ),
            };
        }
    };
    Read {
        sizes: models
            .iter()
            .filter_map(|model| {
                Some((
                    model["id"].as_str()?.to_owned(),
                    model["contextWindowTokens"].as_u64()?,
                ))
            })
            .collect(),
        again_at: Some(now + SIZES_HOLD),
    }
}

fn unavailable() -> AppError {
    AppError::Unavailable("The endpoint did not return its models. Check the connection or enter its model IDs in provider settings.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_size_is_read_only_from_the_two_fields_that_state_it() {
        for (entry, tokens) in [
            // llama.cpp with two slots and `-c 81920`: each request gets 40,960.
            (
                json!({"meta":{"n_ctx":40_960,"n_ctx_train":131_072}}),
                Some(40_960),
            ),
            (json!({"max_model_len":131_072}), Some(131_072)),
            (json!({}), None),
            (json!({"meta":{"n_ctx_train":131_072}}), None),
            (json!({"context_length":131_072}), None),
            (json!({"meta":{"n_ctx":0}}), None),
            (json!({"max_model_len":-1}), None),
            (json!({"max_model_len":"131072"}), None),
            (json!({"max_model_len":512}), None),
            (json!({"max_model_len":9_000_000_000_u64}), None),
        ] {
            assert_eq!(context_window(&entry), tokens, "{entry}");
        }
    }

    #[test]
    fn the_last_sizes_hold_while_the_server_does_not_answer() {
        let now = Instant::now();
        let listed = vec![
            json!({"id":"a","contextWindowTokens":131_072}),
            json!({"id":"b"}),
        ];
        let read = after(Sizes::new(), Ok(listed), now);
        assert_eq!(read.sizes, Sizes::from([("a".into(), 131_072)]));
        assert_eq!(read.again_at, Some(now + SIZES_HOLD));
        for no_answer in [
            Err(Unread::TimedOut),
            Err(Unread::Status(502)),
            Ok(Vec::new()),
        ] {
            let held = after(read.sizes.clone(), no_answer, now);
            assert_eq!(held.sizes, read.sizes);
            assert_eq!(held.again_at, Some(now + FAILURE_HOLDS));
        }
        // The server was started again with a smaller context, or states none now.
        let smaller = vec![json!({"id":"a","contextWindowTokens":32_768})];
        assert_eq!(
            after(read.sizes.clone(), Ok(smaller), now).sizes["a"],
            32_768
        );
        assert!(
            after(read.sizes, Ok(vec![json!({"id":"a"})]), now)
                .sizes
                .is_empty()
        );
    }

    /// Each failure has its own word in the log, and a status its number.
    #[tokio::test]
    async fn a_failed_read_names_its_real_reason() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let routes = axum::Router::new()
                .route("/words", axum::routing::get(|| async { "private words" }))
                .route(
                    "/slow",
                    axum::routing::get(|| async {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }),
                );
            axum::serve(listener, routes).await.unwrap();
        });
        let read = async |page: &str, within: Duration| -> Result<Value, Unread> {
            let client = reqwest::Client::builder().no_proxy().timeout(within);
            let response = client
                .build()?
                .get(format!("http://{address}/{page}"))
                .send()
                .await?;
            Ok(response.json().await?)
        };
        let long = Duration::from_secs(10);
        assert_eq!(read("words", long).await, Err(Unread::Malformed));
        let short = Duration::from_millis(100);
        assert_eq!(read("slow", short).await, Err(Unread::TimedOut));
        server.abort();
        let _ = server.await;
        assert_eq!(read("words", long).await, Err(Unread::NoConnection));
        let reasons = [
            Unread::Unsupported,
            Unread::Connection,
            Unread::Key,
            Unread::Status(502),
            Unread::TimedOut,
            Unread::NoConnection,
            Unread::Malformed,
            Unread::Empty,
        ]
        .map(Unread::reason);
        let different: std::collections::HashSet<_> = reasons.into_iter().collect();
        assert_eq!(different.len(), reasons.len());
    }

    #[test]
    fn configured_endpoint_models_and_transport_are_bounded() {
        assert_eq!(transport(&json!({})).unwrap(), "chat");
        assert_eq!(
            transport(&json!({"transport":"responses"})).unwrap(),
            "responses"
        );
        assert!(transport(&json!({"transport":"other"})).is_err());
        assert_eq!(
            configured_models(&json!({"models":"qwen:7b, org/model"}))
                .unwrap()
                .len(),
            2
        );
        assert!(configured_models(&json!({"models":"../metadata"})).is_err());
        assert!(configured_models(&json!({"models":"a,,b"})).is_err());
    }
}
