//! The images Home shows: the pulse band and avatars. The pulse brings its own dark surface,
//! so it reads the same in Slack's light and dark themes; avatars are opaque circles on a
//! transparent ground.
//!
//! Slack shows an image block at most about 560 points wide, so the pulse is laid out at that
//! width (drawn at twice the size for sharp screens) and no label is smaller than 12 points.
use super::canvas::{Canvas, Rgba, Weight, alpha, rgb};
use crate::chat::status::{PulseGlyph, Status};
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
const AMBER: Rgba = rgb(0xf2c744);
const BLUE: Rgba = rgb(0x5aa9ff);
const GREEN: Rgba = rgb(0x2bd98b);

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
    // Square: Slack rounds an image to its own corners.
    canvas.gradient((0.0, 0.0, WIDTH, height), 0.0, SURFACE_FROM, SURFACE_TO);
    canvas
}

/// The top of Home: one short band with the three counts on the left and the seven-day
/// merged trend on the right, so the list starts near the top of the tab.
pub(super) fn pulse(p: &Pulse) -> Vec<u8> {
    const HEIGHT: f32 = 132.0;
    let mut c = surface(HEIGHT);
    let note = format!("{} · {} · {}", p.person, p.date, p.project);
    let note = c.fit(&note, 12.0, Weight::Bold, WIDTH - 2.0 * PAD - 80.0);
    c.text((PAD, 26.0), "PULSE", 12.0, Weight::Bold, FAINT);
    c.text_right((WIDTH - PAD, 26.0), &note, 12.0, Weight::Bold, MUTED);

    let stats = [
        (
            p.needs,
            "need you",
            p.oldest.as_ref().map(|o| format!("oldest {o}")),
            (Status::Waiting, AMBER),
        ),
        (
            p.building,
            "building now",
            p.freshest.as_ref().map(|f| format!("latest {f}")),
            (Status::InProgress, BLUE),
        ),
        (
            p.merged_today,
            "merged today",
            Some(format!(
                "{} this week",
                p.week.iter().map(|d| d.1).sum::<usize>()
            )),
            (Status::Done, GREEN),
        ),
    ];
    let column = 104.0;
    for (i, (count, label, detail, (status, color))) in stats.into_iter().enumerate() {
        let x = PAD + i as f32 * column;
        let tone = if count == 0 { MUTED } else { color };
        // The embedded Latin font lacks the status glyphs. Draw the three marks the pulse uses.
        if count > 0
            && let Some(glyph) = status.marks().1
        {
            match glyph {
                PulseGlyph::Bubble => {
                    c.rect(x, 54.0, 12.0, 9.0, 4.5, tone);
                    c.circle(x + 3.0, 63.0, 1.5, tone);
                    for offset in [3.0, 6.0, 9.0] {
                        c.circle(x + offset, 58.5, 0.8, SURFACE_FROM);
                    }
                }
                PulseGlyph::Dot => c.circle(x + 6.0, 59.0, 4.0, tone),
                PulseGlyph::Check => {
                    for i in 0..=10 {
                        let dx = i as f32;
                        c.circle(x + dx, 63.0 - (dx - 3.0).abs(), 1.2, tone);
                    }
                }
            }
        }
        c.text(
            (x + 17.0, 70.0),
            &count.to_string(),
            30.0,
            Weight::Bold,
            tone,
        );
        c.text((x, 92.0), label, 13.0, Weight::Bold, MUTED);
        if let Some(detail) = detail {
            let detail = c.fit(&detail, 12.0, Weight::Regular, column - 8.0);
            c.text((x, 110.0), &detail, 12.0, Weight::Regular, FAINT);
        }
    }

    let (left, right, top, bottom) = (PAD + 3.0 * column + 12.0, WIDTH - PAD, 44.0, 98.0);
    let max = p.week.iter().map(|d| d.1).max().unwrap_or(0).max(1) as f32;
    let slot = (right - left) / p.week.len().max(1) as f32;
    let bar = (slot * 0.6).min(18.0);
    for (i, (label, count)) in p.week.iter().enumerate() {
        let cx = left + slot * (i as f32 + 0.5);
        let today = i + 1 == p.week.len();
        let height = if *count == 0 {
            3.0
        } else {
            ((*count as f32 / max) * (bottom - top)).max(6.0)
        };
        let color = if today { GREEN } else { alpha(GREEN, 120) };
        c.rect(
            cx - bar / 2.0,
            bottom - height,
            bar,
            height,
            3.0_f32.min(height / 2.0),
            color,
        );
        let weight = if today { Weight::Bold } else { Weight::Regular };
        c.text_centered(
            (cx, bottom + 16.0),
            label,
            12.0,
            weight,
            if today { INK } else { FAINT },
        );
    }
    c.png()
}

