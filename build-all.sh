#!/usr/bin/env bash
# Build native macOS and cross-compiled Linux/Windows release executables.
set -euo pipefail

cd "$(dirname "$0")"

# Homebrew's keg-only rustup toolchain supports installing cross targets.
if [ -d /opt/homebrew/opt/rustup/bin ]; then
    export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
fi

BIN_NAME="rblink"
DIST_DIR="dist"
TARGETS=(
    "aarch64-apple-darwin:cargo"
    "x86_64-apple-darwin:cargo"
    "x86_64-unknown-linux-gnu:zigbuild"
    "x86_64-pc-windows-gnu:zigbuild"
)

fail() {
    echo "error: $*" >&2
    exit 1
}

command -v cargo >/dev/null || fail "cargo not found; install Rust using rustup"
command -v python3 >/dev/null || fail "python3 not found; it generates THIRD-PARTY-NOTICES.txt"
command -v rustup >/dev/null || fail "rustup not found; install Rust using rustup"
command -v zig >/dev/null || fail "zig not found; install it with: brew install zig"
cargo zigbuild --help >/dev/null 2>&1 ||
    fail "cargo-zigbuild not found; install it with: cargo install cargo-zigbuild"

installed="$(rustup target list --installed)"
for entry in "${TARGETS[@]}"; do
    target="${entry%%:*}"
    grep -qx "$target" <<<"$installed" ||
        fail "Rust target missing; run: rustup target add $target"
done

for file in Cargo.lock rBlink.json.sample License.md README.md; do
    [ -f "$file" ] || fail "required distribution file missing: $file"
done

# Preserve local configuration and previous artifacts; do not recursively clean dist/.
mkdir -p "$DIST_DIR"
for entry in "${TARGETS[@]}"; do
    target="${entry%%:*}"
    builder="${entry#*:}"
    echo "==> $target ($builder)"
    if [ "$builder" = zigbuild ]; then
        cargo zigbuild --release --locked --target "$target"
    else
        cargo build --release --locked --target "$target"
    fi

    ext=""
    case "$target" in *windows*) ext=".exe" ;; esac
    src="${CARGO_TARGET_DIR:-target}/$target/release/$BIN_NAME$ext"
    [ -f "$src" ] || fail "expected binary not found: $src"
    cp "$src" "$DIST_DIR/$BIN_NAME-$target$ext"
done

# Do not distribute machine-specific rBlink.json, or overwrite a user's existing one.
cp rBlink.json.sample License.md README.md "$DIST_DIR/"
# License texts of every crate in the binaries; fails if one is missing.
python3 tools/third_party_notices.py "$DIST_DIR/THIRD-PARTY-NOTICES.txt"

echo
echo "Built into $DIST_DIR/:"
ls -lh "$DIST_DIR"
echo
echo "Copy rBlink.json.sample to rBlink.json beside the executable and configure it."
echo "External rclone/createImageCache helpers and platform runtime libraries are not bundled."
