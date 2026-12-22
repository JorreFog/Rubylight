#!/usr/bin/env bash
# Build and install the PyroWave C API (libpyrowave-shared.so.1) on Linux, from the same
# pinned commit and patch set as build_pyrowave.sh uses for Windows.
#
# Usage: rust/tools/build_pyrowave_linux.sh [prefix]    (default: $PWD/pyrowave-install)
# Environment: PYROWAVE_WORKDIR, PYROWAVE_REPO, PYROWAVE_JOBS as in build_pyrowave.sh.
# Needs git, a C++17 compiler, cmake and ninja. The library loads libvulkan.so.1 through volk.
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
COMMIT=$(sed -n 's/^PINNED_COMMIT=//p' "$SCRIPT_DIR/build_pyrowave.sh")
PREFIX=${1:-$PWD/pyrowave-install}
WORKDIR=${PYROWAVE_WORKDIR:-$PWD/pyrowave-work}
REPO=${PYROWAVE_REPO:-https://github.com/Themaister/pyrowave.git}
PATCH_DIR=$SCRIPT_DIR/../codec-patches/pyrowave
mkdir -p "$WORKDIR" "$PREFIX"
WORKDIR=$(cd "$WORKDIR" && pwd)
PREFIX=$(cd "$PREFIX" && pwd)
SRC=$WORKDIR/pyrowave

if [[ ! -d "$SRC/.git" ]]; then
	git init -q "$SRC"
	git -C "$SRC" remote add origin "$REPO"
fi
git -C "$SRC" remote set-url origin "$REPO"
git -C "$SRC" fetch -q --depth 1 origin "$COMMIT"
git -C "$SRC" -c advice.detachedHead=false checkout -q --force FETCH_HEAD
[[ "$(git -C "$SRC" rev-parse HEAD)" == "$COMMIT" ]] || { echo "error: wrong PyroWave commit" >&2; exit 1; }
(cd "$SRC" && bash ./checkout_granite.sh)
for patch in "$PATCH_DIR"/*.patch; do
	git -C "$SRC" apply "$patch"
done
cmake -S "$SRC" -B "$WORKDIR/build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
	-DCMAKE_INSTALL_PREFIX="$PREFIX" -DCMAKE_INSTALL_LIBDIR=lib \
	-DPYROWAVE_DEVEL=OFF -DPYROWAVE_UTILS=OFF
cmake --build "$WORKDIR/build" ${PYROWAVE_JOBS:+--parallel "$PYROWAVE_JOBS"}
cmake --install "$WORKDIR/build" --strip
mkdir -p "$PREFIX/share/licenses/pyrowave" "$PREFIX/share/pyrowave-shared"
cp "$SRC/LICENSE" "$PREFIX/share/licenses/pyrowave/LICENSE"
cp "$SRC/Granite/LICENSE" "$PREFIX/share/licenses/pyrowave/LICENSE.Granite"
cp "$SRC/Granite/third_party/volk/LICENSE.md" "$PREFIX/share/licenses/pyrowave/LICENSE.volk.md"
printf 'pyrowave_commit=%s\npatch_sha256=%s\nplatform=linux\n' "$COMMIT" \
	"$(cat "$PATCH_DIR"/*.patch | git hash-object --stdin)" > "$PREFIX/share/pyrowave-shared/build-info.txt"
