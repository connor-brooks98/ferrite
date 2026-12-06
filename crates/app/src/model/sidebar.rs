use fs_core::Tag;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use super::settings::SidebarShow;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarSection {
    Favorites,
    ICloud,
    Locations,
    Network,
    SavedSearches,
    Tools,
    Tags,
}

/// The disk tools listed in the sidebar's Tools section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolKind {
    FreeUpSpace,
    LargeFiles,
    Duplicates,
    TidyDownloads,
}

impl ToolKind {
    pub const ALL: [ToolKind; 4] = [
        ToolKind::FreeUpSpace,
        ToolKind::LargeFiles,
        ToolKind::Duplicates,
        ToolKind::TidyDownloads,
    ];

    pub fn title(self) -> &'static str {
        match self {
            ToolKind::FreeUpSpace => "Free Up Space",
            ToolKind::LargeFiles => "Large Files",
            ToolKind::Duplicates => "Duplicates",
            ToolKind::TidyDownloads => "Tidy Downloads",
        }
    }

    /// SF Symbol for the sidebar.
    pub fn symbol(self) -> &'static str {
        match self {
            ToolKind::FreeUpSpace => "internaldrive",
            ToolKind::LargeFiles => "chart.bar.doc.horizontal",
            ToolKind::Duplicates => "doc.on.doc",
            ToolKind::TidyDownloads => "tray.and.arrow.down",
        }
    }
}

/// A search kept in the sidebar: the text as typed, plus its scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SavedSearch {
    pub name: String,
    pub text: String,
    /// Search only under this folder (None = This Mac).
    pub folder: Option<PathBuf>,
    pub include_system: bool,
}

impl SavedSearch {
    pub fn renamed(mut self, name: &str) -> Self {
        self.name = name.into();
        self
    }
}

pub fn saved_searches_to_json(list: &[SavedSearch]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".into())
}

/// Unreadable data gives an empty list (the sidebar must still open).
pub fn saved_searches_from_json(s: &str) -> Vec<SavedSearch> {
    serde_json::from_str(s).unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SidebarItem {
    AirDrop,
    Recents,
    Folder(PathBuf),
    ICloudDrive(PathBuf),
    Volume {
        path: PathBuf,
        name: String,
        ejectable: bool,
    },
    /// A cloud provider's folder in ~/Library/CloudStorage (Google Drive, OneDrive, Dropbox, …).
    Cloud {
        path: PathBuf,
        name: String,
    },
    Tag(Tag),
    SavedSearch(SavedSearch),
    Tool(ToolKind),
    /// Every Trash folder's contents in one list (~/.Trash, iCloud Drive's, other volumes').
    Trash,
}

impl SidebarItem {
    /// The folder a row opens, if it stands for one.
    pub fn path(&self) -> Option<&Path> {
        match self {
            SidebarItem::Folder(p)
            | SidebarItem::ICloudDrive(p)
            | SidebarItem::Volume { path: p, .. }
            | SidebarItem::Cloud { path: p, .. } => Some(p),
            _ => None,
        }
    }
}

/// How AirDrop and Recents are kept in the saved Favorites list (folders are kept as paths).
pub const AIRDROP_ENTRY: &str = "ferrite:airdrop";
pub const RECENTS_ENTRY: &str = "ferrite:recents";

/// What dropping a sidebar row (or a folder) between sidebar rows does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarDrop {
    /// Reorder Favorites: `from` → the gap `to` (gap indices count the list before the move).
    MoveFavorite { from: usize, to: usize },
    AddFavorite { path: PathBuf, at: usize },
    /// Reorder the user's own Locations rows (indices within those rows).
    MoveLocation { from: usize, to: usize },
    AddLocation { path: PathBuf, at: usize },
}

/// The sidebar's contents, section by section, in display order.
#[derive(Debug, Clone)]
pub struct SidebarModel {
    sections: Vec<(SidebarSection, Vec<SidebarItem>)>,
    volumes: Vec<SidebarItem>,
    clouds: Vec<SidebarItem>,
    /// Folders the user added to Locations, after the volumes and cloud drives.
    locations: Vec<PathBuf>,
    /// Every favorite in order, shown or not (the Favorites section holds the shown ones).
    favs: Vec<SidebarItem>,
    show: SidebarShow,
}

