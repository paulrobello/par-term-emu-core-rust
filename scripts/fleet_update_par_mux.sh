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
#     `uname -m`, replace the binary by rename, and restart the default
#     daemon with `par-mux --restart --no-attach`. Nothing is killed by
#     binary path: the lennys also run named daemons (feed-it units) from
#     the same binary, and `pkill -f /usr/local/bin/par-mux` took them
#     down too. A default daemon that still reports the old version after
#     the restart fails the run naming the host, and is stopped by its pid
#     by hand before the update is run again.
#
# A binary of the wrong architecture fails only when it is exec'd, and on
# this path that is after the daemon has been stopped — so each Linux
# host's asset arch is read from the host, and the staged binary must run
# there before anything is replaced. After the restart the daemon must
# report the tag's version, or the run fails naming the host.
#
# The restart announcement: the director (par-director) runs gates inside
# these daemons' panes, so an unannounced restart kills its work. Before
# the first restart the update sends the director ONE message naming every
# host the run restarts and the minute of each restart, at least five
# minutes ahead of the first one:
#
#   subject: par-mux daemon restart announced: minimac lenny1 lenny2 lenny6
#   body:    host: <host> at <YYYY-MM-DDTHH:MM:00Z>      (one line per host)
#
# Each host then restarts at its announced minute (the first one five
# minutes out, rounded up to a whole minute; each next one
# FLEET_ANNOUNCE_SPACING seconds later) and never earlier. Without a
# delivered announcement nothing restarts. A run that cannot wait five
# minutes is run by hand: see "By hand" below.
#
# Usage:
#   scripts/fleet_update_par_mux.sh [TAG]        # TAG defaults to the latest release
#   make fleet-par-mux-update TAG=v0.90.0
#   FLEET_DRY_RUN=1 scripts/fleet_update_par_mux.sh [TAG]
#       # verify the assets, stage each binary on its host, run it there,
#       # remove it: nothing is replaced, restarted or announced
#   scripts/fleet_update_par_mux.sh --self-test  # the arch, version and announcement helpers
#
#   FLEET_DIRECTOR              the director's mesh address
#                               (default director@macdaddy:par-director, the
#                               host that runs the director)
#   FLEET_ANNOUNCE_LEAD         seconds before the first restart; values
#                               under 300 are raised to 300
#   FLEET_ANNOUNCE_SPACING      seconds between two hosts' minutes (default 60)
#   FLEET_ANNOUNCE_SESSION      the update's own mesh identity file (default
#                               ~/.local/state/par-mesh/fleet-par-mux-update.session)
#
# By hand (a shorter run): tell the director yourself which hosts restart
# and when, in the same "host: <host> at <minute>" shape, wait for its
# acknowledgement, then run the per-host steps above for each host.
#
# Requirements on the CONTROLLING machine: gh (authed), minisign, ssh aliases
# for minimac/lenny1/lenny2/lenny6, and the par-mesh CLI (a linked `par-mesh`,
# the plugin bundle, or a ~/Repos/par-mesh checkout with bun). Hosts need no
# tools beyond a shell.

set -euo pipefail

TAG="${1:-}"
REPO="paulrobello/par-term-emu-core-rust"
HOSTS="${FLEET_HOSTS:-minimac lenny1 lenny2 lenny6}"
DRY_RUN="${FLEET_DRY_RUN:-0}"
DIRECTOR="${FLEET_DIRECTOR:-director@macdaddy:par-director}"
ANNOUNCE_LEAD_MIN=300
ANNOUNCE_SPACING="${FLEET_ANNOUNCE_SPACING:-60}"
# Why the last announcement was not sent, for the refusal line.
ANNOUNCE_ERROR=""
PAR_MESH_CLI=()
MINUTE_LINES=()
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

# The remote step of a Linux update. The binary is replaced by rename so a
# running daemon keeps its old inode, and only the default daemon restarts
# (`--restart` acts on the default socket): named daemons run from the same
# binary path, and a pkill by that path took them down too.
linux_swap_script() { # $1 = installed binary, $2 = staged binary, $3 = settle seconds
    printf '%s' "set -e
        cp '$2' '$1.new'
        chmod +x '$1.new'
        mv -f '$1.new' '$1'
        rm -f '$2'
        '$1' --restart --no-attach 2>&1 | tail -1
        sleep $3"
}

# --- The restart announcement ------------------------------------------------

