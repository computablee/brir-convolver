#!/bin/bash
# Compares three versions: the Swift original, the last Rust version before the optimizations, and this one. Prints the
# test results, the cost of the DSP, and the CPU and memory of the running app.
#   Usage: bench/compare.sh path/to/brir.wav
#
# The older versions are built from git history, so this needs their commits and the Swift compiler. The apps run one at
# a time under bundle IDs of their own, so your settings aren't touched. Leave the Mac alone meanwhile, on mains power
# and with nothing else running.
#
# The "convolving" figures need the BRIR Convolver Surround device and microphone access for the terminal. Noise is
# played to that device, and the result to OUTPUT_UID (default: the macOS output, so turn that down first). Without
# sound the comparison would be worthless: how much of the work is skipped in silence differs between versions.
#
# It takes about 40 minutes, 20 of them for the memory over time (MEMORY_MINUTES=0 leaves that out).
set -euo pipefail
cd "$(dirname "$0")/.."
WAV="$(cd "$(dirname "${1:?path to a BRIR}")" && pwd)/$(basename "$1")"
SECONDS_EACH="${SECONDS_EACH:-10}"
ROUNDS="${ROUNDS:-3}"
MEMORY_MINUTES="${MEMORY_MINUTES:-20}"
OUTPUT_UID="${OUTPUT_UID:-}"
WORK="$PWD/build/bench"
VERSIONS="swift before now"
SURROUND=com.phil.brirconvolver.device.surround
ID=com.phil.brirconvolver.bench
mkdir -p "$WORK"

old() { # name commit
    [[ -d "$WORK/$1/build/BRIR Convolver.app" ]] && return
    echo "Building $1 ($2)…"
    rm -rf "${WORK:?}/$1"; mkdir -p "$WORK/$1"
    git archive "$2" | tar -x -C "$WORK/$1"
    CARGO_TARGET_DIR="$WORK/$1/target" "$WORK/$1/build.sh" > "$WORK/$1-build.log" 2>&1
}
old swift 8103a4f
old before d7c8eed
echo "Building this version…"
./build.sh > "$WORK/now-build.log" 2>&1

# The resampling on its own, built from each version's own source files.
xcrun swiftc -O -wmo -parse-as-library -swift-version 5 -target arm64-apple-macos14.4 \
    "$WORK"/swift/Sources/{WAV,BRIR}.swift bench/resample.swift -o "$WORK/resample-swift"
rust_resampler() { # name, folder of that version, its compiled dependencies
    local deps="$3" m
    for m in wav brir parallel; do
        [[ ! -f "$2/src/$m.rs" ]] || echo "#[path = \"$2/src/$m.rs\"] #[allow(dead_code)] mod $m;"
    done > "$WORK/resample-$1.rs"
    cat bench/resample.rs >> "$WORK/resample-$1.rs"
    PATH="$PATH:$HOME/.cargo/bin:/opt/homebrew/bin" rustc --edition 2021 --target aarch64-apple-darwin \
        -C opt-level=3 -C lto=fat -C codegen-units=1 -C panic=abort -L "dependency=$deps" \
        --extern "objc2_foundation=$(ls -t "$deps"/libobjc2_foundation-*.rlib | head -1)" \
        "$WORK/resample-$1.rs" -o "$WORK/resample-$1"
}
DEPS=aarch64-apple-darwin/release/deps
rust_resampler before "$WORK/before" "$WORK/before/target/$DEPS"
rust_resampler now "$PWD" "${CARGO_TARGET_DIR:-$PWD/target}/$DEPS"

xcrun clang -O1 -framework AudioToolbox -framework CoreFoundation bench/noise.c -o "$WORK/noise"
xcrun clang -dynamiclib -framework AppKit bench/windows.m -o "$WORK/windows.dylib"

PID=""; PIDS=""; NOISE=""
cleanup() {
    [[ -n "$PID" ]] && kill "$PID" 2>/dev/null
    [[ -n "$PIDS" ]] && kill $PIDS 2>/dev/null
    [[ -n "$NOISE" ]] && kill "$NOISE" 2>/dev/null
    for v in $VERSIONS; do defaults delete "$ID.$v" 2>/dev/null; done
    return 0
}
trap cleanup EXIT
caffeinate -dis -w $$ &

for v in $VERSIONS; do
    src="$WORK/$v/build/BRIR Convolver.app"; [[ $v == now ]] && src="build/BRIR Convolver.app"
    app="$WORK/$v.app"
    rm -rf "${app:?}"; cp -R "$src" "$app"
    /usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier $ID.$v" "$app/Contents/Info.plist"
    codesign --force --sign - --timestamp=none "$app" 2>/dev/null
    set_() { defaults write "$ID.$v" "$@"; }
    set_ blockSize -int 512; set_ useVirtualDevice -bool false
    set_ inputUID -string $SURROUND; set_ outputUID -string "$OUTPUT_UID"
done

median() { sort -n | awk '{ x[NR] = $1 } END { if (NR) print x[int((NR + 1) / 2)]; else print "–" }'; }

for r in $(seq "$ROUNDS"); do
    for v in $VERSIONS; do
        "$WORK/$v.app/Contents/MacOS/BRIRConvolver" --selftest "$WAV" > "$WORK/$v-selftest-$r.txt" ||
            echo "$v: self-test FAILED"
    done
done
echo; echo "== Self-test: checks the Swift version has and this one doesn't (none, if nothing follows) =="
checks() { grep -E '^\[(PASS|FAIL)\]' "$1" | sed -E 's/:.*//; s/[-+]?[0-9.]+(e-[0-9]+)?//g' | sort -u; }
comm -23 <(checks "$WORK/swift-selftest-1.txt") <(checks "$WORK/now-selftest-1.txt")

