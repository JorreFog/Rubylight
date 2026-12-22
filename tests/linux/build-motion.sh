#!/bin/sh
# Builds tests/linux/motion.c into DIRECTORY. Needs libwayland-dev and wayland-protocols.
set -eu
out=${1:?usage: build-motion.sh DIRECTORY}; here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd); mkdir -p "$out"
xml=$(pkg-config --variable=pkgdatadir wayland-protocols)/stable/xdg-shell/xdg-shell.xml
wayland-scanner client-header "$xml" "$out/xdg-shell-client-protocol.h"
wayland-scanner private-code "$xml" "$out/xdg-shell-protocol.c"
cc -O2 -Wall -Wextra -I"$out" "$here/motion.c" "$out/xdg-shell-protocol.c" $(pkg-config --cflags --libs wayland-client) -o "$out/motion"
