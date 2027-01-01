//! Media in chat posts (decision 622a0587, section 6.6, build step 9).
//!
//! People in a chat conversation are not all members who can view a thread, so a post never
//! carries media bytes, and nothing in it opens without Studio:
//!
//! - Each item shows as its caption and a Studio link that needs sign-in
//!   (`/api/v1/media/<id>`, served under the thread's read rule). The provider does not
//!   unfurl the post's links, so its unfurler fetches nothing.
//! - In a private conversation between the app and the linked member, each item also gets a
//!   member-scoped link ([`crate::media::issue_member_links`]) issued to that member's
//!   connection. It opens without a Studio session, for at most 24 hours, and only while
//!   the member can still view the thread.
//!
//! - Images show inline through those member-scoped links (the JPEG preview), with the
//!   caption as alt text, where everyone who reads the conversation may see them
//!   ([`Reach`]). The caption and Studio link stay in the text, so an image that stops
//!   loading (its link lasts 24 hours) still leaves the way to it. Videos stay links.
//!
//! Only threads the linked member can read in the install's project are shown.
use crate::{AppState, agent_access::Grant, error::AppResult, media, system_mcp::links};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

/// The most threads one post shows media for.
pub(crate) const MAX_THREADS: usize = 3;
/// The most Chief-created prototypes one post shows media for.
pub(crate) const MAX_CREATED_MEDIA: usize = 3;
/// The newest items shown per thread; the rest are counted, with the thread's link.
const ITEMS_PER_THREAD: i64 = 4;
/// Maximum inline image blocks attached to a single chat reply across all shown threads,
/// keeping replies compact even when multiple threads carry screenshots.
pub(crate) const MAX_INLINE_IMAGES: usize = 4;
/// Image types a chat provider shows inline from a link (Slack: PNG, JPEG, GIF). A preview
/// is always JPEG; an original of another type stays a link.
const INLINE_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/gif"];

/// Unambiguous media/visual terms that indicate a user asked to see thread media in chat.
const MEDIA_REQUEST_TERMS: [&str; 22] = [
    "media",
    "screenshot",
    "screenshots",
    "image",
    "images",
    "photo",
    "photos",
    "picture",
    "pictures",
    "video",
    "videos",
    "recording",
    "recordings",
    "visual",
    "visuals",
    "attachment",
    "attachments",
    "diagram",
    "diagrams",
    "chart",
    "charts",
    "mockup",
];

/// Returns `true` when `prompt` explicitly asks for media or visual artifacts (whole-word match,
/// ASCII case-insensitive).
pub(crate) fn prompt_requests_media(prompt: &str) -> bool {
    prompt
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            !word.is_empty()
                && (MEDIA_REQUEST_TERMS
                    .iter()
                    .any(|term| word.eq_ignore_ascii_case(term))
                    || word.eq_ignore_ascii_case("mockups"))
        })
}

/// Returns `true` when Chief's reply text explicitly links to a Studio media item.
pub(crate) fn reply_references_media(result: &Value, origin: &str) -> bool {
    let base = origin.trim_end_matches('/');
    if base.is_empty() {
        return false;
    }
    let marker = format!("{base}/api/v1/media/");
    result["result"]["text"]
        .as_str()
        .is_some_and(|text| text.contains(&marker))
}

/// Threads whose media should be attached to a chat reply:
/// - Always includes threads started in this turn (`startedThreads`).
/// - Includes threads linked in `result["result"]["text"]` only when the user's prompt
///   explicitly asked for media/visuals or Chief's reply itself links to Studio media.
///   Compact summaries and tables that merely cite existing threads stay uncluttered.
pub(crate) fn threads_for_reply(result: &Value, origin: &str, prompt: Option<&str>) -> Vec<Uuid> {
    if prompt.is_some_and(prompt_requests_media) || reply_references_media(result, origin) {
        return threads_named(result, origin);
    }
    let mut threads: Vec<Uuid> = Vec::new();
    for thread in result["startedThreads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|thread| thread["threadId"].as_str()?.parse().ok())
    {
        if !threads.contains(&thread) {
            threads.push(thread);
        }
    }
    threads
}

/// Who reads the conversation a post goes to, which decides how far its media goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// People who are not all members who can read the threads: captions and sign-in links.
    Shared,
    /// The app and the linked member alone: also their own links, and images inline.
    Member,
    /// A conversation where every person is a member who can read every thread
    /// ([`super::audience`]): images inline. The links are the asking member's, so the text
    /// does not offer them as anyone's own.
    Readers,
}

