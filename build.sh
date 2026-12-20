#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"

version=$(cargo metadata --locked --no-deps --format-version 1 | plutil -extract packages.0.version raw -)
if [[ "${GITHUB_REF_TYPE:-}" == tag && "${GITHUB_REF_NAME:-}" != "v$version" ]]; then
  printf 'Release tag %s must match Cargo.toml version v%s.\n' "${GITHUB_REF_NAME:-}" "$version" >&2
  exit 1
fi

MACOSX_DEPLOYMENT_TARGET=$(plutil -extract LSMinimumSystemVersion raw Info.plist)
export MACOSX_DEPLOYMENT_TARGET
target=${CARGO_BUILD_TARGET:-$(rustc --print host-tuple)}
cargo build --locked --release --target "$target" --target-dir target

stage=$(mktemp -d target/app.XXXXXX)
trap 'rm -rf "$stage"' EXIT
app="$stage/NoSleep.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "target/$target/release/no-sleep" "$app/Contents/MacOS/NoSleep"
install -m 644 Info.plist "$app/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$version" "$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"
install -m 644 AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
install -m 644 LICENSE "$app/Contents/Resources/LICENSE"
cargo about generate --locked --fail --target "$target" -o "$app/Contents/Resources/THIRD_PARTY_LICENSES.txt" about.hbs
codesign --force --sign - "$app"
codesign --verify --strict "$app"
rm -rf NoSleep.app
mv "$app" .
echo "Built $PWD/NoSleep.app"
