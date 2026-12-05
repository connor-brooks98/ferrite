//! CSV, archive and font renderers.
//!
//! CSV and archive files are parsed in `prepare` (background); `into_view` only builds a
//! view-based `NSTableView` / `NSOutlineView` whose data source hands out cells lazily, so the
//! main-thread cost does not grow with the row count. Each data source is an associated object of
//! its view: the view keeps it alive and releases it when the view itself is deallocated (after
//! AppKit's own teardown, so the weak `dataSource`/`delegate` never dangle). Every cell is a
//! single-line, truncating label.
//!
//! Fonts are read with `CTFontManagerCreateFontDescriptorsFromURL`, which never registers the font
//! with the process or the system.

use crate::apple::{check, rect};
use crate::textview::{limits, text_scroll, thousands};
use crate::{Facts, Prepared, Purpose, Renderer, Request};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSColor, NSControlTextEditingDelegate, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSLineBreakMode, NSMutableParagraphStyle, NSOutlineView,
    NSOutlineViewDataSource, NSOutlineViewDelegate, NSParagraphStyleAttributeName, NSScrollView,
    NSTableColumn, NSTableColumnResizingOptions, NSTableView, NSTableViewColumnAutoresizingStyle,
    NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle, NSTextAlignment, NSTextField,
    NSUserInterfaceItemIdentification, NSView,
};
use objc2_core_foundation::{CFURL, CGFloat};
use objc2_core_text::{CTFont, CTFontDescriptor, CTFontManagerCreateFontDescriptorsFromURL};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSAttributedStringKey, NSByteCountFormatter,
    NSByteCountFormatterCountStyle, NSDate, NSDateFormatter, NSDateFormatterStyle, NSDictionary,
    NSInteger, NSMutableAttributedString, NSNumber, NSObject, NSObjectProtocol, NSString,
};
use preview::archive::{ArchiveEntry, list_archive};
use preview::table::csv_preview;
use preview::{Cancel, Error, Kind};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Column widths are measured from the header and this many rows, then capped.
const WIDTH_SAMPLE_ROWS: usize = 50;
const MAX_COLUMN_WIDTH: f64 = 300.0;
const MIN_COLUMN_WIDTH: f64 = 40.0;
/// Columns shown, and characters kept per cell (far more than a 300 pt column shows).
const MAX_COLUMNS: usize = 200;
const MAX_CELL_CHARS: usize = 1_000;
/// Room for the cell's insets beyond the text's own width.
const CELL_PADDING: f64 = 10.0;
/// Characters of a sample cell that are measured (longer text is wider than the cap anyway).
const MEASURE_CHARS: usize = 200;
/// Entries between cancellation checks while building the archive tree.
const CANCEL_EVERY: usize = 4096;
const SIZE_COLUMN_WIDTH: f64 = 80.0;
const DATE_COLUMN_WIDTH: f64 = 150.0;
const MIN_NAME_COLUMN_WIDTH: f64 = 120.0;
const SAMPLE: &str = "The quick brown fox jumps over the lazy dog";
const SAMPLE_PT: f64 = 24.0;
const NAME_PT: f64 = 15.0;
/// Characters shown in the viewer's character grid, and the grid's column pitch.
const GRID_MAX_CHARS: usize = 2_000;
const GRID_TAB: f64 = 44.0;

// ---- shared ----

fn byte_count(n: u64) -> String {
    NSByteCountFormatter::stringFromByteCount_countStyle(
        i64::try_from(n).unwrap_or(i64::MAX),
        NSByteCountFormatterCountStyle::File,
    )
    .to_string()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

/// Keep `owner` alive as long as `view`: released when the view is deallocated.
fn retain_with(view: &NSView, owner: &NSObject) {
    static KEY: u8 = 0;
    // SAFETY: both are valid objects; the key is a unique static address; RETAIN_NONATOMIC is
    // the documented policy for a strong main-thread reference.
    unsafe {
        objc2::ffi::objc_setAssociatedObject(
            (view as *const NSView).cast_mut().cast(),
            (&raw const KEY).cast(),
            (owner as *const NSObject).cast_mut().cast(),
            objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
        );
    }
}

/// A single-line, non-editable label that truncates with `mode`.
fn label(id: &NSString, mode: NSLineBreakMode, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let f = NSTextField::labelWithString(&NSString::new(), mtm);
    f.setIdentifier(Some(id));
    f.setLineBreakMode(mode);
    f.setUsesSingleLineMode(true);
    f.setMaximumNumberOfLines(1);
    f
}

/// A recycled cell label for `id`, or a new one.
fn cell(table: &NSTableView, id: &NSString, mode: NSLineBreakMode) -> Retained<NSTextField> {
    // SAFETY: `owner` nil: the cells come from code, not a nib.
    unsafe { table.makeViewWithIdentifier_owner(id, None) }
        .and_then(|v| v.downcast::<NSTextField>().ok())
        .unwrap_or_else(|| label(id, mode, table.mtm()))
}

fn column(id: &str, title: &str, width: f64, mtm: MainThreadMarker) -> Retained<NSTableColumn> {
    let col = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &NSString::from_str(id));
    col.setTitle(&NSString::from_str(title));
    col.headerCell()
        .setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    col.setMinWidth(MIN_COLUMN_WIDTH);
    col.setWidth(width);
    col.setResizingMask(
        NSTableColumnResizingOptions::UserResizingMask
            | NSTableColumnResizingOptions::AutoresizingMask,
    );
    col
}

