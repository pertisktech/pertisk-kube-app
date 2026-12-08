#!/bin/bash
# Build Pertisk Kube 1.0.0 (build 1) and package it for the Mac App Store.
#
# Xcode is not the build system. This script builds the Tauri app, signs it
# with your Mac App Store certificate, and writes a .pkg. Upload that pkg
# with the Transporter app, or set UPLOAD=1 to send it with altool.
#
# One-time setup in Apple Developer and App Store Connect:
#   1. Register the App ID com.pertisk.ptkublet with App Sandbox enabled.
#   2. Create a Mac App Store provisioning profile for that App ID.
#   3. Install an Apple Distribution (or "3rd Party Mac Developer Application")
#      certificate and a "3rd Party Mac Developer Installer" certificate.
#   4. Create the app record (SKU pertisk-kube-mac) and version 1.0.0.
#
# Check certificates without building:
#   store/macos/publish-app-store.sh check
#
# Build:
#   export MAS_PROVISIONING_PROFILE="$HOME/Downloads/Pertisk_Kube.provisionprofile"
#   store/macos/publish-app-store.sh
#
# Upload with an App Store Connect API key (.p8 in ~/.private_keys):
#   export APP_STORE_CONNECT_API_KEY_ID=XXXXXXXXXX
#   export APP_STORE_CONNECT_API_ISSUER_ID=xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx
#   UPLOAD=1 store/macos/publish-app-store.sh

set -euo pipefail

# Cursor's sandbox exports CARGO_TARGET_DIR. A release must use the workspace target.
unset CARGO_TARGET_DIR

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
VERSION="${VERSION:-1.0.0}"
BUILD="${BUILD:-14}"
BUNDLE_ID="com.pertisk.ptkublet"
APP_NAME="Pertisk Kube"
DIST_DIR="$ROOT/store/macos/dist"
APP_PATH="$ROOT/frontend/src-tauri/target/release/bundle/macos/${APP_NAME}.app"
PKG_PATH="$DIST_DIR/Pertisk-Kube-${VERSION}-${BUILD}.pkg"
ENTITLEMENTS_TEMPLATE="$ROOT/store/macos/entitlements.mas.plist"
INHERIT_ENTITLEMENTS="$ROOT/store/macos/entitlements.mas.inherit.plist"
MAS_PROVISIONING_PROFILE="${MAS_PROVISIONING_PROFILE:-$ROOT/store/credentials/pt-kube.provisionprofile}"

die() {
  echo "error: $*" >&2
  exit 1
}

first_identity() {
  local pattern="$1"
  security find-identity -v -p basic 2>/dev/null \
    | sed -n "s/.*\"\\(.*${pattern}.*\\)\"/\\1/p" \
    | head -n 1
}

plist_set() {
  local file="$1"
  local key="$2"
  local type="$3"
  local value="$4"
  if /usr/libexec/PlistBuddy -c "Print :${key}" "$file" >/dev/null 2>&1; then
    /usr/libexec/PlistBuddy -c "Set :${key} ${value}" "$file"
  else
    /usr/libexec/PlistBuddy -c "Add :${key} ${type} ${value}" "$file"
  fi
}

resolve_identities() {
  MAS_APP_IDENTITY="${MAS_APP_IDENTITY:-$(first_identity "3rd Party Mac Developer Application")}"
  if [ -z "${MAS_APP_IDENTITY}" ]; then
    MAS_APP_IDENTITY="$(first_identity "Apple Distribution")"
  fi
  MAS_INSTALLER_IDENTITY="${MAS_INSTALLER_IDENTITY:-$(first_identity "3rd Party Mac Developer Installer")}"
  if [ -z "${MAS_INSTALLER_IDENTITY}" ]; then
    MAS_INSTALLER_IDENTITY="$(first_identity "Mac Installer Distribution")"
  fi
}

print_check() {
  resolve_identities
  echo "App identity:      ${MAS_APP_IDENTITY:-MISSING}"
  echo "Installer identity:${MAS_INSTALLER_IDENTITY:+ }${MAS_INSTALLER_IDENTITY:-MISSING}"
  echo "Profile:           ${MAS_PROVISIONING_PROFILE:-MISSING}"
  echo
  echo "Installed code-signing identities:"
  security find-identity -v -p basic || true
  if [ -z "${MAS_APP_IDENTITY}" ] || [ -z "${MAS_INSTALLER_IDENTITY}" ]; then
    echo
    echo "Install both an application certificate and a Mac App Store installer certificate, then rerun."
    exit 1
  fi
}

if [ "${1:-}" = "check" ]; then
  print_check
  exit 0
fi

[ "$(uname -s)" = "Darwin" ] || die "run this on macOS"
command -v cargo >/dev/null || die "cargo is not installed"
command -v npm >/dev/null || die "npm is not installed"
xcode-select -p >/dev/null 2>&1 || die "Xcode command line tools are not installed"

resolve_identities
[ -n "${MAS_APP_IDENTITY}" ] || die "no Apple Distribution or 3rd Party Mac Developer Application certificate. Run: store/macos/publish-app-store.sh check"
[ -n "${MAS_INSTALLER_IDENTITY}" ] || die "no 3rd Party Mac Developer Installer certificate. The application certificate cannot sign the pkg."
[ -n "${MAS_PROVISIONING_PROFILE:-}" ] || die "set MAS_PROVISIONING_PROFILE to the Mac App Store .provisionprofile file"
[ -f "$MAS_PROVISIONING_PROFILE" ] || die "provisioning profile not found: $MAS_PROVISIONING_PROFILE"