/// A Chief HTML prototype eligible for inline Slack prototype action buttons
/// (`Build prototype`, plus `Share externally` when org sharing is enabled).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharePrototypeButton {
    pub(crate) project_id: Uuid,
    pub(crate) media_id: Uuid,
    pub(crate) caption: String,
    pub(crate) share_enabled: bool,
    /// Posted where some people cannot open it (`Reach::Shared`): its creator is nudged once to
    /// share it.
    pub(crate) outside_readers: bool,
}

/// A post's media: the text to add below it, the images to show inline, and any Chief HTML
/// prototypes eligible for external share buttons.
#[derive(Debug, PartialEq)]
pub(crate) struct Section {
    pub(crate) text: String,
    pub(crate) images: Vec<Image>,
    pub(crate) share_prototypes: Vec<SharePrototypeButton>,
}

/// One image to show inline: a member-scoped link, and its caption as alt text.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Image {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) media_id: Option<Uuid>,
    pub(crate) url: String,
    pub(crate) caption: String,
    /// The Slack file that shows this image, when it was uploaded without a message of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) slack_file: Option<String>,
}

/// The threads an answer names: the threads it started, then threads its text links to on
/// this Studio (`<origin>/threads/<id>` or `<origin>/#thread=<id>`), each once, in that order.
pub(crate) fn threads_named(result: &Value, origin: &str) -> Vec<Uuid> {
    let started = result["startedThreads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|thread| thread["threadId"].as_str()?.parse().ok());
    let base = origin.trim_end_matches('/');
    let path_marker = format!("{base}/threads/");
    let hash_marker = format!("{base}/#thread=");
    let text = result["result"]["text"].as_str().unwrap_or_default();
    let mut linked_positions: Vec<(usize, Uuid)> = text
        .match_indices(&path_marker)
        .filter_map(|(at, _)| {
            let rest = &text[at + path_marker.len()..];
            Some((at, rest.get(..36)?.parse().ok()?))
        })
        .chain(text.match_indices(&hash_marker).filter_map(|(at, _)| {
            let rest = &text[at + hash_marker.len()..];
            Some((at, rest.get(..36)?.parse().ok()?))
        }))
        .collect();
    linked_positions.sort_by_key(|(at, _)| *at);
    let mut threads: Vec<Uuid> = Vec::new();
    for thread in started.chain(linked_positions.into_iter().map(|(_, id)| id)) {
        if !threads.contains(&thread) {
            threads.push(thread);
        }
    }
    threads
}

/// One Chief-created media item reported on a `chief.get` result (`result["media"]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CreatedItem {
    pub(crate) id: Uuid,
    pub(crate) caption: String,
    pub(crate) thread_ids: Vec<Uuid>,
}

