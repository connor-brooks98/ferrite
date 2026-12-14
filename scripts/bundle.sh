#!/bin/zsh
# Build Ferrite.app and sign it with the "Apple Development" identity (never ad-hoc), so that
# Full Disk Access and Keychain grants survive rebuilds.
#   scripts/bundle.sh             release build for this Mac's architecture
#   scripts/bundle.sh --universal arm64 + x86_64 in one binary
# The app lands in target/app.noindex/ (".noindex" keeps Spotlight and Launchpad from listing this
# development copy next to the released Ferrite in /Applications).
set -euo pipefail
cd "${0:A:h}/.."
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

BUILT=target/release/bundle/osx/Ferrite.app   # where cargo-bundle writes it
APP=target/app.noindex/Ferrite.app
IDENTITY="${FERRITE_SIGN_IDENTITY:-Apple Development}"

(cd crates/app && cargo bundle --release --bin Ferrite --format osx >/dev/null 2>&1)
rm -rf "$APP"; mkdir -p "${APP:h}"
mv "$BUILT" "$APP"

if [[ "${1:-}" == "--universal" ]]; then
  cargo build --release -p app --bin Ferrite --target aarch64-apple-darwin
  cargo build --release -p app --bin Ferrite --target x86_64-apple-darwin
  lipo -create -output "$APP/Contents/MacOS/Ferrite" \
    target/aarch64-apple-darwin/release/Ferrite target/x86_64-apple-darwin/release/Ferrite
fi

# The scanning helper runs as its own process (its large scan heap goes back to macOS on exit).
if [[ "${1:-}" == "--universal" ]]; then
  cargo build --release -p index --bin ferrite-indexer --target aarch64-apple-darwin
  cargo build --release -p index --bin ferrite-indexer --target x86_64-apple-darwin
  lipo -create -output "$APP/Contents/MacOS/ferrite-indexer" \
    target/aarch64-apple-darwin/release/ferrite-indexer target/x86_64-apple-darwin/release/ferrite-indexer
else
  cargo build --release -p index --bin ferrite-indexer >/dev/null 2>&1
  cp target/release/ferrite-indexer "$APP/Contents/MacOS/ferrite-indexer"
fi

# Settings cargo-bundle doesn't write.
# Shown when macOS asks to let Ferrite control Finder (used to trash items the system Trash call
# refuses, e.g. some files in iCloud folders).
PLIST="$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Delete :NSPrincipalClass" "$PLIST" 2>/dev/null || true
/usr/libexec/PlistBuddy -c "Add :NSPrincipalClass string NSApplication" "$PLIST"
/usr/libexec/PlistBuddy -c "Set :LSMinimumSystemVersion 15.0" "$PLIST" 2>/dev/null \
  || /usr/libexec/PlistBuddy -c "Add :LSMinimumSystemVersion string 15.0" "$PLIST"
/usr/libexec/PlistBuddy -c "Delete :NSSupportsAutomaticGraphicsSwitching" "$PLIST" 2>/dev/null || true
/usr/libexec/PlistBuddy -c "Add :NSSupportsAutomaticGraphicsSwitching bool true" "$PLIST"
/usr/libexec/PlistBuddy -c "Delete :NSAppleEventsUsageDescription" "$PLIST" 2>/dev/null || true
/usr/libexec/PlistBuddy -c "Add :NSAppleEventsUsageDescription string 'Ferrite asks Finder to move items to the Trash when macOS won’t let it move them itself.'" "$PLIST"

# Shown when macOS asks to let Ferrite read a cloud drive's files (Google Drive, OneDrive, …
# in ~/Library/CloudStorage). Without a purpose string macOS refuses those folders outright
# ("you don't have permission") instead of asking, even with Full Disk Access on.
/usr/libexec/PlistBuddy -c "Delete :NSFileProviderDomainUsageDescription" "$PLIST" 2>/dev/null || true
/usr/libexec/PlistBuddy -c "Add :NSFileProviderDomainUsageDescription string 'Ferrite shows and moves the files in your cloud drives, such as Google Drive and OneDrive.'" "$PLIST"

codesign --force --deep --options runtime --timestamp=none --entitlements resources/Ferrite.entitlements -s "$IDENTITY" "$APP"
echo "$APP"