# The host part of a mesh address (agent@host:project).
address_host() { # $1 = agent@host:project
    local rest="${1#*@}"
    echo "${rest%%:*}"
}

# The lead actually used: five minutes at the least, so a requested shorter
# run cannot move a restart earlier than what an announcement may promise.
announce_lead() { # $1 = requested lead seconds
    local lead="${1:-}"
    case "$lead" in '' | *[!0-9]*) lead=$ANNOUNCE_LEAD_MIN ;; esac
    if [ "$lead" -lt "$ANNOUNCE_LEAD_MIN" ]; then lead=$ANNOUNCE_LEAD_MIN; fi
    echo "$lead"
}

# A wall-clock minute as ISO 8601 UTC (BSD and GNU date).
iso_minute() { # $1 = epoch seconds on a minute boundary
    if date -u -r 0 +%Y >/dev/null 2>&1; then
        date -u -r "$1" +%Y-%m-%dT%H:%M:00Z
    else
        date -u -d "@$1" +%Y-%m-%dT%H:%M:00Z
    fi
}

# MINUTE_LINES, one per host in restart order: "<host> <ISO minute> <epoch>".
# The first host restarts one lead from now, rounded up to a whole minute;
# each next one `spacing` seconds later. No hosts, no lines.
announce_minutes() { # $1 = now, $2 = lead seconds, $3 = spacing seconds, $4.. = hosts
    local at=$(( ($1 + $2 + 59) / 60 * 60 )) spacing="$3" host
    shift 3
    MINUTE_LINES=()
    for host in "$@"; do
        MINUTE_LINES+=("$host $(iso_minute "$at") $at")
        at=$(( at + spacing ))
    done
}

