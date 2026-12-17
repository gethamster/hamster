//! The images Home shows: the pulse, the build pipeline, the shipped timeline, avatars and
//! kind icons. Each card brings its own dark surface, so it reads the same in Slack's light
//! and dark themes; avatars and icons are opaque shapes on a transparent ground.
//!
//! Slack shows an image block at most about 560 points wide, so cards are laid out at that
//! width (drawn at twice the size for sharp screens) and no label is smaller than 12 points.
pub(super) use super::canvas::Rgba;
use super::canvas::{Canvas, Weight, alpha, rgb};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
};

const SCALE: f32 = 2.0;
const WIDTH: f32 = 560.0;
const PAD: f32 = 24.0;
const INK: Rgba = rgb(0xf5f7fa);
const MUTED: Rgba = rgb(0xa9b4c4);
const FAINT: Rgba = rgb(0x6b7687);
const SURFACE_FROM: Rgba = rgb(0x1c2333);
const SURFACE_TO: Rgba = rgb(0x152b28);
pub(super) const AMBER: Rgba = rgb(0xf2c744);
pub(super) const BLUE: Rgba = rgb(0x5aa9ff);
pub(super) const GREEN: Rgba = rgb(0x2bd98b);

/// Names the stages a thread moves through, in order.
pub(super) const STAGES: [&str; 4] = ["Shape", "Build", "Review", "Live"];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Pulse {
    pub(super) project: String,
    pub(super) person: String,
    pub(super) date: String,
    pub(super) needs: usize,
    pub(super) oldest: Option<String>,
    pub(super) building: usize,
    pub(super) freshest: Option<String>,
    pub(super) merged_today: usize,
    /// Merged per day, oldest first, ending today, with each day's one-letter label.
    pub(super) week: Vec<(String, usize)>,
}

fn surface(height: f32) -> Canvas {
    let mut canvas = Canvas::new(WIDTH, height, SCALE);
    canvas.gradient((0.0, 0.0, WIDTH, height), 16.0, SURFACE_FROM, SURFACE_TO);
    canvas
}

/// A card's heading: an uppercase title on the left and a note on the right.
fn heading(c: &mut Canvas, title: &str, note: &str, note_color: Rgba) {
    let note_width = c.text_width(note, 13.0, Weight::Bold);
    let title = c.fit(
        &title.to_uppercase(),
        13.0,
        Weight::Bold,
        WIDTH - 2.0 * PAD - note_width - 16.0,
    );
    c.text((PAD, 34.0), &title, 13.0, Weight::Bold, MUTED);
    c.text_right((WIDTH - PAD, 34.0), note, 13.0, Weight::Bold, note_color);
}