fn scroll(doc: &NSView, size: (f64, f64), mtm: MainThreadMarker) -> Retained<NSView> {
    let sv = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(size.0, size.1));
    sv.setHasVerticalScroller(true);
    sv.setHasHorizontalScroller(true);
    sv.setAutohidesScrollers(true);
    sv.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    sv.setDocumentView(Some(doc));
    Retained::into_super(sv)
}

// ---- CSV ----

pub struct CsvIvars {
    rows: Vec<Vec<String>>,
    cell_id: Retained<NSString>,
}

define_class!(
    /// Data source and delegate of a CSV table: one label per visible cell, made on demand.
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteCsvSource"]
    #[ivars = CsvIvars]
    pub struct CsvSource;

    unsafe impl NSObjectProtocol for CsvSource {}

    unsafe impl NSTableViewDataSource for CsvSource {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> NSInteger {
            self.ivars().rows.len() as NSInteger
        }
    }

    unsafe impl NSControlTextEditingDelegate for CsvSource {}

    unsafe impl NSTableViewDelegate for CsvSource {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for(
            &self,
            table: &NSTableView,
            column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<NSView>> {
            self.cell_for(table, column, row)
        }
    }
);

impl CsvSource {
    fn new(rows: Vec<Vec<String>>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CsvIvars {
            rows,
            cell_id: NSString::from_str("csv"),
        });
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }

    fn cell_for(
        &self,
        table: &NSTableView,
        column: Option<&NSTableColumn>,
        row: NSInteger,
    ) -> Option<Retained<NSView>> {
        let col: usize = column?.identifier().to_string().parse().ok()?;
        let row = self.ivars().rows.get(usize::try_from(row).ok()?)?;
        let text = row.get(col).map_or("", String::as_str);
        let f = cell(
            table,
            &self.ivars().cell_id,
            NSLineBreakMode::ByTruncatingTail,
        );
        f.setStringValue(&NSString::from_str(text));
        Some(Retained::into_super(Retained::into_super(f)))
    }
}

struct CsvTable {
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    columns: usize,
    /// Per column, the longest (by characters) of its header and first sampled cells.
    widest: Vec<String>,
    facts: Facts,
    size: (f64, f64),
}

impl Prepared for CsvTable {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }

    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let (w, h) = self.size;
        let tv = NSTableView::initWithFrame(NSTableView::alloc(mtm), rect(w, h));
        tv.setStyle(NSTableViewStyle::FullWidth);
        tv.setColumnAutoresizingStyle(NSTableViewColumnAutoresizingStyle::NoColumnAutoresizing);
        tv.setUsesAlternatingRowBackgroundColors(true);
        tv.setAllowsColumnReordering(false);
        let probe = NSTextField::labelWithString(&NSString::new(), mtm);
        for i in 0..self.columns {
            probe.setStringValue(&NSString::from_str(&self.widest[i]));
            let width = (probe.intrinsicContentSize().width + CELL_PADDING)
                .clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH);
            let title = self.header.get(i).map_or("", String::as_str);
            tv.addTableColumn(&column(&i.to_string(), title, width, mtm));
        }
        let source = CsvSource::new(self.rows, mtm);
        // SAFETY: the source is retained by the table (below) for the table's whole life.
        unsafe {
            tv.setDataSource(Some(ProtocolObject::from_ref(&*source)));
            tv.setDelegate(Some(ProtocolObject::from_ref(&*source)));
        }
        retain_with(&tv, &source);
        scroll(&tv, self.size, mtm)
    }
}

