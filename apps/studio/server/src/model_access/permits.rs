use super::*;
use crate::intelligence::{ExecutionContext, budgets};
use chrono::{DateTime, Duration, Utc};
use coding::BudgetClass;
use sqlx::{PgConnection, Row, postgres::PgRow};

#[cfg(test)]
pub(super) async fn reserve(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
) -> AppResult<Value> {
    reserve_scoped(state, cfg, args, None).await
}

pub(super) async fn reserve_scoped(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    pre_scoped: Option<(&AppState, &ExecutionContext)>,
) -> AppResult<Value> {
    if args["hostedBroker"] != true {
        return Err(denied("reserve: not a hosted broker call"));
    }
    reserve_owned(state, cfg, args, None, None, false, pre_scoped).await
}

/// Keep the installation model inside both the active window and the current policy.
pub(super) async fn platform_policy(
    conn: &mut PgConnection,
    cfg: &config::Config,
    org: Uuid,
    conversation: Uuid,
    connection: &PgRow,
) -> AppResult<Value> {
    let (budget, input, output, calls, deadline) = {
        let row = interactive_window(&mut *conn, cfg, org, conversation, "FOR SHARE").await?;
        (
            row.get::<Uuid, _>("id"),
            row.get::<i64, _>("max_input_bytes"),
            row.get::<i64, _>("max_output_bytes"),
            row.get::<i32, _>("max_calls"),
            row.get::<DateTime<Utc>, _>("deadline"),
        )
    };
    // Admission is charged to the current aggregate window; its end does not bound the
    // call (see `call_deadline`).
    aggregate(&mut *conn, cfg, org).await?;
    if deadline <= Utc::now() {
        return Err(AppError::Forbidden);
    }
    Ok(json!({"kind":"bounded_calls","budgetId":budget,
        "connectionId":connection.get::<Uuid,_>("id"),"connectionRevision":connection.get::<i64,_>("revision"),
        "maxModelCalls":calls,"maxInputBytes":input.min(cfg.policy.max_input_bytes).min(MAX_CALL_INPUT_BYTES),
        "maxOutputBytes":output.min(cfg.policy.max_output_bytes),"maxTokens":cfg.policy.max_output_tokens,
        "deadlineUnixMs":deadline.timestamp_millis()}))
}

/// Only the installation's brokered model paths admit hosted coding.
pub(super) async fn reserve_platform_scoped(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    pre_scoped: Option<(&AppState, &ExecutionContext)>,
) -> AppResult<Value> {
    if args["hostedBroker"] != true {
        return Err(denied("reserve: not a hosted broker call"));
    }
    reserve_owned(
        state,
        cfg,
        args,
        None,
        None,
        coding::switched_on(),
        pre_scoped,
    )
    .await
}

#[cfg(test)]
pub(super) async fn reserve_native(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    deadline: DateTime<Utc>,
) -> AppResult<Value> {
    reserve_native_scoped(state, cfg, args, deadline, None).await
}

pub(super) async fn reserve_native_scoped(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    deadline: DateTime<Utc>,
    pre_scoped: Option<(&AppState, &ExecutionContext)>,
) -> AppResult<Value> {
    reserve_owned(state, cfg, args, Some(deadline), None, false, pre_scoped).await
}

#[cfg(test)]
pub(crate) async fn reserve_selected(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    selection: &crate::provider_models::Selection,
) -> AppResult<Value> {
    reserve_selected_scoped(state, cfg, args, selection, None).await
}

pub(crate) async fn reserve_selected_scoped(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    selection: &crate::provider_models::Selection,
    pre_scoped: Option<(&AppState, &ExecutionContext)>,
) -> AppResult<Value> {
    // A selected Vertex model is the hosted Vertex path; any other provider is not.
    let coding = selection.wire_provider() == vertex::PROVIDER && coding::switched_on();
    if !coding && BudgetClass::of(args)? == BudgetClass::Coding {
        return Err(denied(
            "reserve: coding class needs the installation’s brokered model",
        ));
    }
    if args["hostedBroker"] != true {
        return Err(denied("reserve_selected: not a hosted broker call"));
    }
    if cfg.tenant != crate::provider_models::budgets::hosted_config()?.tenant {
        return Err(denied("reserve_selected: tenant mismatch"));
    }
    if args["provider"] != selection.wire_provider() || args["modelId"] != selection.model_id {
        return Err(denied("reserve_selected: model differs from selection"));
    }
    reserve_owned(state, cfg, args, None, Some(selection), coding, pre_scoped).await
}

/// A reservation, logged with its step timings when it takes [`SLOW_CLAIM`] or longer: it
/// holds the windows a claim may need, so a slow one says which step held them.
async fn reserve_owned(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    native_deadline: Option<DateTime<Utc>>,
    selection: Option<&crate::provider_models::Selection>,
    coding_path: bool,
    pre_scoped: Option<(&AppState, &ExecutionContext)>,
) -> AppResult<Value> {
    let step = Step::new("read the request");
    let started = std::time::Instant::now();
    let reserved = admission_pool::when_unlocked(|| {
        reserve_steps(
            state,
            cfg,
            args,
            native_deadline,
            selection,
            coding_path,
            pre_scoped,
            &step,
        )
    })
    .await;
    if started.elapsed() >= SLOW_CLAIM {
        tracing::warn!(
            timings = step.timings(),
            reserved = reserved.is_ok(),
            "hosted model reservation was slow"
        );
    }
    reserved
}