/// The top of Home: three counts, then the seven-day merged trend across the full width.
pub(super) fn pulse(p: &Pulse) -> Vec<u8> {
    let mut c = surface(300.0);
    heading(
        &mut c,
        &format!("{} · pulse", p.project),
        &format!("{} · {}", p.person, p.date),
        MUTED,
    );

    let stats = [
        (
            p.needs,
            "need you",
            p.oldest.as_ref().map(|o| format!("oldest {o}")),
            AMBER,
        ),
        (
            p.building,
            "building now",
            p.freshest.as_ref().map(|f| format!("latest {f}")),
            BLUE,
        ),
        (
            p.merged_today,
            "merged today",
            Some(format!(
                "{} this week",
                p.week.iter().map(|d| d.1).sum::<usize>()
            )),
            GREEN,
        ),
    ];
    let column = (WIDTH - 2.0 * PAD) / 3.0;
    for (i, (count, label, detail, color)) in stats.into_iter().enumerate() {
        let x = PAD + i as f32 * column;
        let number_color = if count == 0 {
            MUTED
        } else if i == 0 {
            AMBER
        } else {
            INK
        };
        c.text(
            (x, 100.0),
            &count.to_string(),
            48.0,
            Weight::Bold,
            number_color,
        );
        c.circle(x + 5.0, 121.0, 5.0, color);
        c.text((x + 16.0, 127.0), label, 16.0, Weight::Bold, INK);
        if let Some(detail) = detail {
            let detail = c.fit(&detail, 13.0, Weight::Regular, column - 12.0);
            c.text((x, 148.0), &detail, 13.0, Weight::Regular, MUTED);
        }
    }

    c.rect(PAD, 170.0, WIDTH - 2.0 * PAD, 1.0, 0.0, alpha(INK, 30));
    c.text(
        (PAD, 196.0),
        "Merged · last 7 days",
        13.0,
        Weight::Bold,
        MUTED,
    );
    let (left, right, top, bottom) = (PAD, WIDTH - PAD, 214.0, 268.0);
    let max = p.week.iter().map(|d| d.1).max().unwrap_or(0).max(1) as f32;
    let slot = (right - left) / p.week.len().max(1) as f32;
    let bar = (slot * 0.62).min(48.0);
    for (i, (label, count)) in p.week.iter().enumerate() {
        let cx = left + slot * (i as f32 + 0.5);
        let today = i + 1 == p.week.len();
        let height = if *count == 0 {
            3.0
        } else {
            ((*count as f32 / max) * (bottom - top - 18.0)).max(8.0)
        };
        let color = if today { GREEN } else { alpha(GREEN, 130) };
        c.rect(
            cx - bar / 2.0,
            bottom - height,
            bar,
            height,
            5.0_f32.min(height / 2.0),
            color,
        );
        if *count > 0 {
            c.text_centered(
                (cx, bottom - height - 6.0),
                &count.to_string(),
                13.0,
                Weight::Bold,
                if today { INK } else { MUTED },
            );
        }
        let weight = if today { Weight::Bold } else { Weight::Regular };
        c.text_centered(
            (cx, bottom + 20.0),
            label,
            13.0,
            weight,
            if today { INK } else { FAINT },
        );
    }
    c.png()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Build {
    pub(super) title: String,
    /// Index into [`STAGES`] of the current stage.
    pub(super) stage: usize,
    pub(super) detail: String,
}

/// The Building tab's pipeline: one lane per thread, its title on a line of its own and its
/// stage track across the full width beneath.
pub(super) fn pipeline(builds: &[Build]) -> Vec<u8> {
    let lane = 84.0;
    let height = 52.0 + lane * builds.len().max(1) as f32 + 8.0;
    let mut c = surface(height);
    heading(
        &mut c,
        "In flight",
        &format!("{} building", builds.len()),
        BLUE,
    );
    if builds.is_empty() {
        c.text(
            (PAD, 84.0),
            "Nothing is building right now.",
            15.0,
            Weight::Regular,
            MUTED,
        );
    }
    let seg = (WIDTH - 2.0 * PAD) / STAGES.len() as f32;
    for (row, build) in builds.iter().enumerate() {
        let y = 48.0 + lane * row as f32;
        if row > 0 {
            c.rect(PAD, y, WIDTH - 2.0 * PAD, 1.0, 0.0, alpha(INK, 22));
        }
        let stage = STAGES[build.stage.min(STAGES.len() - 1)];
        let stage_width = c.text_width(stage, 13.0, Weight::Bold);
        c.text_right((WIDTH - PAD, y + 26.0), stage, 13.0, Weight::Bold, BLUE);
        let title = c.fit(
            &build.title,
            15.0,
            Weight::Bold,
            WIDTH - 2.0 * PAD - stage_width - 16.0,
        );
        c.text((PAD, y + 26.0), &title, 15.0, Weight::Bold, INK);
        let detail = c.fit(&build.detail, 13.0, Weight::Regular, WIDTH - 2.0 * PAD);
        c.text((PAD, y + 46.0), &detail, 13.0, Weight::Regular, MUTED);
        let cy = y + 66.0;
        for i in 0..STAGES.len() {
            let x = PAD + seg * i as f32 + 3.0;
            let w = seg - 6.0;
            if i < build.stage {
                c.rect(x, cy - 4.0, w, 8.0, 4.0, alpha(GREEN, 170));
            } else if i == build.stage {
                c.rect(x, cy - 4.0, w, 8.0, 4.0, alpha(BLUE, 60));
                c.rect(x, cy - 4.0, w * 0.55, 8.0, 4.0, BLUE);
                c.circle(x + w * 0.55, cy, 6.0, BLUE);
                c.ring(x + w * 0.55, cy, 10.0, 2.0, alpha(BLUE, 90));
            } else {
                c.rect(x, cy - 4.0, w, 8.0, 4.0, alpha(INK, 26));
            }
        }
    }
    c.png()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Shipped {
    /// Per day, oldest first, ending today: the colours of who merged each change.
    pub(super) days: Vec<(String, Vec<Rgba>)>,
    pub(super) total: usize,
    pub(super) people: Vec<(String, Rgba, usize)>,
}

/// The Shipped tab's timeline: a block per merged change, stacked by day, coloured by author.
pub(super) fn shipped(s: &Shipped) -> Vec<u8> {
    let mut c = surface(232.0);
    heading(
        &mut c,
        "Shipped · last 14 days",
        &format!("{} merged", s.total),
        GREEN,
    );
    let mut x = PAD;
    for (name, color, count) in s.people.iter().take(5) {
        c.circle(x + 5.0, 59.0, 5.0, *color);
        let label = format!("{name} {count}");
        x += 16.0 + c.text((x + 15.0, 64.0), &label, 13.0, Weight::Regular, INK) + 14.0;
    }
    let (left, right, base) = (PAD, WIDTH - PAD, 192.0);
    let slot = (right - left) / s.days.len().max(1) as f32;
    let (block, step) = ((slot * 0.7).min(34.0), 19.0);
    for (i, (label, dots)) in s.days.iter().enumerate() {
        let cx = left + slot * (i as f32 + 0.5);
        let today = i + 1 == s.days.len();
        // A faint column per day, so quiet days still read as days.
        c.rect(
            cx - block / 2.0,
            base - 5.0 * step,
            block,
            5.0 * step - 3.0,
            4.0,
            alpha(INK, if today { 18 } else { 9 }),
        );
        for (j, color) in dots.iter().take(5).enumerate() {
            c.rect(
                cx - block / 2.0,
                base - (j as f32 + 1.0) * step,
                block,
                step - 3.0,
                4.0,
                *color,
            );
        }
        if dots.len() > 5 {
            c.text_centered(
                (cx, base - 5.0 * step - 6.0),
                &format!("+{}", dots.len() - 5),
                12.0,
                Weight::Bold,
                MUTED,
            );
        }
        if i % 2 == (s.days.len() - 1) % 2 {
            let weight = if today { Weight::Bold } else { Weight::Regular };
            c.text_centered(
                (cx, base + 22.0),
                label,
                13.0,
                weight,
                if today { INK } else { FAINT },
            );
        }
    }
    c.png()
}

/// A palette of avatar colours that read on both Slack themes.
const PALETTE: [u32; 8] = [
    0x4a9ee8, 0xe8912d, 0x9b59b6, 0x2bac76, 0xe0566b, 0x16a3a3, 0xd4a20c, 0x6c7ae0,
];

/// The `i`th distinct palette colour, for legends that must not repeat a colour.
pub(super) fn palette(i: usize) -> Rgba {
    rgb(PALETTE[i % PALETTE.len()])
}

pub(super) fn color_for(name: &str) -> Rgba {
    let hash = name.bytes().fold(2166136261u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(16777619)
    });
    rgb(PALETTE[(hash as usize) % PALETTE.len()])
}

pub(super) fn initials(name: &str) -> String {
    let mut letters = name
        .split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
        .flat_map(char::to_uppercase);
    let first = letters.next();
    let last = letters.last();
    first.into_iter().chain(last).collect::<String>()
}

/// A round avatar with the person's initials.
pub(super) fn avatar(name: &str) -> Vec<u8> {
    let mut c = Canvas::new(48.0, 48.0, 2.0);
    c.circle(24.0, 24.0, 24.0, color_for(name));
    let text = initials(name);
    let size = if text.chars().count() > 1 { 19.0 } else { 22.0 };
    c.text_centered(
        (24.0, 24.0 + size * 0.36),
        &text,
        size,
        Weight::Bold,
        rgb(0xffffff),
    );
    c.png()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Decision,
    Change,
    Question,
    Build,
    Shipped,
    Thread,
    Message,
}

impl Kind {
    pub(super) const ALL: [Kind; 7] = [
        Self::Decision,
        Self::Change,
        Self::Question,
        Self::Build,
        Self::Shipped,
        Self::Thread,
        Self::Message,
    ];

    fn index(self) -> usize {
        match self {
            Self::Decision => 0,
            Self::Change => 1,
            Self::Question => 2,
            Self::Build => 3,
            Self::Shipped => 4,
            Self::Thread => 5,
            Self::Message => 6,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Decision => "Decision",
            Self::Change => "Change",
            Self::Question => "Question",
            Self::Build => "Building",
            Self::Shipped => "Shipped",
            Self::Thread => "Thread",
            Self::Message => "Message",
        }
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Change => "change",
            Self::Question => "question",
            Self::Build => "build",
            Self::Shipped => "shipped",
            Self::Thread => "thread",
            Self::Message => "message",
        }
    }
}

