Ferrite 0.1.3 fixes the spinning beachball at launch and adds several Finder-style conveniences.

## New

- **Add to Favorites** is now a right-click option on folders.
- **Back remembers where you were.** Going back out of a folder returns to the same scroll position and selection.
- **Copy the path.** Right-click the path bar at the bottom of a window to copy it.
- **Drag items onto Trash** in the sidebar to move them there.
- **Settings › Search › Spotlight.** A button that opens Spotlight's Search Privacy list, so you can stop Spotlight indexing a folder that changes constantly (code, builds, agents).

## Fixed

- **Spinning beachball at launch.** The bottom bar asked macOS for purgeable free space on the main thread, which could block for seconds while the disk was busy. It now shows an instant figure and fills in the exact one in the background.
- **Trash** now follows changes made outside Ferrite, so its list and icon match the Trash on the desktop.
- **A sidebar favorite whose folder was moved or deleted** now says so, instead of doing nothing when clicked.
- **Google Drive folders** open My Drive directly, and permission errors explain what to do. Ferrite also declares File Provider access, which Google Drive needs.

## Install

With Homebrew:

```sh
brew upgrade --cask ferrite
```

Or let Ferrite update itself from Settings › Updates, or download **Ferrite-0.1.3.dmg** below. It is signed with a Developer ID, notarized by Apple, and runs on Apple silicon and Intel Macs with macOS 15 or later.

SHA-256:
- `Ferrite-0.1.3.dmg`: `d1c02e8b2fac85ced6f2191535fc71d49b69d16d2036414285f3d2be1a97012e`
- `Ferrite-0.1.3.zip`: `ba00fc4ca460954d7069e01541447b8bcfba470b3fcd1e4e912f6aaad0dcd0c5`

## License

MIT.
