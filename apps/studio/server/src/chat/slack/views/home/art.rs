//! Draws and uploads this render's images: the pulse, the tab chart, kind icons and avatars.
//! A person linked to Slack shows their Slack photo; anyone else gets drawn initials.
use super::super::{Install, api};
use super::blocks::{Art, Avatar, Tab};
use super::charts::{self, Kind};
use super::data::{DAYS, Merge};
use super::images;
use super::model::{Person, Row, Snapshot, age};
use crate::AppState;
use crate::agent_access::Grant;
use crate::media::TargetRef;
use chrono::{DateTime, Datelike, Duration, FixedOffset, Utc};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{LazyLock, Mutex},
    time::Instant,
};
use uuid::Uuid;

/// Slack profiles (photo and time zone) are read again after this long.
const PROFILE_LIFE: std::time::Duration = std::time::Duration::from_secs(3600);

#[derive(Clone)]
pub(super) struct Profile {
    pub(super) photo: Option<String>,
    pub(super) offset: i32,
}

/// Slack profiles read, and when, per install and Slack user.
type Profiles = HashMap<(Uuid, String), (Profile, Instant)>;
static PROFILES: LazyLock<Mutex<Profiles>> = LazyLock::new(Mutex::default);

/// A Slack member's photo and time zone offset (seconds), from `users.info`.
pub(super) async fn profile(install: &Install, user: &str) -> Profile {
    let key = (install.id, user.to_owned());
    if let Some((profile, at)) = PROFILES.lock().unwrap_or_else(|p| p.into_inner()).get(&key)
        && at.elapsed() < PROFILE_LIFE
    {
        return profile.clone();
    }
    let profile = match api::call(&install.token, "users.info", json!({"user":user})).await {
        Ok(info) => Profile {
            photo: ["image_72", "image_48"]
                .iter()
                .find_map(|k| info["user"]["profile"][k].as_str())
                .filter(|url| url.starts_with("https://") && !url.contains("gravatar"))
                .map(str::to_owned),
            offset: info["user"]["tz_offset"].as_i64().unwrap_or(0) as i32,
        },
        Err(error) => {
            tracing::info!(%error, "Slack Home has no profile for a member");
            Profile {
                photo: None,
                offset: 0,
            }
        }
    };
    PROFILES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, (profile.clone(), Instant::now()));
    profile
}

fn people(snapshot: &Snapshot) -> BTreeSet<(String, Option<Uuid>)> {
    [
        &snapshot.needs,
        &snapshot.building,
        &snapshot.shipped,
        &snapshot.mine,
    ]
    .into_iter()
    .flatten()
    .filter_map(|r| r.person.clone())
    .chain(snapshot.team.iter().map(|m| m.person.clone()))
    .map(|Person { id, name }| (name, id))
    .collect()
}

async fn upload(install: &Install, png: Vec<u8>, name: &str, alt: &str) -> Option<String> {
    match images::png(&install.token, install.id, png, name, alt).await {
        Ok(file) => Some(file),
        Err(error) => {
            tracing::warn!(%error, name, "Slack Home image was not uploaded");
            None
        }
    }
}

/// Uploads the kind icons and avatars this view uses.
pub(super) async fn art(state: &AppState, install: &Install, snapshot: &Snapshot) -> Art {
    let kinds = [
        Kind::Decision,
        Kind::Change,
        Kind::Question,
        Kind::Build,
        Kind::Shipped,
        Kind::Thread,
    ];
    let icons = futures::future::join_all(kinds.iter().map(|kind| async move {
        let file = upload(
            install,
            charts::kind_icon(*kind),
            &format!("{}.png", kind.key()),
            kind.label(),
        )
        .await;
        file.map(|f| (kind.key(), f))
    }))
    .await;
    let people: Vec<_> = people(snapshot).into_iter().collect();
    let ids: Vec<Uuid> = people.iter().filter_map(|(_, id)| *id).collect();
    let linked: HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT DISTINCT ON (actor_id) actor_id, external_user_id FROM chat_links
         WHERE install_id=$1 AND actor_id=ANY($2) AND revoked_at IS NULL ORDER BY actor_id, created_at DESC",
    )
    .bind(install.id)
    .bind(&ids)
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default()
    .into_iter()
    .collect();
    let avatars = futures::future::join_all(people.iter().map(|(name, id)| {
        let slack = id.and_then(|id| linked.get(&id).cloned());
        async move {
            if let Some(user) = slack
                && let Some(photo) = profile(install, &user).await.photo
            {
                return Some((name.clone(), Avatar::Photo(photo)));
            }
            let file = upload(install, charts::avatar(name), "avatar.png", name).await?;
            Some((name.clone(), Avatar::File(file)))
        }
    }))
    .await;
    Art {
        kinds: icons.into_iter().flatten().collect(),
        avatars: avatars.into_iter().flatten().collect(),
        previews: HashMap::new(),
    }
}

fn local(at: DateTime<Utc>, offset: i32) -> chrono::NaiveDate {
    let zone =
        FixedOffset::east_opt(offset).unwrap_or_else(|| FixedOffset::east_opt(0).expect("utc"));
    at.with_timezone(&zone).date_naive()
}

fn letter(day: chrono::NaiveDate) -> String {
    ["M", "T", "W", "T", "F", "S", "S"][day.weekday().num_days_from_monday() as usize].to_owned()
}

