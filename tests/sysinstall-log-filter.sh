#!/bin/sh
# Check that the systemd-sysinstall@.service drop-in is installed in the right
# place and drops only the per-update progress line.
#
# Usage: sysinstall-log-filter.sh DROP_IN MESON_BUILD_ROOT
set -eu

fail() {
    echo "FAIL: $1" >&2
    exit 1
}

grep -q '/systemd-sysinstall@\.service\.d/10-gnome-setup-log-filter\.conf"' \
    "$2/meson-info/intro-installed.json" || fail "drop-in is not installed"

grep -qx '\[Service\]' "$1" || fail "no [Service] section"

# A leading ~ makes systemd discard the messages that match.
pattern=$(sed -n 's/^LogFilterPatterns=~//p' "$1")
[ -n "$pattern" ] || fail "no discarding LogFilterPatterns"
[ "$(grep -c '^LogFilterPatterns=' "$1")" -eq 1 ] || fail "more than one filter"

dropped() {
    printf '%s\n' "$1" | grep -qE -e "$pattern"
}

dropped 'Installing partitions...' || fail "progress line is kept"
dropped '💽 Installing partitions... (42%)' || fail "progress line with emoji is kept"
! dropped 'Installing boot loader...' || fail "another phase is dropped"
! dropped 'Failed to install partitions: No space left on device' || fail "an error is dropped"