/// Static PNG bytes and their SHA-256 digest, encoded once per process.
pub(super) struct CachedPng {
    pub(super) bytes: Vec<u8>,
    pub(super) sha256: [u8; 32],
}

/// Bounded LRU cache of rendered chart & avatar PNG bytes (no Slack file IDs: `images::UPLOADED`
/// remains the single source of truth for Slack uploads and `images::forget` recovery).
const MAX_RENDERED_CHARTS: usize = 128;

#[derive(PartialEq, Eq, Hash)]
enum ChartKey {
    Pulse(Pulse),
    Pipeline(Vec<Build>),
    Shipped(Shipped),
    Avatar(String),
}

#[derive(Default)]
struct RenderedCharts {
    entries: HashMap<ChartKey, (Arc<CachedPng>, u64)>,
    tick: u64,
}

static RENDERED_CHARTS: LazyLock<Mutex<RenderedCharts>> = LazyLock::new(Mutex::default);

fn cached_chart(key: ChartKey, render: impl FnOnce(&ChartKey) -> Vec<u8>) -> Arc<CachedPng> {
    {
        let mut cache = RENDERED_CHARTS
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        cache.tick += 1;
        let tick = cache.tick;
        if let Some((png, used)) = cache.entries.get_mut(&key) {
            *used = tick;
            return Arc::clone(png);
        }
    }
    let bytes = render(&key);
    let sha256 = Sha256::digest(&bytes).into();
    let png = Arc::new(CachedPng { bytes, sha256 });
    let mut cache = RENDERED_CHARTS
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    cache.tick += 1;
    let tick = cache.tick;
    if !cache.entries.contains_key(&key) && cache.entries.len() >= MAX_RENDERED_CHARTS {
        let min_tick = cache
            .entries
            .values()
            .map(|(_, used)| *used)
            .min()
            .unwrap_or(0);
        let mut removed = false;
        cache.entries.retain(|_, (_, used)| {
            if !removed && *used == min_tick {
                removed = true;
                false
            } else {
                true
            }
        });
    }
    cache.entries.insert(key, (Arc::clone(&png), tick));
    png
}

