#!/bin/sh
set -eu

fixture_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
run_dir=$(mktemp -d "${TMPDIR:-/tmp}/rikka-m4.XXXXXX")
bundle="$run_dir/RikkaM4Fixture.app"
executable="$bundle/Contents/MacOS/RikkaM4Fixture"
mkdir -p "$bundle/Contents/MacOS"

cat > "$bundle/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.rikka.m4.fixture</string>
<key>CFBundleExecutable</key><string>RikkaM4Fixture</string>
<key>CFBundleName</key><string>RikkaM4Fixture</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
PLIST

xcrun swiftc -module-cache-path "$run_dir/swift-cache" \
    "$fixture_dir/window-probe.swift" -o "$executable"
printf 'Fixture state  %s/state.json\n' "$run_dir"
printf 'Fixture commands  %s/command\n' "$run_dir"
exec "$executable" "$run_dir"
