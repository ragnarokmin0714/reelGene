#!/usr/bin/env bash
# Tries reelgene's tray for real: on a small desktop in a container, on X11
# (Xfce's panel) and on Wayland (sway with waybar).
#
#   tests/tray/run.sh [x11|wayland] [program]
#
# Both desktops, and a fresh debug build, when not told otherwise. Screenshots
# and logs go to target/tray/<desktop>/. Needs rootless podman; the first run
# builds the desktop's image, which takes a few minutes and the network.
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
image="localhost/reelgene-tray:$(sha256sum "$here/Containerfile" | cut -c1-12)"
if ! podman image exists "$image"; then
  echo "building the desktop's image ($image)" >&2
  podman build --quiet --tag "$image" --file "$here/Containerfile" "$here" >&2
fi

result=0
for desktop in "${desktops[@]}"; do
  out="$repo/target/tray/$desktop"
  rm -rf "$out"
  mkdir -p "$out"
  echo "== $desktop" >&2
  podman run --rm --init --timeout 600 \
    --network none --read-only --cap-drop ALL --security-opt no-new-privileges \
    --memory 2g --memory-swap 2g --cpus 2 --pids-limit 256 \
    --tmpfs /tmp:rw,nosuid,nodev,size=512m \
    --env HOME=/tmp/home --env XDG_RUNTIME_DIR=/tmp/run \
    --env LIBGL_ALWAYS_SOFTWARE=1 --env NO_AT_BRIDGE=1 --env GTK_A11Y=none \
    --env RUST_BACKTRACE=1 \
    --volume "$program:/opt/reelgene:ro" --volume "$here:/opt/tray:ro" \
    "$image" /usr/bin/python3 /opt/tray/inside.py "$desktop" \
    > "$out/out.tar" || result=1
  if tar -xf "$out/out.tar" -C "$out"; then rm "$out/out.tar"; else result=1; fi
  echo "screenshots and logs: $out" >&2
done
exit $result
