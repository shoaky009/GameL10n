#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
export GAMEL10N_INSTALL_LOCK_TEMP="${GAMEL10N_INSTALL_LOCK_TEMP:-${TMPDIR:-/tmp}}"
TMPDIR="$root/target/tmp"
mkdir -p "$TMPDIR"
export TMPDIR TEMP="$TMPDIR" TMP="$TMPDIR"
exec "$@"
