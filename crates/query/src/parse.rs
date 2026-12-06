//! Plain English → filter chips + name terms. Anything not recognised stays a name term, so a
//! wrong guess costs nothing: the user removes the chip and the word searches as a name again.

use fs_core::Kind;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateField {
    Modified,
    Created,
    Added,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chip {
    Kind(Kind),
    Ext(String),
    SizeOver(u64),
    SizeUnder(u64),
    SizeBetween(u64, u64),
    /// Half-open [start, end) in Unix seconds.
    Date {
        field: DateField,
        range: (i64, i64),
    },
    Within(PathBuf),
    Source(String),
    Tag(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    /// Folded name terms; every one must appear in the folded name.
    pub terms: Vec<String>,
    pub chips: Vec<Chip>,
    /// Show ~/Library, /System, bundle contents, node_modules… (off by default).
    pub include_system: bool,
    /// Follow the window's hidden-files toggle.
    pub show_hidden: bool,
    /// Search only under this folder (Finder's "current folder" scope).
    pub scope: Option<PathBuf>,
    /// The user's home folder (for ~/Library exclusions and "in downloads").
    pub home: PathBuf,
    /// Folders the user left out of search (Settings). A search scoped inside one still looks
    /// there.
    pub excluded: Vec<PathBuf>,
}

impl Query {
    pub fn remove_chip(&mut self, i: usize) {
        if i < self.chips.len() {
            self.chips.remove(i);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.chips.is_empty()
    }
}

fn size_label(n: u64) -> String {
    let (v, u) = if n >= 1_000_000_000 {
        (n as f64 / 1e9, "GB")
    } else if n >= 1_000_000 {
        (n as f64 / 1e6, "MB")
    } else if n >= 1_000 {
        (n as f64 / 1e3, "KB")
    } else {
        (n as f64, "bytes")
    };
    if v.fract() == 0.0 {
        format!("{} {u}", v as u64)
    } else {
        format!("{v:.1} {u}")
    }
}

impl Chip {
    /// The text on the chip.
    pub fn label(&self) -> String {
        match self {
            Chip::Kind(k) => match k {
                Kind::Pdf => "PDF".into(),
                Kind::Folder => "Folders".into(),
                Kind::Application => "Apps".into(),
                other => format!("{other:?}s"),
            },
            Chip::Ext(e) => format!(".{e}"),
            Chip::SizeOver(n) => format!("> {}", size_label(*n)),
            Chip::SizeUnder(n) => format!("< {}", size_label(*n)),
            Chip::SizeBetween(a, b) => format!("{} – {}", size_label(*a), size_label(*b)),
            Chip::Date { field, .. } => match field {
                DateField::Modified => "Modified: date".into(),
                DateField::Created => "Created: date".into(),
                DateField::Added => "Added: date".into(),
            },
            Chip::Within(p) => format!(
                "In {}",
                p.file_name()
                    .map(|n| n.to_string_lossy())
                    .unwrap_or_default()
            ),
            Chip::Source(s) => format!("From {s}"),
            Chip::Tag(t) => format!("Tag: {t}"),
        }
    }
}

// ---------- calendar helpers (proleptic Gregorian, no external crate) ----------

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month, day) for days since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

fn kind_word(w: &str) -> Option<Kind> {
    Some(match w {
        "pdf" | "pdfs" => Kind::Pdf,
        "image" | "images" | "photo" | "photos" | "picture" | "pictures" | "screenshot"
        | "screenshots" => Kind::Image,
        "video" | "videos" | "movie" | "movies" => Kind::Video,
        "music" | "audio" | "song" | "songs" => Kind::Audio,
        "document" | "documents" | "doc" | "docs" => Kind::Document,
        "app" | "apps" | "application" | "applications" => Kind::Application,
        "folder" | "folders" => Kind::Folder,
        "archive" | "archives" | "zip" | "zips" => Kind::Archive,
        "installer" | "installers" | "dmg" | "dmgs" => Kind::Installer,
        _ => return None,
    })
}

fn place_word(w: &str, home: &Path) -> Option<PathBuf> {
    let name = match w {
        "downloads" => "Downloads",
        "documents" => "Documents",
        "desktop" => "Desktop",
        "pictures" => "Pictures",
        "movies" => "Movies",
        "music" => "Music",
        "home" => return Some(home.to_path_buf()),
        "applications" => return Some(PathBuf::from("/Applications")),
        _ => return None,
    };
    Some(home.join(name))
}

fn unit_mult(u: &str) -> Option<u64> {
    Some(match u {
        "b" | "byte" | "bytes" => 1,
        "k" | "kb" => 1_000,
        "m" | "mb" => 1_000_000,
        "g" | "gb" => 1_000_000_000,
        "t" | "tb" => 1_000_000_000_000,
        _ => return None,
    })
}

/// "5", "5mb", "2.5" → (number, attached unit multiplier if any).
fn number_unit(w: &str) -> Option<(f64, Option<u64>)> {
    let split = w
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(w.len());
    if split == 0 {
        return None;
    }
    let n: f64 = w[..split].parse().ok()?;
    let unit = &w[split..];
    if unit.is_empty() {
        Some((n, None))
    } else {
        Some((n, Some(unit_mult(unit)?)))
    }
}

struct Ctx {
    now: i64,
    tz: i64,
}

impl Ctx {
    fn local_day(&self) -> i64 {
        (self.now + self.tz).div_euclid(86_400)
    }
    fn day_start(&self, day: i64) -> i64 {
        day * 86_400 - self.tz
    }
    fn month_start(&self, y: i64, m: i64) -> i64 {
        self.day_start(days_from_civil(y, m, 1))
    }
    fn next_month(&self, y: i64, m: i64) -> i64 {
        if m == 12 {
            self.month_start(y + 1, 1)
        } else {
            self.month_start(y, m + 1)
        }
    }
}

/// Parse `input` relative to `now` (Unix seconds) in a zone `tz_offset_secs` east of UTC.
pub fn parse(input: &str, now: i64, tz_offset_secs: i32, home: &Path) -> Query {
    let ctx = Ctx {
        now,
        tz: tz_offset_secs as i64,
    };
    let words: Vec<String> = input.split_whitespace().map(|w| w.to_lowercase()).collect();
    let mut q = Query {
        home: home.to_path_buf(),
        ..Default::default()
    };
    let mut field = DateField::Modified;
    let mut field_said = false; // "modified/created/added" typed explicitly
    let w = |k: usize| words.get(k).map(String::as_str).unwrap_or("");
    // A size "<n> [unit]" starting at k → (bytes, words used).
    let size_at = |k: usize| -> Option<(u64, usize)> {
        let (n, unit) = number_unit(w(k))?;
        match unit {
            Some(u) => Some(((n * u as f64).round() as u64, 1)),
            None => unit_mult(w(k + 1)).map(|u| ((n * u as f64).round() as u64, 2)),
        }
    };
    let mut i = 0;
    while i < words.len() {
        let cur = w(i);
        match cur {
            "modified" | "edited" | "changed" => {
                field = DateField::Modified;
                field_said = true;
                i += 1;
                continue;
            }
            "created" | "made" => {
                field = DateField::Created;
                field_said = true;
                i += 1;
                continue;
            }
            "added" | "downloaded" => {
                field = DateField::Added;
                field_said = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        if let Some((range, used)) = date_at(&ctx, &words, i) {
            q.chips.push(Chip::Date { field, range });
            i += used;
            continue;
        }
        let comparison = match (cur, w(i + 1)) {
            ("over" | "above" | ">", _) => Some((true, 1)),
            ("under" | "below" | "<", _) => Some((false, 1)),
            ("larger" | "bigger" | "more", "than") => Some((true, 2)),
            ("smaller" | "less", "than") => Some((false, 2)),
            _ => None,
        };
        if let Some((is_over, skip)) = comparison
            && let Some((n, used)) = size_at(i + skip)
        {
            q.chips.push(if is_over {
                Chip::SizeOver(n)
            } else {
                Chip::SizeUnder(n)
            });
            i += skip + used;
            continue;
        }
        if cur == "between"
            && w(i + 2) == "and"
            && let (Some((a, a_unit)), Some((b, used))) = (number_unit(w(i + 1)), size_at(i + 3))
        {
            // "between 10 and 50 mb": the second number's unit applies to both.
            let b_num = number_unit(w(i + 3)).map(|x| x.0).unwrap_or(1.0);
            let mult = a_unit.map(|u| u as f64).unwrap_or(b as f64 / b_num);
            q.chips
                .push(Chip::SizeBetween((a * mult).round() as u64, b));
            i += 3 + used;
            continue;
        }
        if let Some(k) = kind_word(cur) {
            q.chips.push(Chip::Kind(k));
            i += 1;
            continue;
        }
        let ext = cur.strip_prefix("ext:").or_else(|| {
            cur.strip_prefix('.')
                .filter(|e| !e.is_empty() && !e.contains('.'))
        });
        if let Some(ext) = ext {
            q.chips.push(Chip::Ext(ext.to_string()));
            i += 1;
            continue;
        }
        if let Some(tag) = cur.strip_prefix("tag:") {
            let mut c = tag.chars();
            let t = c
                .next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default();
            q.chips.push(Chip::Tag(t));
            i += 1;
            continue;
        }
        if cur == "in" {
            let next = w(i + 1);
            let place = place_word(next, home).or_else(|| {
                (next.starts_with('/') || next.starts_with("~/")).then(|| {
                    next.strip_prefix("~/")
                        .map(|r| home.join(r))
                        .unwrap_or_else(|| PathBuf::from(next))
                })
            });
            if let Some(p) = place {
                q.chips.push(Chip::Within(p));
                i += 2;
                continue;
            }
        }
        if cur == "from" && !w(i + 1).is_empty() {
            if date_at(&ctx, &words, i + 1).is_some() {
                i += 1; // "from last week": the date phrase follows
                continue;
            }
            q.chips.push(Chip::Source(w(i + 1).to_string()));
            i += 2;
            continue;
        }
        // A bare "downloads" or "desktop" is a place ("documents" stays a kind word).
        if let Some(place) = matches!(cur, "downloads" | "desktop")
            .then(|| place_word(cur, home))
            .flatten()
        {
            q.chips.push(Chip::Within(place));
            i += 1;
            continue;
        }
        q.terms.push(index::fold(cur));
        i += 1;
    }
    // In Downloads, "today" means downloaded today unless another date was named.
    let downloads = home.join("Downloads");
    if !field_said
        && q.chips
            .iter()
            .any(|c| *c == Chip::Within(downloads.clone()))
    {
        for c in q.chips.iter_mut() {
            if let Chip::Date { field, .. } = c {
                *field = DateField::Added;
            }
        }
    }
    q
}

/// A date phrase starting at `i` → (range, words used).
fn date_at(ctx: &Ctx, words: &[String], i: usize) -> Option<((i64, i64), usize)> {
    let w = |k: usize| words.get(k).map(String::as_str).unwrap_or("");
    let today = ctx.local_day();
    let (y, m, _) = civil_from_days(today);
    let weekday = (today + 3).rem_euclid(7); // 0 = Monday (1970-01-01 was a Thursday)
    let year = |s: &str| (s.len() == 4).then(|| s.parse::<i64>().ok()).flatten();
    Some(match (w(i), w(i + 1)) {
        ("today", _) => ((ctx.day_start(today), ctx.day_start(today + 1)), 1),
        ("yesterday", _) => ((ctx.day_start(today - 1), ctx.day_start(today)), 1),
        ("this", "week") => ((ctx.day_start(today - weekday), i64::MAX), 2),
        ("last", "week") => (
            (
                ctx.day_start(today - weekday - 7),
                ctx.day_start(today - weekday),
            ),
            2,
        ),
        ("this", "month") => ((ctx.month_start(y, m), i64::MAX), 2),
        ("last", "month") => {
            let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
            ((ctx.month_start(py, pm), ctx.month_start(y, m)), 2)
        }
        ("this", "year") => ((ctx.month_start(y, 1), i64::MAX), 2),
        ("last", "year") => ((ctx.month_start(y - 1, 1), ctx.month_start(y, 1)), 2),
        ("last", n) if n.parse::<i64>().is_ok() && matches!(w(i + 2), "days" | "day") => {
            ((ctx.now - n.parse::<i64>().ok()? * 86_400, i64::MAX), 3)
        }
        ("in", mo) if MONTHS.contains(&mo) => {
            let mi = MONTHS.iter().position(|x| *x == mo)? as i64 + 1;
            let yy = if mi > m { y - 1 } else { y };
            ((ctx.month_start(yy, mi), ctx.next_month(yy, mi)), 2)
        }
        ("before", yr) if year(yr).is_some() => ((i64::MIN, ctx.month_start(year(yr)?, 1)), 2),
        ("after", yr) if year(yr).is_some() => ((ctx.month_start(year(yr)? + 1, 1), i64::MAX), 2),
        ("since", yr) if year(yr).is_some() => ((ctx.month_start(year(yr)?, 1), i64::MAX), 2),
        _ => return None,
    })
}
