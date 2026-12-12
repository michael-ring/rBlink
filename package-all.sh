#!/usr/bin/env bash
# Packages the binaries built by build-all.sh into release files in dist/pkg/:
#   rblink-<v>-macos-universal.dmg        rBlink.app (universal), helpers inside
#   rblink-<v>-windows-x86_64-setup.exe   per-user installer, helpers included
#   rblink-<v>-linux-x86_64.tar.gz        folder with rblink and the helpers
#   SHA256SUMS.txt
# The bundled helpers (createImageCache, rclone) are downloaded at pinned
# versions and checked against pinned SHA-256 sums; downloads are kept in
# target/helpers/. Needs: curl, unzip, lipo, codesign, hdiutil (macOS), makensis.
set -euo pipefail

cd "$(dirname "$0")"

CIC_VERSION="1.0.1"
CIC_URL="https://github.com/michael-ring/createImageCache/releases/download/v$CIC_VERSION"
CIC_SOURCE_URL="https://github.com/michael-ring/createImageCache/archive/refs/tags/v$CIC_VERSION.tar.gz"
RCLONE_VERSION="1.76.1"
RCLONE_URL="https://downloads.rclone.org/v$RCLONE_VERSION"
RCLONE_COPYING_URL="https://raw.githubusercontent.com/rclone/rclone/v$RCLONE_VERSION/COPYING"

# file:sha256 of every download.
DOWNLOADS=(
    "createImageCache-$CIC_VERSION-aarch64-apple-darwin.tar.gz:555bd4ab391c59b4944ff56827f3f6d082c0b569765ffe9e9960bbd0f21a8186"
    "createImageCache-$CIC_VERSION-x86_64-apple-darwin.tar.gz:2feb092816ed4d17a323ab9b40c520f43a13ef3aa1d524837794d787e0218be8"
    "createImageCache-$CIC_VERSION-x86_64-unknown-linux-gnu.tar.gz:e45e7fc558ebbefa4bf49f33737520424c292ec71275f902dc5329dbdb8a3ab4"
    "createImageCache-$CIC_VERSION-x86_64-pc-windows-gnu.zip:7785cd85ce795c81e0aea01c87e5ae483d9ec10bafbace77e6aaa2cf8838ff05"
    "createImageCache-$CIC_VERSION-source.tar.gz:2ae5b5a44060e5a54925733aaac187b4532a9dffcf58969c151449607d8cb721"
    "rclone-v$RCLONE_VERSION-osx-arm64.zip:f8a11796fca19cf93e8f2ea9975c63ce976b48975af3f3ccf734441479eac292"
    "rclone-v$RCLONE_VERSION-osx-amd64.zip:e87e6578a46f1f4fc6c47f06cc998b738c6ef4499ead8409f1a85fef63386213"
    "rclone-v$RCLONE_VERSION-linux-amd64.zip:76e009a1d5d9325eeec3f9e0f6140c48f7b06a8cc66cec4d8ce8f1024ffa6c31"
    "rclone-v$RCLONE_VERSION-windows-amd64.zip:dd427474e0cdb8bf1461c742340c893f153ec7bede92e5c1c80659248ec1dfa8"
    "rclone-$RCLONE_VERSION-COPYING:8cd2e9e750b90a04b7d82dbbca3930c696ae0309d7c10464f90a44f45754cd04"
)

fail() {
    echo "error: $*" >&2
    exit 1
}

for tool in curl unzip tar lipo codesign hdiutil makensis python3 shasum; do
    command -v "$tool" >/dev/null || fail "$tool not found (makensis: brew install makensis)"
done

VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
[ -n "$VERSION" ] || fail "no version in Cargo.toml"
DIST="dist"
for file in rblink-aarch64-apple-darwin rblink-x86_64-apple-darwin \
    rblink-x86_64-unknown-linux-gnu rblink-x86_64-pc-windows-gnu.exe \
    README.md License.md rBlink.json.sample; do
    [ -f "$DIST/$file" ] || fail "$DIST/$file missing; run ./build-all.sh first"
done

HELPERS="target/helpers"
mkdir -p "$HELPERS"
url_of() {
    case "$1" in
    createImageCache-*-source.tar.gz) echo "$CIC_SOURCE_URL" ;;
    createImageCache-*) echo "$CIC_URL/$1" ;;
    rclone-*-COPYING) echo "$RCLONE_COPYING_URL" ;;
    rclone-*) echo "$RCLONE_URL/$1" ;;
    esac
}
for entry in "${DOWNLOADS[@]}"; do
    file="${entry%%:*}"
    sum="${entry#*:}"
    path="$HELPERS/$file"
    if [ ! -f "$path" ]; then
        echo "==> downloading $file"
        curl -fsSL -o "$path.part" "$(url_of "$file")"
        mv "$path.part" "$path"
    fi
    echo "$sum  $path" | shasum -a 256 -c --quiet - || fail "checksum mismatch for $path"
done