impl SidebarModel {
    pub fn default_for(home: &Path) -> Self {
        let favorites = vec![
            SidebarItem::AirDrop,
            SidebarItem::Recents,
            SidebarItem::Folder(PathBuf::from("/Applications")),
            SidebarItem::Folder(home.join("Desktop")),
            SidebarItem::Folder(home.join("Documents")),
            SidebarItem::Folder(home.join("Downloads")),
            SidebarItem::Folder(home.to_path_buf()),
        ];
        let mut sections = vec![(SidebarSection::Favorites, favorites.clone())];
        let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
        if icloud.is_dir() {
            sections.push((
                SidebarSection::ICloud,
                vec![SidebarItem::ICloudDrive(icloud)],
            ));
        }
        sections.push((SidebarSection::Locations, Vec::new()));
        sections.push((SidebarSection::Network, Vec::new()));
        sections.push((SidebarSection::SavedSearches, Vec::new()));
        sections.push((
            SidebarSection::Tools,
            ToolKind::ALL.into_iter().map(SidebarItem::Tool).collect(),
        ));
        sections.push((
            SidebarSection::Tags,
            Tag::standard().into_iter().map(SidebarItem::Tag).collect(),
        ));
        let mut m = Self {
            sections,
            volumes: Vec::new(),
            clouds: cloud_drives(&home.join("Library/CloudStorage")),
            locations: Vec::new(),
            favs: favorites,
            show: SidebarShow::default(),
        };
        m.compose_locations();
        m
    }

    /// Show or hide the optional items (Settings › Sidebar).
    pub fn set_show(&mut self, show: SidebarShow) {
        self.show = show;
        self.compose_favorites();
        self.compose_locations();
    }

    pub fn show(&self) -> SidebarShow {
        self.show
    }

    /// Whether a section is drawn at all (empty ones never are).
    pub fn section_shown(&self, s: SidebarSection) -> bool {
        match s {
            SidebarSection::ICloud => self.show.icloud,
            SidebarSection::SavedSearches => self.show.saved_searches,
            SidebarSection::Tools => self.show.tools,
            SidebarSection::Tags => self.show.tags,
            _ => true,
        }
    }

    fn fav_shown(&self, i: &SidebarItem) -> bool {
        match i {
            SidebarItem::AirDrop => self.show.airdrop,
            SidebarItem::Recents => self.show.recents,
            _ => true,
        }
    }

    fn compose_favorites(&mut self) {
        let shown: Vec<SidebarItem> = self.favs.iter().filter(|i| self.fav_shown(i)).cloned().collect();
        *self.section_mut(SidebarSection::Favorites) = shown;
    }

    /// The position in the full list of the shown row `i`.
    fn fav_index(&self, i: usize) -> Option<usize> {
        let item = self.favorites().get(i)?;
        self.favs.iter().position(|x| x == item)
    }

    /// The full list's gap for the shown gap `g` (just before the shown row `g`, or the end).
    /// None past the end.
    fn fav_gap(&self, g: usize) -> Option<usize> {
        match g.cmp(&self.favorites().len()) {
            std::cmp::Ordering::Less => self.fav_index(g),
            std::cmp::Ordering::Equal => Some(self.favs.len()),
            std::cmp::Ordering::Greater => None,
        }
    }

    pub fn sections(&self) -> &[(SidebarSection, Vec<SidebarItem>)] {
        &self.sections
    }

    pub fn section(&self, s: SidebarSection) -> &[SidebarItem] {
        self.sections
            .iter()
            .find(|(k, _)| *k == s)
            .map_or(&[], |(_, v)| v.as_slice())
    }

    fn section_mut(&mut self, s: SidebarSection) -> &mut Vec<SidebarItem> {
        &mut self
            .sections
            .iter_mut()
            .find(|(k, _)| *k == s)
            .expect("section always present")
            .1
    }

