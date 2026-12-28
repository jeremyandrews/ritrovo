#!/usr/bin/env bash
#
# Print the state of each of Ritrovo's plugins, read from `trovato plugin list`
# on stdin, one "NAME: STATE" to a line. Fails unless every one is enabled and
# loaded: a kernel that refuses a plugin, or was never told to enable it, serves
# the site without it.
#
# Usage: trovato plugin list | scripts/ritrovo-plugins.sh
#
# The states are scripts/plugin-state.sh's. Covered by
# demo/checks/tests/plugin_state.rs.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
list="$(cat)"
status=0
for plugin in ritrovo_access ritrovo_cfp ritrovo_forms ritrovo_importer ritrovo_notify ritrovo_translate; do
    state="$(printf '%s\n' "$list" | "$here/plugin-state.sh" "$plugin")"
    printf '%s: %s\n' "$plugin" "$state"
    [ "$state" = "enabled" ] || status=1
done
exit "$status"
