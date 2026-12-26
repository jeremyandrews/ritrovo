#!/usr/bin/env bash
#
# Build the kernel's own optional plugins that the kernel image does not carry,
# and add them to an assembled overlay.
#
# trovato_semantic is the one: it answers /conferences/similar, and the pinned
# image leaves it out (FRICTION.md, G-IMAGE-LACKS-THE-SEMANTIC-PLUGIN). Its source
# is in the Trovato checkout cargo already fetched for trovato-sdk, at the
# revision Cargo.toml pins, so what this builds is the pinned kernel's plugin,
# unchanged, with the kernel's own lock file.
#
# Usage: scripts/build-kernel-plugins.sh [overlay-dir]   (default: overlay/plugins)
#
# Run it after scripts/assemble-overlay.sh, which empties the directory first.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="${1:-$root/overlay/plugins}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"

sdk="$(cd "$root" && cargo metadata --locked --format-version 1 \
    | grep -o '"manifest_path":"[^"]*/crates/plugin-sdk/Cargo.toml"' \
    | head -n 1 | cut -d '"' -f 4)"
trovato="${sdk%/crates/plugin-sdk/Cargo.toml}"
if [[ -z "$sdk" || ! -d "$trovato/plugins" ]]; then
    echo "error: no Trovato checkout with a plugins directory behind trovato-sdk" >&2
    exit 1
fi

add() {
    local name="$1"
    (cd "$root" && cargo build --locked --release --target wasm32-wasip1 \
        --manifest-path "$trovato/plugins/$name/Cargo.toml")
    rm -rf "${out:?}/$name"
    mkdir -p "$out/$name"
    cp "$CARGO_TARGET_DIR/wasm32-wasip1/release/$name.wasm" "$out/$name/"
    cp "$trovato/plugins/$name/$name.info.toml" "$out/$name/"
    [[ -d "$trovato/plugins/$name/migrations" ]] && cp -R "$trovato/plugins/$name/migrations" "$out/$name/"
    echo "  $name"
}

add trovato_semantic
