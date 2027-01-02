#!/bin/sh
# Builds StemMenu.app (menu bar status for the eseq stem server) into ./build.
# Pass --install to copy it to ~/Applications and launch it.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
out="$here/build/StemMenu.app"
# The menu runs its own copy of the eseq CLI, so cleaning target/ leaves it
# working. Swapped in by rename: the stem server may be running the old one.
(cd "$repo" && cargo build --profile fast -p sequencer --bin eseq)
mkdir -p "$here/build"
cp "${CARGO_TARGET_DIR:-$repo/target}/fast/eseq" "$here/build/eseq.new"
mv -f "$here/build/eseq.new" "$here/build/eseq"
rm -rf "$out"
mkdir -p "$out/Contents/MacOS"
cat > "$here/build/Config.swift" <<CFG
let defaultLibrary = "$repo/.local"
let defaultEseq = "$here/build/eseq"
CFG
swiftc -O -o "$out/Contents/MacOS/StemMenu" "$here/main.swift" "$here/queue.swift" "$here/build/Config.swift"
cat > "$out/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>dev.eseq.stemmenu</string>
  <key>CFBundleName</key><string>StemMenu</string>
  <key>CFBundleExecutable</key><string>StemMenu</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSUIElement</key><true/>
</dict></plist>
PLIST
codesign -s - --force "$out" >/dev/null 2>&1 || true
echo "built $out"
if [ "${1:-}" = "--install" ]; then
  pkill -x StemMenu || true
  rm -rf "$HOME/Applications/StemMenu.app"
  mkdir -p "$HOME/Applications"
  cp -R "$out" "$HOME/Applications/"
  open "$HOME/Applications/StemMenu.app"
  echo "installed and launched ~/Applications/StemMenu.app"
fi
