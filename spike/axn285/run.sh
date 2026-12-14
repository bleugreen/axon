#!/bin/bash
# axn/285 unsandboxed spike. Throwaway; removed before the PR.
# Builds (or copies, with SPIKE_BIN) Spike.app (com.bleugreen.axon.spike285, logging handlers) into
# WORK, runs it as the private launchd job dev.axon.spike285, and drives `open` against it.
# Touches no Axon registration and sends Apple events only to itself.
# Passes SPIKE_EARLY, SPIKE_PORT, SPIKE_TRAILER, SPIKE_LATENCY, SPIKE_BLOCK through (see main.rs).
set -u
SRC=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-$(mktemp -d "${TMPDIR:-/tmp}/axn285-spike.XXXXXX")}
mkdir -p "$WORK"; rm -rf "$WORK/Spike.app" "$WORK"/spike*.log*
LABEL=dev.axon.spike285
DOMAIN=gui/$(id -u)
APP=$WORK/Spike.app
LOG=$WORK/spike.log
EXE=$APP/Contents/MacOS/Spike
LSREG=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null
pkill -f "Spike.app/Contents/MacOS/Spike" 2>/dev/null

mkdir -p "$APP/Contents/MacOS"
if [ -n "${SPIKE_BIN:-}" ]; then
  cp "$SPIKE_BIN" "$EXE"
else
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
<key>RunAtLoad</key><true/>
<key>ProgramArguments</key><array><string>$EXE</string><string>v2</string></array>
<key>EnvironmentVariables</key><dict>
<key>SPIKE_LOG</key><string>$LOG</string>
<key>SPIKE_EARLY</key><string>${SPIKE_EARLY:-}</string>
<key>SPIKE_PORT</key><string>${SPIKE_PORT:-1}</string>
<key>SPIKE_TRAILER</key><string>${SPIKE_TRAILER:-1}</string>
<key>SPIKE_LATENCY</key><string>${SPIKE_LATENCY:-0}</string>
<key>SPIKE_BLOCK</key><string>${SPIKE_BLOCK:-0}</string>
</dict>
<key>ProcessType</key><string>Interactive</string>
</dict></plist>
EOF

spikes() { pgrep -f "Spike.app/Contents/MacOS/Spike" | tr '\n' ' '; }
registered() { lsappinfo list | grep -B4 -A1 "pid = $1 " | grep -E 'bundleID|pid =' | sed -E 's/token=\[[^]]*\]//' || echo "    (not registered)"; }

launchctl bootstrap "$DOMAIN" "$WORK/$LABEL.plist" || { echo "bootstrap failed"; exit 1; }
sleep 2
PID=$(launchctl print "$DOMAIN/$LABEL" | awk '/^\tpid = /{print $3}')
echo "job pid=$PID"
[ -z "$PID" ] && { echo "job did not start"; launchctl bootout "$DOMAIN/$LABEL"; exit 1; }

if [ "${PRE_OPEN:-0}" = 1 ]; then
  echo "== open before check-in"
  open "$APP"; echo "open exit=$?"; sleep 3
  for p in $(spikes); do [ "$p" != "$PID" ] && { echo "second process $p (killed)"; kill "$p"; }; done
  sleep 1
fi

touch "$LOG.checkin"; sleep 4
echo "-- after check-in:"; registered "$PID"
touch "$LOG.block"; sleep 1

for i in 1 2 3 4 5; do
  s=$(date +%s); open "$APP" 2>&1 | sed 's/^/    /'; rc=${PIPESTATUS[0]}
  echo "open #$i exit=$rc secs=$(( $(date +%s) - s ))"; sleep 2
done
echo "spike pids after opens: $(spikes) (job $PID)"

touch "$LOG.send"; sleep 12
echo "== spike log"; cat "$LOG" | sed -E 's/^[0-9]{9}//'
[ -f "$WORK/spike-unmanaged.log" ] && { echo "== unmanaged log"; cat "$WORK/spike-unmanaged.log"; }

launchctl bootout "$DOMAIN/$LABEL"; sleep 0.5
pkill -f "Spike.app/Contents/MacOS/Spike" 2>/dev/null
"$LSREG" -u "$APP" 2>&1 | head -3
rm -rf "$APP" "$WORK/$LABEL.plist"
echo "== cleaned up; spike pids left: $(spikes)"