/// Cut `s` to `MAX_CELL_CHARS` characters.
fn cap_chars(s: &mut String) {
    if let Some((at, _)) = s.char_indices().nth(MAX_CELL_CHARS) {
        s.truncate(at);
    }
}

/// Per column, the longest (in characters) of its title and first `WIDTH_SAMPLE_ROWS` cells,
/// cut to `MEASURE_CHARS`.
fn widest_sample(header: &[String], rows: &[Vec<String>], columns: usize) -> Vec<String> {
    (0..columns)
        .map(|c| {
            let sample = rows.iter().take(WIDTH_SAMPLE_ROWS).filter_map(|r| r.get(c));
            header
                .get(c)
                .into_iter()
                .chain(sample)
                .max_by_key(|s| s.chars().count())
                .map(|s| s.chars().take(MEASURE_CHARS).collect())
                .unwrap_or_default()
        })
        .collect()
}

pub struct Csv;

impl Renderer for Csv {
    fn name(&self) -> &'static str {
        "csv"
    }

    fn supports(&self, kind: &Kind, _: Purpose) -> bool {
        matches!(kind, Kind::Csv(_))
    }

    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        let Kind::Csv(delim) = req.kind else {
            return Err(Error::Unsupported);
        };
        let lim = limits(req.purpose);
        let mut t = csv_preview(
            &req.path,
            delim,
            lim.csv_rows,
            MAX_COLUMNS,
            lim.csv_bytes,
            cancel,
        )?;
        check(cancel)?;
        let all_columns = t.columns;
        // Every column costs main-thread work in `into_view`; cells beyond what a cell can show
        // only cost memory.
        let columns = all_columns.min(MAX_COLUMNS);
        for row in t.rows.iter_mut().chain([&mut t.header]) {
            row.truncate(columns);
            row.iter_mut().for_each(cap_chars);
        }
        let rows = plural(t.rows.len(), "row", "rows");
        let rows = if t.truncated {
            format!("First {rows}")
        } else {
            rows
        };
        let cols = if all_columns > columns {
            format!(
                "first {} of {} columns",
                thousands(columns),
                thousands(all_columns)
            )
        } else {
            plural(columns, "column", "columns")
        };
        let shape = format!("{rows} × {cols}");
        let widest = widest_sample(&t.header, &t.rows, columns);
        Ok(Box::new(CsvTable {
            header: t.header,
            rows: t.rows,
            columns,
            widest,
            facts: Facts(vec![("Table".into(), shape)]),
            size: req.size,
        }))
    }
}

// ---- archive ----

struct Node {
    name: String,
    size: u64,
    modified: Option<SystemTime>,
    dir: bool,
    children: Vec<u32>,
}

/// Entries arranged by their paths; directories that only appear as path prefixes are added.
struct Tree {
    nodes: Vec<Node>,
    roots: Vec<u32>,
}

const ROOT: u32 = u32::MAX;

fn build_tree(entries: Vec<ArchiveEntry>, cancel: &Cancel) -> Result<Tree, Error> {
    let mut nodes: Vec<Node> = Vec::with_capacity(entries.len());
    let mut roots = Vec::new();
    let mut index: HashMap<(u32, String), u32> = HashMap::with_capacity(entries.len());
    for (i, e) in entries.into_iter().enumerate() {
        if i.is_multiple_of(CANCEL_EVERY) {
            check(cancel)?;
        }
        let parts: Vec<&str> = e
            .path
            .split('/')
            .filter(|p| !p.is_empty() && *p != ".")
            .collect();
        let mut parent = ROOT;
        for (depth, part) in parts.iter().enumerate() {
            let last = depth + 1 == parts.len();
            let key = (parent, (*part).to_string());
            let id = match index.get(&key) {
                Some(&id) => id,
                None => {
                    let id = u32::try_from(nodes.len())
                        .map_err(|_| Error::Malformed("too many entries".into()))?;
                    nodes.push(Node {
                        name: key.1.clone(),
                        size: 0,
                        modified: None,
                        dir: true,
                        children: Vec::new(),
                    });
                    match parent {
                        ROOT => roots.push(id),
                        p => nodes[p as usize].children.push(id),
                    }
                    index.insert(key, id);
                    id
                }
            };
            if last {
                let n = &mut nodes[id as usize];
                n.dir = e.is_dir || !n.children.is_empty();
                n.size = e.size;
                n.modified = e.modified;
            } else {
                nodes[id as usize].dir = true;
            }
            parent = id;
        }
    }
    check(cancel)?;
    let key = |nodes: &[Node], id: &u32| nodes[*id as usize].name.to_lowercase();
    roots.sort_by_cached_key(|id| key(&nodes, id));
    for i in 0..nodes.len() {
        let mut children = std::mem::take(&mut nodes[i].children);
        children.sort_by_cached_key(|id| key(&nodes, id));
        nodes[i].children = children;
    }
    Ok(Tree { nodes, roots })
}