/// Merged per local day, oldest first, ending today.
fn per_day(
    merges: &[Merge],
    today: chrono::NaiveDate,
    days: i64,
    offset: i32,
) -> Vec<(chrono::NaiveDate, Vec<&Merge>)> {
    (0..days)
        .rev()
        .map(|back| {
            let day = today - Duration::days(back);
            (
                day,
                merges
                    .iter()
                    .filter(|m| local(m.at, offset) == day)
                    .collect(),
            )
        })
        .collect()
}

pub(super) struct Header<'a> {
    pub(super) project: &'a str,
    pub(super) person: &'a str,
    pub(super) offset: i32,
}

/// The pulse image block for this person and project.
pub(super) async fn pulse(
    install: &Install,
    header: &Header<'_>,
    snapshot: &Snapshot,
    merges: &[Merge],
) -> Option<Value> {
    let now = Utc::now();
    let today = local(now, header.offset);
    let oldest = snapshot
        .needs
        .iter()
        .filter_map(|r| r.at)
        .min()
        .map(|at| age(at, now));
    let freshest = snapshot
        .building
        .iter()
        .filter_map(|r| r.at)
        .max()
        .map(|at| format!("{} ago", age(at, now)).replace("just now ago", "just now"));
    let week: Vec<(String, usize)> = per_day(merges, today, 7, header.offset)
        .into_iter()
        .map(|(day, merged)| (letter(day), merged.len()))
        .collect();
    let merged_today = week.last().map_or(0, |d| d.1);
    let date = (now + Duration::seconds(i64::from(header.offset)))
        .format("%a %-d %b")
        .to_string();
    let png = charts::pulse(&charts::Pulse {
        project: header.project,
        person: header.person,
        date: &date,
        needs: snapshot.needs.len(),
        oldest: oldest.clone(),
        building: snapshot.building.len(),
        freshest,
        merged_today,
        week: week.clone(),
    });
    let alt = format!(
        "{} need you{}, {} building now, {} merged today, {} merged in the last 7 days",
        snapshot.needs.len(),
        oldest.map(|o| format!(" (oldest {o})")).unwrap_or_default(),
        snapshot.building.len(),
        merged_today,
        week.iter().map(|d| d.1).sum::<usize>()
    );
    let file = upload(install, png, "pulse.png", &alt).await?;
    Some(images::block(&file, &alt))
}

/// The chart above a tab's rows: the pipeline for Building, the timeline for Shipped.
pub(super) async fn tab_chart(
    install: &Install,
    tab: Tab,
    snapshot: &Snapshot,
    merges: &[Merge],
    offset: i32,
) -> Option<Value> {
    let now = Utc::now();
    let (png, alt) = match tab {
        Tab::Building if !snapshot.building.is_empty() => {
            let builds: Vec<charts::Build<'_>> = snapshot
                .building
                .iter()
                .take(6)
                .map(|r| charts::Build {
                    title: &r.title,
                    stage: r.stage.unwrap_or(1),
                    detail: [
                        r.person.as_ref().map(|p| p.name.clone()),
                        r.at.map(|at| super::model::freshness(at, now)),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · "),
                })
                .collect();
            let alt = builds
                .iter()
                .map(|b| format!("{}: {}", b.title, charts::STAGES[b.stage.min(3)]))
                .collect::<Vec<_>>()
                .join("; ");
            (charts::pipeline(&builds), alt)
        }
        Tab::Shipped if !merges.is_empty() => {
            let today = local(now, offset);
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for m in merges {
                *counts.entry(&m.author.name).or_default() += 1;
            }
            let mut ranked: Vec<(&str, usize)> = counts.into_iter().collect();
            ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            // One distinct colour per author, the busiest first.
            let colour: HashMap<&str, charts::Rgba> = ranked
                .iter()
                .enumerate()
                .map(|(i, (name, _))| (*name, charts::palette(i)))
                .collect();
            let days = per_day(merges, today, DAYS, offset)
                .into_iter()
                .map(|(day, merged)| {
                    (
                        day.day().to_string(),
                        merged
                            .iter()
                            .map(|m| colour[m.author.name.as_str()])
                            .collect(),
                    )
                })
                .collect();
            let people: Vec<_> = ranked
                .iter()
                .map(|(name, n)| {
                    (
                        name.split_whitespace().next().unwrap_or(name).to_owned(),
                        colour[name],
                        *n,
                    )
                })
                .collect();
            let alt = format!("{} changes merged in the last {DAYS} days", merges.len());
            (
                charts::shipped(&charts::Shipped {
                    days,
                    total: merges.len(),
                    people,
                }),
                alt,
            )
        }
        _ => return None,
    };
    let file = upload(install, png, &format!("{}.png", tab.key()), &alt).await?;
    Some(images::block(&file, &alt))
}

/// Uploads the newest evidence image of each shown row that has one, keyed by row.
pub(super) async fn previews(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    rows: &[Row],
) -> HashMap<String, (String, String)> {
    let found =
        futures::future::join_all(rows.iter().filter(|r| r.evidence > 0).filter_map(|row| {
            let thread = row.thread?;
            let mut targets = vec![TargetRef::Thread(thread)];
            targets.extend(row.change.clone().map(TargetRef::Change));
            Some(async move {
                targets.extend(super::review::submission_targets(state, thread).await);
                let targets = super::review::unique(targets);
                let files = super::review::evidence_files(
                    state,
                    install,
                    grant.org_id,
                    grant.actor_id,
                    grant.project_id,
                    &targets,
                    1,
                )
                .await;
                files.into_iter().next().map(|file| (row.key.clone(), file))
            })
        }))
        .await;
    found.into_iter().flatten().collect()
}