echo; echo "== Computing (median of $ROUNDS) =="
printf '%-34s %8s %8s %8s\n' "" $VERSIONS
line() { # label, sed expression that picks the figure
    printf '%-34s' "$1"
    for v in $VERSIONS; do printf ' %8s' "$(sed -nE "$2" "$WORK/$v"-selftest-[0-9]*.txt | median)"; done
    echo
}
for l in stereo 7.1; do
    for b in 64 128 256 512; do
        line "$l, partition $b, % of a core" "s/^\[INFO\] $l \([0-9]+ sources\) B= *$b .*→ ([0-9.]+)% of one core.*/\1/p"
    done
done
# The app only ever resamples the BRIR; macOS converts what other apps play. Hence a BRIR at an unusual rate.
FAST="$WORK/brir-196k.wav"
afconvert -f WAVE -d LEI24@196000 --src-complexity bats -r 127 "$WAV" "$FAST"
printf '%-34s' "resampling from 196 to 48 kHz, ms"
for v in $VERSIONS; do
    printf ' %8s' "$(for r in $(seq "$ROUNDS"); do "$WORK/resample-$v" "$FAST" 48000; done | tee "$WORK/resample-$v.txt" | median)"
done
echo
line "analysis, ms" 's/^\[INFO\] analysis computed in ([0-9.]+) ms.*/\1/p'

cpu_seconds() { ps -o cputime= -p "$1" | awk -F: '{ t = 0; for (i = 1; i <= NF; i++) t = t * 60 + $i; print t }'; }
megabytes() { footprint -p "$1" 2>/dev/null | awk '/phys_footprint:/ { print $3 ~ /KB/ ? $2 / 1024 : $3 ~ /GB/ ? $2 * 1024 : $2 }'; }
launch() { # version, windows, BRIR; sets PID
    WINDOWS=$2 DYLD_INSERT_LIBRARIES="$WORK/windows.dylib" "$WORK/$1.app/Contents/MacOS/BRIRConvolver" \
        -ApplePersistenceIgnoreState YES -irPath "$3" >/dev/null 2>"$WORK/run.log" &
    PID=$!
}
# Not an argument like the BRIR: those are strings, which the Swift version takes for "off".
convolution() { defaults write "$ID.$1" enabled -bool "$([[ $2 == on ]] && echo true || echo false)"; }
measure() { # version, windows, on|off, native|196k
    local t0 a b memory run="$WORK/run-$1-$2-$3-$4" brir="$WAV"
    [[ $4 == 196k ]] && brir="$FAST"
    t0=$(date "+%Y-%m-%d %H:%M:%S")
    convolution "$1" "$3"
    launch "$1" "$2" "$brir"
    sleep 7
    a=$(cpu_seconds $PID); sleep "$SECONDS_EACH"; b=$(cpu_seconds $PID)
    memory=$(megabytes $PID)
    if [[ $3 == on ]] && ! /usr/bin/log show --start "$t0" --style compact --info \
        --predicate "processID == $PID AND eventMessage BEGINSWITH 'capture '" 2>/dev/null | grep -qE 'callbacks \+[1-9]'; then
        echo "$1, windows $2: no audio callbacks, not counted" >&2
    else
        awk "BEGIN { printf \"%.2f\n\", ($b - $a) * 100 / $SECONDS_EACH }" >> "$run.cpu"
        echo "$memory" >> "$run.memory"
    fi
    echo "$1 $2 $3 $4: $(tail -1 "$run.cpu" 2>/dev/null)% $memory MB; $(grep windows: "$WORK/run.log")" >> "$WORK/runs.txt"
    kill $PID; wait $PID 2>/dev/null || true
    PID=""
}

if [[ ! -d /Library/Audio/Plug-Ins/HAL/BRIRConvolverSurround.driver ]]; then
    echo "The running app: skipped (needs the surround device)"; exit
fi
rm -f "$WORK"/run-*.cpu "$WORK"/run-*.memory "$WORK/runs.txt"
"$WORK/noise" $SURROUND & NOISE=$!
STATES="closed-on-native analysis-on-native analysis-off-native closed-on-196k analysis-on-196k"
for r in $(seq "$ROUNDS"); do
    for s in $STATES; do
        for v in $VERSIONS; do measure $v ${s//-/ }; done
    done
done
for what in cpu memory; do
    echo; echo "== The running app, $what ($([[ $what == cpu ]] && echo '% of a core' || echo 'MB, just after launch'), median of $ROUNDS × $SECONDS_EACH s) =="
    printf '%-34s %8s %8s %8s\n' "windows-convolution-BRIR" $VERSIONS
    for s in $STATES; do
        printf '%-34s' "$s"
        for v in $VERSIONS; do printf ' %8s' "$(cat "$WORK/run-$v-$s.$what" 2>/dev/null | median)"; done
        echo
    done
done

# The Swift version leaks at every update of its meters, 15 times a second, which the figures above are too early to
# show. Memory doesn't depend on how busy the Mac is, so all the apps can run at once here.
if [[ "$MEMORY_MINUTES" != 0 ]]; then
    echo; echo "== Memory over time while convolving, MB =="
    printf '%-10s' minutes; PIDS=""
    for w in closed analysis; do
        for v in $VERSIONS; do
            convolution $v on; launch $v $w "$WAV"
            PIDS="$PIDS $PID"; printf ' %16s' "$v-$w"
        done
    done
    echo; PID=""
    sleep 20
    for m in $(seq 0 "$MEMORY_MINUTES"); do
        [[ $m == 0 ]] || sleep 60
        printf '%-10s' "$m"; for p in $PIDS; do printf ' %16s' "$(megabytes $p)"; done; echo
    done
fi