pub struct ArchiveIvars {
    tree: Tree,
    /// One item object per node, made the first time the outline view asks for it.
    items: RefCell<Vec<Option<Retained<NSNumber>>>>,
    dates: Retained<NSDateFormatter>,
    ids: [Retained<NSString>; 3],
}

define_class!(
    /// Data source and delegate of an archive listing.
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteArchiveSource"]
    #[ivars = ArchiveIvars]
    pub struct ArchiveSource;

    unsafe impl NSObjectProtocol for ArchiveSource {}

    unsafe impl NSOutlineViewDataSource for ArchiveSource {
        #[unsafe(method(outlineView:numberOfChildrenOfItem:))]
        fn number_of_children(&self, _o: &NSOutlineView, item: Option<&AnyObject>) -> NSInteger {
            self.children(item).len() as NSInteger
        }

        #[unsafe(method_id(outlineView:child:ofItem:))]
        fn child(
            &self,
            _o: &NSOutlineView,
            index: NSInteger,
            item: Option<&AnyObject>,
        ) -> Retained<AnyObject> {
            // AppKit only asks for existing children; anything else gets an empty leaf rather
            // than a panic inside a callback.
            match usize::try_from(index)
                .ok()
                .and_then(|i| self.children(item).get(i).copied())
            {
                Some(id) => self.item(id),
                None => NSNumber::new_u32(ROOT).into(),
            }
        }

        #[unsafe(method(outlineView:isItemExpandable:))]
        fn expandable(&self, _o: &NSOutlineView, item: &AnyObject) -> bool {
            self.node(item).is_some_and(|n| !n.children.is_empty())
        }
    }

    unsafe impl NSControlTextEditingDelegate for ArchiveSource {}

    unsafe impl NSOutlineViewDelegate for ArchiveSource {
        #[unsafe(method_id(outlineView:viewForTableColumn:item:))]
        fn view_for(
            &self,
            outline: &NSOutlineView,
            column: Option<&NSTableColumn>,
            item: &AnyObject,
        ) -> Option<Retained<NSView>> {
            self.cell_for(outline, column, item)
        }
    }
);

impl ArchiveSource {
    fn new(tree: Tree, ids: [Retained<NSString>; 3], mtm: MainThreadMarker) -> Retained<Self> {
        let dates = NSDateFormatter::new();
        dates.setDateStyle(NSDateFormatterStyle::MediumStyle);
        dates.setTimeStyle(NSDateFormatterStyle::ShortStyle);
        let items = RefCell::new(vec![None; tree.nodes.len()]);
        let this = Self::alloc(mtm).set_ivars(ArchiveIvars {
            tree,
            items,
            dates,
            ids,
        });
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }

    fn cell_for(
        &self,
        outline: &NSOutlineView,
        column: Option<&NSTableColumn>,
        item: &AnyObject,
    ) -> Option<Retained<NSView>> {
        let node = self.node(item)?;
        let ids = &self.ivars().ids;
        let col = column?.identifier();
        let (id, mode, text) = if *col == *ids[0] {
            (
                &ids[0],
                NSLineBreakMode::ByTruncatingMiddle,
                node.name.clone(),
            )
        } else if *col == *ids[1] {
            let size = if node.dir {
                "--".into()
            } else {
                byte_count(node.size)
            };
            (&ids[1], NSLineBreakMode::ByTruncatingTail, size)
        } else {
            (
                &ids[2],
                NSLineBreakMode::ByTruncatingTail,
                self.date(node.modified),
            )
        };
        let f = cell(outline, id, mode);
        if **id == *ids[1] {
            f.setAlignment(NSTextAlignment::Right);
        }
        f.setStringValue(&NSString::from_str(&text));
        Some(Retained::into_super(Retained::into_super(f)))
    }

    fn node(&self, item: &AnyObject) -> Option<&Node> {
        let id = item.downcast_ref::<NSNumber>()?.as_u32();
        self.ivars().tree.nodes.get(id as usize)
    }

