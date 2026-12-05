#!/bin/zsh
# Build a signed, notarized, stapled Ferrite for distribution: Ferrite-<version>.dmg (and a .zip)
# in target/dist.noindex/ (".noindex" keeps Spotlight from listing a second Ferrite in Apps).
#
#   scripts/release.sh                 universal build, Developer ID sign, notarize, staple
#   scripts/release.sh --upload        ...then attach the DMG and zip to the GitHub release v<version>
#                                      and point the Homebrew tap's cask at the new DMG
#   scripts/release.sh --dry-run       sign with any identity, verify, skip notarization
#   scripts/release.sh --app PATH      use an existing Ferrite.app instead of building
#
# One-time setup (run by the owner; it asks for an app-specific password from account.apple.com):
#   xcrun notarytool store-credentials ferrite-notary --apple-id <Apple ID> --team-id <TEAMID>
# Environment:
#   FERRITE_RELEASE_IDENTITY   signing identity (default: the first "Developer ID Application")
#   FERRITE_NOTARY_PROFILE     notarytool keychain profile (default: ferrite-notary)
#   FERRITE_RELEASE_REPO       GitHub repo for --upload (default: connor-brooks98/ferrite)
#   FERRITE_TAP_REPO           Homebrew tap updated by --upload (default: connor-brooks98/homebrew-ferrite;
#                              set it empty to skip). Commits use FERRITE_TAP_EMAIL (default: the
#                              GitHub no-reply address).
set -euo pipefail
cd "${0:A:h}/.."
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

DRY=0 UPLOAD=0 SRC_APP=""
while (( $# )); do
  case "$1" in
    --dry-run) DRY=1 ;;
    --upload) UPLOAD=1 ;;
    --app) SRC_APP="$2"; shift ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

VERSION=$(sed -nE 's/^version = "([^"]+)"/\1/p' Cargo.toml | head -1)
PROFILE="${FERRITE_NOTARY_PROFILE:-ferrite-notary}"
ENT=resources/Ferrite.entitlements
OUT=target/dist.noindex
APP="$OUT/Ferrite.app"
DMG="$OUT/Ferrite-$VERSION.dmg"
ZIP="$OUT/Ferrite-$VERSION.zip"

if [[ -n "${FERRITE_RELEASE_IDENTITY:-}" ]]; then
  IDENTITY="$FERRITE_RELEASE_IDENTITY"
elif (( DRY )); then
  IDENTITY="Apple Development"
else
  IDENTITY=$(security find-identity -v -p codesigning | sed -nE 's/.*"(Developer ID Application:[^"]+)".*/\1/p' | head -1)
  if [[ -z "$IDENTITY" ]]; then
    echo "No \"Developer ID Application\" certificate in the keychain." >&2
    echo "Create one: Xcode > Settings > Accounts > Manage Certificates > + > Developer ID Application." >&2
    exit 1
  fi
fi
if (( ! DRY )) && ! xcrun notarytool history --keychain-profile "$PROFILE" >/dev/null 2>&1; then
  echo "No notarytool credentials named \"$PROFILE\". Run once:" >&2
  echo "  xcrun notarytool store-credentials $PROFILE --apple-id <Apple ID> --team-id <TEAMID>" >&2
  exit 1
fi
echo "== Ferrite $VERSION, signing as: ${IDENTITY%% \(*}"

# ---- build (universal) ----
rm -rf "$OUT"; mkdir -p "$OUT"
if [[ -z "$SRC_APP" ]]; then
  scripts/bundle.sh --universal >/dev/null
  SRC_APP=target/release/bundle/osx/Ferrite.app
fi
ditto "$SRC_APP" "$APP"
echo "   architectures: $(lipo -archs "$APP/Contents/MacOS/Ferrite")"