/// Chief-created media items carried in `result["media"]`, capped at [`MAX_CREATED_MEDIA`].
pub(crate) fn created_items(result: &Value) -> Vec<CreatedItem> {
    let mut out = Vec::new();
    for entry in result["media"].as_array().into_iter().flatten() {
        if out.len() >= MAX_CREATED_MEDIA {
            break;
        }
        let Some(id) = entry["mediaId"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        if out.iter().any(|known: &CreatedItem| known.id == id) {
            continue;
        }
        let Some(caption) = entry["caption"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let thread_ids = entry["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str()?.strip_prefix("thread:")?.parse().ok())
            .collect();
        out.push(CreatedItem {
            id,
            caption: caption.to_owned(),
            thread_ids,
        });
    }
    out
}

/// Formats Chief-created prototypes (`result["media"]`) for a chat post, each with its own
/// [`Reach`]: DMs get member links and inline JPEG previews (`Reach::Member`); shared channels
/// get inline previews only when everyone there may read the prototype (`Reach::Readers`): through
/// its threads, or through Chief's conversation when it is on no thread and the channel is an
/// internal private channel or group DM. Otherwise they get caption + sign-in link only
/// (`Reach::Shared`).
pub(crate) async fn created_section(
    state: &AppState,
    grant: &Grant,
    items: &[(CreatedItem, Reach)],
) -> AppResult<Option<Section>> {
    if items.is_empty() {
        return Ok(None);
    }
    let link_ids: Vec<Uuid> = items
        .iter()
        .filter(|(_, reach)| *reach != Reach::Shared)
        .map(|(item, _)| item.id)
        .collect();
    let member_links = if link_ids.is_empty() {
        Vec::new()
    } else {
        media::issue_member_links(state, grant.id, &link_ids).await?
    };
    let mut section = render_created(state.config.origin(), items, &member_links);
    public_images(state, &mut section.images);
    Ok(Some(section))
}

/// Points image links at the public origin, which Slack fetches them from. The instance origin
/// can be one Slack cannot reach (a local stack's localhost), and an image block Slack cannot
/// fetch refuses the whole message, its buttons included.
fn public_images(state: &AppState, images: &mut [Image]) {
    let public = super::public_origin(state);
    for image in images {
        image.url = public_url(&image.url, state.config.origin(), &public);
    }
}

/// `url` on the `public` origin when it is on `origin`; otherwise unchanged.
fn public_url(url: &str, origin: &str, public: &str) -> String {
    let origin = origin.trim_end_matches('/');
    match url.strip_prefix(origin) {
        Some(rest) if rest.starts_with('/') => format!("{}{rest}", public.trim_end_matches('/')),
        _ => url.to_owned(),
    }
}

/// Pure renderer for [`created_section`], sharing the same section-header and item formatting
/// helpers as [`render`] so DM 1-link and shared-channel output never drift.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn render_created(
    origin: &str,
    items: &[(CreatedItem, Reach)],
    member_links: &[media::MemberLinks],
) -> Section {
    let origin = origin.trim_end_matches('/');
    let mut text = "\n\n**Interactive prototypes**:".to_string();
    let mut images = Vec::new();
    for (item, reach) in items {
        let link = (*reach != Reach::Shared)
            .then(|| member_links.iter().find(|l| l.media_id == item.id))
            .flatten();
        let member_link = (*reach == Reach::Member)
            .then_some(link.map(|l| l.url.as_str()))
            .flatten();
        text.push_str(&format_media_item(
            origin,
            &item.caption,
            item.id,
            member_link,
            "",
        ));
        if let Some(link) = link
            && let Some(preview) = &link.preview_url
        {
            images.push(Image {
                media_id: Some(item.id),
                url: preview.clone(),
                caption: item.caption.clone(),
                slack_file: None,
            });
        }
    }
    Section {
        text,
        images,
        share_prototypes: Vec::new(),
    }
}

/// One thread's media, as a post shows it.
#[derive(Debug, PartialEq)]
pub(super) struct Shown {
    pub(super) thread: Uuid,
    pub(super) title: String,
    pub(super) items: Vec<Item>,
    /// Ready items on the thread beyond those shown.
    pub(super) more: i64,
}

#[derive(Debug, PartialEq)]
pub(super) struct Item {
    pub(super) id: Uuid,
    pub(super) caption: String,
    pub(super) video: bool,
    /// An HTML page (decision 8ca7f39e).
    pub(super) page: bool,
    pub(super) media_type: String,
    /// The member-scoped link, in a private conversation.
    pub(super) member_link: Option<String>,
    /// The link an inline image loads from, where the post shows images.
    pub(super) inline: Option<String>,
}

/// The media section to add to a post about `threads`, or `None` when the member can see
/// no media there. `reach` says who reads the conversation.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn section(
    state: &AppState,
    grant: &Grant,
    threads: &[Uuid],
    reach: Reach,
) -> AppResult<Option<Section>> {
    section_excluding(state, grant, threads, reach, &[]).await
}

/// Like [`section`], omitting any media IDs listed in `exclude` (for example, prototypes
/// already shown in earlier turns of the same chat conversation).
pub(crate) async fn section_excluding(
    state: &AppState,
    grant: &Grant,
    threads: &[Uuid],
    reach: Reach,
    exclude: &[Uuid],
) -> AppResult<Option<Section>> {
    let mut shown = Vec::new();
    for &thread in threads.iter().take(MAX_THREADS) {
        if let Some(found) = thread_media(state, grant, thread, reach, exclude).await? {
            shown.push(found);
        }
    }
    if shown.is_empty() {
        return Ok(None);
    }
    if reach != Reach::Shared {
        let ids: Vec<Uuid> = shown
            .iter()
            .flat_map(|s| s.items.iter().map(|i| i.id))
            .collect();
        let links = media::issue_member_links(state, grant.id, &ids).await?;
        for item in shown.iter_mut().flat_map(|s| s.items.iter_mut()) {
            let Some(link) = links.iter().find(|link| link.media_id == item.id) else {
                continue;
            };
            if reach == Reach::Member {
                item.member_link = Some(link.url.clone());
            }
            item.inline = inline_link(item, link);
        }
    }
    let mut section = Section {
        text: render(state.config.origin(), &shown),
        images: shown
            .iter()
            .flat_map(|s| s.items.iter())
            .filter_map(|item| {
                Some(Image {
                    media_id: Some(item.id),
                    url: item.inline.clone()?,
                    caption: item.caption.clone(),
                    slack_file: None,
                })
            })
            .take(MAX_INLINE_IMAGES)
            .collect(),
        share_prototypes: Vec::new(),
    };
    public_images(state, &mut section.images);
    Ok(Some(section))
}

/// The link an image loads from inline: the original for animated GIFs (whose JPEG preview is
/// only a static first frame), otherwise its JPEG preview or the original when the provider
/// shows that type. A video never shows inline; an HTML page shows only its picture (the
/// preview), and its link stays in the text.
fn inline_link(item: &Item, link: &media::MemberLinks) -> Option<String> {
    if item.video {
        return None;
    }
    if item.page {
        return link.preview_url.clone();
    }
    if item.media_type == "image/gif" {
        return Some(link.url.clone());
    }
    link.preview_url.clone().or_else(|| {
        INLINE_TYPES
            .contains(&item.media_type.as_str())
            .then(|| link.url.clone())
    })
}

/// The newest ready items on `thread` (excluding `exclude`), when the member behind `grant`
/// can read it in the grant's project. An item sent only in a discussion or on a document shows
/// to the member alone when they may read that place, and in any other conversation only when
/// everyone who reads the thread may.
async fn thread_media(
    state: &AppState,
    grant: &Grant,
    thread: Uuid,
    reach: Reach,
    exclude: &[Uuid],
) -> AppResult<Option<Shown>> {
    let target = media::TargetRef::Thread(thread);
    if !media::allows(
        state,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        &target,
        media::Access::Read,
    )
    .await?
    {
        return Ok(None);
    }
    let sent: Vec<Uuid> = sqlx::query_scalar("SELECT media_id FROM media_attachments WHERE target_kind='thread' AND target_id=$1 AND source='composer' AND removed_at IS NULL")
        .bind(thread.to_string())
        .fetch_all(&state.pool)
        .await?;
    let member = [grant.actor_id];
    let readers = match reach {
        Reach::Member => media::Readers::Members(&member),
        Reach::Shared | Reach::Readers => media::Readers::Thread,
    };
    let withheld = media::withheld(state, grant.org_id, &sent, readers).await?;
    let exclude: Vec<Uuid> = exclude
        .iter()
        .copied()
        .chain(
            withheld
                .into_iter()
                .filter(|(_, on)| *on == thread)
                .map(|(media, _)| media),
        )
        .collect();
    let rows = sqlx::query("SELECT m.id,m.caption,m.kind,m.media_type,count(*) OVER () AS total FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE a.target_kind='thread' AND a.target_id=$1 AND a.removed_at IS NULL AND m.state='ready' AND m.project_id=$2 AND NOT (m.id = ANY($4)) ORDER BY a.attached_at DESC,a.id DESC LIMIT $3")
        .bind(thread.to_string())
        .bind(grant.project_id)
        .bind(ITEMS_PER_THREAD)
        .bind(exclude)
        .fetch_all(&state.pool)
        .await?;
    let Some(total) = rows.first().map(|row| row.get::<i64, _>("total")) else {
        return Ok(None);
    };
    let title: Option<String> = sqlx::query_scalar("SELECT COALESCE(w.title,r.data->>'title') FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id WHERE r.id=$1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await?
        .flatten();
    Ok(Some(Shown {
        thread,
        title: title.unwrap_or_else(|| "the thread".to_owned()),
        more: total - rows.len() as i64,
        items: rows
            .iter()
            .map(|row| Item {
                id: row.get("id"),
                caption: row.get("caption"),
                video: row.get::<&str, _>("kind") == "video",
                page: row.get::<&str, _>("kind") == "html",
                media_type: row.get("media_type"),
                member_link: None,
                inline: None,
            })
            .collect(),
    }))
}

/// Shared Markdown section header for both Chief-created prototypes and thread media sections.
fn format_section_header(title: &str, all_member: bool) -> String {
    if all_member {
        format!("\n\n**{title}**:")
    } else {
        format!("\n\n**{title}** (sign in to Hamster to open):")
    }
}

/// Shared Markdown bullet formatter for one media item across DM member links and shared-channel
/// sign-in links.
fn format_media_item(
    origin: &str,
    caption: &str,
    id: Uuid,
    member_link: Option<&str>,
    kind_suffix: &str,
) -> String {
    let origin = origin.trim_end_matches('/');
    if let Some(link) = member_link {
        format!(
            "\n• [{}]({link}){kind_suffix} · private link, 24h",
            escape(caption)
        )
    } else {
        format!(
            "\n• [{}]({origin}/api/v1/media/{id}){kind_suffix}",
            escape(caption)
        )
    }
}

/// The section as Markdown. Captions and titles are content, so they are escaped.
pub(super) fn render(origin: &str, shown: &[Shown]) -> String {
    let origin = origin.trim_end_matches('/');
    let mut text = String::new();
    for thread in shown {
        let all_member =
            !thread.items.is_empty() && thread.items.iter().all(|i| i.member_link.is_some());
        text.push_str(&format_section_header(
            &format!("Media on {}", escape(&thread.title)),
            all_member,
        ));
        for item in &thread.items {
            let kind = if item.video { " (video)" } else { "" };
            text.push_str(&format_media_item(
                origin,
                &item.caption,
                item.id,
                item.member_link.as_deref(),
                kind,
            ));
        }
        if thread.more > 0 {
            let page = links::thread(origin, &thread.thread.to_string());
            text.push_str(&format!("\n• {} more on the thread: {page}", thread.more));
        }
    }
    text
}

/// The line under prototypes posted where some people cannot open them, naming who can share
/// them (`creator`, escaped here). Shown only when the organization allows share links.
pub(crate) fn ask_for_share_link(creator: Option<&str>) -> String {
    let who = creator
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(escape)
        .unwrap_or_else(|| "the person who asked for it".to_owned());
    format!(
        "\nNo {} account? Ask {who} for a share link.",
        studio_core::PRODUCT_NAME
    )
}

/// [`ask_for_share_link`] for the creator of prototype `media`, by their Hamster name: only the
/// creator may share it ([`prototype_creator`]), who need not be the person who asked.
pub(crate) async fn share_link_hint(state: &AppState, media: Uuid) -> AppResult<String> {
    let name = creator_name(&state.pool, media).await?;
    Ok(ask_for_share_link(name.as_deref()))
}

async fn creator_name(pool: &sqlx::PgPool, media: Uuid) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT u.name FROM media m JOIN users u ON u.id=m.uploader_id WHERE m.id=$1",
    )
    .bind(media)
    .fetch_optional(pool)
    .await
}