    fn children(&self, item: Option<&AnyObject>) -> &[u32] {
        match item {
            None => &self.ivars().tree.roots,
            Some(it) => self.node(it).map_or(&[], |n| &n.children),
        }
    }

    fn item(&self, id: u32) -> Retained<AnyObject> {
        let mut items = self.ivars().items.borrow_mut();
        let slot = &mut items[id as usize];
        let n = slot.get_or_insert_with(|| NSNumber::new_u32(id));
        n.clone().into()
    }

    fn date(&self, t: Option<SystemTime>) -> String {
        let Some(secs) = t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()) else {
            return "--".into();
        };
        let d = NSDate::dateWithTimeIntervalSince1970(secs.as_secs_f64());
        self.ivars().dates.stringFromDate(&d).to_string()
    }
}

struct Listing {
    tree: Tree,
    facts: Facts,
    size: (f64, f64),
}

impl Prepared for Listing {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }

    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let (w, h) = self.size;
        let ov = NSOutlineView::initWithFrame(NSOutlineView::alloc(mtm), rect(w, h));
        ov.setStyle(NSTableViewStyle::FullWidth);
        ov.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::FirstColumnOnlyAutoresizingStyle,
        );
        ov.setUsesAlternatingRowBackgroundColors(true);
        ov.setAllowsColumnReordering(false);
        let ids = ["name", "size", "date"].map(NSString::from_str);
        let name_w = (w - SIZE_COLUMN_WIDTH - DATE_COLUMN_WIDTH - 24.0).max(MIN_NAME_COLUMN_WIDTH);
        let name = column("name", "Name", name_w, mtm);
        ov.addTableColumn(&name);
        ov.addTableColumn(&column("size", "Size", SIZE_COLUMN_WIDTH, mtm));
        ov.addTableColumn(&column("date", "Date Modified", DATE_COLUMN_WIDTH, mtm));
        // SAFETY: a column of this outline view.
        unsafe { ov.setOutlineTableColumn(Some(&name)) };
        let source = ArchiveSource::new(self.tree, ids, mtm);
        // SAFETY: the source is retained by the outline view (below) for its whole life.
        unsafe {
            ov.setDataSource(Some(ProtocolObject::from_ref(&*source)));
            ov.setDelegate(Some(ProtocolObject::from_ref(&*source)));
        }
        retain_with(&ov, &source);
        scroll(&ov, self.size, mtm)
    }
}

pub struct Archive;

impl Renderer for Archive {
    fn name(&self) -> &'static str {
        "archive"
    }

    fn supports(&self, kind: &Kind, _: Purpose) -> bool {
        matches!(kind, Kind::Archive(_))
    }

    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        let Kind::Archive(fmt) = req.kind else {
            return Err(Error::Unsupported);
        };
        let lim = limits(req.purpose);
        let l = list_archive(
            &req.path,
            fmt,
            lim.archive_entries,
            lim.archive_bytes,
            cancel,
        )?;
        let n = l.entries.len();
        let entries = if l.truncated {
            format!("First {}", thousands(n))
        } else {
            thousands(n)
        };
        let facts = Facts(vec![
            ("Entries".into(), entries),
            ("Uncompressed".into(), byte_count(l.total_size)),
        ]);
        let tree = build_tree(l.entries, cancel)?;
        Ok(Box::new(Listing {
            tree,
            facts,
            size: req.size,
        }))
    }
}

// ---- font ----

struct FontPreview {
    font: objc2_core_foundation::CFRetained<CTFont>,
    name: String,
    /// Characters the font covers, for the viewer's grid (empty in the pane).
    grid: Vec<char>,
    viewer: bool,
    facts: Facts,
    size: (f64, f64),
}

// SAFETY: the only non-Send field is the CTFont, which is immutable; Core Text documents font
// objects as safe to use from any thread.
unsafe impl Send for FontPreview {}