async fn reserve_steps(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    native_deadline: Option<DateTime<Utc>>,
    selection: Option<&crate::provider_models::Selection>,
    coding_path: bool,
    pre_scoped: Option<(&AppState, &ExecutionContext)>,
    step: &Step,
) -> AppResult<Value> {
    let request_hash = text(args, "requestHash", 64)?;
    if request_hash.len() != 64 || !request_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Forbidden);
    }
    let provider = text(args, "provider", 128)?;
    if selection.is_none() && provider != platform::ROUTER {
        route(provider)?;
    }
    let model = text(args, "modelId", 256)?;
    let call = id(args, "callId")?;
    // A call reserves its own input bytes. The claim may top the reservation up to the
    // broker's measured wire bytes (see `claim`). A request above the per-call ceiling could
    // never be claimed, so it is refused here, with the sentence for the person: only a
    // smaller request helps. An empty request is no call the agent makes, so it stays 403.
    let input_bytes = number(args, "inputBytes")?;
    if input_bytes == 0 {
        return Err(denied("reserve: empty request"));
    }
    if input_bytes > MAX_CALL_INPUT_BYTES {
        return Err(too_large("reserve: request above the per-call input limit"));
    }
    let class = BudgetClass::of(args)?;
    if class == BudgetClass::Coding && !coding_path {
        return Err(denied(
            "reserve: coding class needs the installation’s brokered model",
        ));
    }
    let session = text(&args["scope"], "sessionId", 256)?;
    step.at("check the call's scope");
    let owned_scope;
    let (scoped, context) = if let Some((s, c)) = pre_scoped {
        (s, c)
    } else {
        owned_scope = budgets::scoped(state, &args["scope"]).await?;
        (&owned_scope.0, &owned_scope.1)
    };
    step.at("check the caller's authorization and the connection");
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    let participant = crate::integrations::conversations::readers::model_participant(
        scoped,
        context.actor_id,
        context.organization_id,
        conversation,
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    admission_pool::bound_waits(&mut tx).await?;
    crate::integrations::conversations::readers::may_use_models(
        scoped,
        &mut tx,
        context.actor_id,
        context.organization_id,
        conversation,
        participant,
    )
    .await?;
    if class == BudgetClass::Coding {
        coding::admit_delivery(
            &mut tx,
            context.organization_id,
            context.conversation_id.ok_or(AppError::Forbidden)?,
        )
        .await?;
    }
    let (connection_id, provider_connection_id, revision) = if let Some(selection) = selection {
        crate::provider_models::authorize_selected(&mut tx, context, selection).await?;
        (
            None,
            Some(selection.connection_id),
            selection.connection_revision,
        )
    } else {
        // Only the operator's packaged hosted model starts selected; other platform
        // providers stay an administrator's choice.
        if provider == vertex::PROVIDER {
            connections::ensure_platform(
                &mut tx,
                &cfg.tenant,
                provider,
                None,
                context.organization_id,
            )
            .await?;
        }
        let connection=sqlx::query("SELECT * FROM model_connections WHERE org_id=$1 AND tenant_id=$2 AND provider=$3 AND state='active' AND is_default FOR SHARE").bind(context.organization_id).bind(&cfg.tenant).bind(provider).fetch_optional(&mut *tx).await?.ok_or_else(|| no_hosted_connection(provider))?;
        if provider == platform::ROUTER
            && (connection.get::<String, _>("ownership") != "platform"
                || connection.get::<Uuid, _>("id")
                    != connections::platform_connection_id(
                        &cfg.tenant,
                        context.organization_id,
                        provider,
                    )
                || connection.get::<Option<Value>, _>("provider_binding")
                    != Some(json!({"kind":"openrouter","model_id":model})))
        {
            return Err(AppError::Forbidden);
        }
        connections::authorized(scoped, &mut tx, &connection).await?;
        (
            Some(connection.get::<Uuid, _>("id")),
            None,
            connection.get::<i64, _>("revision"),
        )
    };
    let mut held_until: Option<DateTime<Utc>> = None;
    step.at("lock the conversation window");
    let (budget, input, output, window, max_tokens, aggregate) = {
        let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
        let row = class_window(
            &mut tx,
            cfg,
            context.organization_id,
            conversation,
            "FOR UPDATE",
            class,
        )
        .await?;
        let budget: Uuid = row.get("id");
        // Window, then aggregate, then permit rows, as in `claim`. Both locks are held before
        // the replacement reads the clock, so no wait after it shortens a permit's claim time.
        step.at("lock the instance window");
        let aggregate = aggregate(&mut tx, cfg, context.organization_id).await?;
        step.at("count the windows and record the permit");
        if native_deadline.is_none() {
            // A retry of the same request from the same session (the agent's wait-out sends
            // the same request hash with a new call id) replaces that session's unclaimed
            // reservation for it and inherits its expiry, so a replacement never extends the
            // hold on that request's bytes. A reservation with `CLAIM_FLOOR_SECONDS` or less
            // left, read on the database's clock now that every lock is held, is not
            // replaced: it keeps counting its call but holds no more bytes, and the new one
            // starts a fresh lifetime. So every permit can be claimed for at least
            // `CLAIM_FLOOR_SECONDS`, a caller holding a request pays one call per unclaimed
            // lifetime, and nothing is held twice. An unclaimed permit never had a lease, so
            // it was never sent; a claimed one is never touched. The conversation lock held
            // here also serializes this against a claim of that permit. Two identical
            // requests running at once in one session would look like a retry: the first
            // would lose its unclaimed reservation and its claim would be refused. No caller
            // does that today (Adam and the agent make a session's model calls one after
            // another).
            // The window is the class's own, so a retry replaces only a permit of its class.
            let same_request = "interactive_budget_id=$1 AND tenant_id=$2 AND org_id=$3 AND actor_id=$4 AND conversation_id=$5 AND session_id=$6 AND scope=$7 AND provider=$8 AND model_id=$9 AND request_hash=$10 AND NOT native_call AND lease_id IS NULL AND completion IS NULL";
            held_until = sqlx::query_scalar(&format!("WITH clock AS (SELECT clock_timestamp()+make_interval(secs=>{CLAIM_FLOOR_SECONDS}) AS floor), retired AS (UPDATE model_call_permits SET permit_expires_at=now() FROM clock WHERE {same_request} AND permit_expires_at>now() AND permit_expires_at<=clock.floor), replaced AS (DELETE FROM model_call_permits USING clock WHERE {same_request} AND permit_expires_at>clock.floor RETURNING permit_expires_at) SELECT max(permit_expires_at) FROM replaced"))
                .bind(budget).bind(&cfg.tenant).bind(context.organization_id).bind(context.actor_id)
                .bind(conversation).bind(session).bind(&args["scope"]).bind(provider).bind(model)
                .bind(request_hash).fetch_one(&mut *tx).await?;
        }
        // A request that can never fit is refused before any remaining-allowance check, so
        // nobody is told to try again later for a request no window will ever admit.
        for (limit, check) in [
            (
                row.get::<i64, _>("max_input_bytes"),
                "reserve: request above the conversation's input window",
            ),
            (
                aggregate_limits(cfg, &aggregate, class).1,
                "reserve: request above the instance's input window",
            ),
            (
                native_deadline.map_or(i64::MAX, |_| cfg.policy.max_input_bytes),
                "reserve: native request above the policy's input limit",
            ),
            (
                match class {
                    BudgetClass::Coding => cfg.policy.coding_limits().call_input_bytes,
                    BudgetClass::Conversation => i64::MAX,
                },
                "reserve: coding request above the coding input limit",
            ),
        ] {
            if input_bytes > limit {
                return Err(too_large(check));
            }
        }
        let totals = budget_usage(&mut tx, budget, false).await?;
        let input = row
            .get::<i64, _>("max_input_bytes")
            .checked_sub(totals.get("input"))
            .filter(|n| *n > 0)
            .ok_or(ModelRefusal::ConversationModelBudgetUsed)?;
        let output = row
            .get::<i64, _>("max_output_bytes")
            .checked_sub(totals.get("output"))
            .filter(|n| *n > 0)
            .ok_or(ModelRefusal::ConversationModelBudgetUsed)?;
        if totals.get::<i64, _>("calls") >= i64::from(row.get::<i32, _>("max_calls"))
            || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
            || input_bytes > input
        {
            return Err(ModelRefusal::ConversationModelBudgetUsed.into());
        }
        // The interactive window decides admission (checked above); an admitted
        // call is not cut short when the window ends.
        (
            budget,
            input,
            output,
            row.get::<i64, _>("max_output_bytes"),
            row.get::<i64, _>("max_output_tokens"),
            aggregate,
        )
    };
    let (aggregate_calls, aggregate_input, aggregate_output) =
        aggregate_limits(cfg, &aggregate, class);
    let totals = aggregate_usage(&mut tx, aggregate.get("id"), class).await?;
    if totals.get::<i64, _>("calls") >= aggregate_calls {
        return Err(ModelRefusal::InstanceModelBudgetUsed.into());
    }
    let input = input.min(
        aggregate_input
            .checked_sub(totals.get("input"))
            .filter(|n| *n > 0)
            .ok_or(ModelRefusal::InstanceModelBudgetUsed)?,
    );
    let output = output.min(
        aggregate_output
            .checked_sub(totals.get("output"))
            .filter(|n| *n > 0)
            .ok_or(ModelRefusal::InstanceModelBudgetUsed)?,
    );
    // The conversation's own input was checked above, so only the instance's can fall short.
    if input_bytes > input {
        return Err(ModelRefusal::InstanceModelBudgetUsed.into());
    }
    let input = input_bytes;
    let output = output
        .min(16_777_216)
        .min(if native_deadline.is_some() {
            cfg.policy.max_output_bytes
        } else {
            i64::MAX
        })
        .min(match class {
            BudgetClass::Coding => cfg.policy.coding_limits().call_output_bytes,
            BudgetClass::Conversation => i64::MAX,
        });
    let deadline = call_deadline(Utc::now(), native_deadline);
    let requested = number(args, "requestedOutputTokens")?;
    let max_tokens = if requested > 0 {
        max_tokens.min(requested)
    } else {
        max_tokens
    };
    let max_tokens = max_tokens.min(64_000);
    // Both personal and installation OpenRouter calls use this framing.
    let output = reserve_provider_output(provider, output, window, max_tokens);
    let permit = random()?;
    // A native permit is claimed at once and never replaced, so it keeps the 60 s it had.
    let lifetime = if native_deadline.is_some() {
        CLAIM_FLOOR_SECONDS
    } else {
        UNCLAIMED_LIFETIME_SECONDS
    };
    let expires = held_until
        .unwrap_or_else(|| Utc::now() + Duration::seconds(lifetime))
        .min(deadline);
    sqlx::query("INSERT INTO model_call_permits(aggregate_budget_id,call_id,tenant_id,org_id,actor_id,conversation_id,session_id,scope,interactive_budget_id,connection_id,connection_revision,provider,model_id,permit_hash,permit_expires_at,deadline,input_reserved,output_reserved,max_output_tokens,request_hash,native_call,provider_connection_id,class) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23)")
 .bind(aggregate.get::<Uuid,_>("id")).bind(call).bind(&cfg.tenant).bind(context.organization_id).bind(context.actor_id).bind(context.conversation_id).bind(session).bind(&args["scope"]).bind(budget).bind(connection_id).bind(revision).bind(provider).bind(model).bind(hash(&permit)).bind(expires).bind(deadline).bind(input).bind(output).bind(max_tokens).bind(request_hash).bind(native_deadline.is_some()).bind(provider_connection_id).bind(class.as_str()).execute(&mut *tx).await?;
    step.at("commit the permit");
    tx.commit().await?;
    Ok(
        json!({"callId":call,"callPermit":permit,"connectionId":connection_id.or(provider_connection_id),"connectionRevision":revision,"personalConnection":selection.is_some_and(|s| s.personal_connection),"personalModel":selection.is_some_and(|s| s.personal_model),"outputTokens":max_tokens,"outputBytes":output,"policy":{"kind":"bounded_calls","deadlineUnixMs":deadline.timestamp_millis(),"maxInputBytes":input,"maxOutputBytes":output}}),
    )
}
/// A request no call, window or policy here can admit. Retrying it fails the same way; a
/// smaller one can pass, so it is the person's refusal, and the log names the check.
fn too_large(check: &'static str) -> AppError {
    tracing::warn!(check, "hosted model admission refused: request too large");
    ModelRefusal::ModelRequestTooLarge.into()
}
/// The broker's per-call input ceiling (its pilot maximum): no reservation or claim exceeds it.
pub(crate) const MAX_CALL_INPUT_BYTES: i64 = 2_097_152;
/// How long an unclaimed permit holds its reservation: the agent's wait-out, plus the claim
/// floor, plus 5 s.
const UNCLAIMED_LIFETIME_SECONDS: i64 = 110;
/// The least time any permit, first or retry, has for its claim: a replacement inherits the
/// earlier permit's expiry only when more than this is left. The broker contract promises a
/// permit 60 s, which covers a relayed reservation reply (accepted up to 40 s late) and a
/// model request queued in the guest relay. The agent's wait-out starts no attempt more than
/// 45 s after its first, so its last attempt inherits with at least 110 - 45 = 65 s left.
const CLAIM_FLOOR_SECONDS: i64 = 60;
const _: () = assert!(
    CLAIM_FLOOR_SECONDS >= 60
        && UNCLAIMED_LIFETIME_SECONDS - CLAIM_FLOOR_SECONDS
            > system_service_lifecycle::wait::Wait::CALLER
                .budget
                .as_secs() as i64
);
/// Stream framing every reservation covers on top of its tokens.
const FRAMING_BYTES: i64 = 16 * 1024;
/// Observed Vertex streams carry 23-40 bytes per token, plus fixed framing.
const VERTEX_BYTES_PER_TOKEN: i64 = 64;
/// An allowance for OpenRouter's per-event reasoning metadata, not a measured figure.
const OPENROUTER_BYTES_PER_TOKEN: i64 = 1024;
/// The OpenRouter share of a conversation's output window is a third of it. This sizes the
/// share; it does not limit admission, and three calls fit only when each reserves no more
/// than the share.
const CONCURRENT_CALLS: i64 = 3;