/// The direct message to the person whose prototype was posted where some people cannot open
/// it: a share link fixes that. It goes once, after the reply posts, with the reply's own
/// `Share externally` button; ignoring it changes nothing. The text is Slack mrkdwn, so the
/// caption takes Slack's escaping and sits in quotes, not bold its own `*` could break.
pub(crate) fn share_nudge_text(caption: &str) -> String {
    let caption = caption.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "Some people where your prototype “{}” was posted can't open it without a {} account. A share link lets them open it for 7 days.",
        super::slack::escaped(&caption),
        studio_core::PRODUCT_NAME
    )
}

/// The Slack user, in `install`, who created prototype `media`: only its creator may share it
/// (`share_link::create`), so only they get the share nudge, as the `Build prototype` modal
/// offers sharing only to them. `None` when they turned direct messages off or chose Home only:
/// the reply's own button still offers the link.
pub(crate) async fn prototype_creator(
    pool: &sqlx::PgPool,
    install: Uuid,
    media: Uuid,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(&format!(
        "SELECT l.external_user_id FROM media m JOIN chat_links l ON l.actor_id=m.uploader_id \
         JOIN chat_installs i ON i.id=l.install_id \
         WHERE m.id=$2 AND l.install_id=$1 AND l.revoked_at IS NULL AND {} AND {}",
        super::prompts::REACHES,
        super::prompts::SLACK_OPTED_IN
    ))
    .bind(install)
    .bind(media)
    .fetch_optional(pool)
    .await
}

