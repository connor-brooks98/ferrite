Ferrite 0.1.2 adds a Settings window and updates itself from now on.

## New

- **Settings (⌘,)** with four tabs:
  - **General:** Light, Dark or Automatic appearance. Where new windows open (Home, Desktop, Documents or the last folder you were in). The view folders open in (Icons, List or Gallery), and whether new windows show hidden files and the preview pane. Whether double-click opens files in Ferrite Viewer. Full Disk Access status, with a link to turn it on.
  - **Sidebar:** choose which items show: Recents, AirDrop, iCloud Drive, cloud drives, Trash, Saved Searches, Tools and Tags.
  - **Search:** the quick-search shortcut (⌥Space, ⌃⌥Space, ⇧⌥Space or Off). How big the search index is, and a Rebuild Index button. Folders to leave out of search results, which takes effect immediately.
  - **Updates:** check for updates now or once a day, read what's new, then Install and Relaunch.
- **Built-in updates.** An update is installed only if its checksum matches, it is signed by Ferrite's Developer ID, notarized by Apple, and the version promised. The old version goes to the Trash. If you installed with Homebrew, Ferrite points you at `brew upgrade` instead. This is the first version that can update itself, so 0.1.1 and earlier need this one installed by hand.
- **First-scan progress.** While Ferrite indexes your disk for the first time, the bottom bar shows a progress bar, how much is scanned, about how many items are left and, after a few seconds, about how long that will take.

## Changed

- ⌘N opens the folder chosen in Settings › General › New windows open at (Home by default), instead of the front window's folder. Choose "The last folder you were in" for close to the old behaviour.

## Install

With Homebrew:

```sh
brew tap connor-brooks98/ferrite
brew trust connor-brooks98/ferrite   # once; Homebrew 7 and later only load taps you trust
brew install --cask ferrite          # or: brew upgrade --cask ferrite
```

Or download **Ferrite-0.1.2.dmg** below, open it, and drag Ferrite to Applications. It is signed with a Developer ID, notarized by Apple, and runs on Apple silicon and Intel Macs with macOS 15 or later. Then turn on Ferrite in System Settings › Privacy & Security › Full Disk Access, and reopen it: Ferrite needs that to show the Trash and index the whole disk.

SHA-256:
- `Ferrite-0.1.2.dmg`: `797167eb8030f8d148dc39beb63e5e9bc18261e20d09fbd1a8b6b6620f01fbc2`
- `Ferrite-0.1.2.zip`: `3f102a4d0fcacadcdb498e61f8d11e7443724c3240768d62c0eaac35effaddce`

## License

MIT.
