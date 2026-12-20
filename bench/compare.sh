#!/bin/bash
# Compares this version with the Swift one it replaced: test results, DSP cost, and the CPU and memory of the
# running app.   Usage: bench/compare.sh [path/to/brir.wav]
#
# The Swift version is built from git history, so this needs its commit and the Swift compiler. The apps run one at
# a time under bundle IDs of their own, so your settings aren't touched. Keep their windows uncovered for a fair
# comparison. The "convolving" figures need the BRIR Convolver Surround device (used as a silent capture source), a
# second output device, and microphone access for the terminal; without them they're skipped.
set -euo pipefail
cd "$(dirname "$0")/.."
SWIFT_COMMIT=8103a4f
WORK="$PWD/build/bench"
WAV="${1:-}"
[[ -n "$WAV" ]] && WAV="$(cd "$(dirname "$WAV")" && pwd)/$(basename "$WAV")"
SECONDS_EACH="${SECONDS_EACH:-20}"
mkdir -p "$WORK"

if [[ ! -d "$WORK/swift/build/BRIR Convolver.app" ]]; then
    echo "Building the Swift version ($SWIFT_COMMIT)…"
    rm -rf "$WORK/swift"; mkdir -p "$WORK/swift"
    git archive "$SWIFT_COMMIT" | tar -x -C "$WORK/swift"
    "$WORK/swift/build.sh" > "$WORK/swift-build.log" 2>&1
fi
echo "Building the Rust version…"
./build.sh > "$WORK/rust-build.log" 2>&1

ID=com.phil.brirconvolver.bench
PID=""
cleanup() {
    [[ -n "$PID" ]] && kill "$PID" 2>/dev/null
    defaults delete "$ID.swift" 2>/dev/null
    defaults delete "$ID.rust" 2>/dev/null
    return 0
}
trap cleanup EXIT

for v in swift rust; do
    src="build/BRIR Convolver.app"; [[ $v == swift ]] && src="$WORK/swift/$src"
    app="$WORK/$v.app"
    rm -rf "$app"; cp -R "$src" "$app"
    /usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier $ID.$v" "$app/Contents/Info.plist"
    codesign --force --sign - --timestamp=none "$app" 2>/dev/null
    "$app/Contents/MacOS/BRIRConvolver" --selftest "$WAV" > "$WORK/$v-selftest.txt" || echo "$v: self-test FAILED"
done

echo; echo "== Self-test: checks by name (no output below means the same checks pass) =="
checks() { grep -E '^\[(PASS|FAIL)\]' "$1" | sed -E 's/:.*//; s/[-+]?[0-9.]+(e-[0-9]+)?//g'; }
diff <(checks "$WORK/swift-selftest.txt") <(checks "$WORK/rust-selftest.txt") || true

echo; echo "== DSP, % of one core (lower is better) =="
printf '%-22s %8s %8s\n' "" Swift Rust
cost() { sed -nE 's/^\[INFO\] (.*) \([0-9]+ sources\) B= *([0-9]+) .*→ ([0-9.]+)% of one core.*/\1 B=\2|\3/p' "$1"; }
join -t'|' <(cost "$WORK/swift-selftest.txt" | sort) <(cost "$WORK/rust-selftest.txt" | sort) |
    while IFS='|' read -r name a b; do printf '%-22s %8s %8s\n' "$name" "$a" "$b"; done

cpu_seconds() { ps -o cputime= -p "$1" | awk -F: '{ t = 0; for (i = 1; i <= NF; i++) t = t * 60 + $i; print t }'; }
measure() { # version label
    "$WORK/$1.app/Contents/MacOS/BRIRConvolver" -ApplePersistenceIgnoreState YES >/dev/null 2>&1 &
    PID=$!
    sleep 8
    local a b memory running=""
    a=$(cpu_seconds $PID); sleep "$SECONDS_EACH"; b=$(cpu_seconds $PID)
    memory=$(footprint -p $PID 2>/dev/null | awk '/phys_footprint:/ { print $2, $3 }')
    if [[ "$2" == convolving ]]; then
        log show --last "$((SECONDS_EACH + 10))s" --style compact --info \
            --predicate "processID == $PID AND eventMessage BEGINSWITH 'capture '" 2>/dev/null |
            grep -qE 'callbacks \+[1-9]' || running="  (no audio callbacks: not a valid result)"
    fi
    printf '%-12s %-6s %6s%% CPU  %s%s\n' "$2" "$1" \
        "$(awk "BEGIN { printf \"%.1f\", ($b - $a) * 100 / $SECONDS_EACH }")" "$memory" "$running"
    kill $PID; wait $PID 2>/dev/null || true
    PID=""
}

echo; echo "== Running app, window open, over $SECONDS_EACH s =="
set_both() { for v in swift rust; do defaults write "$ID.$v" "$@"; done; }
[[ -n "$WAV" ]] && set_both irPath -string "$WAV"
set_both useVirtualDevice -bool false
set_both enabled -bool false
for v in swift rust; do measure $v idle; done
if [[ -n "$WAV" && -d /Library/Audio/Plug-Ins/HAL/BRIRConvolverSurround.driver ]]; then
    set_both inputUID -string com.phil.brirconvolver.device.surround
    set_both enabled -bool true
    for v in swift rust; do measure $v convolving; done
else
    echo "convolving: skipped (needs a BRIR argument and the surround device)"
fi
