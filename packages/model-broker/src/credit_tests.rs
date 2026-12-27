//! Many paid calls at once on a small balance, against a ledger that keeps holds as the
//! account site does.
use crate::tests::{Fixture, only_tenant, request_as};
use axum::{
    body::{Body, to_bytes},
    http::StatusCode,
};
use futures::future::join_all;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::path};

/// A long conversation: 300 KB of input and the model's whole output allowance.
const INPUT: u64 = 300_000;
const OUTPUT: u64 = 64_000;
const HOLD: i64 = 364_000;
/// What such a call really used.
const USED: (i64, i64) = (70_000, 5_000);

/// An account's credit, in tokens. A call holds the most it can cost until it reports.
struct Ledger {
    balance: i64,
    holds: HashMap<String, i64>,
    lowest: i64,
    /// Whether the site says in a code why it refuses. One from before the code does not.
    codes: bool,
}
impl Ledger {
    fn free(&self) -> i64 {
        self.balance - self.holds.values().sum::<i64>()
    }
    fn reserve(&mut self, asked: &Value) -> ResponseTemplate {
        let units = asked["units"].as_i64().unwrap();
        if self.free() < units {
            let mut refusal = json!({"error":"Add funds before starting paid work."});
            if self.codes {
                let held = self.balance >= units;
                refusal["code"] = if held { "credit_held" } else { "no_credit" }.into();
            }
            return ResponseTemplate::new(409).set_body_json(refusal);
        }
        self.holds
            .insert(asked["requestId"].as_str().unwrap().to_owned(), units);
        ResponseTemplate::new(200).set_body_json(json!({"id":asked["requestId"]}))
    }
    fn charge(&mut self, usage: &Value) -> ResponseTemplate {
        self.holds.remove(usage["reservationId"].as_str().unwrap());
        self.balance -= usage["units"].as_i64().unwrap();
        self.lowest = self.lowest.min(self.balance);
        ResponseTemplate::new(200).set_body_json(json!({"recorded":true}))
    }
}

/// A hosted instance whose organization has `ledger`; a reply takes a second.
async fn hosted(ledger: &Arc<Mutex<Ledger>>, outbox: &std::path::Path) -> (Fixture, MockServer) {
    let mut f = Fixture::new().await;
    let billing = MockServer::start().await;
    let tenant = only_tenant(&mut f.broker);
    tenant.binding.connections[0].platform_funded = true;
    tenant.billing = Some(Arc::new(crate::billing::Billing {
        authority: crate::authority::Authority {
            client: reqwest::Client::new(),
            base: billing.uri(),
            token: zeroize::Zeroizing::new("billing-only".to_owned()),
        },
        outbox: Arc::new(
            crate::outbox::Outbox::open(outbox.to_path_buf(), crate::outbox::Settled::Archive)
                .unwrap(),
        ),
        tenant: "one".to_owned(),
    }));
    let of = ledger.clone();
    Mock::given(path("/api/internal/billing/reservations"))
        .respond_with(move |asked: &Request| {
            of.lock().unwrap().reserve(&asked.body_json().unwrap())
        })
        .mount(&billing)
        .await;
    let of = ledger.clone();
    Mock::given(path("/api/internal/billing/usage"))
        .respond_with(move |usage: &Request| of.lock().unwrap().charge(&usage.body_json().unwrap()))
        .mount(&billing)
        .await;
    let lease = f.lease();
    Mock::given(path("/internal/models/claim"))
        .respond_with(move |_: &Request| {
            let mut lease = lease.clone();
            lease["call_id"] = json!(Uuid::new_v4());
            lease["lease_id"] = json!(Uuid::new_v4());
            lease["max_input_bytes"] = INPUT.into();
            lease["max_output_tokens"] = OUTPUT.into();
            ResponseTemplate::new(200).set_body_json(lease)
        })
        .mount(&f.studio)
        .await;
    f.completion().await;
    let reply = format!(
        "data: {}\n\n",
        json!({"type":"response.completed","response":{"usage":{"input_tokens":USED.0,"output_tokens":USED.1}}})
    );
    Mock::given(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(1))
                .set_body_raw(reply, "text/event-stream"),
        )
        .mount(&f.upstream)
        .await;
    (f, billing)
}

/// One call, read to its end: its status, and the class of its refusal.
async fn call(f: &Fixture) -> (StatusCode, Option<String>) {
    let mut request = request_as("one");
    *request.body_mut() = Body::from(
        json!({"model":"gpt-test","input":"hello","stream":true,"max_output_tokens":OUTPUT,
            "store":false})
        .to_string(),
    );
    let response = f.broker.clone().router().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let class = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|body| Some(body["error"]["class"].as_str()?.to_owned()));
    (status, class)
}

/// Waits until every finished call was charged.
async fn settled(ledger: &Mutex<Ledger>) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !ledger.lock().unwrap().holds.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("every call was charged");
}

/// 50 calls at once, and credit for the holds of 20: about 1.10 dollars. The others are
/// refused for now (429), as credit that is held, never as no credit (402): it is not used up.
/// It never falls below zero, the next call runs, and only a balance too small for one call
/// with nothing running is no credit. The same with an account site that sends no code.
#[tokio::test]
async fn credit_held_by_running_calls_is_never_called_used_up() {
    for codes in [true, false] {
        let outbox = tempfile::tempdir().unwrap();
        let ledger = Arc::new(Mutex::new(Ledger {
            balance: 20 * HOLD,
            holds: HashMap::new(),
            lowest: i64::MAX,
            codes,
        }));
        let (f, _billing) = hosted(&ledger, outbox.path()).await;
        let mut ended = BTreeMap::new();
        for (status, class) in join_all((0..50).map(|_| call(&f))).await {
            let held = (status == StatusCode::TOO_MANY_REQUESTS).then_some("credit_held");
            assert_eq!(class.as_deref(), held, "codes: {codes}");
            *ended.entry(status.as_u16()).or_insert(0) += 1;
        }
        assert_eq!(
            ended,
            BTreeMap::from([(200, 20), (429, 30)]),
            "codes: {codes}"
        );
        settled(&ledger).await;
        let left = 20 * (HOLD - USED.0 - USED.1);
        assert_eq!(ledger.lock().unwrap().balance, left);
        assert_eq!(call(&f).await.0, StatusCode::OK, "codes: {codes}");
        settled(&ledger).await;
        assert!(ledger.lock().unwrap().lowest > 0);

        ledger.lock().unwrap().balance = HOLD - 1;
        let refused = (StatusCode::PAYMENT_REQUIRED, Some("billing".to_owned()));
        assert_eq!(call(&f).await, refused, "codes: {codes}");
    }
}
