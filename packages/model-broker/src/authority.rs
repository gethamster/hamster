use anyhow::ensure;
use futures::StreamExt;
use serde::{Serialize, de::DeserializeOwned};
use std::time::Duration;
use zeroize::Zeroizing;

/// Studio could not take the request: no connection, or a 502-504. Its proxy answers
/// those while it restarts, and Studio itself answers 503 for a request it gave up before
/// it committed anything (a claim it could not admit in time). Distinct from a refusal, so
/// a caller may wait for Studio and try again. A late or lost reply is not this, and
/// neither is Studio's own 500: Studio may already have committed the request. It holds
/// the kind of failure as far as the error tells it.
#[derive(Debug)]
pub(crate) struct Unavailable(pub(crate) &'static str);
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Studio authority unavailable")
    }
}
impl std::error::Error for Unavailable {}

/// Studio answered the request with an error status other than 502-504.
#[derive(Debug)]
pub(crate) struct Refused(pub reqwest::StatusCode);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Studio denied model access")
    }
}
impl std::error::Error for Refused {}

/// The authority refused the request itself (a 4xx): its final word on that request.
/// No answer, a timeout or a 5xx says nothing about the request: the authority is down.
pub(crate) fn is_refusal(error: &anyhow::Error) -> bool {
    refusal(error).is_some()
}

/// The status of the authority's refusal (a 4xx), when `error` is one.
pub(crate) fn refusal(error: &anyhow::Error) -> Option<reqwest::StatusCode> {
    error
        .downcast_ref::<Refused>()
        .map(|refused| refused.0)
        .filter(reqwest::StatusCode::is_client_error)
}

/// What the billing authority's 409 says about the credit for a paid call. Held beside the
/// [`Refused`] it explains, so it stays a refusal for every reader.
#[derive(Clone, Copy, Debug)]
enum Credit {
    /// None is left.
    Gone,
    /// There is some, but calls that still run hold it.
    Held,
    /// Too little is free. An account site that sends no code does not say which of the two.
    Short,
}
impl Credit {
    /// How the account site's text starts when it means credit.
    const TEXT: &'static str = "Add funds";
    /// `None` for every other conflict: the same status also answers a reservation number
    /// that was used before, which no credit helps.
    fn of(body: &serde_json::Value) -> Option<Self> {
        match body["code"].as_str() {
            Some("no_credit") => Some(Self::Gone),
            Some("credit_held") => Some(Self::Held),
            Some(_) => None,
            None => body["error"]
                .as_str()
                .filter(|text| text.starts_with(Self::TEXT))
                .map(|_| Self::Short),
        }
    }
}
impl std::fmt::Display for Credit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not enough free credit")
    }
}

/// What the billing authority's error means to the caller; `holding` says whether other
/// calls of the tenant hold credit now.
///
/// Only a lack of credit is a 402: the person is told to add credit. Credit that running
/// calls hold comes back when they end, so that is a 429, as for a full share. A credential,
/// an address or a pace the authority does not take, and a reservation it already has, are
/// faults of ours that another try can clear: a 503, like a failure of the authority. Any
/// other refusal is a 403, because the same request is refused again.
pub(crate) fn billing_status(error: &anyhow::Error, holding: bool) -> reqwest::StatusCode {
    use reqwest::StatusCode;
    match (refusal(error), error.downcast_ref::<Credit>()) {
        (Some(StatusCode::PAYMENT_REQUIRED), _) | (Some(_), Some(Credit::Gone)) => {
            StatusCode::PAYMENT_REQUIRED
        }
        (Some(_), Some(Credit::Held)) => StatusCode::TOO_MANY_REQUESTS,
        (Some(_), Some(Credit::Short)) if holding => StatusCode::TOO_MANY_REQUESTS,
        (Some(_), Some(Credit::Short)) => StatusCode::PAYMENT_REQUIRED,
        (
            None
            | Some(
                StatusCode::UNAUTHORIZED
                | StatusCode::NOT_FOUND
                | StatusCode::REQUEST_TIMEOUT
                | StatusCode::CONFLICT
                | StatusCode::TOO_MANY_REQUESTS,
            ),
            None,
        )
        | (None, Some(_)) => StatusCode::SERVICE_UNAVAILABLE,
        (Some(_), None) => StatusCode::FORBIDDEN,
    }
}

/// Why a claim that reached Studio got no lease, for the broker's log: Studio's status,
/// no reply in time, or a reply the broker could not use. Only the kind is named. The
/// client's own error text carries the request URL, and Studio's body is not logged.
pub(crate) fn claim_failure(error: &anyhow::Error) -> String {
    if let Some(refused) = error.downcast_ref::<Refused>() {
        return format!("Studio answered {}", refused.0.as_u16());
    }
    if error.downcast_ref::<Late>().is_some() {
        return "no reply within 5 seconds".into();
    }
    if error.downcast_ref::<serde_json::Error>().is_some() {
        return "the reply was not a lease".into();
    }
    match error.downcast_ref::<reqwest::Error>() {
        Some(error) if error.is_timeout() => "no reply within 5 seconds".into(),
        Some(_) => "the connection ended before the reply was complete".into(),
        None => "the reply was not a lease".into(),
    }
}

