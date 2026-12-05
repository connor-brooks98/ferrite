use fs_core::Tag;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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
    Tag(Tag),
    SavedSearch(SavedSearch),
    Tool(ToolKind),
    /// Every Trash folder's contents in one list (~/.Trash, iCloud Drive's, other volumes').
    Trash,
}

/// The sidebar's contents, section by section, in display order.
#[derive(Debug, Clone)]
pub struct SidebarModel {
    sections: Vec<(SidebarSection, Vec<SidebarItem>)>,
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
        let mut sections = vec![(SidebarSection::Favorites, favorites)];
        let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
        if icloud.is_dir() {
            sections.push((
                SidebarSection::ICloud,
                vec![SidebarItem::ICloudDrive(icloud)],
            ));
        }
        sections.push((SidebarSection::Locations, vec![SidebarItem::Trash]));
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
        Self { sections }
    }

    pub fn sections(&self) -> &[(SidebarSection, Vec<SidebarItem>)] {
        &self.sections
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
        &self
            .sections
            .iter()
            .find(|(k, _)| *k == SidebarSection::Favorites)
            .expect("favorites")
            .1
    }

    /// Replace the user's favorite folders (AirDrop and Recents stay first).
    pub fn set_favorite_folders(&mut self, folders: Vec<PathBuf>) {
        let favs = self.section_mut(SidebarSection::Favorites);
        favs.retain(|i| !matches!(i, SidebarItem::Folder(_)));
        favs.extend(folders.into_iter().map(SidebarItem::Folder));
    }

    pub fn favorite_folders(&self) -> Vec<PathBuf> {
        self.favorites()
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

    /// Insert a folder at `index` (clamped). Already-present folders are not duplicated.
    pub fn add_favorite(&mut self, path: PathBuf, index: usize) {
        let favs = self.section_mut(SidebarSection::Favorites);
        let item = SidebarItem::Folder(path);
        if favs.contains(&item) {
            return;
        }
        let i = index.min(favs.len());
        favs.insert(i, item);
    }

    pub fn remove_favorite(&mut self, index: usize) {
        let favs = self.section_mut(SidebarSection::Favorites);
        if index < favs.len() {
            favs.remove(index);
        }
    }

    /// The mounted volumes, followed by the Trash.
    pub fn set_volumes(&mut self, mut volumes: Vec<SidebarItem>) {
        volumes.push(SidebarItem::Trash);
        *self.section_mut(SidebarSection::Locations) = volumes;
    }

    pub fn saved_searches(&self) -> Vec<SavedSearch> {
        self.sections
            .iter()
            .find(|(k, _)| *k == SidebarSection::SavedSearches)
            .map(|(_, v)| {
                v.iter()
                    .filter_map(|i| match i {
                        SidebarItem::SavedSearch(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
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
