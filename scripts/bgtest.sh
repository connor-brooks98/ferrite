#!/bin/zsh
# Run a Ferrite test-driver script in the background (never activates the app or sends input).
#   scripts/bgtest.sh path/to/script.txt   → prints the JSON lines written by `dump`
# The script should end with `quit`; the run is killed after FERRITE_TEST_TIMEOUT seconds (60).
# No FERRITE_INDEX_DIR: the run has no index at all (searches find nothing). To test search, set
# FERRITE_INDEX_DIR and FERRITE_INDEX_ROOTS to a temp folder in the environment.
set -uo pipefail
cd "${0:A:h}/.."
APP=target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite
OUT=$(mktemp -t ferrite-test)
FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT="$1" FERRITE_TEST_OUT="$OUT" "$APP" >/dev/null 2>&1 &
PID=$!
for _ in $(seq 1 $(( ${FERRITE_TEST_TIMEOUT:-60} * 10 ))); do
  kill -0 $PID 2>/dev/null || break
  sleep 0.1
done
kill $PID 2>/dev/null && echo '{"label":"TIMEOUT"}'
cat "$OUT"
rm -f "$OUT"
