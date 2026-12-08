#!/usr/bin/env bash
#
# Update par-mux on the fleet hosts (minimac + lenny1/2/6) from a published
# GitHub release, restart each daemon, and verify. Encodes the per-host
# deployment models discovered 2026-11-24:
#   - minimac (macOS): the launchd job execs the Par-mux.app bundle binary;
#     deploy the CI Developer-ID-signed binary into the bundle WITHOUT
#     re-signing (the bundle seal is left stale by design — the inner
#     binary's team signature is what doctor's stable-identity reads) and
#     also refresh ~/.local/bin/par-mux, plus a ~/.cargo/bin/par-mux copy
#     when one is installed. Restart via launchctl bootout/bootstrap when
#     the job is spawn-throttled.
#   - lenny1/2/6 (Linux, root): /usr/local/bin/par-mux, self-daemonized
#     (no service manager). Deploy the release asset for the host's own
#     `uname -m` and restart with `par-mux --restart --no-attach` (a
#     wedged daemon needs pkill first).
#
# A binary of the wrong architecture fails only when it is exec'd, and on
# this path that is after the daemon has been stopped — so each Linux
# host's asset arch is read from the host, and the staged binary must run
# there before anything is replaced. After the restart the daemon must
# report the tag's version, or the run fails naming the host.
#
# Usage:
#   scripts/fleet_update_par_mux.sh [TAG]        # TAG defaults to the latest release
#   make fleet-par-mux-update TAG=v0.90.0
#   FLEET_DRY_RUN=1 scripts/fleet_update_par_mux.sh [TAG]
#       # verify the assets, stage each binary on its host, run it there,
#       # remove it: nothing is replaced and no daemon is restarted
#   scripts/fleet_update_par_mux.sh --self-test  # the arch and version helpers
#
# Requirements on the CONTROLLING machine: gh (authed), minisign, ssh aliases
# for minimac/lenny1/lenny2/lenny6. Hosts need no tools beyond a shell.

set -euo pipefail

TAG="${1:-}"
REPO="paulrobello/par-term-emu-core-rust"
HOSTS="${FLEET_HOSTS:-minimac lenny1 lenny2 lenny6}"
DRY_RUN="${FLEET_DRY_RUN:-0}"
PUBKEY='untrusted comment: minisign public key 7D5A457F1AB85B55
RWRVW7gaf0VafV4bihSeMbq2JiaTYTanOpdm5EkgpPk65edfjHsAnA+t'
MAC_ASSET_ARCH="aarch64-apple-darwin"

# The release asset arch for a Linux host's `uname -m`.
linux_asset_arch() { # $1 = uname -m
    case "$1" in
        x86_64) echo "x86_64-unknown-linux-gnu" ;;
        aarch64 | arm64) echo "aarch64-unknown-linux-gnu" ;;
        *) echo "fleet_update: no par-mux release asset for Linux '$1'" >&2; return 1 ;;
    esac
}

# Fail unless a daemon's `par-mux --cmd version` line reports the tag's
# version; the stamp after `+` is the build's own.
verify_version() { # $1 = host, $2 = the version line
    local want="${TAG#v}"
    case "${2:-}" in
        "$want" | "$want+"*) return 0 ;;
        *)
            echo "fleet_update: ${1}: daemon reports '${2:-nothing}' after the restart, expected ${want}" >&2
            return 1
            ;;
    esac
}

self_test() {
    local pair got good bad
    for pair in "x86_64 x86_64-unknown-linux-gnu" \
        "aarch64 aarch64-unknown-linux-gnu" "arm64 aarch64-unknown-linux-gnu"; do
        got="$(linux_asset_arch "${pair%% *}")"
        [ "$got" = "${pair#* }" ] || {
            echo "self-test: ${pair%% *} mapped to '$got'" >&2; return 1; }
    done
    if linux_asset_arch riscv64 2>/dev/null; then
        echo "self-test: an unsupported arch must refuse" >&2; return 1
    fi
    TAG=v0.98.0
    for good in "0.98.0+abc1234" "0.98.0"; do
        verify_version host "$good" 2>/dev/null || {
            echo "self-test: '$good' must pass" >&2; return 1; }
    done
    for bad in "0.97.0+abc1234" "0.98.01+x" "" "par-mux 0.98.0"; do
        if verify_version host "$bad" 2>/dev/null; then
            echo "self-test: '$bad' must fail" >&2; return 1
        fi
    done
    echo "self-test ok: arch mapping, unsupported arch refused, version check accepts only the tag's version"
}

if [ "${1:-}" = "--self-test" ]; then
    self_test
    exit
fi

if ! command -v gh >/dev/null 2>&1 || ! command -v minisign >/dev/null 2>&1; then
    echo "fleet_update: gh and minisign are required on the controlling machine" >&2
    exit 2
fi

if [[ -z "$TAG" ]]; then
    TAG="$(gh release list --repo "$REPO" --limit 20 --json tagName,isLatest \
        --jq '.[] | select(.isLatest) | .tagName')"
    [[ -n "$TAG" ]] || { echo "fleet_update: could not determine the latest release tag" >&2; exit 2; }
fi
MODE=""
if [ "$DRY_RUN" = 1 ]; then
    MODE=" (dry run)"
fi
echo "fleet_update: updating ${HOSTS} from ${TAG}${MODE}"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

