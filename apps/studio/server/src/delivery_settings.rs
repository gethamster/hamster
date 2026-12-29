//! Settings > Delivery: each project's Docker mode, the size a new delivery sandbox starts at
//! and the largest size it may step up to (decision "Delivery sandboxes have a size and a
//! Docker setting"). The lifecycle owner says which sizes its host may place (`record_offer`);
//! only those are offered, and `desired` hands each thread its project's effective settings.
//! People never see the runtime's name: a sandbox runs "with Docker" or "without Docker".
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// Every named size, smallest first, as the lifecycle owner and sandbox access name them.
pub const SIZES: [&str; 4] = ["small", "standard", "large", "extra-large"];
/// The Docker modes, the default first.
pub const DOCKER_MODES: [&str; 3] = ["automatic", "always", "off"];
/// What a host offers when its owner has not said: the base size every placement has.
const BASE_OFFER: &[&str] = &["standard"];

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/projects/{project}/delivery-settings",
        get(read).put(save),
    )
}

/// The name people see for a size.
pub fn size_label(size: &str) -> Option<&'static str> {
    Some(match size {
        "small" => "Small",
        "standard" => "Standard",
        "large" => "Large",
        "extra-large" => "Extra large",
        _ => return None,
    })
}

/// The CPU and memory people see for a size.
fn size_shape(size: &str) -> &'static str {
    match size {
        "small" => "2 vCPU, 4 GiB",
        "large" => "8 vCPU, 16 GiB",
        "extra-large" => "8 vCPU, 32 GiB",
        _ => "4 vCPU, 8 GiB",
    }
}

fn rank(size: &str) -> Option<usize> {
    SIZES.iter().position(|known| *known == size)
}

fn docker_label(mode: &str) -> (&'static str, &'static str) {
    match mode {
        "always" => (
            "Always on",
            "For projects that use Docker Compose on every task.",
        ),
        "off" => (
            "Off",
            "The docker command says Docker is off, and the work carries on without it.",
        ),
        _ => ("Automatic", "Turns on the first time the work runs docker."),
    }
}

/// One project's settings as stored, before the host's offer limits them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub docker: String,
    pub size: String,
    pub largest_size: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            docker: "automatic".into(),
            size: "standard".into(),
            largest_size: "large".into(),
        }
    }
}

/// The offered size nearest `size`: the largest offered one not above it, else the smallest
/// offered. `offered` is smallest first and never empty.
fn nearest(size: &str, offered: &[String]) -> String {
    let wanted = rank(size).unwrap_or(1);
    offered
        .iter()
        .rev()
        .find(|known| rank(known).is_some_and(|at| at <= wanted))
        .or_else(|| offered.first())
        .cloned()
        .unwrap_or_else(|| "standard".into())
}

impl Settings {
    /// The settings a new sandbox follows on a host that offers `offered`: each size is one
    /// the host may place, and the largest is never below the default.
    pub fn effective(&self, offered: &[String]) -> Self {
        let size = nearest(&self.size, offered);
        let largest = nearest(&self.largest_size, offered);
        let largest_size = if rank(&largest) < rank(&size) {
            size.clone()
        } else {
            largest
        };
        Self {
            docker: if DOCKER_MODES.contains(&self.docker.as_str()) {
                self.docker.clone()
            } else {
                "automatic".into()
            },
            size,
            largest_size,
        }
    }

    /// What `desired` hands the lifecycle owner for one thread.
    pub fn to_owner(&self) -> Value {
        json!({"docker": self.docker, "size": self.size, "largestSize": self.largest_size})
    }
}

/// The sizes the lifecycle owner last said its host may place, smallest first. The base
/// size alone until an owner has said.
pub async fn offered(pool: &PgPool) -> AppResult<Vec<String>> {
    let sizes: Option<Vec<String>> =
        sqlx::query_scalar("SELECT sizes FROM delivery_sandbox_offer WHERE id")
            .fetch_optional(pool)
            .await?;
    Ok(order(sizes.unwrap_or_default()))
}

/// Known sizes only, smallest first, with the base size always among them.
fn order(sizes: Vec<String>) -> Vec<String> {
    let mut known: Vec<String> = SIZES
        .iter()
        .filter(|size| BASE_OFFER.contains(size) || sizes.iter().any(|offered| offered == *size))
        .map(|size| (*size).to_owned())
        .collect();
    known.dedup();
    known
}

