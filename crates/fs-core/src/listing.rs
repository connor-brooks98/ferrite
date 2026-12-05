use crate::{Entry, FsError, read_dir_bulk};
use std::cmp::Ordering;
use std::path::Path;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum SortKey {
    #[default]
    Name,
    Modified,
    Created,
    Added,
    Size,
    Kind,
}

/// Sort like Finder. Ties on the chosen key fall back to name (always ascending).
pub fn sort_entries(v: &mut [Entry], key: SortKey, ascending: bool) {
    v.sort_by(|a, b| {
        let primary = match key {
            SortKey::Name => finder_name_cmp(&a.name, &b.name),
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::Created => a.created.cmp(&b.created),
            SortKey::Added => a.added.cmp(&b.added),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Kind => format!("{:?}", a.kind).cmp(&format!("{:?}", b.kind)),
        };
        let primary = if ascending {
            primary
        } else {
            primary.reverse()
        };
        primary.then_with(|| finder_name_cmp(&a.name, &b.name))
    });
}

/// Case-insensitive, number-aware comparison ("file2" < "file10"), as Finder sorts names.
pub fn finder_name_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b), // equal ignoring case: stable tiebreak
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let na = take_digits(&mut ai);
                let nb = take_digits(&mut bi);
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                let o = x.to_lowercase().cmp(y.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

fn take_digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
        s.push(c);
        it.next();
    }
    s
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListOptions {
    pub show_hidden: bool,
}

/// List a folder's direct children. Hidden items (dotfiles, `UF_HIDDEN`) are dropped
/// unless `opts.show_hidden` is set. Order is unspecified; sort with `sort_entries`.
pub fn list_dir(dir: &Path, opts: &ListOptions) -> Result<Vec<Entry>, FsError> {
    let mut v = read_dir_bulk(dir)?;
    if !opts.show_hidden {
        v.retain(|e| !e.flags.is_hidden());
    }
    Ok(v)
}