# Seconds from `now` until the host's announced minute; 0 once it has passed
# (an earlier host ran long): later than announced is allowed, earlier never.
seconds_until() { # $1 = now, $2 = host, $3.. = MINUTE_LINES
    local now="$1" host="$2" line left
    shift 2
    for line in "$@"; do
        case "$line" in
            "$host "*)
                left=$(( ${line##* } - now ))
                if [ "$left" -gt 0 ]; then echo "$left"; else echo 0; fi
                return
                ;;
        esac
    done
    echo 0
}

announce_subject() { # $1.. = MINUTE_LINES
    local line out=""
    for line in "$@"; do out="$out ${line%% *}"; done
    echo "par-mux daemon restart announced:${out}"
}

# The body's one line per host, "host: <host> at <minute>", is the shape the
# director's drain-window matcher reads.
announce_body() { # $1 = tag, $2.. = MINUTE_LINES
    local line host iso at
    echo "The par-mux daemon on each host below restarts at its minute; every pane in it is respawned then."
    echo "tag: $1"
    shift
    for line in "$@"; do
        read -r host iso at <<<"$line"
        echo "host: $host at $iso"
    done
    echo "source: scripts/fleet_update_par_mux.sh"
}

# The par-mesh CLI on the controlling machine, as PAR_MESH_CLI: a linked
# binary, the plugin bundle, or a checkout with bun. Fails when none is there.
par_mesh_cli() {
    PAR_MESH_CLI=()
    local linked root
    if command -v par-mesh >/dev/null 2>&1; then PAR_MESH_CLI=(par-mesh); return; fi
    for linked in "$HOME/.bun/bin/par-mesh" "$HOME/.local/bin/par-mesh"; do
        if [ -x "$linked" ]; then PAR_MESH_CLI=("$linked"); return; fi
    done
    for root in "$HOME"/.claude/plugins/cache/*/par-mesh/*/ "$HOME/Repos/par-mesh/"; do
        if [ -f "${root}dist/cli.js" ]; then
            PAR_MESH_CLI=(bun --no-env-file --config=/dev/null "${root}dist/cli.js")
            return
        fi
    done
    return 1
}

# Send one message under the update's own mesh identity and wait for its
# delivery. Fails, saying why in ANNOUNCE_ERROR, when no CLI exists, the
# identity cannot be registered, or the message is not delivered.
send_mesh_message() { # $1 = address, $2 = subject, $3 = body file
    local out
    if ! par_mesh_cli; then
        ANNOUNCE_ERROR="no par-mesh CLI on the controlling machine"
        return 1
    fi
    export PAR_MESH_SESSION_PATH="${FLEET_ANNOUNCE_SESSION:-$HOME/.local/state/par-mesh/fleet-par-mux-update.session}"
    if ! mkdir -p "$(dirname "$PAR_MESH_SESSION_PATH")"; then
        ANNOUNCE_ERROR="cannot create $PAR_MESH_SESSION_PATH"
        return 1
    fi
    if ! grep -q '"addr"' < <("${PAR_MESH_CLI[@]}" whoami 2>/dev/null); then
        if ! "${PAR_MESH_CLI[@]}" register --name fleet-par-mux-update --harness cli \
            --delivery poll --project par-term-emu-core-rust >/dev/null 2>&1; then
            ANNOUNCE_ERROR="could not register the update's own mesh identity"
            return 1
        fi
    fi
    if ! out="$("${PAR_MESH_CLI[@]}" send "$1" --file "$3" --subject "$2" \
        --priority next-turn --wait 30 2>&1)"; then
        ANNOUNCE_ERROR="send failed: $(printf '%s' "$out" | tail -n 1)"
        return 1
    fi
}

# Compose the announcement for MINUTE_LINES and send it to the director.
announce() {
    local subject body="$WORK/announce-body.txt"
    subject="$(announce_subject "$@")"
    announce_body "$TAG" "$@" >"$body"
    echo "fleet_update: announcing to ${DIRECTOR}: ${subject}"
    send_mesh_message "$DIRECTOR" "$subject" "$body"
}

# Sleep until the host's announced minute.
wait_for_minute() { # $1 = host, $2.. = MINUTE_LINES
    local wait
    wait="$(seconds_until "$(date +%s)" "$@")"
    if [ "$wait" -gt 0 ]; then
        echo "fleet_update: $1 restarts in ${wait}s, at its announced minute"
        sleep "$wait"
    fi
}

# Announce, then restart each planned host at its announced minute. Without a
# delivered announcement nothing restarts, and the refusal is one line.
execute_plan() { # $1 = now, $2.. = plans (host=arch)
    local now="$1" lead plan
    shift
    local plans=("$@") hosts=()
    [ "${#plans[@]}" -gt 0 ] || return 0
    for plan in "${plans[@]}"; do hosts+=("${plan%%=*}"); done
    lead="$(announce_lead "${FLEET_ANNOUNCE_LEAD:-}")"
    announce_minutes "$now" "$lead" "$ANNOUNCE_SPACING" "${hosts[@]}"
    if ! announce "${MINUTE_LINES[@]}"; then
        echo "fleet_update: no announcement was sent to ${DIRECTOR} (${ANNOUNCE_ERROR}); refusing to restart: ${hosts[*]}" >&2
        return 1
    fi
    for plan in "${plans[@]}"; do
        wait_for_minute "${plan%%=*}" "${MINUTE_LINES[@]}"
        update_host "${plan%%=*}" "${plan#*=}"
    done
}

update_host() { # $1 = host, $2 = asset arch
    case "$1" in
        minimac) update_mac_host "$1" "$2" ;;
        *) update_linux_host "$1" "$2" ;;
    esac
}

