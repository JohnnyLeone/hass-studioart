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
"${0%/*}/check" --supervise || status=$?
case "$status" in
    0) mark "stock verified before simulated MessageBoxHandler" ;;
    10) mark "restore required" ;;
    124) mark "checker timed out" ;;
    *) mark "unknown result ($status)"; exit 1 ;;
esac
exit "$status"
