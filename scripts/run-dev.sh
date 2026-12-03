#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
export GAMEL10N_INSTALL_LOCK_TEMP="${GAMEL10N_INSTALL_LOCK_TEMP:-${TMPDIR:-/tmp}}"
TMPDIR="$root/target/tmp"
mkdir -p "$TMPDIR"
export TMPDIR TEMP="$TMPDIR" TMP="$TMPDIR"
# Local test providers and desktop IPC use loopback even on proxy-configured build hosts.
no_proxy=${no_proxy:-${NO_PROXY:-}}
no_proxy="${no_proxy:+$no_proxy,}localhost,127.0.0.1,::1"
export no_proxy NO_PROXY="$no_proxy"
exec "$@"
