#!/system/bin/sh
# Full dual-freeze acceptance on AVD (root). Expects:
#   /data/local/tmp/bgfreeze  — x86_64 (or matching ABI) bgfreeze binary
# Usage: adb root && adb push ... && adb shell sh /data/local/tmp/avd-full-test.sh
set -e
PKG=io.appium.android.apis
MOD=/data/adb/modules/ksu-bgfreeze
DATA=/data/adb/ksu-bgfreeze
LOG=/data/local/tmp/ksu-bgfreeze.log
BIN=/data/local/tmp/bgfreeze
RESULT=/data/local/tmp/avd-full-test.result

rm -f "$RESULT" "$LOG"
mkdir -p "$MOD/bin" "$DATA"
cp -f "$BIN" "$MOD/bin/bgfreeze"
chmod 755 "$MOD/bin/bgfreeze"
printf 'id=ksu-bgfreeze\nname=KSU BG Freeze\nversion=v0.6.9\nversionCode=609\nauthor=btwl\ndescription=avd-full-test\n' > "$MOD/module.prop"
echo stop > "$DATA/mode"
echo "$PKG" > "$DATA/blacklist.txt"
rm -f "$DATA/allow-disable" "$DATA/circuit.open" "$DATA/panic" "$DATA"/frozen.* "$DATA"/tombstone.* "$DATA/daemon.lock" "$DATA/daemon.pid"
touch "$DATA/allow-binder-freeze"
pkill -f bgfreeze 2>/dev/null || true
sleep 1

echo "===selfcheck==="
"$BIN" selfcheck || true
UID=$(awk -v p="$PKG" '$1==p {print $2; exit}' /data/system/packages.list)
echo "uid=$UID"
[ -n "$UID" ] || { echo FAIL_no_uid > "$RESULT"; exit 1; }
CG=/sys/fs/cgroup/apps/uid_${UID}/cgroup.freeze
echo "cgroup_node=$CG"

am force-stop "$PKG" 2>/dev/null || true
am start -n io.appium.android.apis/.ApiDemos >/dev/null 2>&1 || \
  monkey -p "$PKG" -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1
sleep 3
input keyevent 3
sleep 2

"$MOD/bin/bgfreeze" daemon >/dev/null 2>&1 &
DPID=$!
echo "daemon_pid=$DPID"

FROZEN=0
i=0
while [ $i -lt 20 ]; do
  if [ -f "$DATA/frozen.$PKG" ]; then FROZEN=1; break; fi
  if [ -f "$CG" ] && [ "$(cat "$CG" 2>/dev/null)" = 1 ]; then FROZEN=1; break; fi
  i=$((i + 1))
  sleep 3
done

echo "===log_freeze==="
tail -n 50 "$LOG" 2>/dev/null || true

if [ "$FROZEN" != 1 ]; then
  echo FAIL_freeze_timeout > "$RESULT"
  kill "$DPID" 2>/dev/null || true
  exit 2
fi

CGVAL=$(cat "$CG" 2>/dev/null || echo missing)
echo "cgroup.freeze=$CGVAL"
if [ "$CGVAL" != 1 ]; then
  echo FAIL_cgroup_not_1 > "$RESULT"
  kill "$DPID" 2>/dev/null || true
  exit 3
fi
if ! grep -q "binder-freeze $PKG" "$LOG" && ! grep -q "freeze $PKG .*binder=ok=" "$LOG"; then
  echo FAIL_no_binder_log > "$RESULT"
  kill "$DPID" 2>/dev/null || true
  exit 4
fi

am start -n io.appium.android.apis/.ApiDemos >/dev/null 2>&1 || \
  monkey -p "$PKG" -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1
sleep 10

echo "===log_thaw==="
tail -n 50 "$LOG" 2>/dev/null || true
CGVAL2=$(cat "$CG" 2>/dev/null || echo missing)
echo "cgroup.freeze_after=$CGVAL2"
if [ "$CGVAL2" = 1 ]; then
  echo FAIL_thaw_still_1 > "$RESULT"
  kill "$DPID" 2>/dev/null || true
  exit 5
fi
if ! grep -q "thaw $PKG" "$LOG"; then
  echo FAIL_no_thaw_log > "$RESULT"
  kill "$DPID" 2>/dev/null || true
  exit 6
fi

rm -f "$DATA/allow-binder-freeze"
kill "$DPID" 2>/dev/null || true
echo "PASS_dual_freeze_uid=$UID" | tee "$RESULT"
exit 0