    pub fn favorites(&self) -> &[SidebarItem] {
        self.section(SidebarSection::Favorites)
    }

    /// Replace the user's favorite folders (AirDrop and Recents stay first).
    pub fn set_favorite_folders(&mut self, folders: Vec<PathBuf>) {
        self.favs.retain(|i| !matches!(i, SidebarItem::Folder(_)));
        self.favs.extend(folders.into_iter().map(SidebarItem::Folder));
        self.compose_favorites();
    }

    pub fn favorite_folders(&self) -> Vec<PathBuf> {
        self.favs
            .iter()
            .filter_map(|i| {
                if let SidebarItem::Folder(p) = i {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Favorites in order, as saved: folder paths plus `AIRDROP_ENTRY` / `RECENTS_ENTRY`.
    pub fn favorite_entries(&self) -> Vec<String> {
        self.favs
            .iter()
            .filter_map(|i| match i {
                SidebarItem::AirDrop => Some(AIRDROP_ENTRY.to_string()),
                SidebarItem::Recents => Some(RECENTS_ENTRY.to_string()),
                SidebarItem::Folder(p) => Some(p.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect()
    }

    /// Restore Favorites from `favorite_entries`. Lists saved before Favorites could be
    /// reordered hold only folders: AirDrop and Recents then go first, as they used to.
    pub fn set_favorite_entries(&mut self, entries: &[String]) {
        let mut favs: Vec<SidebarItem> = Vec::new();
        for e in entries {
            let item = match e.as_str() {
                AIRDROP_ENTRY => SidebarItem::AirDrop,
                RECENTS_ENTRY => SidebarItem::Recents,
                "" => continue,
                p => SidebarItem::Folder(PathBuf::from(p)),
            };
            if !favs.contains(&item) {
                favs.push(item);
            }
        }
        if !favs.contains(&SidebarItem::Recents) {
            favs.insert(0, SidebarItem::Recents);
        }
        if !favs.contains(&SidebarItem::AirDrop) {
            favs.insert(0, SidebarItem::AirDrop);
        }
        self.favs = favs;
        self.compose_favorites();
    }

    /// Insert a folder at `index` (clamped). Already-present folders are not duplicated.
    /// Indexes and gaps here count the rows shown.
    pub fn add_favorite(&mut self, path: PathBuf, index: usize) -> bool {
        let item = SidebarItem::Folder(path);
        if self.favs.contains(&item) {
            return false;
        }
        let i = self.fav_gap(index.min(self.favorites().len())).unwrap_or(self.favs.len());
        self.favs.insert(i, item);
        self.compose_favorites();
        true
    }

    pub fn remove_favorite(&mut self, index: usize) {
        if let Some(i) = self.fav_index(index) {
            self.favs.remove(i);
            self.compose_favorites();
        }
    }

    /// Move a Favorites row into the gap `to` (counted before the move). False if nothing moved.
    pub fn move_favorite(&mut self, from: usize, to: usize) -> bool {
        let (Some(f), Some(t)) = (self.fav_index(from), self.fav_gap(to)) else { return false };
        let moved = move_to_gap(&mut self.favs, f, t);
        self.compose_favorites();
        moved
    }

    /// The mounted volumes (Locations: volumes, cloud drives, the user's folders, Trash).
    pub fn set_volumes(&mut self, volumes: Vec<SidebarItem>) {
        self.volumes = volumes;
        self.compose_locations();
    }

    /// The cloud providers' folders (see `cloud_drives`).
    pub fn set_clouds(&mut self, clouds: Vec<SidebarItem>) {
        self.clouds = clouds;
        self.compose_locations();
    }

    pub fn user_locations(&self) -> &[PathBuf] {
        &self.locations
    }

    pub fn set_user_locations(&mut self, paths: Vec<PathBuf>) {
        self.locations.clear();
        for p in paths {
            if !p.as_os_str().is_empty() && !self.locations.contains(&p) {
                self.locations.push(p);
            }
        }
        self.compose_locations();
    }

    /// Where the user's own rows start within Locations (after volumes and cloud drives).
    pub fn user_locations_start(&self) -> usize {
        self.volumes.len() + self.shown_clouds().len()
    }

    fn shown_clouds(&self) -> &[SidebarItem] {
        if self.show.cloud_drives { &self.clouds } else { &[] }
    }

    /// Add a folder to Locations at `at` among the user's rows (clamped). Folders Locations
    /// already shows (a volume, a cloud drive, an added folder) aren't added again.
    pub fn add_location(&mut self, path: PathBuf, at: usize) -> bool {
        let shown = self
            .volumes
            .iter()
            .chain(&self.clouds)
            .any(|i| i.path() == Some(path.as_path()));
        if shown || self.locations.contains(&path) {
            return false;
        }
        let at = at.min(self.locations.len());
        self.locations.insert(at, path);
        self.compose_locations();
        true
    }

    pub fn move_location(&mut self, from: usize, to: usize) -> bool {
        let moved = move_to_gap(&mut self.locations, from, to);
        self.compose_locations();
        moved
    }

    pub fn remove_location(&mut self, path: &Path) -> bool {
        let n = self.locations.len();
        self.locations.retain(|p| p != path);
        self.compose_locations();
        self.locations.len() != n
    }

    fn compose_locations(&mut self) {
        let mut v = self.volumes.clone();
        v.extend(self.shown_clouds().iter().cloned());
        v.extend(self.locations.iter().cloned().map(SidebarItem::Folder));
        if self.show.trash {
            v.push(SidebarItem::Trash);
        }
        *self.section_mut(SidebarSection::Locations) = v;
    }

    /// What dropping the row at (`from`, index) into the gap `gap` of section `to` would do,
    /// and the gap it lands in (Locations only takes drops among the user's own rows, so the
    /// gap is moved there). None: the drop isn't allowed.
    pub fn plan_row_drop(
        &self,
        from: (SidebarSection, usize),
        to: SidebarSection,
        gap: usize,
    ) -> Option<(SidebarDrop, usize)> {
        let item = self.section(from.0).get(from.1)?;
        match to {
            SidebarSection::Favorites => {
                let gap = gap.min(self.favorites().len());
                if from.0 == SidebarSection::Favorites {
                    return Some((SidebarDrop::MoveFavorite { from: from.1, to: gap }, gap));
                }
                self.plan_folder_drop(item.path()?, to, gap)
            }
            SidebarSection::Locations => {
                let start = self.user_locations_start();
                let gap = gap.clamp(start, start + self.locations.len());
                if from.0 == SidebarSection::Locations {
                    let i = from.1.checked_sub(start).filter(|i| *i < self.locations.len())?;
                    return Some((SidebarDrop::MoveLocation { from: i, to: gap - start }, gap));
                }
                self.plan_folder_drop(item.path()?, to, gap)
            }
            _ => None,
        }
    }

    /// Dropping a folder (from a file list, Finder, or another sidebar section) into a gap.
    pub fn plan_folder_drop(
        &self,
        path: &Path,
        to: SidebarSection,
        gap: usize,
    ) -> Option<(SidebarDrop, usize)> {
        match to {
            SidebarSection::Favorites => {
                let gap = gap.min(self.favorites().len());
                let item = SidebarItem::Folder(path.to_path_buf());
                (!self.favorites().contains(&item))
                    .then(|| (SidebarDrop::AddFavorite { path: path.into(), at: gap }, gap))
            }
            SidebarSection::Locations => {
                let start = self.user_locations_start();
                let gap = gap.clamp(start, start + self.locations.len());
                let shown = self.section(to).iter().any(|i| i.path() == Some(path));
                (!shown).then(|| {
                    (SidebarDrop::AddLocation { path: path.into(), at: gap - start }, gap)
                })
            }
            _ => None,
        }
    }

    /// Carry out a planned drop. True if the sidebar changed.
    pub fn apply_drop(&mut self, d: SidebarDrop) -> bool {
        match d {
            SidebarDrop::MoveFavorite { from, to } => self.move_favorite(from, to),
            SidebarDrop::AddFavorite { path, at } => self.add_favorite(path, at),
            SidebarDrop::MoveLocation { from, to } => self.move_location(from, to),
            SidebarDrop::AddLocation { path, at } => self.add_location(path, at),
        }
    }

    pub fn saved_searches(&self) -> Vec<SavedSearch> {
        self.section(SidebarSection::SavedSearches)
            .iter()
            .filter_map(|i| match i {
                SidebarItem::SavedSearch(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn set_saved_searches(&mut self, list: Vec<SavedSearch>) {
        *self.section_mut(SidebarSection::SavedSearches) =
            list.into_iter().map(SidebarItem::SavedSearch).collect();
    }

    /// Add a search, replacing one with the same name (in place).
    pub fn add_saved_search(&mut self, s: SavedSearch) {
        let list = self.section_mut(SidebarSection::SavedSearches);
        match list
            .iter_mut()
            .find(|i| matches!(i, SidebarItem::SavedSearch(x) if x.name == s.name))
        {
            Some(slot) => *slot = SidebarItem::SavedSearch(s),
            None => list.push(SidebarItem::SavedSearch(s)),
        }
    }

    pub fn remove_saved_search(&mut self, name: &str) {
        self.section_mut(SidebarSection::SavedSearches)
            .retain(|i| !matches!(i, SidebarItem::SavedSearch(x) if x.name == name));
    }
}

/// Move `v[from]` into the gap `to` (0 = before the first item, len = after the last), with
/// gaps counted before the move, as NSOutlineView reports drop positions.
fn move_to_gap<T>(v: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from >= v.len() || to > v.len() {
        return false;
    }
    let dest = if to > from { to - 1 } else { to };
    if dest == from {
        return false;
    }
    let x = v.remove(from);
    v.insert(dest, x);
    true
}

/// The cloud providers' folders in `dir` (~/Library/CloudStorage), named as Finder names them,
/// sorted by name. Only the folder itself is listed, never what's inside it.
pub fn cloud_drives(dir: &Path) -> Vec<SidebarItem> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let names: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    cloud_titles(&names)
        .into_iter()
        .map(|(n, name)| SidebarItem::Cloud {
            path: dir.join(n),
            name,
        })
        .collect()
}

/// (folder name, title) for CloudStorage folders such as `GoogleDrive-me@example.com`,
/// `OneDrive-Personal`, `OneDrive-Contoso`, `Dropbox`, `Box-Box`. The account is shown only
/// when it tells two folders apart, or names a OneDrive work account. Sorted by title.
pub fn cloud_titles(names: &[String]) -> Vec<(String, String)> {
    fn split(n: &str) -> (&str, Option<&str>) {
        match n.split_once('-') {
            Some((p, a)) if !a.is_empty() => (p, Some(a)),
            _ => (n.trim_end_matches('-'), None),
        }
    }
    fn provider(p: &str) -> String {
        match p {
            "GoogleDrive" => "Google Drive".into(),
            "OneDrive" => "OneDrive".into(),
            "Dropbox" => "Dropbox".into(),
            "Box" => "Box".into(),
            "pCloudDrive" | "pCloud" => "pCloud Drive".into(),
            other => other.into(),
        }
    }
    let mut out: Vec<(String, String)> = names
        .iter()
        .map(|n| {
            let (p, acct) = split(n);
            let same = names.iter().filter(|m| split(m).0 == p).count();
            let title = provider(p);
            let show = match acct {
                None => false,
                Some(a) if a == p || a == "Personal" => same > 1 && a != p,
                Some(_) if p == "OneDrive" => true,
                Some(_) => same > 1,
            };
            let title = match acct {
                Some(a) if show => format!("{title} – {a}"),
                _ => title,
            };
            (n.clone(), title)
        })
        .collect();
    out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()).then(a.0.cmp(&b.0)));
    out
}
