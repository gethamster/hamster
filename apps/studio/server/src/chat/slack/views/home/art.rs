//! Draws and uploads this render's images: the pulse, teammates' avatars and the newest
//! evidence image. A person linked to Slack shows their Slack photo; anyone else gets drawn
//! initials.
use super::super::{Install, api};
use super::blocks::{Art, Avatar, Preview, TEAM};
use super::charts;
use super::data::Merge;
use super::images;
use super::model::{Person, Row, Snapshot, Teammate, chart_age};
use crate::AppState;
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
/// Maximum number of Slack profiles retained in memory.
const MAX_PROFILES: usize = 2048;

#[derive(Clone)]
pub(super) struct Profile {
    pub(super) photo: Option<String>,
    pub(super) offset: i32,
}

/// Slack profiles read, and when, per install and Slack user.
type Profiles = HashMap<(Uuid, String), (Profile, Instant)>;
static PROFILES: LazyLock<Mutex<Profiles>> = LazyLock::new(Mutex::default);

fn store_profile(
    profiles: &mut Profiles,
    key: (Uuid, String),
    profile: Profile,
    now: Instant,
    max_entries: usize,
) {
    if !profiles.contains_key(&key) && profiles.len() >= max_entries {
        profiles.retain(|_, (_, at)| now.saturating_duration_since(*at) < PROFILE_LIFE);
        while profiles.len() >= max_entries {
            let Some(oldest) = profiles
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            profiles.remove(&oldest);
        }
    }
    profiles.insert(key, (profile, now));
}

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
    store_profile(
        &mut PROFILES.lock().unwrap_or_else(|p| p.into_inner()),
        key,
        profile.clone(),
        Instant::now(),
        MAX_PROFILES,
    );
    profile
}

fn people(team: &[Teammate]) -> BTreeSet<(String, Option<Uuid>)> {
    team.iter()
        .take(TEAM)
        .map(|m| &m.person)
        .map(|Person { id, name }| (name.clone(), *id))
        .collect()
}

async fn upload_cached(
    install: &Install,
    png: &charts::CachedPng,
    name: &str,
    alt: &str,
) -> Option<String> {
    match images::png_cached(
        &install.token,
        install.id,
        png.sha256,
        &png.bytes,
        name,
        alt,
    )
    .await
    {
        Ok(file) => Some(file),
        Err(error) => {
            tracing::warn!(%error, name, "Slack Home image was not uploaded");
            None
        }
    }
}