fn framed(max_tokens: i64, bytes_per_token: i64) -> i64 {
    FRAMING_BYTES.saturating_add(max_tokens.max(1).saturating_mul(bytes_per_token))
}

/// Output bytes reserved for one call: what its token limit can produce, within what the
/// budgets have left. Reserving everything left let one unsettled call (in flight, or
/// interrupted before completing) starve every concurrent or later call in the
/// conversation of output budget.
pub(crate) fn reserve_output(remaining: i64, max_tokens: i64) -> i64 {
    remaining.min(framed(max_tokens, VERTEX_BYTES_PER_TOKEN))
}

/// Output bytes reserved for a call whose stream framing costs more per token than
/// Vertex's: its framed need, but at most the larger of a third of the conversation's
/// output window (`window`, its `max_output_bytes`) and what `reserve_output` would
/// reserve. Always within what the budgets have left. `⌊window / r⌋` calls of reservation
/// `r` fit at once; that is at least three when the Vertex rule for the call is at most a
/// third of the window, fewer when the Vertex rule is above a third, and one when it
/// reaches the window, as for Vertex itself.
/// The broker stops a stream that outgrows its reservation.
fn reserve_framed_output(
    remaining: i64,
    window: i64,
    max_tokens: i64,
    bytes_per_token: i64,
) -> i64 {
    let share = (window / CONCURRENT_CALLS).max(framed(max_tokens, VERTEX_BYTES_PER_TOKEN));
    remaining.min(framed(max_tokens, bytes_per_token).min(share))
}

/// Bytes reserved per output token. OpenRouter pays for per-event reasoning metadata;
/// every other hosted wire uses the Vertex figure. An unknown name keeps that Vertex
/// figure: `model_call_permits_provider_check` (`schema.sql`) refuses a new permit whose
/// provider is not one of the hosted wires, so this arm is not a saved charge.
fn output_bytes_per_token(provider: &str) -> i64 {
    match provider {
        "openrouter.chat" => OPENROUTER_BYTES_PER_TOKEN,
        "tuara.chat" | "openai.chat" | "openai.responses" | "codex.responses"
        | "anthropic.messages" | "google.vertex.chat" => VERTEX_BYTES_PER_TOKEN,
        other => {
            tracing::warn!(
                provider = other,
                "unknown wire provider; reserving Vertex output bytes"
            );
            VERTEX_BYTES_PER_TOKEN
        }
    }
}

