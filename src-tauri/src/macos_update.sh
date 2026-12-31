#!/bin/sh
# Atomic macOS .app updater (.zip and .dmg):
# 1. Waits for the old app PID to exit cleanly.
# 2. Unpacks verified .zip or mounts verified .dmg read-only, strips quarantine,
#    verifies bundle signature + CFBundleIdentifier.
# 3. Atomically replaces the old .app with the new .app, launches the new version,
#    verifies startup readiness (rolling back on crash), brings the new window to front,
#    and deletes previous.app + temporary staging directory + optional source package.
pid=$1
pkg_path=$2
stage=$3
app_dest=$4
status_file=$5
cleanup_source=${6:-}
keep_stage=0
dmg_mounted=0
mnt_dir="$stage/mnt"

case "$stage" in
  "$(dirname "$app_dest")"/qdl-update-*) ;;
  *) exit 1 ;;
esac
[ -d "$stage" ] && [ ! -L "$stage" ] && [ -d "$app_dest" ] && [ ! -L "$app_dest" ] || exit 1

cleanup_all() {
  if [ "$dmg_mounted" = 1 ]; then
    /usr/bin/hdiutil detach "$mnt_dir" -quiet 2>/dev/null || /usr/bin/hdiutil detach "$mnt_dir" -force -quiet 2>/dev/null || true
  fi
  if [ "$keep_stage" = 0 ]; then
    /bin/rm -rf -- "$stage"
  fi
}
trap cleanup_all EXIT

save_status() {
  /usr/bin/printf '%s\n' "$1" > "$stage/result" &&
    /bin/mv -f "$stage/result" "$status_file"
}

relaunch_previous() {
  /usr/bin/open "$app_dest" >/dev/null 2>&1 || true
  exit 1
}

fail_before_swap() {
  save_status failed || true
  relaunch_previous
}

start_previous() {
  save_status restored || true
  relaunch_previous
}

for attempt in $(/usr/bin/seq 1 160); do
  kill -0 "$pid" 2>/dev/null || break
  /bin/sleep 0.25
done
if kill -0 "$pid" 2>/dev/null; then exit 1; fi

unpacked="$stage/unpacked"
plist=/usr/libexec/PlistBuddy
bundle_id=$("$plist" -c 'Print CFBundleIdentifier' "$app_dest/Contents/Info.plist") || fail_before_swap
/bin/mkdir "$unpacked" || fail_before_swap

case "$pkg_path" in
  *.dmg|*.DMG)
    /bin/mkdir "$mnt_dir" || fail_before_swap
    /usr/bin/hdiutil attach -nobrowse -readonly -noverify -mountpoint "$mnt_dir" "$pkg_path" >/dev/null 2>&1 || fail_before_swap
    dmg_mounted=1
    dmg_app=$(/usr/bin/find "$mnt_dir" -maxdepth 2 -name '*.app' -type d -print -quit)
    [ -n "$dmg_app" ] || fail_before_swap
    src_app="$unpacked/$(basename "$dmg_app")"
    /usr/bin/ditto "$dmg_app" "$src_app" || fail_before_swap
    if /usr/bin/hdiutil detach "$mnt_dir" -quiet 2>/dev/null; then
      dmg_mounted=0
    fi
    ;;
  *)
    /usr/bin/ditto -x -k "$pkg_path" "$unpacked" || fail_before_swap
    src_app=$(/usr/bin/find "$unpacked" -maxdepth 2 -name '*.app' -type d -print -quit)
    ;;
esac

[ -n "$src_app" ] || fail_before_swap
/usr/bin/xattr -dr com.apple.quarantine "$src_app" >/dev/null 2>&1 || true
/usr/bin/codesign --verify --deep --strict "$src_app" >/dev/null 2>&1 || fail_before_swap
[ "$("$plist" -c 'Print CFBundleIdentifier' "$src_app/Contents/Info.plist")" = "$bundle_id" ] || fail_before_swap
executable=$("$plist" -c 'Print CFBundleExecutable' "$src_app/Contents/Info.plist") || fail_before_swap
case "$executable" in ''|.|..|*/*) fail_before_swap ;; esac
[ -f "$src_app/Contents/MacOS/$executable" ] && [ ! -L "$src_app/Contents/MacOS/$executable" ] || fail_before_swap

previous="$stage/previous.app"
/bin/mv "$app_dest" "$previous" || fail_before_swap
if /bin/mv "$src_app" "$app_dest"; then
  QDL_MAC_UPDATE_STAGE="$stage" "$app_dest/Contents/MacOS/$executable" </dev/null >/dev/null 2>&1 &
  new_pid=$!
  for attempt in $(/usr/bin/seq 1 45); do
    kill -0 "$new_pid" 2>/dev/null || break
    if [ "$(/bin/cat "$stage/ready" 2>/dev/null)" = "$new_pid" ]; then
      /bin/sleep 1
      if kill -0 "$new_pid" 2>/dev/null; then
        if [ -n "$cleanup_source" ] && [ -f "$cleanup_source" ] && [ ! -L "$cleanup_source" ]; then
          /bin/rm -f -- "$cleanup_source" 2>/dev/null || true
        fi
        /usr/bin/open "$app_dest" >/dev/null 2>&1 || true
        exit 0
      fi
      break
    fi
    /bin/sleep 1
  done
  if kill -0 "$new_pid" 2>/dev/null; then
    kill -TERM "$new_pid" 2>/dev/null || true
    for attempt in $(/usr/bin/seq 1 20); do
      kill -0 "$new_pid" 2>/dev/null || break
      /bin/sleep 0.25
    done
    if kill -0 "$new_pid" 2>/dev/null; then
      kill -KILL "$new_pid" 2>/dev/null || true
      for attempt in $(/usr/bin/seq 1 20); do
        kill -0 "$new_pid" 2>/dev/null || break
        /bin/sleep 0.25
      done
    fi
    if kill -0 "$new_pid" 2>/dev/null; then
      keep_stage=1
      exit 1
    fi
  fi
  if ! /bin/mv "$app_dest" "$stage/failed.app"; then
    keep_stage=1
    exit 1
  fi
fi
if ! /bin/mv "$previous" "$app_dest"; then
  keep_stage=1
  exit 1
fi
start_previous