# The restart announcement, against fakes: no mesh, no clock, no host.
announce_self_test() (
    local TMP log now line host iso at subject body wait first
    TMP="$(mktemp -d)"
    trap 'rm -rf "$TMP"' EXIT
    log="$TMP/log"
    fail() { echo "self-test: $*" >&2; exit 1; }
    # The plan's "now": the fakes read it instead of the clock.
    PLAN_NOW=1000

    [ "$(address_host director@macdaddy:par-director)" = macdaddy ] || fail "address host"
    [ "$(announce_lead 10)" = 300 ] || fail "a lead under five minutes is raised"
    [ "$(announce_lead 900)" = 900 ] || fail "a longer lead is kept"
    [ "$(announce_lead)" = 300 ] || fail "the default lead is five minutes"

    # Three hosts: three lines, in order, each on a minute, the first one
    # at least the lead out, each next one the spacing later.
    announce_minutes 1000 300 60 alpha bravo charlie
    [ "${#MINUTE_LINES[@]}" = 3 ] || fail "three hosts must give three lines"
    at=1260
    for line in "${MINUTE_LINES[@]}"; do
        read -r host iso at <<<"$line"
        [ $((at % 60)) = 0 ] || fail "$host is not placed on a minute"
        case "$iso" in *:00Z) ;; *) fail "$iso is not a minute" ;; esac
    done
    read -r host iso at <<<"${MINUTE_LINES[0]}"
    [ "$host" = alpha ] && [ "$at" = 1320 ] || fail "the first minute is one lead out, rounded up (${MINUTE_LINES[0]})"
    read -r host iso at <<<"${MINUTE_LINES[1]}"
    [ "$host" = bravo ] && [ "$at" = 1380 ] || fail "the second minute is one spacing later (${MINUTE_LINES[1]})"
    read -r host iso at <<<"${MINUTE_LINES[2]}"
    [ "$host" = charlie ] && [ "$at" = 1440 ] || fail "the third minute is two spacings later (${MINUTE_LINES[2]})"

    # Control: a plan with no host has no minute and sends nothing.
    announce_minutes 1000 300 60
    [ "${#MINUTE_LINES[@]}" = 0 ] || fail "no host must give no line"
    : >"$log"
    announce() { echo "announce $*" >>"$log"; }
    wait_for_minute() { echo "wait $1 $(seconds_until "$PLAN_NOW" "$1" "${MINUTE_LINES[@]}")" >>"$log"; }
    update_host() { echo "update $1" >>"$log"; }
    execute_plan "$PLAN_NOW" || fail "an empty plan is not an error"
    [ ! -s "$log" ] || fail "a plan with no host must send and restart nothing"

    # One message naming every host, before any restart step.
    : >"$log"
    execute_plan "$PLAN_NOW" alpha=x bravo=y charlie=z || fail "a three-host plan"
    [ "$(grep -c '^announce ' "$log")" = 1 ] || fail "exactly one announcement ($(grep -c '^announce ' "$log"))"
    read -r first <"$log"
    case "$first" in
        "announce alpha "*" bravo "*" charlie "*) ;;
        *) fail "the first step is the announcement naming all three: $first" ;;
    esac
    [ "$(grep -c '^update ' "$log")" = 3 ] || fail "each host restarts once"
    [ "$(tail -n 1 "$log")" = "update charlie" ] || fail "the plan runs in order"
    subject="$(announce_subject "${MINUTE_LINES[@]}")"
    case "$subject" in
        "par-mux daemon restart announced: alpha bravo charlie") ;;
        *) fail "the subject names every host, in order: $subject" ;;
    esac
    body="$(announce_body v0.98.0 "${MINUTE_LINES[@]}")"
    grep -qx 'host: alpha at 1970-01-01T00:22:00Z' <<<"$body" || fail "the body carries each host's minute: $body"
    grep -qx 'host: charlie at 1970-01-01T00:24:00Z' <<<"$body" || fail "the body carries the last host's minute: $body"

    # No delivered announcement: one line saying so, and nothing restarts.
    : >"$log"
    announce() { ANNOUNCE_ERROR="send failed: undelivered"; return 1; }
    if execute_plan "$PLAN_NOW" alpha=x bravo=y 2>"$log.err"; then
        fail "an unannounced run must refuse"
    fi
    [ ! -s "$log" ] || fail "nothing may restart without an announcement"
    [ "$(wc -l <"$log.err" | tr -d ' ')" = 1 ] || fail "the refusal is one line"
    grep -q 'no announcement was sent to director@macdaddy:par-director (send failed: undelivered); refusing to restart: alpha bravo' "$log.err" \
        || fail "the refusal names the director, the reason and the hosts: $(cat "$log.err")"

    # The director's own host first: its restart waits the whole lead, and a
    # shorter requested lead never moves it earlier.
    : >"$log"
    announce() { echo "announce" >>"$log"; }
    FLEET_DIRECTOR=director@macdaddy:par-director FLEET_ANNOUNCE_LEAD=30 \
        execute_plan "$PLAN_NOW" macdaddy=x lenny1=y || fail "the director's host first"
    wait="$(sed -n 's/^wait macdaddy //p' "$log")"
    [ "$wait" = 320 ] || fail "the director's host waits the five-minute lead ($wait s)"
    [ "$(sed -n 's/^wait lenny1 //p' "$log")" = 380 ] || fail "the next host waits one spacing more"
    : >"$log"
    FLEET_DIRECTOR=director@macdaddy:par-director FLEET_ANNOUNCE_LEAD=900 \
        execute_plan "$PLAN_NOW" macdaddy=x || fail "a longer lead"
    [ "$(sed -n 's/^wait macdaddy //p' "$log")" = 920 ] || fail "a longer lead is kept"

    # The mesh CLI is found where it lives, and its absence is an error.
    mkdir -p "$TMP/onpath" "$TMP/checkout/Repos/par-mesh/dist"
    : >"$TMP/onpath/par-mesh"
    chmod +x "$TMP/onpath/par-mesh"
    PATH="$TMP/onpath:$PATH" par_mesh_cli || fail "a linked par-mesh"
    [ "${PAR_MESH_CLI[*]}" = par-mesh ] || fail "a linked par-mesh is used as is"
    : >"$TMP/checkout/Repos/par-mesh/dist/cli.js"
    # The caller's PATH is kept out: a linked par-mesh on it would take the
    # first branch, and this step is about the checkout.
    HOME="$TMP/checkout" PATH="/usr/bin:/bin" par_mesh_cli || fail "a checkout with bun"
    case "${PAR_MESH_CLI[*]}" in
        *"${TMP}/checkout/Repos/par-mesh/dist/cli.js") ;;
        *) fail "the checkout CLI: ${PAR_MESH_CLI[*]}" ;;
    esac
    mkdir -p "$TMP/bare"
    if HOME="$TMP/bare" PATH="/usr/bin:/bin" par_mesh_cli 2>/dev/null; then
        fail "no CLI anywhere must fail"
    fi
)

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
    announce_self_test
    linux_swap_self_test
    echo "self-test ok: arch mapping, unsupported arch refused, version check accepts only the tag's version, restart announcement, Linux swap leaves named daemons alone"
}

