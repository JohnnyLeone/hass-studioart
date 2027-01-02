#!/bin/sh
# SPDX-License-Identifier: MIT
# Model only the p3957 interval between LibreEnv and MessageBoxHandler.
# Run by absolute path in a private directory beside the read-only check.
# No service launch, configuration change or automatic recovery action.
case "$0" in /*) ;; *) exit 2 ;; esac
case "$#" in 0) ;; *) exit 2 ;; esac

mark() {
    stamp=unknown
    if test -r /proc/uptime; then
        read -r stamp rest </proc/uptime || stamp=unknown
    fi
    echo "rehearsal uptime=$stamp $1"
}

mark "simulated LibreEnv"
sleep 3 || exit 1
mark "simulated luci_service"
status=0
report=$("${0%/*}/check" --supervise) || status=$?
printf '%s\n' "$report"
# p3957 ash returns zero for an empty executable. Require the supervisor's
# matching report as well as a successful exit before proceeding.
case "$status:$report" in
    "0:rehearsal check=stock probe_ms="[12][0-9][0-9][0-9]" elapsed_ms="2[0-4][0-9][0-9])
        mark "stock verified before simulated MessageBoxHandler" ;;
    "10:rehearsal check=disabled "*) mark "restore required" ;;
    "124:rehearsal check=timeout "*) mark "checker timed out" ;;
    *) mark "unknown result ($status)"; exit 1 ;;
esac
exit "$status"
