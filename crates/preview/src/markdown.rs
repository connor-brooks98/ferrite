//! Markdown (GFM) to a flat, UI-agnostic block model.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text {
        s: String,
        bold: bool,
        italic: bool,
        strike: bool,
        code: bool,
        link: Option<String>,
    },
    FootnoteRef(String),
    Break,
    /// An image inside other inline content (heading, table cell, link, text run).
    /// `resolved` follows the same rules as `Block::Image`.
    Image {
        src: String,
        resolved: Option<PathBuf>,
        alt: String,
        link: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    None,
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    /// `Some(checked)` for a task list item.
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        content: Vec<Inline>,
    },
    Paragraph(Vec<Inline>),
    Code {
        lang: Option<String>,
        text: String,
    },
    Quote(Vec<Block>),
    List {
        ordered: bool,
        start: u64,
        items: Vec<ListItem>,
    },
    Table {
        align: Vec<Align>,
        header: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Rule,
    /// `resolved` is set only for local paths; remote and `data:` sources stay `None`.
    Image {
        src: String,
        resolved: Option<PathBuf>,
        alt: String,
    },
    FootnoteDef {
        label: String,
        blocks: Vec<Block>,
    },
}

/// Enclosing container of the block list currently being filled.
enum Ctx {
    Quote,
    Item(Option<bool>),
    Footnote(String),
}

/// Containers (quotes, lists, items, footnotes) nested deeper than this are flattened: their
/// content flows into the innermost kept container. Bounds every recursive walk of the
/// block tree (layout, image collection, drop) whatever the input; pulldown-cmark itself
/// has no nesting limit.
pub const MAX_CONTAINER_DEPTH: usize = 64;

#[derive(Default)]
struct Builder {
    /// Container starts dropped because of `MAX_CONTAINER_DEPTH`, not yet ended.
    overflow: usize,
    /// `blocks.len() == ctx.len() + 1`; the last entry receives finished blocks.
    blocks: Vec<Vec<Block>>,
    ctx: Vec<Ctx>,
    lists: Vec<(bool, u64, Vec<ListItem>)>,
    inlines: Vec<Inline>,
    bold: u32,
    italic: u32,
    strike: u32,
    links: Vec<String>,
    code: Option<(Option<String>, String)>,
    image: Option<(String, String)>,
    table_align: Vec<Align>,
    table_header: Vec<Vec<Inline>>,
    table_rows: Vec<Vec<Vec<Inline>>>,
    row: Vec<Vec<Inline>>,
}

impl Builder {
    fn push_block(&mut self, b: Block) {
        self.blocks
            .last_mut()
            .expect("root level always present")
            .push(b);
    }

    /// Emit pending inline content (e.g. tight list item text) as a paragraph.
    fn flush_paragraph(&mut self) {
        if self.inlines.is_empty() {
            return;
        }
        let mut v = std::mem::take(&mut self.inlines);
        // A paragraph whose sole content is one unlinked image is an image block.
        if let [Inline::Image { link: None, .. }] = v.as_slice() {
            if let Some(Inline::Image {
                src, resolved, alt, ..
            }) = v.pop()
            {
                self.push_block(Block::Image { src, resolved, alt });
            }
            return;
        }
        self.push_block(Block::Paragraph(v));
    }

    fn push_text(&mut self, s: &str, code: bool) {
        if let Some((_, alt)) = &mut self.image {
            alt.push_str(s);
            return;
        }
        let (bold, italic, strike) = (self.bold > 0, self.italic > 0, self.strike > 0);
        let link = self.links.last().cloned();
        if let Some(Inline::Text {
            s: prev,
            bold: b,
            italic: i,
            strike: st,
            code: c,
            link: l,
        }) = self.inlines.last_mut()
            && *b == bold
            && *i == italic
            && *st == strike
            && *c == code
            && *l == link
        {
            prev.push_str(s);
            return;
        }
        self.inlines.push(Inline::Text {
            s: s.to_string(),
            bold,
            italic,
            strike,
            code,
            link,
        });
    }

    /// Whether a container start must be flattened (counted in `overflow` instead).
    fn suppress_start(&mut self) -> bool {
        if self.overflow > 0 || self.ctx.len() + self.lists.len() >= MAX_CONTAINER_DEPTH {
            self.overflow += 1;
            true
        } else {
            false
        }
    }

    /// Whether a container end matches a flattened start. Starts and ends nest, so the
    /// ends of flattened containers all come before the end of the innermost kept one.
    fn suppress_end(&mut self) -> bool {
        if self.overflow > 0 {
            self.overflow -= 1;
            true
        } else {
            false
        }
    }

    fn open_container(&mut self, c: Ctx) {
        self.flush_paragraph();
        self.ctx.push(c);
        self.blocks.push(Vec::new());
    }

    fn close_container(&mut self) -> (Ctx, Vec<Block>) {
        self.flush_paragraph();
        let blocks = self.blocks.pop().expect("container opened");
        (self.ctx.pop().expect("container opened"), blocks)
    }