# The Linux swap, run for real against fakes: the installed binary is
# replaced by rename, the new one is asked to restart the default daemon
# only, and a process whose argv names the same binary keeps running.
linux_swap_self_test() (
    local TMP installed staged script named_pid
    TMP="$(mktemp -d)"
    fail() { echo "self-test: $*" >&2; kill "${named_pid:-0}" 2>/dev/null || true; rm -rf "$TMP"; exit 1; }
    installed="$TMP/par-mux"
    staged="$TMP/par-mux-deploy"
    printf '#!/bin/sh\necho old\n' >"$installed"
    printf '#!/bin/sh\necho "new $*" >>"%s/calls"\n' "$TMP" >"$staged"
    chmod +x "$installed" "$staged"
    # A named daemon: a process whose argv names the installed binary, the
    # shape the old pkill -f pattern matched.
    (exec -a "$installed list" sleep 30) &
    named_pid=$!
    script="$(linux_swap_script "$installed" "$staged" 0)"
    case "$script" in *pkill*) fail "the swap must not kill by binary path" ;; esac
    sh -c "$script" >/dev/null || fail "the swap script failed"
    kill -0 "$named_pid" 2>/dev/null || fail "the named daemon did not survive the swap"
    [ ! -e "$staged" ] || fail "the staged binary must be removed"
    [ -x "$installed" ] || fail "the installed binary must be in place"
    [ "$(cat "$TMP/calls")" = "new --restart --no-attach" ] \
        || fail "the new binary must restart the default daemon only: $(cat "$TMP/calls" 2>&1)"
    # Control: a swap whose staged binary is missing stops before restarting.
    rm -f "$TMP/calls"
    if sh -c "$(linux_swap_script "$installed" "$TMP/absent" 0)" >/dev/null 2>&1; then
        fail "a missing staged binary must fail the swap"
    fi
    [ ! -e "$TMP/calls" ] || fail "nothing may restart after a failed copy"
    kill "$named_pid" 2>/dev/null || true
    rm -rf "$TMP"
)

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
    ssh -o BatchMode=yes "$host" "$(linux_swap_script /usr/local/bin/par-mux /tmp/par-mux-deploy 4)"
    if ! verify_version "$host" "$(daemon_version "$host")"; then
        echo "fleet_update: ${host}: the default daemon did not take the new binary; named daemons were left running; stop the default one by its pid and run the update again" >&2
        return 1
    fi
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

# A dry run restarts nothing, so it announces nothing.
read -ra plan_array <<<"$PLANS"
if [ "$DRY_RUN" = 1 ]; then
    for plan in "${plan_array[@]}"; do
        update_host "${plan%%=*}" "${plan#*=}"
    done
    echo "fleet_update: dry run complete — nothing was replaced, restarted or announced"
else
    if [ "${#plan_array[@]}" -gt 0 ]; then
        execute_plan "$(date +%s)" "${plan_array[@]}"
    fi
    echo "fleet_update: complete — every daemon reports ${TAG#v}"
fi