impl Prepared for FontPreview {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }

    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        // SAFETY: CTFont is toll-free bridged to NSFont.
        let font: &NSFont = unsafe { &*(&*self.font as *const CTFont).cast() };
        let label = NSColor::labelColor();
        let s = NSMutableAttributedString::new();
        let add = |text: &str, f: &NSFont, para: Option<&NSMutableParagraphStyle>| {
            let mut keys: Vec<&NSAttributedStringKey> = Vec::new();
            let mut values: Vec<&AnyObject> = Vec::new();
            // SAFETY: reading AppKit's immutable attribute-name constants.
            unsafe {
                keys.extend([NSFontAttributeName, NSForegroundColorAttributeName]);
            }
            values.extend::<[&AnyObject; 2]>([f.as_ref(), label.as_ref()]);
            if let Some(p) = para {
                // SAFETY: as above.
                keys.push(unsafe { NSParagraphStyleAttributeName });
                values.push(p.as_ref());
            }
            let attrs = NSDictionary::from_slices(&keys, &values);
            // SAFETY: each value matches its key (font, colour, paragraph style).
            let part = unsafe {
                NSAttributedString::initWithString_attributes(
                    NSAttributedString::alloc(),
                    &NSString::from_str(text),
                    Some(&attrs),
                )
            };
            s.appendAttributedString(&part);
        };
        add(
            &format!("{}\n\n", self.name),
            &NSFont::boldSystemFontOfSize(NAME_PT),
            None,
        );
        add(SAMPLE, font, None);
        if self.viewer {
            add(
                "\n\nABCDEFGHIJKLMNOPQRSTUVWXYZ\nabcdefghijklmnopqrstuvwxyz\n0123456789\n\n",
                font,
                None,
            );
            let grid = NSMutableParagraphStyle::new();
            grid.setTabStops(Some(&NSArray::new()));
            grid.setDefaultTabInterval(GRID_TAB as CGFloat);
            let text: String = self.grid.iter().flat_map(|&c| [c, '\t']).collect();
            add(&text, font, Some(&grid));
        }
        Retained::into_super(text_scroll(&s, self.size, self.viewer, None, mtm))
    }
}

/// Unicode general category Cf (format characters: invisible bidi controls, zero-width marks,
/// tags), which would only show as empty grid cells or reorder the grid.
fn is_format(cp: u32) -> bool {
    matches!(
        cp,
        0xAD | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x890..=0x891
            | 0x8E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Printable characters the font covers, in code point order, at most `GRID_MAX_CHARS`.
fn covered(font: &CTFont, cancel: &Cancel) -> Result<Vec<char>, Error> {
    // SAFETY: plain getter on a valid font.
    let set = unsafe { font.character_set() };
    let mut out = Vec::new();
    for cp in 0x21..=0x10FFFFu32 {
        if cp.is_multiple_of(0x10000) {
            check(cancel)?;
        }
        let Some(c) = char::from_u32(cp) else {
            continue;
        };
        if c.is_control() || c.is_whitespace() || is_format(cp) || !set.is_long_character_member(cp)
        {
            continue;
        }
        out.push(c);
        if out.len() == GRID_MAX_CHARS {
            break;
        }
    }
    Ok(out)
}

pub struct Font;

impl Renderer for Font {
    fn name(&self) -> &'static str {
        "font"
    }

    fn supports(&self, kind: &Kind, _: Purpose) -> bool {
        matches!(kind, Kind::Font)
    }

    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        let not_font = || Error::Malformed("not a font".into());
        let url = CFURL::from_file_path(&req.path).ok_or_else(not_font)?;
        // SAFETY: a valid file URL. Creates descriptors only; nothing is registered.
        let descs =
            unsafe { CTFontManagerCreateFontDescriptorsFromURL(&url) }.ok_or_else(not_font)?;
        // SAFETY: the function returns an array of CTFontDescriptor.
        let descs = unsafe { descs.cast_unchecked::<CTFontDescriptor>() };
        let desc = descs.get(0).ok_or_else(not_font)?;
        check(cancel)?;
        // SAFETY: a valid descriptor; a null matrix means the identity transform.
        let font = unsafe { CTFont::with_font_descriptor(&desc, SAMPLE_PT, std::ptr::null()) };
        // SAFETY: plain getters on a valid font.
        let (family, name, style, glyphs) = unsafe {
            (
                font.family_name().to_string(),
                font.display_name().to_string(),
                font.name(objc2_core_text::kCTFontStyleNameKey)
                    .map(|s| s.to_string()),
                font.glyph_count(),
            )
        };
        let viewer = req.purpose == Purpose::Viewer;
        let grid = if viewer {
            covered(&font, cancel)?
        } else {
            Vec::new()
        };
        let mut facts = vec![("Family".into(), family)];
        if let Some(style) = style {
            facts.push(("Style".into(), style));
        }
        facts.push((
            "Glyphs".into(),
            thousands(usize::try_from(glyphs).unwrap_or(0)),
        ));
        if descs.len() > 1 {
            facts.push(("Fonts".into(), thousands(descs.len())));
        }
        Ok(Box::new(FontPreview {
            font,
            name,
            grid,
            viewer,
            facts: Facts(facts),
            size: req.size,
        }))
    }
}