pub(super) fn pulse_cached(input: Pulse) -> Arc<CachedPng> {
    cached_chart(ChartKey::Pulse(input), |k| match k {
        ChartKey::Pulse(p) => pulse(p),
        _ => unreachable!(),
    })
}

pub(super) fn pipeline_cached(builds: Vec<Build>) -> Arc<CachedPng> {
    cached_chart(ChartKey::Pipeline(builds), |k| match k {
        ChartKey::Pipeline(b) => pipeline(b),
        _ => unreachable!(),
    })
}

pub(super) fn shipped_cached(input: Shipped) -> Arc<CachedPng> {
    cached_chart(ChartKey::Shipped(input), |k| match k {
        ChartKey::Shipped(s) => shipped(s),
        _ => unreachable!(),
    })
}

pub(super) fn avatar_cached(name: &str) -> Arc<CachedPng> {
    cached_chart(ChartKey::Avatar(name.to_owned()), |k| match k {
        ChartKey::Avatar(n) => avatar(n),
        _ => unreachable!(),
    })
}

static KIND_ICONS: LazyLock<[CachedPng; 7]> = LazyLock::new(|| {
    Kind::ALL.map(|kind| {
        let bytes = render_kind_icon(kind);
        let sha256 = Sha256::digest(&bytes).into();
        CachedPng { bytes, sha256 }
    })
});

/// Pre-encoded kind icon PNG bytes and SHA-256 digest (never re-encoded on CPU).
pub(super) fn kind_icon_cached(kind: Kind) -> &'static CachedPng {
    &KIND_ICONS[kind.index()]
}

/// A rounded tile with a glyph for each kind of row.
#[cfg(test)]
pub(super) fn kind_icon(kind: Kind) -> Vec<u8> {
    kind_icon_cached(kind).bytes.clone()
}