fn reserve_provider_output(provider: &str, remaining: i64, window: i64, max_tokens: i64) -> i64 {
    match provider {
        "openrouter.chat" => reserve_framed_output(
            remaining,
            window,
            max_tokens,
            output_bytes_per_token(provider),
        ),
        "tuara.chat" | "openai.chat" | "openai.responses" | "codex.responses"
        | "anthropic.messages" | "google.vertex.chat" => reserve_output(remaining, max_tokens),
        other => {
            tracing::warn!(
                provider = other,
                "unknown wire provider; reserving Vertex output bytes"
            );
            reserve_output(remaining, max_tokens)
        }
    }
}

/// How long an admitted model call may run.
///
/// Budget windows (a conversation's interactive window, the organization's aggregate
/// accounting window) decide whether a call is admitted and which window it is charged
/// to; they never shorten a call already admitted. Otherwise a call made near the end
/// of an hour-aligned aggregate window received a deadline of a few seconds and was
/// aborted mid-response.
fn call_deadline(now: DateTime<Utc>, native_deadline: Option<DateTime<Utc>>) -> DateTime<Utc> {
    native_deadline.unwrap_or(now + Duration::minutes(30))
}

/// The conversation's current interactive budget window. Windows are immutable rows: when
/// the latest has ended, the next call opens a new one, so long-lived conversations
/// (delivery threads run for hours) keep a bounded rate instead of losing model access
/// after their first window. A per-conversation lock opens at most one window at a time.
pub(crate) async fn interactive_window(
    conn: &mut PgConnection,
    cfg: &config::Config,
    org: Uuid,
    conversation: Uuid,
    lock: &'static str,
) -> AppResult<PgRow> {
    class_window(
        conn,
        cfg,
        org,
        conversation,
        lock,
        BudgetClass::Conversation,
    )
    .await
}

/// The conversation's current window of one budget class. A coding window is a separate
/// row with the coding limits: its own calls, output tokens and length, and bytes scaled
/// from the per-call limits (`config::CodingLimits::window_bytes`).
async fn class_window(
    conn: &mut PgConnection,
    cfg: &config::Config,
    org: Uuid,
    conversation: Uuid,
    lock: &'static str,
    class: BudgetClass,
) -> AppResult<PgRow> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text,413920577))")
        .bind(conversation)
        .execute(&mut *conn)
        .await?;
    let latest = format!(
        "SELECT * FROM model_interactive_budgets WHERE org_id=$1 AND conversation_id=$2 AND class=$3 AND deadline>now() ORDER BY deadline DESC LIMIT 1 {lock}"
    );
    if let Some(row) = sqlx::query(&latest)
        .bind(org)
        .bind(conversation)
        .bind(class.as_str())
        .fetch_optional(&mut *conn)
        .await?
    {
        return Ok(row);
    }
    let p = &cfg.policy;
    let (calls, input, output, tokens, seconds) = match class {
        BudgetClass::Conversation => (
            p.max_calls,
            p.max_input_bytes,
            p.max_output_bytes,
            p.max_output_tokens,
            p.duration_seconds,
        ),
        BudgetClass::Coding => {
            let coding = p.coding_limits();
            let (input, output) = coding.window_bytes();
            (
                coding.max_calls,
                input,
                output,
                coding.max_output_tokens,
                coding.duration_seconds,
            )
        }
    };
    let insert = "INSERT INTO model_interactive_budgets(id,org_id,conversation_id,max_calls,max_input_bytes,max_output_bytes,max_output_tokens,deadline,class) VALUES($1,$2,$3,$4,$5,$6,$7,now()+make_interval(secs=>$8),$9) RETURNING *";
    let row = sqlx::query(insert)
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(conversation)
        .bind(calls)
        .bind(input)
        .bind(output)
        .bind(tokens)
        .bind(seconds as f64)
        .bind(class.as_str())
        .fetch_one(&mut *conn)
        .await?;
    Ok(row)
}

pub(crate) async fn aggregate(
    conn: &mut PgConnection,
    cfg: &config::Config,
    org: Uuid,
) -> AppResult<PgRow> {
    // Organization lock serializes across window/config changes; an overlapping
    // existing window remains authoritative instead of being reset by a new policy.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,713502332))")
        .bind(&cfg.tenant)
        .execute(&mut *conn)
        .await?;
    let existing=sqlx::query("SELECT * FROM model_aggregate_budgets WHERE tenant_id=$1 AND deadline>now() ORDER BY window_start LIMIT 1 FOR UPDATE").bind(&cfg.tenant).fetch_optional(&mut *conn).await?;
    if let Some(row) = existing {
        return Ok(row);
    }
    let seconds = cfg.policy.aggregate.window_seconds;
    let start =
        chrono::DateTime::from_timestamp(Utc::now().timestamp().div_euclid(seconds) * seconds, 0)
            .ok_or(AppError::Forbidden)?;
    let end = start + Duration::seconds(seconds);
    sqlx::query("INSERT INTO model_aggregate_budgets(id,org_id,window_start,deadline,max_calls,max_input_bytes,max_output_bytes,tenant_id,coding_max_calls) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(tenant_id,window_start) DO NOTHING").bind(Uuid::new_v4()).bind(org).bind(start).bind(end).bind(cfg.policy.aggregate.max_calls).bind(cfg.policy.aggregate.max_input_bytes).bind(cfg.policy.aggregate.max_output_bytes).bind(&cfg.tenant).bind(cfg.policy.coding_limits().aggregate_max_calls).execute(&mut *conn).await?;
    Ok(sqlx::query(
        "SELECT * FROM model_aggregate_budgets WHERE tenant_id=$1 AND window_start=$2 FOR UPDATE",
    )
    .bind(&cfg.tenant)
    .bind(start)
    .fetch_one(&mut *conn)
    .await?)
}
/// Budget usage: calls, plus bytes a call actually used or can still use. A reservation
/// counts only while its call can still run (an unclaimed permit until it expires, a claimed
/// call until its deadline); after that only measured usage counts, so an interrupted call
/// does not hold the budget indefinitely. A settled call counts its measured output: a
/// `completed` receipt, or a brokered call's `failed` one, charges its output bytes.
/// `unknown` and `cancelled` keep the whole reservation until the deadline; after it, a
/// brokered call's receipt charges the output bytes the broker measured. A native call's
/// `failed` receipt keeps the whole reservation until the deadline and nothing after it,
/// as before a brokered call's receipt charged the bytes the broker measured: on the native
/// path the agent reports its own usage, and a native receipt is
/// `failed` when that report breaks a limit (`vertex::budgets::settle`), whatever byte
/// count it names.
const USAGE: &str = "count(*) AS calls,\
coalesce(sum(CASE WHEN wire_input_bytes IS NOT NULL THEN wire_input_bytes WHEN claimed_at IS NULL AND permit_expires_at<=now() THEN 0 ELSE input_reserved END),0)::bigint AS input,\
coalesce(sum(CASE WHEN completion->>'outcome'='completed' OR (NOT native_call AND completion->>'outcome'='failed') THEN (completion->>'output_bytes')::bigint WHEN claimed_at IS NULL AND permit_expires_at<=now() THEN 0 WHEN deadline<=now() AND NOT native_call AND completion IS NOT NULL THEN (completion->>'output_bytes')::bigint WHEN deadline<=now() THEN 0 ELSE output_reserved END),0)::bigint AS output";
/// A brokered call's `failed` receipt with no output byte counts nothing at all: no call,
/// no input, no output. The broker sends one only when no provider body byte crossed it:
/// nothing left the broker, or the provider answered with an error status. Counting the
/// second case as nothing assumes a provider does not bill a request it answered with an
/// error status. A native call's receipt never counts as nothing: its agent could report
/// zero bytes for an answered call.
const FREE_FAILURE: &str = "coalesce(NOT native_call AND completion->>'outcome'='failed' AND (completion->>'output_bytes')::bigint=0,false)";