# ---- sign: inside out, secure timestamp, hardened runtime; no --deep ----
TS=--timestamp
(( DRY )) && TS=--timestamp=none   # a development dry run needn't reach Apple's timestamp server
codesign --force --options runtime $TS -s "$IDENTITY" "$APP/Contents/MacOS/ferrite-indexer"
codesign --force --options runtime $TS --entitlements "$ENT" -s "$IDENTITY" "$APP"
codesign --verify --strict --deep --verbose=1 "$APP"
# (Capture first: `cmd | grep -q` fails under pipefail when grep exits early.)
info=$(codesign -d --entitlements - --xml "$APP" 2>/dev/null)
[[ "$info" == *automation.apple-events* ]] || { echo "entitlements missing from the signature" >&2; exit 1; }
for b in Ferrite ferrite-indexer; do
  info=$(codesign -dv "$APP/Contents/MacOS/$b" 2>&1)
  [[ "$info" == *"(runtime)"* ]] || { echo "$b: hardened runtime missing" >&2; exit 1; }
done
echo "   signature verified (hardened runtime, entitlements)"

notarize() {  # $1: file to submit
  local log="$OUT/notary-${1:t}.json"
  xcrun notarytool submit "$1" --keychain-profile "$PROFILE" --wait --output-format json > "$log"
  local st id
  st=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['status'])" "$log")
  id=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['id'])" "$log")
  if [[ "$st" != "Accepted" ]]; then
    echo "notarization of ${1:t}: $st" >&2
    xcrun notarytool log "$id" --keychain-profile "$PROFILE" >&2 || true
    exit 1
  fi
  echo "   notarized ${1:t} ($id)"
}

if (( DRY )); then
  echo "== dry run: not notarized; $APP"
  exit 0
fi

# ---- notarize and staple the app ----
ditto -c -k --keepParent "$APP" "$OUT/submit.zip"
notarize "$OUT/submit.zip"
rm -f "$OUT/submit.zip"
xcrun stapler staple -q "$APP"
spctl --assess --type execute -vv "$APP" 2>&1 | sed 's/^/   /'

# ---- zip and DMG (the DMG is signed and notarized too) ----
ditto -c -k --keepParent "$APP" "$ZIP"
STAGE="$OUT/dmg-stage"; mkdir -p "$STAGE"
ditto "$APP" "$STAGE/Ferrite.app"
ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -volname "Ferrite $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG"
rm -rf "$STAGE"
codesign --force $TS -s "$IDENTITY" "$DMG"
notarize "$DMG"
xcrun stapler staple -q "$DMG"
spctl --assess --type open --context context:primary-signature -vv "$DMG" 2>&1 | sed 's/^/   /'
shasum -a 256 "$DMG" "$ZIP" | sed 's/^/   sha256 /'

if (( UPLOAD )); then
  REPO="${FERRITE_RELEASE_REPO:-connor-brooks98/ferrite}"
  gh release upload "v$VERSION" "$DMG" "$ZIP" --repo "$REPO" --clobber
  echo "   uploaded to $REPO v$VERSION"

  # ---- Homebrew tap: point Casks/ferrite.rb at this DMG ----
  TAP="${FERRITE_TAP_REPO-connor-brooks98/homebrew-ferrite}"
  if [[ -n "$TAP" ]]; then
    SHA=$(shasum -a 256 "$DMG" | cut -d' ' -f1)
    TAPDIR="$OUT/tap"
    rm -rf "$TAPDIR"
    gh repo clone "$TAP" "$TAPDIR" -- -q
    CASK="$TAPDIR/Casks/ferrite.rb"
    sed -i '' -E "s/^  version \"[^\"]*\"/  version \"$VERSION\"/; s/^  sha256 \"[^\"]*\"/  sha256 \"$SHA\"/" "$CASK"
    if git -C "$TAPDIR" diff --quiet; then
      echo "   tap already at $VERSION"
    else
      git -C "$TAPDIR" -c user.name="${FERRITE_TAP_NAME:-connor-brooks98}" \
        -c user.email="${FERRITE_TAP_EMAIL:-247718836+connor-brooks98@users.noreply.github.com}" \
        commit -qam "ferrite $VERSION"
      git -C "$TAPDIR" push -q
      echo "   tap $TAP: ferrite $VERSION"
    fi
    rm -rf "$TAPDIR"
  fi
fi
echo "== done: $DMG"