    fn event(&mut self, ev: Event<'_>, base: &Path) {
        match ev {
            Event::Start(tag) => self.start(tag),
            Event::End(end) => self.end(end, base),
            Event::Text(s) => {
                if let Some((_, buf)) = &mut self.code {
                    buf.push_str(&s);
                } else {
                    self.push_text(&s, false);
                }
            }
            Event::Code(s) => self.push_text(&s, true),
            Event::Html(s) | Event::InlineHtml(s) => self.push_text(&s, false),
            Event::SoftBreak => self.push_text(" ", false),
            Event::HardBreak => {
                if self.image.is_none() {
                    self.inlines.push(Inline::Break)
                }
            }
            Event::Rule => {
                self.flush_paragraph();
                self.push_block(Block::Rule);
            }
            Event::FootnoteReference(l) => self.inlines.push(Inline::FootnoteRef(l.to_string())),
            Event::TaskListMarker(done) => {
                if let Some(Ctx::Item(t)) = self.ctx.last_mut() {
                    *t = Some(done);
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::Heading { .. } | Tag::TableCell => self.flush_paragraph(),
            Tag::BlockQuote(_) | Tag::List(_) | Tag::Item | Tag::FootnoteDefinition(_)
                if self.suppress_start() =>
            {
                self.flush_paragraph()
            }
            Tag::BlockQuote(_) => self.open_container(Ctx::Quote),
            Tag::CodeBlock(kind) => {
                self.flush_paragraph();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().map(str::to_string)
                    }
                    CodeBlockKind::Indented => None,
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                self.flush_paragraph();
                self.lists
                    .push((start.is_some(), start.unwrap_or(1), Vec::new()));
            }
            Tag::Item => self.open_container(Ctx::Item(None)),
            Tag::FootnoteDefinition(l) => self.open_container(Ctx::Footnote(l.to_string())),
            Tag::Table(aligns) => {
                self.flush_paragraph();
                self.table_align = aligns
                    .iter()
                    .map(|a| match a {
                        pulldown_cmark::Alignment::None => Align::None,
                        pulldown_cmark::Alignment::Left => Align::Left,
                        pulldown_cmark::Alignment::Center => Align::Center,
                        pulldown_cmark::Alignment::Right => Align::Right,
                    })
                    .collect();
                self.table_header.clear();
                self.table_rows.clear();
                self.row.clear();
            }
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => self.links.push(dest_url.to_string()),
            Tag::Image { dest_url, .. } => {
                self.image = Some((dest_url.to_string(), String::new()));
            }
            _ => {}
        }
    }

    fn end(&mut self, end: TagEnd, base: &Path) {
        match end {
            TagEnd::Paragraph => self.flush_paragraph(),
            TagEnd::Heading(level) => {
                let content = std::mem::take(&mut self.inlines);
                self.push_block(Block::Heading {
                    level: heading_level(level),
                    content,
                });
            }
            TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item | TagEnd::FootnoteDefinition
                if self.suppress_end() =>
            {
                self.flush_paragraph()
            }
            TagEnd::BlockQuote(_) => {
                let (_, blocks) = self.close_container();
                self.push_block(Block::Quote(blocks));
            }
            TagEnd::CodeBlock => {
                if let Some((lang, text)) = self.code.take() {
                    self.push_block(Block::Code { lang, text });
                }
            }
            TagEnd::List(_) => {
                if let Some((ordered, start, items)) = self.lists.pop() {
                    self.push_block(Block::List {
                        ordered,
                        start,
                        items,
                    });
                }
            }
            TagEnd::Item => {
                if let (Ctx::Item(task), blocks) = self.close_container()
                    && let Some(list) = self.lists.last_mut()
                {
                    list.2.push(ListItem { task, blocks });
                }
            }
            TagEnd::FootnoteDefinition => {
                if let (Ctx::Footnote(label), blocks) = self.close_container() {
                    self.push_block(Block::FootnoteDef { label, blocks });
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inlines);
                self.row.push(cell);
            }
            TagEnd::TableHead => self.table_header = std::mem::take(&mut self.row),
            TagEnd::TableRow => {
                let row = std::mem::take(&mut self.row);
                self.table_rows.push(row);
            }
            TagEnd::Table => {
                let align = std::mem::take(&mut self.table_align);
                let header = std::mem::take(&mut self.table_header);
                let rows = std::mem::take(&mut self.table_rows);
                self.push_block(Block::Table {
                    align,
                    header,
                    rows,
                });
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image => {
                if let Some((src, alt)) = self.image.take() {
                    let resolved = resolve_image(&src, base);
                    let link = self.links.last().cloned();
                    self.inlines.push(Inline::Image {
                        src,
                        resolved,
                        alt,
                        link,
                    });
                }
            }
            _ => {}
        }
    }
}

fn heading_level(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Local paths only: relative ones join `base`, absolute ones are kept. URL schemes
/// (`http:`, `data:`, ...) and protocol-relative `//host` sources give `None`.
/// Never touches the filesystem.
fn resolve_image(src: &str, base: &Path) -> Option<PathBuf> {
    if src.is_empty() || src.starts_with("//") {
        return None;
    }
    let scheme_end = src.find(':');
    if let Some(i) = scheme_end {
        let scheme = &src[..i];
        let mut chars = scheme.chars();
        if chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
    }
    let path = PathBuf::from(percent_decode(src));
    Some(if path.is_absolute() {
        path
    } else {
        base.join(path)
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Parse GFM `text` (tables, task lists, footnotes, strikethrough) into blocks.
/// Relative image sources are resolved against `base_dir`.
pub fn markdown(text: &str, base_dir: &Path) -> Vec<Block> {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH;
    let mut b = Builder {
        blocks: vec![Vec::new()],
        ..Default::default()
    };
    for ev in Parser::new_ext(text, opts) {
        b.event(ev, base_dir);
    }
    b.flush_paragraph();
    b.blocks.swap_remove(0)
}