TEAM_ID="$(printf '%s' "$MAS_APP_IDENTITY" | sed -n 's/.*(\([A-Z0-9][A-Z0-9]*\))$/\1/p')"
[ -n "$TEAM_ID" ] || die "could not read the team id from: $MAS_APP_IDENTITY"

echo "Version ${VERSION} ($(printf 'build %s' "$BUILD"))"
echo "Signing app with: $MAS_APP_IDENTITY"
echo "Signing pkg with: $MAS_INSTALLER_IDENTITY"

echo "Building backend..."
MACOSX_DEPLOYMENT_TARGET=12.0 cargo build --release -p pertisk-kube-backend --manifest-path "$ROOT/Cargo.toml"

echo "Building app bundle..."
if [ -z "${KTAIL_BINARY_PATH:-}" ] && [ -x /usr/local/bin/ktail ]; then
  KTAIL_BINARY_PATH="/usr/local/bin/ktail"
fi
(
  cd "$ROOT/frontend"
  if [ -n "${KTAIL_BINARY_PATH:-}" ]; then
    export KTAIL_BINARY_PATH
  fi
  MACOSX_DEPLOYMENT_TARGET=12.0 VITE_APP_VERSION="$VERSION" npm run tauri:build -- --bundles app --config "{\"version\":\"${VERSION}\"}"
)

[ -d "$APP_PATH" ] || die "app bundle was not produced at $APP_PATH"

INFO_PLIST="$APP_PATH/Contents/Info.plist"
plist_set "$INFO_PLIST" CFBundleShortVersionString string "$VERSION"
plist_set "$INFO_PLIST" CFBundleVersion string "$BUILD"
plist_set "$INFO_PLIST" LSMinimumSystemVersion string "12.0"
plist_set "$INFO_PLIST" CFBundleIdentifier string "$BUNDLE_ID"
plist_set "$INFO_PLIST" LSApplicationCategoryType string public.app-category.developer-tools
plist_set "$INFO_PLIST" ITSAppUsesNonExemptEncryption bool false

mkdir -p "$DIST_DIR"
GENERATED_ENTITLEMENTS="$DIST_DIR/entitlements.mas.plist"
sed "s/__TEAM_ID__/${TEAM_ID}/g" "$ENTITLEMENTS_TEMPLATE" > "$GENERATED_ENTITLEMENTS"

xattr -cr "$MAS_PROVISIONING_PROFILE" || true
cp "$MAS_PROVISIONING_PROFILE" "$APP_PATH/Contents/embedded.provisionprofile"
xattr -cr "$APP_PATH"

MAIN_EXECUTABLE="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$INFO_PLIST")"
echo "Signing nested binaries..."
while IFS= read -r -d '' binary; do
  if [ "$(basename "$binary")" = "$MAIN_EXECUTABLE" ]; then
    continue
  fi
  codesign --force --options runtime --timestamp \
    --entitlements "$INHERIT_ENTITLEMENTS" \
    --sign "$MAS_APP_IDENTITY" \
    "$binary"
done < <(find "$APP_PATH/Contents" -type f -print0 | while IFS= read -r -d '' candidate; do
  if file -b "$candidate" | grep -q 'Mach-O'; then
    printf '%s\0' "$candidate"
  fi
done)

echo "Signing app..."
codesign --force --options runtime --timestamp \
  --entitlements "$GENERATED_ENTITLEMENTS" \
  --sign "$MAS_APP_IDENTITY" \
  "$APP_PATH"
codesign --verify --deep --strict --verbose=2 "$APP_PATH"

echo "Building installer package..."
rm -f "$PKG_PATH"
productbuild \
  --component "$APP_PATH" /Applications \
  --sign "$MAS_INSTALLER_IDENTITY" \
  --product "$INFO_PLIST" \
  "$PKG_PATH"

echo
echo "Package: $PKG_PATH"
echo "Upload it with the Transporter app, or rerun with UPLOAD=1."

if [ "${UPLOAD:-0}" = "1" ]; then
  if [ -z "${APP_STORE_CONNECT_API_KEY_ID:-}" ]; then
    key_file="$(find "$ROOT/store/credentials" -name 'AuthKey_*.p8' -print -quit 2>/dev/null || true)"
    if [ -n "$key_file" ]; then
      APP_STORE_CONNECT_API_KEY_ID="$(basename "$key_file" | sed -n 's/^AuthKey_\(.*\)\.p8$/\1/p')"
    fi
  fi
  [ -n "${APP_STORE_CONNECT_API_KEY_ID:-}" ] || die "set APP_STORE_CONNECT_API_KEY_ID"
  APP_STORE_CONNECT_API_ISSUER_ID="${APP_STORE_CONNECT_API_ISSUER_ID:-d78dcf9a-ae0d-4d66-b428-9199b47ab9c1}"
  key_src="$ROOT/store/credentials/AuthKey_${APP_STORE_CONNECT_API_KEY_ID}.p8"
  [ -f "$key_src" ] || die "missing $key_src"
  mkdir -p "$HOME/.private_keys"
  cp "$key_src" "$HOME/.private_keys/AuthKey_${APP_STORE_CONNECT_API_KEY_ID}.p8"
  chmod 600 "$HOME/.private_keys/AuthKey_${APP_STORE_CONNECT_API_KEY_ID}.p8"
  xcrun altool --upload-app \
    --file "$PKG_PATH" \
    --type macos \
    --apiKey "$APP_STORE_CONNECT_API_KEY_ID" \
    --apiIssuer "$APP_STORE_CONNECT_API_ISSUER_ID"
  echo "Upload started. The build appears in App Store Connect after processing."
fi