fn render_kind_icon(kind: Kind) -> Vec<u8> {
    let white = rgb(0xffffff);
    let mut c = Canvas::new(48.0, 48.0, 2.0);
    let tile = match kind {
        Kind::Decision => rgb(0x7c5cff),
        Kind::Change => rgb(0x2f81f7),
        Kind::Question => rgb(0xe8912d),
        Kind::Build => rgb(0x16a3a3),
        Kind::Shipped => rgb(0x2bac76),
        Kind::Thread => rgb(0x6b7385),
        Kind::Message => rgb(0xd6457a),
    };
    c.rect(0.0, 0.0, 48.0, 48.0, 12.0, tile);
    match kind {
        Kind::Decision => {
            // A signpost: a pole with two arrows.
            c.line((24.0, 12.0), (24.0, 37.0), 3.5, white);
            c.rect(14.0, 13.0, 20.0, 8.0, 2.0, white);
            c.rect(16.0, 24.0, 20.0, 8.0, 2.0, white);
        }
        Kind::Change => {
            c.ring(17.0, 14.0, 4.0, 3.0, white);
            c.ring(17.0, 34.0, 4.0, 3.0, white);
            c.ring(32.0, 24.0, 4.0, 3.0, white);
            c.line((17.0, 18.5), (17.0, 29.5), 3.0, white);
            c.line((20.0, 17.0), (28.5, 22.0), 3.0, white);
        }
        Kind::Question => c.text_centered((24.0, 33.0), "?", 28.0, Weight::Bold, white),
        Kind::Build => {
            c.ring(24.0, 24.0, 11.0, 3.5, alpha(white, 90));
            c.line((24.0, 13.0), (24.0, 24.0), 3.5, white);
            c.line((24.0, 24.0), (31.0, 28.0), 3.5, white);
        }
        Kind::Shipped => {
            c.line((14.0, 25.0), (21.0, 32.0), 4.0, white);
            c.line((21.0, 32.0), (34.0, 16.0), 4.0, white);
        }
        Kind::Thread => {
            c.rect(12.0, 14.0, 24.0, 4.0, 2.0, white);
            c.rect(12.0, 22.0, 18.0, 4.0, 2.0, white);
            c.rect(12.0, 30.0, 21.0, 4.0, 2.0, white);
        }
        Kind::Message => {
            // A speech bubble with its tail.
            c.rect(11.0, 13.0, 26.0, 18.0, 5.0, white);
            c.line((18.0, 30.0), (18.0, 36.0), 4.0, white);
        }
    }
    c.png()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decodes(png: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory(png).expect("png");
        (image.width(), image.height())
    }

    #[test]
    fn every_image_renders_at_twice_its_size() {
        let week = ["W", "T", "F", "S", "S", "M", "T"]
            .iter()
            .zip([1, 0, 3, 0, 0, 2, 4])
            .map(|(d, n)| (d.to_string(), n))
            .collect();
        let pulse_png = pulse(&Pulse {
            project: "System".into(),
            person: "Max".into(),
            date: "Tue 16 Dec".into(),
            needs: 4,
            oldest: Some("2 d".into()),
            building: 3,
            freshest: Some("< 1 h ago".into()),
            merged_today: 4,
            week,
        });
        assert_eq!(decodes(&pulse_png), (1120, 600));
        let builds = [Build {
            title: "Deliveries fail with the model refused".into(),
            stage: 1,
            detail: "updated < 1 h ago".into(),
        }];
        assert_eq!(decodes(&pipeline(&builds)).0, 1120);
        let days = (0..14)
            .map(|i| (i.to_string(), vec![color_for("Edwin"); i % 3]))
            .collect();
        let shipped_png = shipped(&Shipped {
            days,
            total: 13,
            people: vec![("Edwin".into(), color_for("Edwin"), 13)],
        });
        assert_eq!(decodes(&shipped_png).0, 1120);
        assert_eq!(decodes(&avatar("Edwin Chow")), (96, 96));
        assert_eq!(decodes(&kind_icon(Kind::Change)), (96, 96));
        assert_eq!(initials("Edwin Chow"), "EC");
        assert_eq!(initials("max"), "M");
    }

    #[test]
    fn kind_icons_are_cached_in_lazy_lock_with_matching_sha256() {
        for kind in Kind::ALL {
            let first = kind_icon_cached(kind);
            let second = kind_icon_cached(kind);
            assert!(std::ptr::eq(first, second), "{kind:?} must not re-encode");
            let digest: [u8; 32] = Sha256::digest(&first.bytes).into();
            assert_eq!(first.sha256, digest);
            assert_eq!(decodes(&first.bytes), (96, 96));
        }
    }

    #[test]
    fn pulse_and_pipeline_pngs_are_byte_identical_across_sub_hour_minute_ticks() {
        let now = chrono::Utc::now();
        let t_4m = now - chrono::Duration::minutes(4);
        let t_47m = now - chrono::Duration::minutes(47);
        let make_pulse = |at| {
            pulse(&Pulse {
                project: "System".into(),
                person: "Edwin".into(),
                date: "Wed 17 Dec".into(),
                needs: 2,
                oldest: Some(super::super::model::chart_age(at, now)),
                building: 1,
                freshest: Some(format!("{} ago", super::super::model::chart_age(at, now))),
                merged_today: 1,
                week: vec![("W".into(), 1)],
            })
        };
        assert_eq!(make_pulse(t_4m), make_pulse(t_47m));

        let make_pipeline = |at| {
            pipeline(&[Build {
                title: "Slack Home perf".into(),
                stage: 1,
                detail: format!("Edwin · {}", super::super::model::chart_freshness(at, now)),
            }])
        };
        assert_eq!(make_pipeline(t_4m), make_pipeline(t_47m));
    }
}