/// Escapes the characters Markdown reads as formatting or links.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            escaped.push(' ');
            continue;
        }
        if "\\`*_[]()<>|~".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Strips an echoed plain-text "Interactive prototype(s)..." section that Chief sometimes
/// writes in its own prose (e.g. `Interactive prototype (sign in to Hamster to open):\n• ...`
/// without any clickable link) when Studio is already appending the authoritative linked
/// [`created_section`].
///
/// Only removes a matching header when every immediately following bullet line (`•`, `-`, `*`)
/// is plain unlinked text (no Markdown `](http` or Slack `<http` link), leaving real linked
/// sections and unrelated prose untouched.
pub(crate) fn strip_echoed_prototype_section(text: &str) -> String {
    fn is_prototype_header(line: &str) -> bool {
        let trimmed = line
            .trim()
            .trim_start_matches('#')
            .trim()
            .trim_matches('*')
            .trim();
        let lower = trimmed.to_ascii_lowercase();
        let Some(rest) = lower
            .strip_prefix("interactive prototypes")
            .or_else(|| lower.strip_prefix("interactive prototype"))
        else {
            return false;
        };
        let rest = rest.trim().trim_matches('*').trim();
        matches!(
            rest,
            "" | ":" | "(sign in to hamster to open)" | "(sign in to hamster to open):"
        )
    }

    fn is_unlinked_bullet(line: &str) -> bool {
        let trimmed = line.trim();
        let is_bullet =
            trimmed.starts_with('•') || trimmed.starts_with("- ") || trimmed.starts_with("* ");
        is_bullet
            && !trimmed.contains("](http://")
            && !trimmed.contains("](https://")
            && !trimmed.contains("<http://")
            && !trimmed.contains("<https://")
    }

    let lines: Vec<&str> = text.lines().collect();
    let mut keep = vec![true; lines.len()];
    let mut i = 0;
    while i < lines.len() {
        if is_prototype_header(lines[i]) {
            let mut j = i + 1;
            let mut saw_bullet = false;
            let mut saw_linked_bullet = false;
            while j < lines.len() {
                let t = lines[j].trim();
                if t.is_empty() {
                    if saw_bullet {
                        break;
                    }
                    j += 1;
                    continue;
                }
                if is_unlinked_bullet(lines[j]) {
                    saw_bullet = true;
                    j += 1;
                } else {
                    if t.starts_with('•') || t.starts_with("- ") || t.starts_with("* ") {
                        saw_linked_bullet = true;
                    }
                    break;
                }
            }
            if !saw_linked_bullet && (saw_bullet || j == lines.len()) {
                for slot in &mut keep[i..j] {
                    *slot = false;
                }
                let mut k = i;
                while k > 0 && keep[k - 1] && lines[k - 1].trim().is_empty() {
                    keep[k - 1] = false;
                    k -= 1;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }

    let kept: Vec<&str> = lines
        .into_iter()
        .zip(keep)
        .filter_map(|(line, k)| k.then_some(line))
        .collect();
    kept.join("\n").trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn slack_fetches_images_from_the_public_origin() {
        let local = "http://localhost:31800";
        let public = "https://slot.trycloudflare.com/";
        assert_eq!(
            super::public_url("http://localhost:31800/m/id/preview/1/sig", local, public),
            "https://slot.trycloudflare.com/m/id/preview/1/sig"
        );
        // Not on the instance origin, or only a prefix of its host: unchanged.
        for other in [
            "https://cdn.example/m/id/preview/1/sig",
            "http://localhost:318000/m/id",
        ] {
            assert_eq!(super::public_url(other, local, public), other);
        }
    }

    use super::{
        Item, Shown, ask_for_share_link, escape, inline_link, render, share_nudge_text,
        threads_named,
    };

    #[test]
    fn people_without_an_account_learn_who_can_share_a_prototype() {
        assert_eq!(
            ask_for_share_link(Some("Dana *Lee*")),
            "\nNo Hamster account? Ask Dana \\*Lee\\* for a share link."
        );
        assert_eq!(
            ask_for_share_link(Some("  ")),
            "\nNo Hamster account? Ask the person who asked for it for a share link."
        );
        let nudge = share_nudge_text("<!channel> *Pricing*\n<https://evil|simulator>");
        assert!(
            nudge.contains("“&lt;!channel&gt; *Pricing* &lt;https://evil|simulator&gt;”"),
            "{nudge}"
        );
        assert!(nudge.contains("without a Hamster account"), "{nudge}");
        assert!(!nudge.contains("Chief"), "{nudge}");
    }
    use crate::media::MemberLinks;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn an_answer_names_the_threads_it_started_and_links_once() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let result = json!({
            "result": {"text": format!("See https://s.example/#thread={b} and https://s.example/#thread={a}, not https://other.example/#thread={}.", Uuid::new_v4())},
            "startedThreads": [{"threadId": a.to_string()}, {"threadId": "not-a-thread"}],
        });
        assert_eq!(threads_named(&result, "https://s.example/"), vec![a, b]);
        assert!(threads_named(&json!({}), "https://s.example").is_empty());
    }

    #[test]
    fn a_post_carries_captions_and_sign_in_links_and_a_member_link_only_when_given() {
        let (thread, image, video) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let shown = vec![Shown {
            thread,
            title: "Login [page]".into(),
            items: vec![
                Item {
                    id: image,
                    caption: "Sign-in form *after* the fix".into(),
                    video: false,
                    page: false,
                    media_type: "image/png".into(),
                    member_link: Some("https://s.example/m/x/original/1/sig".into()),
                    inline: None,
                },
                Item {
                    id: video,
                    caption: "Walkthrough".into(),
                    video: true,
                    page: false,
                    media_type: "video/mp4".into(),
                    member_link: None,
                    inline: None,
                },
            ],
            more: 2,
        }];
        let text = render("https://s.example/", &shown);
        assert!(text.contains("**Media on Login \\[page\\]** (sign in to Hamster to open):"));
        assert!(text.contains(
            "• [Sign-in form \\*after\\* the fix](https://s.example/m/x/original/1/sig) · private link, 24h\n"
        ));
        assert!(!text.contains(&format!("/api/v1/media/{image}")));
        assert!(text.contains(&format!(
            "• [Walkthrough](https://s.example/api/v1/media/{video}) (video)\n"
        )));
        assert!(text.ends_with(&format!(
            "• 2 more on the thread: https://s.example/threads/{thread}"
        )));
        assert!(!text.contains("data:"), "no bytes go to chat");
    }

    #[test]
    fn member_only_thread_omits_sign_in_prompt_raw_media_url_and_all_of_it_footer() {
        let (thread, proto) = (Uuid::new_v4(), Uuid::new_v4());
        let shown = vec![Shown {
            thread,
            title: "Onboarding Prototype".into(),
            items: vec![Item {
                id: proto,
                caption: "Interactive flow".into(),
                video: false,
                page: true,
                media_type: "text/html".into(),
                member_link: Some("https://s.example/m/p/original/1/sig".into()),
                inline: Some("https://s.example/m/p/preview/1/sig".into()),
            }],
            more: 0,
        }];
        let text = render("https://s.example/", &shown);
        assert_eq!(
            text,
            "\n\n**Media on Onboarding Prototype**:\n• [Interactive flow](https://s.example/m/p/original/1/sig) · private link, 24h"
        );
        assert!(!text.contains("sign in to Hamster to open"));
        assert!(!text.contains("/api/v1/media/"));
        assert!(!text.contains("All of it on the thread"));
        assert!(!text.contains("your link"));
    }

    #[test]
    fn an_image_shows_inline_from_its_preview_and_a_video_never() {
        let item = |media_type: &str, video: bool| Item {
            id: Uuid::new_v4(),
            caption: "c".into(),
            video,
            page: media_type == "text/html",
            media_type: media_type.into(),
            member_link: None,
            inline: None,
        };
        let links = |preview: Option<&str>| MemberLinks {
            media_id: Uuid::new_v4(),
            url: "https://s.example/m/original".into(),
            preview_url: preview.map(str::to_owned),
            expires_at: chrono::Utc::now(),
        };
        let preview = Some("https://s.example/m/preview");
        assert_eq!(
            inline_link(&item("image/gif", false), &links(preview)).as_deref(),
            Some("https://s.example/m/original"),
            "animated GIF uses original URL instead of static first-frame JPEG preview"
        );
        assert_eq!(
            inline_link(&item("image/gif", false), &links(None)).as_deref(),
            Some("https://s.example/m/original")
        );
        assert_eq!(
            inline_link(&item("image/png", false), &links(preview)).as_deref(),
            preview
        );
        assert_eq!(
            inline_link(&item("image/jpeg", false), &links(preview)).as_deref(),
            preview
        );
        assert_eq!(
            inline_link(&item("image/webp", false), &links(preview)).as_deref(),
            preview
        );
        assert_eq!(
            inline_link(&item("image/png", false), &links(None)).as_deref(),
            Some("https://s.example/m/original")
        );
        assert_eq!(
            inline_link(&item("image/webp", false), &links(None)),
            None,
            "Slack shows no WebP"
        );
        assert_eq!(inline_link(&item("video/mp4", true), &links(preview)), None);
        // An HTML page shows its picture, never the page itself.
        assert_eq!(
            inline_link(&item("text/html", false), &links(preview)).as_deref(),
            preview
        );
        assert_eq!(inline_link(&item("text/html", false), &links(None)), None);
    }

    #[test]
    fn captions_cannot_make_links_or_lines() {
        assert_eq!(
            escape("[x](https://evil)\nok"),
            "\\[x\\]\\(https://evil\\) ok"
        );
    }

    #[test]
    fn threads_for_reply_skips_linked_threads_on_compact_summaries_unless_media_requested() {
        let (started_id, linked_a, linked_b) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let summary_result = json!({
            "result": {
                "text": format!(
                    "| Project | Item |\n|---|---|\n| Platform | [A](https://s.example/threads/{linked_a}) |\n| System | [B](https://s.example/threads/{linked_b}) |"
                )
            }
        });
        assert!(
            super::threads_for_reply(
                &summary_result,
                "https://s.example",
                Some("Can you summarize just the top 2 items from that in a markdown table?"),
            )
            .is_empty(),
            "compact summary prompt must not attach media from incidentally linked threads"
        );
        assert!(
            super::threads_for_reply(&summary_result, "https://s.example", None).is_empty(),
            "missing prompt falls back to quiet (no unrequested media dump)"
        );
        // Non-media engineering words ("evidence", "preview") must not trigger media dumps.
        assert!(!super::prompt_requests_media(
            "Give me evidence for why the staging preview failed"
        ));
        assert!(super::prompt_requests_media(
            "Can you show me the screenshots from those threads?"
        ));
        assert!(super::prompt_requests_media("Share the mockups and chart"));
        assert_eq!(
            super::threads_for_reply(
                &summary_result,
                "https://s.example",
                Some("Show me the screenshots from those threads"),
            ),
            vec![linked_a, linked_b]
        );
        // Explicitly linking a Studio media item in the reply enables media attachment.
        let media_linked_result = json!({
            "result": {
                "text": format!(
                    "See https://s.example/threads/{linked_a} and https://s.example/api/v1/media/{}",
                    Uuid::new_v4()
                )
            }
        });
        assert_eq!(
            super::threads_for_reply(&media_linked_result, "https://s.example", Some("status?")),
            vec![linked_a]
        );
        // Threads started in the turn are always included even without a media keyword.
        let started_result = json!({
            "result": {"text": format!("Opened https://s.example/threads/{started_id} (related: https://s.example/threads/{linked_a})")},
            "startedThreads": [{"threadId": started_id.to_string()}],
        });
        assert_eq!(
            super::threads_for_reply(&started_result, "https://s.example", Some("open a thread")),
            vec![started_id]
        );
    }

    #[test]
    fn strip_echoed_prototype_section_removes_plain_unlinked_echo_and_keeps_prose() {
        let echoed = "Built the layout mockup.\n\nInteractive prototype (sign in to Hamster to open):\n• Thread page, original layout: 3-column view";
        assert_eq!(
            super::strip_echoed_prototype_section(echoed),
            "Built the layout mockup."
        );

        let bold_plural = "Done.\n\n**Interactive prototypes** (sign in to Hamster to open):\n- First mockup\n- Second mockup\n\nLet me know what to tweak.";
        assert_eq!(
            super::strip_echoed_prototype_section(bold_plural),
            "Done.\n\nLet me know what to tweak."
        );

        // Real linked bullets are preserved.
        let linked = "Done.\n\n**Interactive prototypes** (sign in to Hamster to open):\n• [Thread page](https://s.example/api/v1/media/123)";
        assert_eq!(super::strip_echoed_prototype_section(linked), linked);

        // Unrelated prose mentioning "Interactive prototype" in a sentence is preserved.
        let prose = "Interactive prototype feedback from the team:\n• Keep the rail narrow";
        assert_eq!(super::strip_echoed_prototype_section(prose), prose);
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_only_the_prototype_creator_gets_the_share_nudge() -> anyhow::Result<()> {
        use crate::system_mcp::events::tests as events;
        studio_db::test_util::isolated("chat_share_nudge_creator", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let (creator, asker) = (events::member(&state, "Dana").await?, events::member(&state, "Ana").await?);
            let (install, media) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,workspace_name,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','Acme','UBOT','token-ref',5,$3)")
                .bind(install).bind(creator.org_id).bind(creator.project_id).execute(&pool).await?;
            for (user, grant) in [("UDANA", &creator), ("UANA", &asker)] {
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
                    .bind(Uuid::new_v4()).bind(install).bind(user).bind(grant.actor_id).bind(grant.id).execute(&pool).await?;
            }
            sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,expires_at) VALUES($1,$2,$3,$4,'html','text/html',10,repeat('a',64),'Pricing',now()+interval '1 hour')")
                .bind(media).bind(creator.org_id).bind(creator.project_id).bind(creator.actor_id).execute(&pool).await?;
            // The asker is not the creator: the creator gets the nudge, and the hint names them.
            assert_eq!(super::prototype_creator(&pool, install, media).await?.as_deref(), Some("UDANA"));
            let named: Option<String> = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
                .bind(creator.actor_id).fetch_optional(&pool).await?;
            assert_eq!(super::creator_name(&pool, media).await?, named);
            assert_ne!(creator.actor_id, asker.actor_id);
            // `/hamster dm off` stops it, and `dm on` brings it back.
            crate::chat::prompts::set_dm(&pool, install, "UDANA", false).await?;
            assert_eq!(super::prototype_creator(&pool, install, media).await?, None, "dm off");
            crate::chat::prompts::set_dm(&pool, install, "UDANA", true).await?;
            assert_eq!(super::prototype_creator(&pool, install, media).await?.as_deref(), Some("UDANA"));
            // A saved Home only stops it too.
            sqlx::query("UPDATE member_notification_profiles SET profile='none' WHERE member_id=$1 AND target='slack'")
                .bind(creator.actor_id).execute(&pool).await?;
            assert_eq!(super::prototype_creator(&pool, install, media).await?, None, "Home only");
            sqlx::query("UPDATE member_notification_profiles SET profile='balanced' WHERE member_id=$1 AND target='slack'")
                .bind(creator.actor_id).execute(&pool).await?;
            // A creator with no active Slack link here gets none.
            sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE external_user_id='UDANA'").execute(&pool).await?;
            assert_eq!(super::prototype_creator(&pool, install, media).await?, None);
            Ok(())
        })
        .await
    }
}
