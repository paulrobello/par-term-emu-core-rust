#!/usr/bin/env bash
#
# Build, Developer ID-sign, notarize, and staple the Par-mux.app TCC shim
# (crates/par-mux/app/) for the par-mux release archives (deployment.yml
# build-mux-binaries). Consumes the same five APPLE_* secrets as
# ci-macos-sign.sh — all five or none — and produces build/Par-mux.app.
#
# Why credentials-gated: TCC grants bind to the bundle's designated
# requirement, and an ad-hoc signature voids every grant on each rebuild and
# cannot hold a stored deny — the exact bundle `make app` refuses to build
# (docs/MUX.md "macOS app bundle"). So: no credentials → skip with a loud
# warning (archives stay binary-only); a partial set → fail loudly (same
# contract as ci-macos-sign.sh); the full set → require Developer ID sign +
# notarize + staple or fail the job.
#
# Sign the nested Contents/MacOS binary first, then the bundle (vault:
# macos-nested-daemon-signing-order). Notarize the zipped bundle, then
# staple — unlike a bare Mach-O, a .app accepts a staple.
#
# Usage: scripts/ci-macos-app-bundle.sh <version> [target-triple]
#   version        release version stamped into the bundle's Info.plist
#                  (CFBundleShortVersionString)
#   target-triple  launcher -arch: *x86_64* → x86_64, otherwise arm64
#
# Credentials (GitHub Actions secrets; all five or none):
#   APPLE_CERTIFICATE_P12        base64 of the Developer ID Application .p12 bundle
#   APPLE_CERTIFICATE_PASSWORD   password protecting that .p12
#   APPLE_API_KEY_ID             App Store Connect API key id (the "Key ID")
#   APPLE_API_ISSUER_ID          App Store Connect API issuer id (UUID)
#   APPLE_API_KEY                base64 of the App Store Connect .p8 private key
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
	echo "ci-macos-app-bundle: runs on macOS runners only" >&2
	exit 1
fi

if [[ $# -lt 1 ]]; then
	echo "usage: ci-macos-app-bundle.sh <version> [target-triple]" >&2
	exit 1
fi
VERSION="$1"
ARCH="arm64"
case "${2:-}" in
*x86_64*) ARCH="x86_64" ;;
esac

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_SRC="$ROOT/crates/par-mux/app"
OUT_APP="$ROOT/build/Par-mux.app"

set_vars=()
missing=()
for var in APPLE_CERTIFICATE_P12 APPLE_CERTIFICATE_PASSWORD APPLE_API_KEY_ID APPLE_API_ISSUER_ID APPLE_API_KEY; do
	if [[ -n "${!var:-}" ]]; then set_vars+=("$var"); else missing+=("$var"); fi
done
if ((${#set_vars[@]} == 0)); then
	echo "ci-macos-app-bundle: no APPLE_* credentials; skipping the TCC shim bundle" >&2
	echo "ci-macos-app-bundle: (a shipped .app must never be ad-hoc-signed: TCC grants bind to" >&2
	echo "ci-macos-app-bundle:  the signature and an ad-hoc one voids them on every rebuild)" >&2
	echo "ci-macos-app-bundle: archives ship binary-only as before" >&2
	exit 0
fi
if ((${#set_vars[@]} && ${#missing[@]})); then
	echo "ci-macos-app-bundle: incomplete credentials, missing: ${missing[*]}" >&2
	exit 1
fi

WORKDIR="$(mktemp -d)"
trap 'rm -rf "$WORKDIR"' EXIT

CERT_PATH="$WORKDIR/cert.p12"
API_KEY_PATH="$WORKDIR/api-key.p8"

echo "ci-macos-app-bundle: decoding credentials"
(
	umask 077
	printf '%s' "$APPLE_CERTIFICATE_P12" | base64 --decode >"$CERT_PATH"
	printf '%s' "$APPLE_API_KEY" | base64 --decode >"$API_KEY_PATH"
)

echo "ci-macos-app-bundle: importing the Developer ID identity into a temp keychain"
KEYCHAIN_PASS="$(uuidgen)"
KEYCHAIN="$WORKDIR/sign.keychain-db"
security create-keychain -p "$KEYCHAIN_PASS" "$KEYCHAIN"
security set-keychain-settings -lut 21600 "$KEYCHAIN"
security import "$CERT_PATH" -k "$KEYCHAIN" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -k "$KEYCHAIN_PASS" "$KEYCHAIN" >/dev/null
security list-keychain -d user -s "$KEYCHAIN" login.keychain-db
IDENTITY="$(security find-identity -v -p codesigning "$KEYCHAIN" \
	| awk '/Developer ID Application/ {print $2; exit}')"
if [[ -z "$IDENTITY" ]]; then
	echo "ci-macos-app-bundle: no Developer ID Application identity in the imported p12" >&2
	exit 1
fi

echo "ci-macos-app-bundle: assembling the bundle ($ARCH launcher)"
rm -rf "$OUT_APP"
mkdir -p "$OUT_APP/Contents/MacOS" "$OUT_APP/Contents/Resources"
cc -O2 -arch "$ARCH" \
	-o "$OUT_APP/Contents/MacOS/Par-mux" \
	"$APP_SRC/launcher.c" "$APP_SRC/permissions.m" \
	-framework CoreGraphics -framework ApplicationServices -framework AVFoundation
cp "$APP_SRC/Info.plist" "$OUT_APP/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$VERSION" "$OUT_APP/Contents/Info.plist"
printf 'APPL????' >"$OUT_APP/Contents/PkgInfo"
plutil -lint "$OUT_APP/Contents/Info.plist" >/dev/null

echo "ci-macos-app-bundle: signing nested launcher, then the bundle"
codesign --force --timestamp --options runtime \
	--entitlements "$APP_SRC/Par-mux.entitlements" -s "$IDENTITY" \
	"$OUT_APP/Contents/MacOS/Par-mux"
codesign --force --timestamp --options runtime \
	--entitlements "$APP_SRC/Par-mux.entitlements" -s "$IDENTITY" \
	"$OUT_APP"
codesign --verify --strict "$OUT_APP/Contents/MacOS/Par-mux"
codesign --verify --strict "$OUT_APP"

echo "ci-macos-app-bundle: submitting the bundle for notarization"
PROFILE="par-term-bundle-notary-$$"
xcrun notarytool store-credentials "$PROFILE" \
	--key "$API_KEY_PATH" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER_ID"
ZIP_PATH="$WORKDIR/Par-mux.app.zip"
(cd "$ROOT/build" && zip -q -r -X "$ZIP_PATH" Par-mux.app)
for attempt in 1 2 3; do
	if xcrun notarytool submit "$ZIP_PATH" --keychain-profile "$PROFILE" --wait \
		--timeout 30m >/dev/null 2>&1; then
		echo "ci-macos-app-bundle: notarized Par-mux.app"
		break
	fi
	echo "ci-macos-app-bundle: notarization attempt $attempt failed" >&2
	if [[ "$attempt" == 3 ]]; then
		xcrun notarytool submit "$ZIP_PATH" --keychain-profile "$PROFILE" --wait \
			--timeout 30m >&2 || true
		exit 1
	fi
	sleep 30
done

echo "ci-macos-app-bundle: stapling the bundle"
xcrun stapler staple "$OUT_APP"
xcrun stapler validate "$OUT_APP"
codesign --verify --strict "$OUT_APP"
echo "ci-macos-app-bundle: done: $OUT_APP"
