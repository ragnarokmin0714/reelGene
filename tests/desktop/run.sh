#!/usr/bin/env bash
# Tries reelgene's tray and its window at different display scales for real:
# on a small desktop in a container, on X11 (Xfce) and on Wayland (sway).
#
#   tests/desktop/run.sh [x11|wayland] [tray|scaling] [program]
#
# Everything, on both desktops, with a fresh debug build, when not told
# otherwise; the four run side by side, as they share nothing. Screenshots and
# logs go to target/desktop/<desktop>-<what>/. Needs rootless podman; the first
# run builds the desktop's image, which takes a few minutes and the network.
#
# The container gets the program and this folder, read-only, and nothing else
# of this machine: no network, home folder, display or D-Bus. What it has to
# show comes back as a tar on stdout.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"

desktops=(x11 wayland)
case "${1:-}" in
  x11 | wayland) desktops=("$1"); shift ;;
esac
subjects=(tray scaling)
case "${1:-}" in
  tray | scaling) subjects=("$1"); shift ;;
esac
if [ $# -gt 0 ]; then
  program="$(realpath -- "$1")"
else
  (cd "$repo" && cargo build --locked)
  program="${CARGO_TARGET_DIR:-$repo/target}/debug/reelgene"
fi
[ -x "$program" ] || { echo "not a program: $program" >&2; exit 2; }

# Without this shell's environment: podman 4.9.3 can be made to show it to the
# image (CVE-2026-57231).
podman() {
  env -i PATH=/usr/local/bin:/usr/bin:/bin HOME="$HOME" \
    XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" \
    DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-}" \
    podman "$@"
}

# Named by what it is built from, so a changed Containerfile builds anew.
image="localhost/reelgene-desktop:$(sha256sum "$here/Containerfile" | cut -c1-12)"
if ! podman image exists "$image"; then
  echo "building the desktop's image ($image)" >&2
  podman build --quiet --tag "$image" --file "$here/Containerfile" "$here" >&2
fi

try() {
  local desktop="$1" what="$2" result=0
  local out="$repo/target/desktop/$desktop-$what"
  rm -rf "$out"
  mkdir -p "$out"
  podman run --rm --init --timeout 600 \
    --network none --read-only --cap-drop ALL --security-opt no-new-privileges \
    --memory 2g --memory-swap 2g --cpus 2 --pids-limit 256 \
    --tmpfs /tmp:rw,nosuid,nodev,size=512m \
    --env HOME=/tmp/home --env XDG_RUNTIME_DIR=/tmp/run \
    --env LIBGL_ALWAYS_SOFTWARE=1 --env NO_AT_BRIDGE=1 --env GTK_A11Y=none \
    --env RUST_BACKTRACE=1 \
    --volume "$program:/opt/reelgene:ro" --volume "$here:/opt/desktop:ro" \
    "$image" /usr/bin/python3 /opt/desktop/inside.py "$desktop" "$what" \
    > "$out/out.tar" 2> "$out/said.txt" || result=1
  if tar -xf "$out/out.tar" -C "$out"; then rm "$out/out.tar"; else result=1; fi
  # In one piece, so that what the four say does not mix.
  { echo "== $desktop, $what"; cat "$out/said.txt"; echo "screenshots and logs: $out"; } >&2
  return $result
}

running=()
for desktop in "${desktops[@]}"; do
  for what in "${subjects[@]}"; do
    try "$desktop" "$what" &
    running+=($!)
  done
done
result=0
for one in "${running[@]}"; do wait "$one" || result=1; done
exit $result