verify_platform() { # $1 = asset arch
    local arch="$1" pub
    (cd "$WORK" && gh release download "$TAG" --repo "$REPO" \
        -p "par-mux-${TAG}-${arch}.tar.gz" \
        -p "par-mux-${TAG}-${arch}.tar.gz.minisig")
    pub="$WORK/release.pub"
    printf '%s\n' "$PUBKEY" > "$pub"
    minisign -V -q -p "$pub" -m "$WORK/par-mux-${TAG}-${arch}.tar.gz" \
        -x "$WORK/par-mux-${TAG}-${arch}.tar.gz.minisig" \
        || { echo "fleet_update: minisign verification FAILED for ${arch}" >&2; exit 1; }
    (cd "$WORK" && tar -xzf "par-mux-${TAG}-${arch}.tar.gz")
    echo "fleet_update: verified ${arch} asset for ${TAG}"
}

# Copy the verified binary to the host and prove it runs there: an
# exec-format failure must land on /tmp, never on the path the daemon
# starts from.
stage_binary() { # $1 = host, $2 = local binary
    scp -q "$2" "$1:/tmp/par-mux-deploy"
    ssh -o BatchMode=yes "$1" '
        if ! /tmp/par-mux-deploy --version >/dev/null 2>&1; then
            echo "staged par-mux does not run on $(uname -m)" >&2
            rm -f /tmp/par-mux-deploy
            exit 1
        fi'
}

# A dry run stops here: the staged binary ran, so show its version and
# leave the host as it was.
finish_dry_run() { # $1 = host
    ssh -o BatchMode=yes "$1" '/tmp/par-mux-deploy --version; rm -f /tmp/par-mux-deploy'
    echo "--- $1: dry run, nothing replaced, nothing restarted"
}

# The daemon's version line, read through the host's installed client.
daemon_version() { # $1 = host
    ssh -o BatchMode=yes "$1" 'par-mux --cmd version 2>/dev/null | head -1'
}

update_mac_host() { # $1 = host, $2 = asset arch
    local host="$1" bin="$WORK/par-mux-${TAG}-$2/par-mux"
    echo "--- ${host}: deploy signed binary + restart ---"
    stage_binary "$host" "$bin"
    if [ "$DRY_RUN" = 1 ]; then
        finish_dry_run "$host"
        return 0
    fi
    ssh -o BatchMode=yes "$host" '
        rm -f /Applications/Par-mux.app/Contents/MacOS/Par-mux
        cp /tmp/par-mux-deploy /Applications/Par-mux.app/Contents/MacOS/Par-mux
        chmod +x /Applications/Par-mux.app/Contents/MacOS/Par-mux
        rm -f ~/.local/bin/par-mux
        cp /tmp/par-mux-deploy ~/.local/bin/par-mux
        chmod +x ~/.local/bin/par-mux
        if [ -e ~/.cargo/bin/par-mux ]; then
            rm -f ~/.cargo/bin/par-mux
            cp /tmp/par-mux-deploy ~/.cargo/bin/par-mux
            chmod +x ~/.cargo/bin/par-mux
        fi
        rm -f /tmp/par-mux-deploy
        launchctl bootout gui/$(id -u)/com.paulrobello.par-mux 2>/dev/null || true
        sleep 3
        PLIST=$(ls ~/Library/LaunchAgents/com.paulrobello.par-mux.plist /Library/LaunchAgents/com.paulrobello.par-mux.plist 2>/dev/null | head -1)
        launchctl bootstrap gui/$(id -u) "$PLIST"
        sleep 8'
    verify_version "$host" "$(daemon_version "$host")"
    ssh -o BatchMode=yes "$host" 'par-mux --cmd doctor | grep -i verdict | head -1' || true
    echo "--- ${host}: done"
}

update_linux_host() { # $1 = host, $2 = asset arch
    local host="$1" bin="$WORK/par-mux-${TAG}-$2/par-mux"
    echo "--- ${host} ($2): deploy binary + restart ---"
    stage_binary "$host" "$bin"
    if [ "$DRY_RUN" = 1 ]; then
        finish_dry_run "$host"
        return 0
    fi
    ssh -o BatchMode=yes "$host" '
        pkill -f "/usr/local/bin/par-mux" 2>/dev/null || true
        sleep 2
        cp /tmp/par-mux-deploy /usr/local/bin/par-mux
        chmod +x /usr/local/bin/par-mux
        rm -f /tmp/par-mux-deploy
        par-mux --restart --no-attach 2>&1 | tail -1
        sleep 4'
    verify_version "$host" "$(daemon_version "$host")"
    echo "--- ${host}: done"
}

# One "host=arch" plan per host, each Linux arch read from the host
# itself, so only the assets the fleet needs are downloaded.
PLANS=""
for host in $HOSTS; do
    case "$host" in
        minimac) PLANS="$PLANS $host=$MAC_ASSET_ARCH" ;;
        *)
            arch="$(linux_asset_arch "$(ssh -o BatchMode=yes -o ConnectTimeout=15 "$host" uname -m)")"
            PLANS="$PLANS $host=$arch"
            ;;
    esac
done

VERIFIED=""
for plan in $PLANS; do
    arch="${plan#*=}"
    case " $VERIFIED " in
        *" $arch "*) ;;
        *) verify_platform "$arch"; VERIFIED="$VERIFIED $arch" ;;
    esac
done

for plan in $PLANS; do
    host="${plan%%=*}"
    arch="${plan#*=}"
    case "$host" in
        minimac) update_mac_host "$host" "$arch" ;;
        *) update_linux_host "$host" "$arch" ;;
    esac
done

if [ "$DRY_RUN" = 1 ]; then
    echo "fleet_update: dry run complete — nothing was replaced or restarted"
else
    echo "fleet_update: complete — every daemon reports ${TAG#v}"
fi