/// The authority gave no complete reply within the request deadline.
#[derive(Debug)]
struct Late;
impl std::fmt::Display for Late {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Studio authority timeout")
    }
}
impl std::error::Error for Late {}

/// What a configuration says about one authority: its endpoint, its trust bundle and its
/// credential, each checked. Building one opens nothing.
#[derive(PartialEq)]
pub(crate) struct Binding {
    pub(crate) base: String,
    pub(crate) ca_pem: String,
    pub(crate) token: Zeroizing<String>,
}
impl Binding {
    pub fn new(base: &str, ca: &str, token: &str) -> anyhow::Result<Self> {
        let url = url::Url::parse(base)?;
        ensure!(
            url.scheme() == "https"
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "invalid Studio endpoint"
        );
        let token = Zeroizing::new(token.trim().to_owned());
        ensure!(
            (32..=256).contains(&token.len()) && token.bytes().all(|c| c.is_ascii_graphic()),
            "invalid authority credential"
        );
        ensure!(
            !reqwest::Certificate::from_pem_bundle(ca.as_bytes())?.is_empty(),
            "empty Studio trust bundle"
        );
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            ca_pem: ca.to_owned(),
            token,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Authority {
    pub client: reqwest::Client,
    pub base: String,
    pub token: Zeroizing<String>,
}
impl Authority {
    /// A client that trusts only the binding's bundle.
    pub fn new(binding: &Binding) -> anyhow::Result<Self> {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(3))
            .tls_built_in_root_certs(false);
        for root in reqwest::Certificate::from_pem_bundle(binding.ca_pem.as_bytes())? {
            builder = builder.add_root_certificate(root);
        }
        Ok(Self {
            client: builder.build()?,
            base: binding.base.clone(),
            token: binding.token.clone(),
        })
    }
    pub async fn post<T: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &T,
    ) -> anyhow::Result<R> {
        self.post_with_error_code(path, body, None).await
    }
    pub async fn post_with_error_code<T: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &T,
        error_code: Option<&str>,
    ) -> anyhow::Result<R> {
        let request = self
            .client
            .post(format!("{}{path}", self.base))
            .bearer_auth(self.token.as_str())
            .json(body);
        let request = match error_code {
            Some(code) => request.header("x-hamster-model-error-code", code),
            None => request,
        };
        // Entire response read is under the deadline, including a stalled body.
        let refused = match tokio::time::timeout(Duration::from_secs(5), async {
            let response = request.send().await.map_err(|error| {
                if error.is_connect() {
                    anyhow::Error::new(Unavailable(connect_failure(&error)))
                } else {
                    error.into()
                }
            })?;
            // The status alone does not say which of the two answered: the proxy while
            // Studio restarts, or Studio itself when it could not take the request now.
            match response.status().as_u16() {
                502 => return Err(Unavailable("Studio or its proxy answered 502").into()),
                503 => return Err(Unavailable("Studio or its proxy answered 503").into()),
                504 => return Err(Unavailable("Studio or its proxy answered 504").into()),
                _ => {}
            }
            if !response.status().is_success() {
                return Ok(Err(response));
            }
            Ok::<_, anyhow::Error>(Ok(serde_json::from_slice(&bounded(response).await?)?))
        })
        .await
        .map_err(|_| anyhow::Error::new(Late))??
        {
            Ok(reply) => return Ok(reply),
            Err(refused) => refused,
        };
        Err(refused_error(refused).await)
    }
}

async fn bounded(response: reqwest::Response) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        ensure!(
            bytes.len() + chunk.len() <= 16_384,
            "oversized authority reply"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The status alone is the refusal. A 409's body is read only to tell credit from every
/// other conflict; a body that is late, too large or not JSON leaves the plain refusal.
async fn refused_error(response: reqwest::Response) -> anyhow::Error {
    let status = response.status();
    let refused = anyhow::Error::new(Refused(status));
    if status != reqwest::StatusCode::CONFLICT {
        return refused;
    }
    let body = tokio::time::timeout(Duration::from_secs(1), bounded(response)).await;
    let credit = body
        .ok()
        .and_then(Result::ok)
        .and_then(|bytes| Credit::of(&serde_json::from_slice(&bytes).ok()?));
    match credit {
        Some(credit) => refused.context(credit),
        None => refused,
    }
}

/// Why a connection to an authority failed, as far as the error tells it: the server's
/// certificate is not trusted by the pinned bundle, the connection was refused, it timed
/// out, or something else. A renewed certificate the bundle does not hold yet reads as
/// the first; a server that is down, as the second or third. Only the causes below the
/// client's own error are read: that error's text carries the request URL, and a server
/// address must not decide the kind. A cause the match does not know reads as `other`.
fn connect_failure(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        return "timed out";
    }
    let mut cause = std::error::Error::source(error);
    while let Some(error) = cause {
        if let Some(io) = error.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => return "connection refused",
                std::io::ErrorKind::TimedOut => return "timed out",
                _ => {}
            }
        }
        if error.to_string().contains("certificate") {
            return "certificate not trusted";
        }
        cause = error.source();
    }
    "other"
}
