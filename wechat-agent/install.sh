#!/usr/bin/env bash
# Builds wechat-agent for Android and installs it on the phone connected over adb, along with
# the boot script that keeps it running. Safe to run again to update: settings and the saved
# position are kept.
#
#   ./wechat-agent/install.sh
#
# With several devices connected, pick one first: export ANDROID_SERIAL=<id from adb devices>
set -euo pipefail
cd "$(dirname "$0")"

export PATH="$HOME/.cargo/bin:$PATH"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-/opt/homebrew/share/android-ndk}"
if [ ! -d "$ANDROID_NDK_HOME" ]; then
  echo "No Android NDK at $ANDROID_NDK_HOME. Install it, or set ANDROID_NDK_HOME to where it is." >&2
  exit 1
fi
for tool in adb cargo-ndk; do
  if ! command -v "$tool" > /dev/null; then
    echo "$tool isn't installed. See README.md, under What you need." >&2
    exit 1
  fi
done

echo "Building for Android..."
cargo ndk -t arm64-v8a -P 29 build --release
BIN=target/aarch64-linux-android/release/wechat-agent

echo "Checking the phone..."
adb get-state > /dev/null
if ! adb shell su -c id 2> /dev/null | grep -q "uid=0"; then
  echo "adb can't get root on the phone. In KernelSU, grant root to Shell, then run this again." >&2
  exit 1
fi

TMP=/data/local/tmp/dreta-wechat-install
echo "Installing..."
adb shell "rm -rf $TMP && mkdir -p $TMP"
adb push -q "$BIN" phone/dreta-wechat.sh phone/install-on-phone.sh "$TMP/"
adb shell su -c "sh $TMP/install-on-phone.sh"
