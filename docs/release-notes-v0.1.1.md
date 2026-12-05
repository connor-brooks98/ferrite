Ferrite 0.1.1 fixes the Trash on new installs and lets you arrange the sidebar.

## Fixed

- **Trash looked empty on a fresh install.** macOS lets an app move files to the Trash but not list it until the app has Full Disk Access. Ferrite now says so in the Trash view, with where to turn access on, instead of showing "No items". Your files were never lost: they were in the Trash all along.

## New

- **Reorder Favorites:** drag any Favorites row, AirDrop and Recents included. The order is kept.
- **Cloud drives in Locations:** Google Drive, OneDrive, Dropbox, Box and other providers that keep a folder in `~/Library/CloudStorage` appear in Locations by name.
- **Your own Locations:** drop a folder, iCloud Drive or a favorite into Locations to keep it there. Drag to reorder, and right-click › Remove from Sidebar to take it out.

## Install

With Homebrew:

```sh
brew tap connor-brooks98/ferrite
brew trust connor-brooks98/ferrite   # once; Homebrew 7 and later only load taps you trust
brew install --cask ferrite
```

Or download **Ferrite-0.1.1.dmg** below, open it, and drag Ferrite to Applications. It is signed with a Developer ID, notarized by Apple, and runs on Apple silicon and Intel Macs with macOS 15 or later. Then turn on Ferrite in System Settings › Privacy & Security › Full Disk Access, and reopen it: Ferrite needs that to show the Trash and index the whole disk.

SHA-256:
- `Ferrite-0.1.1.dmg`: `9dd3a67b15fede968072949ec7c0aaea3158e19cbc8e4557e5ea91319bbd6fa7`
- `Ferrite-0.1.1.zip`: `e5e3a6db7504ee151e6c25bc2f96e5ac62144fa362df9adab530a68725663353`

## License

MIT.