/// Records the sizes the lifecycle owner says its host may place, from its poll for work.
/// The same poll carries the owner's optional capacity report. Refresh a live
/// report once a minute so that it expires when the owner stops reporting.
pub async fn record_offer(pool: &PgPool, sizes: &Value, capacity: Option<&Value>) -> AppResult<()> {
    let Some(sizes) = sizes.as_array() else {
        return Ok(());
    };
    let sizes = order(
        sizes
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    );
    sqlx::query("INSERT INTO delivery_sandbox_offer AS o(id,sizes,sandbox_capacity) VALUES(true,$1,$2)
        ON CONFLICT (id) DO UPDATE SET sizes=EXCLUDED.sizes,sandbox_capacity=EXCLUDED.sandbox_capacity,reported_at=now()
        WHERE o.sizes IS DISTINCT FROM EXCLUDED.sizes OR o.sandbox_capacity IS DISTINCT FROM EXCLUDED.sandbox_capacity
        OR (EXCLUDED.sandbox_capacity IS NOT NULL AND o.reported_at < now()-interval '60 seconds')")
        .bind(&sizes)
        .bind(capacity)
        .execute(pool)
        .await?;
    Ok(())
}

/// The settings stored on a project row that selected `delivery_docker`, `delivery_size`
/// and `delivery_largest_size`.
pub fn stored(row: &sqlx::postgres::PgRow) -> Settings {
    Settings {
        docker: row.get("delivery_docker"),
        size: row.get("delivery_size"),
        largest_size: row.get("delivery_largest_size"),
    }
}

async fn authorize(state: &AppState, actor: Uuid, org: Uuid, project: Uuid) -> AppResult<()> {
    state.authz.check(actor, org, org, "manage_org").await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project)
            .bind(org)
            .fetch_one(&state.pool)
            .await?;
    if exists {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

/// The project's preview-link opt-in, as Settings > Delivery shows it beside the sandbox
/// settings.
fn preview_links(state: &AppState, enabled: bool) -> Value {
    json!({"enabled": enabled, "offered": crate::team_work::preview::offered(),
        "sizePage": crate::team_work::instance_settings_page(state)})
}

/// The page's view: the effective settings, each choice with its words, and whether prices
/// apply. A size the host does not offer is not listed; `chooseSize` is false when the host
/// offers one size only, so there is nothing to pick.
fn view(project: Uuid, settings: &Settings, offered: &[String], billed: bool) -> Value {
    let sizes: Vec<Value> = offered
        .iter()
        .map(|size| json!({"value": size, "label": size_label(size), "shape": size_shape(size)}))
        .collect();
    let modes: Vec<Value> = DOCKER_MODES
        .iter()
        .map(|mode| {
            let (label, description) = docker_label(mode);
            json!({"value": mode, "label": label, "description": description})
        })
        .collect();
    json!({
        "projectId": project,
        "docker": settings.docker,
        "size": settings.size,
        "largestSize": settings.largest_size,
        "sizes": sizes,
        "chooseSize": offered.len() > 1,
        "dockerModes": modes,
        "billed": billed,
        "applies": "Changes apply to delivery sandboxes that start after you save. A sandbox that runs out of memory moves up one size, up to the largest size.",
    })
}

/// The project's delivery settings as Settings > Delivery shows them.
pub(crate) async fn read_in(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    authorize(state, actor, org, project).await?;
    let row = sqlx::query("SELECT delivery_docker,delivery_size,delivery_largest_size,preview_links FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let offered = offered(&state.pool).await?;
    let settings = stored(&row).effective(&offered);
    let mut result = view(
        project,
        &settings,
        &offered,
        crate::team_work::billed(state),
    );
    result["previewLinks"] = preview_links(state, row.get("preview_links"));
    if let Some(prices) = crate::team_work::sandbox_prices::for_sizes(state, &offered).await {
        result["prices"] = prices;
    }
    Ok(result)
}

async fn read(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    read_in(&state, user.user_id, org, project).await.map(Json)
}

/// A change to some of the settings; the others keep their value.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    pub docker: Option<String>,
    pub size: Option<String>,
    pub largest_size: Option<String>,
    /// The project's opt-in to a preview link on its delivery threads.
    pub preview_links: Option<bool>,
}

/// Checks `change` against what the host offers and returns the settings it saves.
fn apply(current: &Settings, change: &Change, offered: &[String]) -> AppResult<Settings> {
    if change.docker.is_none()
        && change.size.is_none()
        && change.largest_size.is_none()
        && change.preview_links.is_none()
    {
        return Err(AppError::Invalid(
            "Name a setting to change: docker, size, largestSize or previewLinks.".into(),
        ));
    }
    if let Some(docker) = &change.docker
        && !DOCKER_MODES.contains(&docker.as_str())
    {
        return Err(AppError::Invalid(
            "Docker is automatic, always or off. Choose one of them.".into(),
        ));
    }
    let names = || {
        offered
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    for size in [&change.size, &change.largest_size].into_iter().flatten() {
        if !offered.contains(size) {
            return Err(AppError::Invalid(format!(
                "This installation offers these sizes: {}. Choose one of them.",
                names()
            )));
        }
    }
    // Unchanged values are read as the host offers them, so an earlier size it no longer
    // places does not block a change to the others.
    let current = current.effective(offered);
    let next = Settings {
        docker: change.docker.clone().unwrap_or(current.docker),
        size: change.size.clone().unwrap_or(current.size),
        largest_size: change.largest_size.clone().unwrap_or(current.largest_size),
    };
    if rank(&next.largest_size) < rank(&next.size) {
        return Err(AppError::Invalid(format!(
            "The largest size cannot be smaller than the default size ({}). Choose a larger largest size or a smaller default.",
            size_label(&next.size).unwrap_or("Standard")
        )));
    }
    Ok(next)
}

/// Saves `change` as `actor`, an organization admin, and returns the page's new view.
pub(crate) async fn save_in(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    change: &Change,
) -> AppResult<Value> {
    authorize(state, actor, org, project).await?;
    let offered = offered(&state.pool).await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let row = sqlx::query("SELECT delivery_docker,delivery_size,delivery_largest_size,preview_links FROM projects WHERE id=$1 AND org_id=$2 FOR UPDATE")
        .bind(project).bind(org).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let before = stored(&row);
    let next = apply(&before, change, &offered)?;
    let previews: bool = row.get("preview_links");
    let previews = match change.preview_links {
        Some(enabled) if enabled != previews => {
            sqlx::query("UPDATE projects SET preview_links=$2 WHERE id=$1")
                .bind(project)
                .bind(enabled)
                .execute(&mut *tx)
                .await?;
            Authorization::bump_in_tx(
                &mut tx,
                org,
                actor,
                project,
                "project.preview_links",
                json!({"enabled": enabled}),
            )
            .await?;
            enabled
        }
        _ => previews,
    };
    if next != before {
        sqlx::query("UPDATE projects SET delivery_docker=$2,delivery_size=$3,delivery_largest_size=$4 WHERE id=$1")
            .bind(project)
            .bind(&next.docker)
            .bind(&next.size)
            .bind(&next.largest_size)
            .execute(&mut *tx)
            .await?;
        Authorization::bump_in_tx(
            &mut tx,
            org,
            actor,
            project,
            "project.delivery_settings",
            next.to_owner(),
        )
        .await?;
    }
    tx.commit().await?;
    let mut result = view(project, &next, &offered, crate::team_work::billed(state));
    result["previewLinks"] = preview_links(state, previews);
    if let Some(prices) = crate::team_work::sandbox_prices::for_sizes(state, &offered).await {
        result["prices"] = prices;
    }
    Ok(result)
}

async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(change): Json<Change>,
) -> AppResult<Json<Value>> {
    save_in(&state, user.user_id, org, project, &change)
        .await
        .map(Json)
}

/// The words people see for a sandbox's recorded size and Docker state, as the thread shows
/// them: "Large, with Docker". None when the owner reported neither.
pub fn sandbox_words(size: Option<&str>, docker: Option<bool>) -> Option<String> {
    let size = size.and_then(size_label);
    let docker = docker.map(|on| if on { "with Docker" } else { "without Docker" });
    match (size, docker) {
        (Some(size), Some(docker)) => Some(format!("{size}, {docker}")),
        (Some(size), None) => Some(size.to_owned()),
        (None, Some(docker)) => Some(docker.to_owned()),
        (None, None) => None,
    }
}
