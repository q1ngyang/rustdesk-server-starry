#!/usr/bin/env bash
# Work only on a disposable, previously verified overlay replay.
set -euo pipefail
umask 077
if [ "$#" -ne 2 ]; then
  echo 'usage: build_amd64_dev.sh REPLAY_DIR NEW_OUTPUT_DIR' >&2
  exit 2
fi
: "${CARGO_TARGET_DIR:?}" "${DEV_TEMP_BASE:?}"
root=$(cd "$(dirname "$0")/.." && pwd)
replay=$(realpath "$1")
output=$(realpath -m "$2")
target=x86_64-unknown-linux-musl
base=$(realpath "$DEV_TEMP_BASE")
for directory in "$replay" "$output" "$(realpath -m "$CARGO_TARGET_DIR")"; do
  [[ "$directory" == "$base"/* ]] || { echo 'expected development volume' >&2; exit 1; }
done
[[ "$CARGO_TARGET_DIR" == /* && ! -e "$2" && ! -L "$2" ]] || exit 1
cmp "$root/overlay/Cargo.lock" "$replay/Cargo.lock"
cmp "$root/PATCH_VERSION" "$replay/PATCH_VERSION"
# For the offline handoff, normalize source locations at compile time.
# Check the actual Cargo resolution before writing the generated version.
if [[ -n "${STARRY_VENDOR_DIR:-}" ]]; then
  [[ -z "${RUSTFLAGS:-}" && -z "${CARGO_ENCODED_RUSTFLAGS:-}" ]] || {
    echo 'use an unmodified compiler flag environment for the offline handoff' >&2
    exit 1
  }
  export CARGO_TARGET_DIR
  CARGO_TARGET_DIR=$(realpath -m "$CARGO_TARGET_DIR")
  vendor=$(realpath "$STARRY_VENDOR_DIR")
  [[ -d "$vendor" && "$vendor" == "$base"/* ]] || exit 1
  sysroot=$(cd "$replay" && rustc --print sysroot)
  flags=$(cd "$replay" && cargo metadata --frozen --format-version=1 --filter-platform "$target" |
    python3 -B "$root/scripts/amd64_paths.py" "$vendor" "$replay" "$CARGO_TARGET_DIR" "$sysroot")
  export CARGO_ENCODED_RUSTFLAGS="$flags"
fi
# hbb_common writes src/version.rs into the disposable tree and watches
# Cargo.toml. A shared Cargo cache may still consider build.rs fresh when
# replaying a clean tree with the original timestamps. Re-run it explicitly.
[[ -f "$replay/Cargo.toml" && ! -L "$replay/Cargo.toml" && ! -L "$replay/src" && ! -L "$replay/src/version.rs" ]] || exit 1
touch -c -- "$replay/Cargo.toml"
(cd "$replay" && cargo build --offline --locked --release --target "$target" --bins)
mkdir -- "$output"
mkdir -m 755 -- "$output/bin"
for name in hbbs hbbr starry-control-agent rustdesk-utils; do
  install -m 0755 "$CARGO_TARGET_DIR/$target/release/$name" "$output/bin/$name"
done
python3 -B "$root/scripts/check_linux_amd64.py" "$output/bin"
(cd "$output" && sha256sum bin/* > SHA256SUMS && sha256sum -c SHA256SUMS)
echo 'Unsigned development files only. No registry, release or signing operations.'
