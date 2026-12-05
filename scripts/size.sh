#!/bin/zsh
# Build the release bundle and report stripped binary sizes plus the bundle total.
# Exits 1 when the bundle exceeds FERRITE_SIZE_BUDGET_KB (M3 baseline + 4608 KB; raised from +4096 at M4, owner kept symbol names).
#   scripts/size.sh                 build via scripts/bundle.sh, then measure
#   FERRITE_SIZE_NOBUILD=1 ...      measure the existing bundle only
set -euo pipefail
cd "${0:A:h}/.."
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

BASELINE_KB=4696
BUDGET_KB="${FERRITE_SIZE_BUDGET_KB:-$((BASELINE_KB + 4608))}"
APP=target/release/bundle/osx/Ferrite.app

[[ -n "${FERRITE_SIZE_NOBUILD:-}" ]] || scripts/bundle.sh >/dev/null

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
for b in Ferrite ferrite-indexer; do
  strip -o "$TMP/$b" "$APP/Contents/MacOS/$b" 2>/dev/null
  printf '%-16s %6d KB (stripped)\n' "$b" "$(( $(stat -f %z "$TMP/$b") / 1024 ))"
done

TOTAL_KB="$(du -sk "$APP" | cut -f1)"
printf '%-16s %6d KB (budget %d KB, baseline %d KB)\n' bundle "$TOTAL_KB" "$BUDGET_KB" "$BASELINE_KB"
if (( TOTAL_KB > BUDGET_KB )); then
  echo "FAIL: bundle exceeds budget by $((TOTAL_KB - BUDGET_KB)) KB" >&2
  exit 1
fi
echo OK