/// A palette of avatar colours that read on both Slack themes.
const PALETTE: [u32; 8] = [
    0x4a9ee8, 0xe8912d, 0x9b59b6, 0x2bac76, 0xe0566b, 0x16a3a3, 0xd4a20c, 0x6c7ae0,
];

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
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Decision => "Decision",
            Self::Change => "Code change",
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
        let mut cache = RENDERED_CHARTS.lock().unwrap_or_else(|p| p.into_inner());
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
    let mut cache = RENDERED_CHARTS.lock().unwrap_or_else(|p| p.into_inner());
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

pub(super) fn avatar_cached(name: &str) -> Arc<CachedPng> {
    cached_chart(ChartKey::Avatar(name.to_owned()), |k| match k {
        ChartKey::Avatar(n) => avatar(n),
        _ => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decodes(png: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory(png).expect("png");
        (image.width(), image.height())
    }

    fn sample(oldest: Option<String>, freshest: Option<String>) -> Pulse {
        Pulse {
            project: "System".into(),
            person: "Max".into(),
            date: "Tue 16 Dec".into(),
            needs: 4,
            oldest,
            building: 3,
            freshest,
            merged_today: 4,
            week: ["W", "T", "F", "S", "S", "M", "T"]
                .iter()
                .zip([1, 0, 3, 0, 0, 2, 4])
                .map(|(d, n)| (d.to_string(), n))
                .collect(),
        }
    }

    #[test]
    fn the_pulse_is_a_short_band_drawn_at_twice_its_size() {
        let (width, height) = decodes(&pulse(&sample(
            Some("2 d".into()),
            Some("< 1 h ago".into()),
        )));
        assert_eq!(width, 1120);
        // Under a quarter of its width tall, so rows start near the top of Home.
        assert!(height * 4 <= width, "{width}x{height}");
        // Nothing to report still draws.
        let quiet = Pulse {
            needs: 0,
            building: 0,
            merged_today: 0,
            week: Vec::new(),
            ..sample(None, None)
        };
        assert_eq!(decodes(&pulse(&quiet)).0, 1120);
        assert_eq!(decodes(&avatar("Edwin Chow")), (96, 96));
        // Filled to the corner: Slack rounds the image itself.
        let corner = image::load_from_memory(&pulse(&quiet)).unwrap().to_rgba8();
        assert_eq!(corner.get_pixel(0, 0).0[3], 255);
        assert_eq!(initials("Edwin Chow"), "EC");
        assert_eq!(initials("max"), "M");
    }

    #[test]
    fn pulse_pngs_are_byte_identical_across_sub_hour_minute_ticks() {
        let now = chrono::Utc::now();
        let make = |mins| {
            let at = now - chrono::Duration::minutes(mins);
            let age = super::super::model::chart_age(at, now);
            pulse(&sample(Some(age.clone()), Some(format!("{age} ago"))))
        };
        assert_eq!(make(4), make(47));
        let cached = pulse_cached(sample(Some("2 d".into()), None));
        assert!(Arc::ptr_eq(
            &cached,
            &pulse_cached(sample(Some("2 d".into()), None))
        ));
    }
}