/// The one count of a window, for every caller: hosted and direct calls charge the same
/// admission window, and the direct-provider admission reads its windows here too. An
/// aggregate window's count here is its conversation calls; [`aggregate_usage`] counts
/// either class.
pub(crate) async fn budget_usage(
    conn: &mut PgConnection,
    budget: Uuid,
    aggregate: bool,
) -> AppResult<PgRow> {
    if aggregate {
        return aggregate_usage(conn, budget, BudgetClass::Conversation).await;
    }
    usage(conn, budget, None).await
}

/// One class's count of an aggregate window. Direct provider calls are conversation calls.
async fn aggregate_usage(
    conn: &mut PgConnection,
    aggregate: Uuid,
    class: BudgetClass,
) -> AppResult<PgRow> {
    usage(conn, aggregate, Some(class)).await
}

/// An interactive window's count (`class` None: the window is one class's own), or one
/// class's count of an aggregate window.
async fn usage(
    conn: &mut PgConnection,
    budget: Uuid,
    class: Option<BudgetClass>,
) -> AppResult<PgRow> {
    let (permit_column, provider_column) = if class.is_some() {
        ("aggregate_budget_id", "aggregate_budget_id")
    } else {
        ("interactive_budget_id", "budget_id")
    };
    let (permit_class, provider_class) = match class {
        None => ("", ""),
        Some(BudgetClass::Conversation) => (" AND class='conversation'", ""),
        Some(BudgetClass::Coding) => (" AND class='coding'", " AND false"),
    };
    let query = format!(
        "SELECT sum(calls)::bigint AS calls,sum(input)::bigint AS input,sum(output)::bigint AS output FROM \
         (SELECT {USAGE} FROM model_call_permits WHERE {permit_column}=$1{permit_class} AND NOT {FREE_FAILURE} UNION ALL \
         SELECT count(*)::bigint,coalesce(sum(input_bytes),0)::bigint,\
         coalesce(sum(coalesce((receipt->>'outputBytes')::bigint,output_reserved)),0)::bigint \
         FROM provider_model_calls WHERE {provider_column}=$1{provider_class}) totals"
    );
    Ok(sqlx::query(&query).bind(budget).fetch_one(conn).await?)
}

/// One class's limits in an aggregate window: (calls, input bytes, output bytes). The
/// coding call limit is the window's own, fixed when it opened; a window opened before
/// Studio recorded one uses the current policy's. Coding bytes scale from the per-call
/// limits (`config::CodingLimits::aggregate_bytes`).
fn aggregate_limits(
    cfg: &config::Config,
    aggregate: &PgRow,
    class: BudgetClass,
) -> (i64, i64, i64) {
    match class {
        BudgetClass::Conversation => (
            aggregate.get("max_calls"),
            aggregate.get("max_input_bytes"),
            aggregate.get("max_output_bytes"),
        ),
        BudgetClass::Coding => {
            let coding = cfg.policy.coding_limits();
            let calls = aggregate
                .get::<Option<i64>, _>("coding_max_calls")
                .unwrap_or(coding.aggregate_max_calls);
            let (input, output) = coding.aggregate_bytes(calls);
            (calls, input, output)
        }
    }
}

async fn context(state: &AppState, row: &PgRow) -> AppResult<(AppState, ExecutionContext)> {
    budgets::scoped(state, &row.get::<Value, _>("scope")).await
}
/// Whether `context`'s caller takes part in its shared Chief conversation; ask before
/// opening the transaction [`authorized`] runs in.
async fn participant(state: &AppState, context: &ExecutionContext) -> AppResult<bool> {
    crate::integrations::conversations::readers::model_participant(
        state,
        context.actor_id,
        context.organization_id,
        context.conversation_id.ok_or(AppError::Forbidden)?,
    )
    .await
}
async fn authorized(
    state: &AppState,
    context: &ExecutionContext,
    conn: &mut PgConnection,
    row: &PgRow,
    participant: bool,
) -> AppResult<()> {
    crate::integrations::conversations::readers::may_use_models(
        state,
        conn,
        context.actor_id,
        context.organization_id,
        context.conversation_id.ok_or(AppError::Forbidden)?,
        participant,
    )
    .await?;
    if row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || row.get::<Option<Value>, _>("completion").is_some()
    {
        return Err(AppError::Forbidden);
    }
    if row
        .get::<Option<Uuid>, _>("provider_connection_id")
        .is_some()
    {
        crate::provider_models::authorize_call(conn, context, row).await?;
    } else {
        connections::valid(state, conn, row).await?;
    }
    Ok(())
}
fn binding(cfg: &config::Config, row: &PgRow, args: &Value) -> AppResult<()> {
    if text(args, "tenant_id", 128)? != cfg.tenant
        || row.get::<String, _>("tenant_id") != cfg.tenant
        || row.get::<Option<Uuid>, _>("lease_id") != Some(id(args, "lease_id")?)
        || connection_id(row)? != id(args, "connection_id")?
        || row.get::<i64, _>("connection_revision") != number(args, "connection_revision")?
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
fn connection_id(row: &PgRow) -> AppResult<Uuid> {
    row.get::<Option<Uuid>, _>("connection_id")
        .or(row.get::<Option<Uuid>, _>("provider_connection_id"))
        .ok_or(AppError::Forbidden)
}
fn projection(row: &PgRow, lease: Uuid) -> Value {
    json!({"tenant_id":row.get::<String,_>("tenant_id"),"call_id":row.get::<Uuid,_>("call_id"),"lease_id":lease,"organization_id":row.get::<Uuid,_>("org_id"),"actor_id":row.get::<Uuid,_>("actor_id"),"conversation_id":row.get::<Uuid,_>("conversation_id"),"session_id":row.get::<String,_>("session_id"),"invocation_id":null,"provider":row.get::<String,_>("provider"),"model_id":row.get::<String,_>("model_id"),"connection_id":connection_id(row).ok(),"connection_revision":row.get::<i64,_>("connection_revision"),"budget_kind":"bounded_calls","deadline_unix_ms":row.get::<DateTime<Utc>,_>("deadline").timestamp_millis(),"max_input_bytes":row.get::<i64,_>("input_reserved"),"max_output_bytes":row.get::<i64,_>("output_reserved"),"max_output_tokens":row.get::<i64,_>("max_output_tokens")})
}

/// How long Studio works on a claim before it answers 503. The broker waits 5 s for the
/// reply and then refuses the call with its own 403, a refusal the agent does not wait out.
/// A 503 the agent waits out with a fresh reservation.
/// So a claim that cannot finish in time (its credential export, or a budget row another
/// call's reservation holds) gives up before the broker does, and takes no lease.
const CLAIM_SECONDS: u64 = 4;
/// A claim of a permit with less than this left locks the budget windows, as a top-up does.
const UNLOCKED_CLAIM_MARGIN_SECONDS: i64 = 10;
const _: () = assert!(CLAIM_SECONDS < 5);

/// What a claim is doing, and how long each step took, for the one line Studio logs when it
/// refuses the claim, gives it up, or finishes slowly: the broker answers either with its own
/// status, and this server's request log says nothing for a 4xx.
struct Step(std::sync::Mutex<Steps>);
struct Steps {
    current: &'static str,
    started: std::time::Instant,
    /// Each finished step and its milliseconds, in order.
    done: Vec<(&'static str, u128)>,
}
impl Step {
    fn new(first: &'static str) -> Self {
        Self(std::sync::Mutex::new(Steps {
            current: first,
            started: std::time::Instant::now(),
            done: Vec::new(),
        }))
    }
    fn steps(&self) -> std::sync::MutexGuard<'_, Steps> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn at(&self, step: &'static str) {
        let mut steps = self.steps();
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(steps.started).as_millis();
        let finished = steps.current;
        steps.done.push((finished, elapsed));
        steps.current = step;
        steps.started = now;
    }
    fn get(&self) -> &'static str {
        self.steps().current
    }
    /// Every step so far with its milliseconds, the current one last and still running:
    /// `find the permit=12ms, ...`.
    fn timings(&self) -> String {
        let steps = self.steps();
        let running = (steps.current, steps.started.elapsed().as_millis());
        steps
            .done
            .iter()
            .chain(std::iter::once(&running))
            .map(|(step, ms)| format!("{step}={ms}ms"))
            .collect::<Vec<_>>()
            .join(", ")
    }
    /// A refusal of this claim for `check`.
    fn refused(&self, check: &'static str) -> AppError {
        self.at(check);
        AppError::Forbidden
    }
}
/// A claim that takes longer than this is logged with its step timings even when it succeeds.
const SLOW_CLAIM: std::time::Duration = std::time::Duration::from_secs(1);