/// Uploads the avatars of the teammates on the team board and of the senders on Needs you.
pub(super) async fn art(
    state: &AppState,
    install: &Install,
    team: &[Teammate],
    senders: &[Person],
) -> Art {
    let mut people = people(team);
    // ponytail: the first dozen senders; more would slow every render with uploads.
    people.extend(senders.iter().take(12).map(|p| (p.name.clone(), p.id)));
    let people: Vec<_> = people.into_iter().collect();
    let ids: Vec<Uuid> = people.iter().filter_map(|(_, id)| *id).collect();
    let linked: HashMap<Uuid, String> = if ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (Uuid, String)>(
            "SELECT DISTINCT ON (actor_id) actor_id, external_user_id FROM chat_links
             WHERE install_id=$1 AND actor_id=ANY($2) AND revoked_at IS NULL ORDER BY actor_id, created_at DESC",
        )
        .bind(install.id)
        .bind(&ids)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
    };
    let avatars = futures::future::join_all(people.iter().map(|(name, id)| {
        let slack = id.and_then(|id| linked.get(&id).cloned());
        async move {
            if let Some(user) = slack
                && let Some(photo) = profile(install, &user).await.photo
            {
                return Some((name.clone(), Avatar::Photo(photo)));
            }
            let png = charts::avatar_cached(name);
            let file = upload_cached(install, &png, "avatar.png", name).await?;
            Some((name.clone(), Avatar::File(file)))
        }
    }))
    .await;
    Art {
        avatars: avatars.into_iter().flatten().collect(),
        latest: None,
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
        .waiting()
        .filter_map(|r| r.at)
        .min()
        .map(|at| chart_age(at, now));
    let freshest = snapshot
        .building
        .iter()
        .filter_map(|r| r.at)
        .max()
        .map(|at| format!("{} ago", chart_age(at, now)));
    let week: Vec<(String, usize)> = per_day(merges, today, 7, header.offset)
        .into_iter()
        .map(|(day, merged)| (letter(day), merged.len()))
        .collect();
    let merged_today = week.last().map_or(0, |d| d.1);
    let date = (now + Duration::seconds(i64::from(header.offset)))
        .format("%a %-d %b")
        .to_string();
    let week_total: usize = week.iter().map(|d| d.1).sum();
    let alt = format!(
        "{} need you{}, {} building now, {} merged today, {} merged in the last 7 days",
        snapshot.waiting().count(),
        oldest
            .as_deref()
            .map(|o| format!(" (oldest {o})"))
            .unwrap_or_default(),
        snapshot.building.len(),
        merged_today,
        week_total
    );
    let input = charts::Pulse {
        project: header.project.to_owned(),
        person: header.person.to_owned(),
        date,
        needs: snapshot.waiting().count(),
        oldest,
        building: snapshot.building.len(),
        freshest,
        merged_today,
        week,
    };
    let png = tokio::task::spawn_blocking(move || charts::pulse_cached(input))
        .await
        .ok()?;
    let file = upload_cached(install, &png, "pulse.png", &alt).await?;
    Some(images::block(&file, &alt))
}

/// Uploads the newest evidence image of the first shown row that has one.
pub(super) async fn latest(
    state: &AppState,
    install: &Install,
    org_id: Uuid,
    actor_id: Uuid,
    project_id: Uuid,
    rows: &[Row],
) -> Option<Preview> {
    // ponytail: first row with evidence only; Home shows one thumbnail, Review shows the rest.
    let row = rows.iter().find(|r| r.evidence > 0 && r.thread.is_some())?;
    let thread = row.thread?;
    let mut targets = vec![TargetRef::Thread(thread)];
    targets.extend(row.change.clone().map(TargetRef::Change));
    targets.extend(super::review::submission_targets(state, thread).await);
    let targets = super::review::unique(targets);
    let (file, caption) =
        super::review::evidence_files(state, install, org_id, actor_id, project_id, &targets, 1)
            .await
            .into_iter()
            .next()?;
    Some(Preview {
        row: row.key.clone(),
        file,
        caption,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_are_the_top_five_teammates() {
        let team: Vec<Teammate> = (0..7)
            .map(|i| Teammate {
                person: Person {
                    id: Some(Uuid::new_v4()),
                    name: format!("Mate {i}"),
                },
                building: 1,
                reviewing: 0,
                shipped: 0,
            })
            .collect();
        let names: BTreeSet<String> = people(&team).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names.len(), 5);
        assert!(names.contains("Mate 4") && !names.contains("Mate 5"));
    }

    #[test]
    fn profile_cache_evicts_oldest_when_capped() {
        let install = Uuid::new_v4();
        let mut profiles = Profiles::new();
        let t0 = Instant::now();
        let p = Profile {
            photo: None,
            offset: 0,
        };
        store_profile(&mut profiles, (install, "U1".into()), p.clone(), t0, 2);
        store_profile(
            &mut profiles,
            (install, "U2".into()),
            p.clone(),
            t0 + std::time::Duration::from_secs(1),
            2,
        );
        store_profile(
            &mut profiles,
            (install, "U3".into()),
            p,
            t0 + std::time::Duration::from_secs(2),
            2,
        );
        assert_eq!(profiles.len(), 2);
        assert!(!profiles.contains_key(&(install, "U1".into())));
        assert!(profiles.contains_key(&(install, "U2".into())));
        assert!(profiles.contains_key(&(install, "U3".into())));
    }
}
