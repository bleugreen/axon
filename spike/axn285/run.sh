#!/bin/bash
# axn/285 unsandboxed spike rerun. Throwaway; removed before the PR.
# Builds Spike.app (com.bleugreen.axon.spike285, log-only handlers) in a temp dir, runs it as the
# private launchd job dev.axon.spike285, and drives `open` against it. Touches no Axon registration.
set -u
# SPIKE_BIN: a prebuilt spike binary (built elsewhere and copied in); otherwise cargo builds it.
# WORK: the bench directory (default a fresh temp dir); its logs are kept.
SRC=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-$(mktemp -d "${TMPDIR:-/tmp}/axn285-spike.XXXXXX")}
mkdir -p "$WORK"; rm -rf "$WORK/Spike.app" "$WORK"/spike*.log*
LABEL=dev.axon.spike285
DOMAIN=gui/$(id -u)
APP=$WORK/Spike.app
LOG=$WORK/spike.log
EXE=$APP/Contents/MacOS/Spike
launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null
pkill -f "Spike.app/Contents/MacOS/Spike" 2>/dev/null

mkdir -p "$APP/Contents/MacOS"
if [ -n "${SPIKE_BIN:-}" ]; then
  cp "$SPIKE_BIN" "$EXE"
else
  echo "== build"
  cargo build -q --release --manifest-path "$SRC/Cargo.toml" --target-dir "$WORK/target" || exit 1
  cp "$WORK/target/release/spike" "$EXE"
fi
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.bleugreen.axon.spike285</string>
<key>CFBundleExecutable</key><string>Spike</string>
<key>CFBundleName</key><string>Spike</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>
EOF
codesign -s - -f "$APP" >/dev/null 2>&1
cat > "$WORK/$LABEL.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$LABEL</string>
<key>ProgramArguments</key><array><string>$EXE</string><string>v2</string></array>
<key>EnvironmentVariables</key><dict>
<key>SPIKE_LOG</key><string>$LOG</string>
<key>SPIKE_SEND_TO</key><string>com.apple.finder,com.bleugreen.axon.spike285</string>
<key>SPIKE_EARLY</key><string>${SPIKE_EARLY:-}</string>
<key>SPIKE_PORT</key><string>${SPIKE_PORT:-1}</string>
</dict>
<key>ProcessType</key><string>Interactive</string>
</dict></plist>
EOF

spikes() { pgrep -f "Spike.app/Contents/MacOS/Spike" | tr '\n' ' '; }
registered() { lsappinfo list | grep -B4 -A1 "pid = $1 " | grep -E 'bundleID|pid =|sandboxed' | sed -E 's/token=\[[^]]*\]//' || echo "    (not registered)"; }

echo "== bootstrap"
launchctl bootstrap "$DOMAIN" "$WORK/$LABEL.plist" || { echo "bootstrap failed"; exit 1; }
sleep 2
PID=$(launchctl print "$DOMAIN/$LABEL" | awk '/^\tpid = /{print $3}')
echo "job pid=$PID"
echo "-- LaunchServices before check-in:"; registered "$PID"

echo "== open before check-in (does it launch a second process?)"
open "$APP"; echo "open exit=$?"; sleep 3
echo "spike pids: $(spikes)"
for p in $(spikes); do [ "$p" != "$PID" ] && { echo "second process $p:"; registered "$p"; kill "$p"; }; done
sleep 1

echo "== check in, take port, start receiver"
touch "$LOG.checkin"; sleep 4
echo "-- LaunchServices after check-in:"; registered "$PID"
echo "-- visibility (type, application mode, front app):"
lsappinfo info -only type -only applicationType -only isStopped -only hidden "$PID" 2>&1 | head -5
lsappinfo front | xargs -I{} lsappinfo info -only name {} 2>/dev/null | head -2

for i in 1 2 3 4 5; do
  echo "== open #$i"; s=$(date +%s); open "$APP"; echo "open exit=$? secs=$(( $(date +%s) - s ))"; sleep 2
done
echo "spike pids after opens: $(spikes)"

touch "$LOG.send"; sleep 25
echo "== spike log"; cat "$LOG"
[ -f "$WORK/spike-unmanaged.log" ] && { echo "== unmanaged log"; cat "$WORK/spike-unmanaged.log"; }

launchctl bootout "$DOMAIN/$LABEL"; sleep 0.5
pkill -f "Spike.app/Contents/MacOS/Spike" 2>/dev/null
LSREG=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
"$LSREG" -u "$APP" 2>&1 | head -3
rm -rf "$APP" "$WORK/$LABEL.plist"
echo "== cleaned up (logs kept in $WORK)"; echo "spike pids left: $(spikes)"