/// The broker's claim of a permit, within [`CLAIM_SECONDS`].
pub(super) async fn claim(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
) -> AppResult<Value> {
    let limit = std::time::Duration::from_secs(CLAIM_SECONDS);
    claim_within(state, cfg, args, Some(limit)).await
}

/// A native call's claim of the permit its own reservation just made, in that reservation's
/// request. No broker waits for it, so it has no time limit.
pub(super) async fn claim_native(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
) -> AppResult<Value> {
    claim_within(state, cfg, args, None).await
}

async fn claim_within(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    limit: Option<std::time::Duration>,
) -> AppResult<Value> {
    let step = Step::new("read the claim");
    let started = std::time::Instant::now();
    let taken = match limit {
        Some(limit) => tokio::time::timeout(limit, take(state, cfg, args, &step)).await,
        None => Ok(take(state, cfg, args, &step).await),
    };
    let error = match taken {
        // Only a claim that finished in time commits. One that ran out of time is dropped
        // before this, so its transaction rolls back and the permit stays unclaimed: no
        // lease is ever committed behind a 503.
        Ok(Ok((tx, lease))) => {
            step.at("commit the lease");
            tx.commit().await?;
            if started.elapsed() >= SLOW_CLAIM {
                tracing::warn!(timings = step.timings(), "hosted model claim was slow");
            }
            return Ok(lease);
        }
        Ok(Err(error)) => error,
        Err(_) => {
            tracing::warn!(
                step = step.get(),
                timings = step.timings(),
                seconds = CLAIM_SECONDS,
                "hosted model claim not taken in time"
            );
            return Err(AppError::Unavailable(
                "Studio could not admit the model call in time. Try again in a few minutes.".into(),
            ));
        }
    };
    // Every failed claim says where it stopped and how long each step took: a 503 the agent
    // waits out, a 500, or a refusal the caller reads only as the broker's 403.
    if matches!(
        error,
        AppError::Unavailable(_) | AppError::Database(_) | AppError::Internal(_)
    ) {
        tracing::warn!(step = step.get(), timings = step.timings(), %error, "hosted model claim gave up");
    } else {
        tracing::warn!(step = step.get(), timings = step.timings(), %error, "hosted model claim refused");
    }
    Err(error)
}

