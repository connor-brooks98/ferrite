//! Text decoding, JSON pretty-printing and syntax highlighting.

use crate::{Cancel, Error};
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme as SynTheme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDoc {
    pub text: String,
    pub encoding: &'static str,
    pub truncated: bool,
}

/// Read at most `limit` bytes of `path` and decode them as UTF-8 or UTF-16 (BOM).
/// Any other byte pattern yields `Err(Error::Unsupported)`.
pub fn read_text(path: &Path, limit: usize, cancel: &Cancel) -> Result<TextDoc, Error> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let file = std::fs::File::open(path)?;
    // One extra byte tells us whether the file continues past the limit. The buffer is sized
    // up front: growing it by doubling frees 2 + 4 + … + 32 MB on the way to a 50 MB file, and
    // macOS's allocator keeps such freed blocks dirty in the process (the Ferrite Viewer grew
    // by 64 MB per large text file opened and closed).
    let size = file.metadata().map_or(0, |m| m.len());
    let mut bytes = Vec::with_capacity(size.min(limit as u64 + 1) as usize);
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let mut truncated = bytes.len() > limit;
    bytes.truncate(limit);
    let (mut text, encoding) = decode_owned(bytes, truncated).ok_or(Error::Unsupported)?;
    if text.len() > limit {
        // UTF-16 can expand past the limit when decoded; that is a truncation too.
        truncated = true;
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    Ok(TextDoc {
        text,
        encoding,
        truncated,
    })
}

/// Decode a complete buffer as UTF-8 (BOM optional) or UTF-16 with a BOM.
pub fn decode_utf(bytes: &[u8]) -> Option<(String, &'static str)> {
    decode_prefix(bytes, false)
}

/// `decode_prefix` for a buffer we own: UTF-8 becomes the String without a second copy.
fn decode_owned(mut bytes: Vec<u8>, partial: bool) -> Option<(String, &'static str)> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_prefix(&bytes, partial);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes.drain(..3);
    }
    match String::from_utf8(bytes) {
        Ok(s) => Some((s, "UTF-8")),
        // error_len None: input merely ends inside a character.
        Err(e) if partial && e.utf8_error().error_len().is_none() => {
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).ok().map(|s| (s, "UTF-8"))
        }
        Err(_) => None,
    }
}

/// `partial`: the buffer may end mid-character (it was cut at a size limit).
fn decode_prefix(bytes: &[u8], partial: bool) -> Option<(String, &'static str)> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, partial, u16::from_le_bytes).map(|s| (s, "UTF-16LE"));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, partial, u16::from_be_bytes).map(|s| (s, "UTF-16BE"));
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(body) {
        Ok(s) => Some((s.to_string(), "UTF-8")),
        // error_len None: input merely ends inside a character.
        Err(e) if partial && e.error_len().is_none() => {
            let valid = std::str::from_utf8(&body[..e.valid_up_to()]).ok()?;
            Some((valid.to_string(), "UTF-8"))
        }
        Err(_) => None,
    }
}

fn utf16(bytes: &[u8], partial: bool, conv: fn([u8; 2]) -> u16) -> Option<String> {
    let even = bytes.len() & !1;
    if even != bytes.len() && !partial {
        return None;
    }
    let mut units: Vec<u16> = bytes[..even]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| conv(*c))
        .collect();
    if partial && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
        units.pop(); // high surrogate split by the limit
    }
    String::from_utf16(&units).ok()
}

/// Pretty-print JSON with two-space indent; `None` if `text` is not valid JSON.
pub fn pretty_json(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    serde_json::to_string_pretty(&v).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub rgb: [u8; 3],
    pub bold: bool,
    pub italic: bool,
}

struct Assets {
    syntaxes: SyntaxSet,
    light: SynTheme,
    dark: SynTheme,
}

fn assets() -> &'static Assets {
    static A: OnceLock<Assets> = OnceLock::new();
    A.get_or_init(|| {
        let mut themes = ThemeSet::load_defaults().themes;
        Assets {
            syntaxes: two_face::syntax::extra_newlines(),
            light: themes.remove("InspiredGitHub").unwrap_or_default(),
            dark: themes.remove("base16-ocean.dark").unwrap_or_default(),
        }
    })
}

/// Resolve a `Kind::Code` token (extension or name) to a syntax, with common aliases.
fn find_syntax<'a>(set: &'a SyntaxSet, token: &str) -> Option<&'a SyntaxReference> {
    let alias = match token {
        "yml" => "yaml",
        "htm" => "html",
        "zsh" | "fish" => "bash",
        "make" | "gnumakefile" => "makefile",
        "mjs" => "js",
        "hpp" | "cc" => "cpp",
        t => t,
    };
    set.find_syntax_by_token(token)
        .or_else(|| set.find_syntax_by_token(alias))
        .or_else(|| set.find_syntax_by_extension(alias))
}

/// Initial span capacity per highlighted line (see `highlight`).
const SPANS_PER_LINE: usize = 16;

/// Lines longer than this (bytes) are left unhighlighted.
const MAX_HIGHLIGHT_LINE: usize = 4096;

/// Colour spans (byte ranges into `text`) for the first `max_lines` lines.
/// Empty when the syntax is unknown or `cancel` fires.
pub fn highlight(
    text: &str,
    syntax: &str,
    theme: Theme,
    max_lines: usize,
    cancel: &Cancel,
) -> Vec<Span> {
    let a = assets();
    let Some(syn) = find_syntax(&a.syntaxes, syntax) else {
        return Vec::new();
    };
    let theme = match theme {
        Theme::Light => &a.light,
        Theme::Dark => &a.dark,
    };
    let mut h = HighlightLines::new(syn, theme);
    // Sized up front from typical code (one span per 3.5 bytes, about 7 per line): growing by
    // doubling instead frees a trail of multi-megabyte blocks that macOS keeps dirty.
    let mut out: Vec<Span> =
        Vec::with_capacity((text.len() / 3).min(max_lines.saturating_mul(SPANS_PER_LINE)));
    let mut offset = 0usize;
    for line in LinesWithEndings::from(text).take(max_lines) {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        if line.len() > MAX_HIGHLIGHT_LINE {
            // A single onig call on a huge (minified) line cannot be cancelled.
            offset += line.len();
            continue;
        }
        let Ok(ranges) = h.highlight_line(line, &a.syntaxes) else {
            break;
        };
        for (style, piece) in ranges {
            let range = offset..offset + piece.len();
            offset = range.end;
            let rgb = [style.foreground.r, style.foreground.g, style.foreground.b];
            let bold = style.font_style.contains(FontStyle::BOLD);
            let italic = style.font_style.contains(FontStyle::ITALIC);
            if let Some(last) = out.last_mut()
                && last.range.end == range.start
                && last.rgb == rgb
                && last.bold == bold
                && last.italic == italic
            {
                last.range.end = range.end;
                continue;
            }
            out.push(Span {
                range,
                rgb,
                bold,
                italic,
            });
        }
    }
    out
}
