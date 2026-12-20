#!/bin/bash
# Double-click to build BRIR Convolver, run its DSP self-test, and install it to /Applications.
cd "$(dirname "$0")"
{
  echo "=== $(date) ==="
  sw_vers; "$HOME/.cargo/bin/rustc" --version 2>/dev/null || rustc --version 2>&1
  ./build.sh --test && ./build.sh --install
  echo "EXIT: $?"
} 2>&1 | tee build.log
echo; echo "Done — you can close this window."