/// Everything of a claim before its commit: the open transaction that holds the lease, and
/// the lease as the broker reads it.
async fn take(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    step: &Step,
) -> AppResult<(sqlx::Transaction<'static, sqlx::Postgres>, Value)> {
    if text(args, "tenant_id", 128)? != cfg.tenant {
        return Err(step.refused("tenant differs from this installation's"));
    }
    let token = text(args, "permit", 43)?;
    let bytes = number(args, "input_bytes")?;
    if token.len() != 43 {
        return Err(step.refused("permit is not a permit"));
    }
    step.at("find the permit");
    let row = sqlx::query("SELECT * FROM model_call_permits WHERE permit_hash=$1 AND tenant_id=$2")
        .bind(hash(token))
        .bind(&cfg.tenant)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| step.refused("no such permit: never reserved, or replaced by a retry"))?;
    validate_claim(&row, args).map_err(|check| step.refused(check))?;
    // The call's scope is resolved once, and the credential export and the transaction
    // below both check against it.
    step.at("check the call's scope");
    let (scoped, context) = context(state, &row).await?;
    // Resolve before claiming and outside database locks. A failed or slow export
    // leaves the permit unconsumed; concurrent claimants still race on one lease.
    step.at("export the provider credential, with its connection checks");
    let credential = if row
        .get::<Option<Uuid>, _>("provider_connection_id")
        .is_some()
    {
        Some(crate::provider_models::credentials::for_call(state, &context, &row).await?)
    } else {
        None
    };
    let participant = participant(&scoped, &context).await?;
    step.at("open the claim's transaction");
    let mut tx = state.pool.begin().await?;
    step.at("check the caller's authorization and the connection");
    authorized(&scoped, &context, &mut tx, &row, participant).await?;
    let budget = row.get::<Option<Uuid>, _>("interactive_budget_id");
    let aggregate = row.get::<Uuid, _>("aggregate_budget_id");
    // The windows' counts change only when the claim takes more than its reservation, or
    // when it claims a permit that is about to expire (an expired unclaimed permit counts
    // nothing, a claimed one counts its bytes). Only then does the claim lock the windows.
    // Otherwise it locks just its own permit: the instance's aggregate window is one row
    // that every reservation locks, and a claim queued behind them gave up (Foundry,
    // 2026-11-25). A reservation also locks the permits it replaces after the windows, so
    // this order cannot deadlock with it.
    let counts_change = bytes > row.get::<i64, _>("input_reserved")
        || row.get::<DateTime<Utc>, _>("permit_expires_at")
            <= Utc::now() + Duration::seconds(UNLOCKED_CLAIM_MARGIN_SECONDS);
    if counts_change {
        // Lock order: organization authorization, interactive budget, aggregate, call, as in
        // `reserve_owned`.
        step.at("lock the budget windows");
        if let Some(b) = budget {
            sqlx::query("SELECT id FROM model_interactive_budgets WHERE id=$1 FOR UPDATE")
                .bind(b)
                .fetch_one(&mut *tx)
                .await?;
        }
        sqlx::query("SELECT id FROM model_aggregate_budgets WHERE id=$1 FOR UPDATE")
            .bind(aggregate)
            .fetch_one(&mut *tx)
            .await?;
    }
    step.at("lock the permit");
    // Only the permit the token names: a retry of the same request may have replaced it
    // since it was read, and a later reservation may reuse its call id.
    let row = sqlx::query(
        "SELECT * FROM model_call_permits WHERE call_id=$1 AND permit_hash=$2 FOR UPDATE",
    )
    .bind(row.get::<Uuid, _>("call_id"))
    .bind(hash(token))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| step.refused("permit replaced by a retry while the claim ran"))?;
    validate_claim(&row, args).map_err(|check| step.refused(check))?;
    let reserved = row.get::<i64, _>("input_reserved");
    if bytes > reserved && !counts_change {
        // Not reached: only a claim changes a permit's reservation, and a claimed permit is
        // refused above. Refused rather than topped up without the window locks.
        return Err(step.refused("reservation changed while the claim ran"));
    }
    if bytes > reserved {
        // A native call claims its own reservation size; only a hosted call is topped up.
        let (Some(budget), false) = (budget, row.get::<bool, _>("native_call")) else {
            return Err(step.refused("wire body above the reservation"));
        };
        let class = match row.get::<String, _>("class").as_str() {
            "coding" => BudgetClass::Coding,
            _ => BudgetClass::Conversation,
        };
        top_up(
            &mut tx,
            cfg,
            (budget, aggregate, class),
            bytes,
            bytes - reserved,
            step,
        )
        .await?;
    }
    step.at("take the lease");
    let wire = text(args, "wire_sha256", 64)?;
    let lease = Uuid::new_v4();
    let row = sqlx::query("UPDATE model_call_permits SET lease_id=$2,wire_sha256=$3,wire_input_bytes=$4,input_reserved=GREATEST(input_reserved,$4),claimed_at=now() WHERE call_id=$1 RETURNING *").bind(row.get::<Uuid,_>("call_id")).bind(lease).bind(wire).bind(bytes).fetch_one(&mut *tx).await?;
    let mut projection = projection(&row, lease);
    // Only a broker that advertises this expansion receives the optional field.
    // Older brokers reject unknown lease fields.
    if args["web_search_capable"] == true {
        projection["web_search"] = json!(crate::web_research::builtin_enabled_on(&mut *tx).await?);
    }
    if let Some(id) = row.get::<Option<Uuid>, _>("provider_connection_id") {
        let connection =
            sqlx::query("SELECT library_id,public_config FROM provider_connections WHERE id=$1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if connection.get::<String, _>("library_id") == "openai-compatible" {
            if args["endpoint_capable"] != true {
                return Err(step.refused("broker does not support the selected endpoint"));
            }
            let config: Value = connection.get("public_config");
            projection["provider_endpoint"] = config["endpoint"].clone();
        }
    }
    if let Some(credential) = credential {
        projection["provider_credential"] = json!(credential.as_str());
    }
    Ok((tx, projection))
}
/// A call reserves its abstract request size; the broker measures the provider wire body,
/// which adds provider defaults and can be larger. The claim takes the difference from what
/// the conversation and the instance have left, within the per-call ceiling, or refuses as a
/// wire body above the reservation always was. The refusal is 403, like every other refused
/// claim: the broker answers any refused claim (other than 502-504) with its own 403 and no
/// lease, so nothing is sent or settled, and a 409 here would reach the agent the same way.
/// The claim's one log line names the refusal (`step`).
async fn top_up(
    tx: &mut PgConnection,
    cfg: &config::Config,
    (budget, aggregate, class): (Uuid, Uuid, BudgetClass),
    wire: i64,
    extra: i64,
    step: &Step,
) -> AppResult<()> {
    if wire > MAX_CALL_INPUT_BYTES {
        return Err(step.refused("wire body above the per-call input limit"));
    }
    let window: i64 = sqlx::query_scalar(
        "SELECT max_input_bytes::bigint FROM model_interactive_budgets WHERE id=$1",
    )
    .bind(budget)
    .fetch_one(&mut *tx)
    .await?;
    let row = sqlx::query("SELECT * FROM model_aggregate_budgets WHERE id=$1")
        .bind(aggregate)
        .fetch_one(&mut *tx)
        .await?;
    let instance = aggregate_limits(cfg, &row, class).1;
    for (max, used) in [
        (window, usage(&mut *tx, budget, None).await?),
        (instance, aggregate_usage(&mut *tx, aggregate, class).await?),
    ] {
        if extra > max - used.get::<i64, _>("input") {
            return Err(step.refused("no room to top up the input reservation to the wire body"));
        }
    }
    Ok(())
}
pub(super) async fn authorize(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
) -> AppResult<Value> {
    let row = sqlx::query("SELECT * FROM model_call_permits WHERE call_id=$1")
        .bind(id(args, "call_id")?)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::Forbidden)?;
    binding(cfg, &row, args)?;
    let (scoped, context) = context(state, &row).await?;
    let participant = participant(&scoped, &context).await?;
    let mut tx = state.pool.begin().await?;
    authorized(&scoped, &context, &mut tx, &row, participant).await?;
    let current = sqlx::query(
        "SELECT completion,deadline FROM model_call_permits WHERE call_id=$1 FOR SHARE",
    )
    .bind(row.get::<Uuid, _>("call_id"))
    .fetch_one(&mut *tx)
    .await?;
    if current.get::<Option<Value>, _>("completion").is_some()
        || current.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
    {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    Ok(json!({"authorized":true}))
}
/// Only the broker may settle a send. A completed or failed receipt charges its measured
/// output, and a failed one with no output byte counts nothing (see [`USAGE`]); unknown and
/// cancelled keep the full reservation until the deadline, then charge their measured output.
pub(super) async fn complete(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
) -> AppResult<Value> {
    complete_with_error(state, cfg, args, None).await
}

pub(super) async fn complete_with_error(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
    error_code: Option<&str>,
) -> AppResult<Value> {
    let call = id(args, "call_id")?;
    let row = sqlx::query("SELECT * FROM model_call_permits WHERE call_id=$1")
        .bind(call)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::Forbidden)?;
    binding(cfg, &row, args)?;
    let mut tx = state.pool.begin().await?;
    // Completion never needs fresh resource authority; it can only account the bound send.
    if let Some(budget) = row.get::<Option<Uuid>, _>("interactive_budget_id") {
        sqlx::query("SELECT id FROM model_interactive_budgets WHERE id=$1 FOR UPDATE")
            .bind(budget)
            .fetch_one(&mut *tx)
            .await?;
    }
    let row = sqlx::query("SELECT * FROM model_call_permits WHERE call_id=$1 FOR UPDATE")
        .bind(call)
        .fetch_one(&mut *tx)
        .await?;
    let outcome = text(args, "outcome", 16)?;
    if !matches!(outcome, "completed" | "cancelled" | "failed" | "unknown") {
        return Err(AppError::Forbidden);
    }
    let output = number(args, "output_bytes")?;
    let tokens = match (
        args["input_tokens"].as_i64(),
        args["output_tokens"].as_i64(),
    ) {
        (Some(a), Some(b)) if a >= 0 && b >= 0 => Some((a, b)),
        (None, None) if args["input_tokens"].is_null() && args["output_tokens"].is_null() => None,
        _ => return Err(AppError::Forbidden),
    };
    if outcome == "completed" && tokens.is_none() && !row.get::<bool, _>("native_call") {
        return Err(AppError::Forbidden);
    }
    let receipt = json!({"outcome":outcome,"output_bytes":output,"input_tokens":tokens.map(|t|t.0),"output_tokens":tokens.map(|t|t.1)});
    if let Some(old) = row.get::<Option<Value>, _>("completion") {
        if old != receipt {
            return Err(AppError::Conflict(
                "The model usage record changed. Send the message again.".into(),
            ));
        }
        return Ok(json!({"settled":true}));
    }
    if outcome == "completed" && output > row.get::<i64, _>("output_reserved") {
        return Err(AppError::Forbidden);
    }
    sqlx::query("UPDATE model_call_permits SET completion=$2 WHERE call_id=$1")
        .bind(call)
        .bind(receipt)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::telemetry_http::model_call(&row, outcome);
    let created: DateTime<Utc> = row.get("created_at");
    let duration = (Utc::now() - created).to_std().unwrap_or_default();
    let (terminal, error_code) = match (outcome, error_code) {
        ("completed", _) => ("success", ""),
        ("cancelled", Some("timeout")) => ("platform_error", "timeout"),
        ("cancelled", _) => ("cancelled", ""),
        ("failed", Some("provider_error")) => ("provider_error", "provider_error"),
        (
            "failed",
            Some(code @ ("upstream_unavailable" | "stream_decode" | "billing_unavailable")),
        ) => ("platform_error", code),
        (
            "failed",
            Some(code @ ("authorization" | "billing_rejected" | "output_budget_exceeded")),
        ) => ("rejected", code),
        (
            "unknown",
            Some(code @ ("incomplete_stream" | "invalid_stream" | "upstream_outcome_unknown")),
        ) => ("unknown", code),
        _ => ("unknown", ""),
    };
    crate::platform_telemetry::record_operation(
        "inference",
        "model_call",
        terminal,
        error_code,
        duration,
    );
    Ok(json!({"settled":true}))
}