WORK="target/package"
rm -rf "$WORK"
mkdir -p "$WORK/unpacked"
for entry in "${DOWNLOADS[@]}"; do
    file="${entry%%:*}"
    case "$file" in
    *.zip) unzip -q "$HELPERS/$file" -d "$WORK/unpacked" ;;
    *.tar.gz) tar xzf "$HELPERS/$file" -C "$WORK/unpacked" ;;
    esac
done
U="$WORK/unpacked"
cic() { echo "$U/createImageCache-$CIC_VERSION-$1/createImageCache$2"; }
rcl() { echo "$U/rclone-v$RCLONE_VERSION-$1/rclone$2"; }

# createImageCache.json.sample comes with createImageCache.
CIC_SAMPLE="$U/createImageCache-$CIC_VERSION-x86_64-unknown-linux-gnu/createImageCache.json.sample"
[ -f "$CIC_SAMPLE" ] || fail "createImageCache.json.sample missing in the createImageCache archive"

echo "==> THIRD-PARTY-NOTICES.txt"
python3 tools/third_party_notices.py "$WORK/THIRD-PARTY-NOTICES.txt" \
    --program "createImageCache=$U/createImageCache-$CIC_VERSION" \
    --text "createImageCache $CIC_VERSION=0BSD=$U/createImageCache-$CIC_VERSION/License.md" \
    --text "rclone $RCLONE_VERSION=MIT=$HELPERS/rclone-$RCLONE_VERSION-COPYING"

# Files every package carries besides the programs.
docs() {
    cp "$DIST/README.md" "$DIST/License.md" "$DIST/rBlink.json.sample" \
        "$CIC_SAMPLE" "$WORK/THIRD-PARTY-NOTICES.txt" "$1/"
}

PKG="$DIST/pkg"
rm -rf "$PKG"
mkdir -p "$PKG"

echo "==> macOS app bundle and DMG"
APP="$WORK/dmg/rBlink.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/rblink" \
    "$DIST/rblink-aarch64-apple-darwin" "$DIST/rblink-x86_64-apple-darwin"
lipo -create -output "$APP/Contents/MacOS/createImageCache" \
    "$(cic aarch64-apple-darwin "")" "$(cic x86_64-apple-darwin "")"
lipo -create -output "$APP/Contents/MacOS/rclone" \
    "$(rcl osx-arm64 "")" "$(rcl osx-amd64 "")"
chmod 755 "$APP/Contents/MacOS/"*
sed "s/@VERSION@/$VERSION/g" packaging/macos/Info.plist >"$APP/Contents/Info.plist"
printf 'APPL????' >"$APP/Contents/PkgInfo"
cp assets/rBlink.icns "$APP/Contents/Resources/"
docs "$APP/Contents/Resources"
# Ad-hoc signature (arm64 requires one); not a Developer ID, not notarized.
# The helpers are signed first; signing the bundle signs its main executable.
for program in createImageCache rclone; do
    codesign --force --sign - --timestamp=none "$APP/Contents/MacOS/$program"
done
codesign --force --sign - --timestamp=none "$APP"
codesign --verify --strict "$APP"
ln -s /Applications "$WORK/dmg/Applications"
hdiutil create -quiet -volname "rBlink $VERSION" -srcfolder "$WORK/dmg" \
    -fs HFS+ -format UDZO -imagekey zlib-level=9 -ov "$PKG/rblink-$VERSION-macos-universal.dmg"

echo "==> Windows installer"
WIN="$WORK/windows"
mkdir -p "$WIN"
cp "$DIST/rblink-x86_64-pc-windows-gnu.exe" "$WIN/rblink.exe"
cp "$(cic x86_64-pc-windows-gnu .exe)" "$WIN/createImageCache.exe"
cp "$(rcl windows-amd64 .exe)" "$WIN/rclone.exe"
cp assets/rBlink.ico "$WIN/"
docs "$WIN"
makensis -V2 -DVERSION="$VERSION" -DSTAGE="$PWD/$WIN" \
    -DOUTFILE="$PWD/$PKG/rblink-$VERSION-windows-x86_64-setup.exe" packaging/windows/rblink.nsi

echo "==> Linux archive"
LIN="$WORK/linux/rblink-$VERSION-linux-x86_64"
mkdir -p "$LIN"
cp "$DIST/rblink-x86_64-unknown-linux-gnu" "$LIN/rblink"
cp "$(cic x86_64-unknown-linux-gnu "")" "$LIN/createImageCache"
cp "$(rcl linux-amd64 "")" "$LIN/rclone"
chmod 755 "$LIN/rblink" "$LIN/createImageCache" "$LIN/rclone"
docs "$LIN"
COPYFILE_DISABLE=1 tar czf "$PKG/rblink-$VERSION-linux-x86_64.tar.gz" -C "$WORK/linux" "rblink-$VERSION-linux-x86_64"

(cd "$PKG" && shasum -a 256 rblink-* >SHA256SUMS.txt)
echo
echo "Packages in $PKG/:"
ls -lh "$PKG"
