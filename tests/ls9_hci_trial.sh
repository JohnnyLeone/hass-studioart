#!/bin/sh
# Run only in a disposable Linux container with gcc and musl-dev.
# SELFTEST uses this fixture, never a Bluetooth socket or stock process.
set -eu
for flag in "" "-DRESTART_ONLY"; do
    gcc -Wall -Wextra -Werror -Os $flag -o /tmp/check-only tools/ls9_hci_trial.c
    action=--trial
    if test -n "$flag"; then action=--restart-only; fi
    rc=0
    /tmp/check-only "$action" 123 || rc=$?
    test "$rc" = 1
done
mkdir -p /tmp/fixture
gcc -Wall -Wextra -Werror -Os -DSELFTEST -o /tmp/trial tools/ls9_hci_trial.c
gcc -Wall -Wextra -Werror -Os -DSELFTEST -DRESTART_ONLY -o /tmp/restart tools/ls9_hci_trial.c
cd /tmp/fixture
echo 'test-identity-0000' >identity
echo 'closed' >pcm
echo 'fixture' >properties
gcc -Wall -Wextra -Werror -Os -x c -o MessageBoxHandler - <<'C'
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
int main(void) {
    char c;
    if (!getenv("ANDROID_PROPERTY_WORKSPACE") ||
        strcmp(getenv("ANDROID_PROPERTY_WORKSPACE"),"9,32768") ||
        pread(9,&c,1,0) != 1 || c!='f' || access("identity",R_OK))
        return 2;
    for (;;) pause();
}
C
export ANDROID_PROPERTY_WORKSPACE=9,32768
./MessageBoxHandler 9<properties &
pid=$!
# A failed step must not leave the fixture (restarted under new PIDs) running.
trap 'kill $(pidof MessageBoxHandler) 2>/dev/null || true' EXIT
sleep 1
test "$(/tmp/trial --flags)" = "hci0 flags=0x5 up=1 running=1"
/tmp/trial --check "$pid"
echo 'active' >pcm
rc=0
/tmp/trial --trial "$pid" || rc=$?
test "$rc" = 3
kill -0 "$pid"
echo 'closed' >pcm
rc=0
/tmp/restart --trial "$pid" || rc=$?
test "$rc" = 1
kill -0 "$pid"
TEST_BUSY=1 /tmp/restart --restart-only "$pid"
next=$(pidof MessageBoxHandler)
test "$pid" != "$next"
/tmp/restart --check "$next"
pid=$next
echo "restart only: recovered"
for scenario in normal busy crash stall; do
    rc=0
    case "$scenario" in
        normal) expected=0 ;;
        busy) expected=13; export TEST_BUSY=1 ;;
        crash) expected=21; export TEST_CRASH=1 ;;
        stall) expected=23; export TEST_STALL=1 ;;
    esac
    /tmp/trial --trial "$pid" || rc=$?
    test "$rc" = "$expected"
    next=$(pidof MessageBoxHandler)
    test "$pid" != "$next"
    /tmp/trial --check "$next"
    pid=$next
    unset TEST_BUSY TEST_CRASH TEST_STALL
    echo "$scenario: recovered"
done
kill "$pid"