pub(super) async fn telemetry(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
) -> AppResult<Value> {
    let row = sqlx::query("SELECT * FROM model_call_permits WHERE call_id=$1")
        .bind(id(args, "call_id")?)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::Forbidden)?;
    binding(cfg, &row, args)?;
    let spans = args["spans"].as_array().ok_or(AppError::Forbidden)?;
    if !crate::telemetry_http::broker_inference(&row, spans)? {
        return Err(AppError::Unavailable(
            "Inference telemetry export is unavailable.".into(),
        ));
    }
    Ok(json!({"accepted":true}))
}

/// Checks a claim against its permit; the error names the check that refused it. The wire
/// size is checked against the reservation under the conversation lock, where `claim` may
/// top it up.
fn validate_claim(row: &PgRow, args: &Value) -> Result<(), &'static str> {
    let text = |key: &str| args[key].as_str().unwrap_or_default();
    let wire = text("wire_sha256");
    let tokens = args["max_output_tokens"].as_i64().unwrap_or(0);
    let checks = [
        (
            "wire hash is not a SHA-256 digest",
            wire.len() != 64 || !wire.bytes().all(|b| b.is_ascii_hexdigit()),
        ),
        (
            "permit already claimed",
            row.get::<Option<Uuid>, _>("lease_id").is_some(),
        ),
        (
            "permit expired",
            row.get::<DateTime<Utc>, _>("permit_expires_at") <= Utc::now(),
        ),
        (
            "route differs from the reserved provider",
            text("route") != row.get::<String, _>("provider"),
        ),
        (
            "model differs from the reserved model",
            text("model_id") != row.get::<String, _>("model_id"),
        ),
        (
            "output tokens missing or above the reservation",
            tokens <= 0 || tokens > row.get::<i64, _>("max_output_tokens"),
        ),
    ];
    match checks.iter().find(|(_, refused)| *refused) {
        Some((check, _)) => Err(check),
        None => Ok(()),
    }
}

#[cfg(test)]
mod call_deadline_tests {
    use super::{call_deadline, reserve_framed_output, reserve_output, reserve_provider_output};

    /// Today's hosted reservation for a 1024-token call in a 1 MiB window.
    #[test]
    fn todays_output_reservation_charges_stay_on_their_provider() {
        let remaining = 1_048_576;
        let window = 1_048_576;
        let tokens = 1024;
        let vertex = 16 * 1024 + tokens * 64;
        // OpenRouter's framed need is above a third of this window, so the share binds.
        let table = [
            ("openrouter.chat", window / 3),
            ("tuara.chat", vertex),
            ("openai.chat", vertex),
            ("openai.responses", vertex),
            ("codex.responses", vertex),
            ("anthropic.messages", vertex),
            ("google.vertex.chat", vertex),
        ];
        for (provider, reserved) in table {
            assert_eq!(
                reserve_provider_output(provider, remaining, window, tokens),
                reserved,
                "{provider}"
            );
        }
    }

    #[test]
    fn a_call_reserves_what_its_token_limit_can_produce() {
        // A 4096-token call covers 64 bytes per token plus framing, and three such calls
        // still fit concurrently in a 1 MiB output budget.
        let one = reserve_output(1_048_576, 4096);
        assert_eq!(one, 16 * 1024 + 4096 * 64);
        assert!(3 * one <= 1_048_576);
        // Never more than the budgets have left.
        assert_eq!(reserve_output(10_000, 4096), 10_000);
        assert_eq!(reserve_output(1_048_576, 0), 16 * 1024 + 64);
    }

    #[test]
    fn an_openrouter_call_reserves_its_need_up_to_a_third_of_the_window_or_the_vertex_rule() {
        // A 512 KiB window and a 2048-token call: the framed need (2 MiB + framing) is
        // capped at a third of the window, so three such calls fit at once.
        let one = reserve_framed_output(524_288, 524_288, 2048, 1024);
        assert_eq!(one, 524_288 / 3);
        assert_eq!(one, 174_762);
        assert!(3 * one <= 524_288);
        // A 64 KiB window and a 50-token call: the third (21,845) is above the Vertex rule
        // (19,584) and below the framed need (67,584), so the third binds.
        assert_eq!(reserve_framed_output(65_536, 65_536, 50, 1024), 21_845);
        // A third of a 64 KiB window (21,845) is less than the Vertex rule's 22,784 for
        // 100 tokens: the call never reserves less than the Vertex rule, so two such calls
        // fit, not three.
        assert_eq!(
            reserve_framed_output(65_536, 65_536, 100, 1024),
            16 * 1024 + 100 * 64
        );
        // A 1 MiB window and a 32,768-token call: the Vertex rule (2,113,536) exceeds the
        // window, so the call takes everything left, exactly as `reserve_output` does.
        assert_eq!(
            reserve_framed_output(1_048_576, 1_048_576, 32_768, 1024),
            1_048_576
        );
        assert_eq!(
            reserve_framed_output(1_048_576, 1_048_576, 32_768, 1024),
            reserve_output(1_048_576, 32_768)
        );
        // A large window and a 4096-token call: the third does not bind, so the call
        // reserves its whole framed need.
        assert_eq!(
            reserve_framed_output(16_777_216, 16_777_216, 4096, 1024),
            16 * 1024 + 4096 * 1024
        );
        // Never more than the budgets have left.
        assert_eq!(reserve_framed_output(10_000, 524_288, 2048, 1024), 10_000);
        // At 64 bytes per token the share never applies: the reservation equals
        // `reserve_output`, including for a window smaller than the call's need.
        for window in [4096, 65_536, 524_288, 1_048_576, 16_777_216] {
            for tokens in [0, 1, 100, 1024, 2048, 4096, 32_768] {
                for remaining in [window, window / 2, 1] {
                    assert_eq!(
                        reserve_framed_output(remaining, window, tokens, 64),
                        reserve_output(remaining, tokens),
                        "window {window}, tokens {tokens}, remaining {remaining}"
                    );
                }
            }
        }
    }
    use chrono::{Duration, TimeZone, Utc};

    #[test]
    fn an_admitted_interactive_call_gets_the_full_call_limit() {
        let now = Utc.with_ymd_and_hms(2026, 11, 2, 21, 59, 55).unwrap();
        // Five seconds before the aggregate window ends, the call still gets 30 minutes.
        assert_eq!(call_deadline(now, None), now + Duration::minutes(30));
    }

    #[test]
    fn a_native_deadline_bounds_the_call() {
        let now = Utc::now();
        let native = now + Duration::minutes(5);
        assert_eq!(call_deadline(now, Some(native)), native);
    }
}
