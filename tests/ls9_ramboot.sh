#!/bin/sh
# Diskless QEMU virt test only. Run inside a disposable Linux container.
# The guest uses a distribution kernel and tests/ls9_bt_boot.c (fake Binder).
# No vendor image, device storage, networking or bootloader is involved.
set -eu
umask 077
input=$PWD
for f in busybox vmlinuz check bt_startup_rehearsal.sh; do
    test -s "$input/$f" || exit 2
done
work=$(mktemp -d)
cd "$work"
mkdir -p root/bin root/proc
cp "$input/busybox" root/bin/
ln -s busybox root/bin/sh
ln -s busybox root/bin/sleep

archive_guest() {
    # Build only from our private staging directory.
    (cd root && find . | sort | cpio -o -H newc > ../guest.cpio)
    gzip -c guest.cpio > "$1.gz"
}

# Deliberately omit the trial, supervisor and service scripts from recovery.
cat > root/init <<'EOF'
#!/bin/sh
test "$$" = 1 || exit 2
echo "RAMBOOT recovery pid=$$"
/bin/busybox poweroff -f
EOF
chmod 700 root/init
archive_guest recovery
mv root/init recovery-init
archive_guest no-init

cp "$input/bt_startup_rehearsal.sh" root/rehearse
cat > root/init <<'EOF'
#!/bin/sh
set -eu
test "$$" = 1 || exit 2
export PATH=/bin
busybox mount -t proc proc /proc
echo "RAMBOOT trial pid=$$"
case "$trial" in
    hang) sleep 60 ;;
    disabled) SIMULATED_READS=00 ;;
    stalled) SIMULATED_READS='~' ;;
    stock|missing|late-hang|late-panic) SIMULATED_READS=33 ;;
    *) exit 2 ;;
esac
export SIMULATED_READS
rc=0
/bin/sh /rehearse || rc=$?
echo "RAMBOOT decision=$rc"
if test "$trial" = late-hang; then sleep 60; fi
echo "RAMBOOT done"
if test "$trial" = late-panic; then exit 1; fi
busybox poweroff -f
EOF
chmod 700 root/init
archive_guest missing
cp "$input/check" root/check
archive_guest trial
sha256sum *.gz "$input/vmlinuz" > before

boot_guest() {
    # QEMU can exit zero on SIGTERM, even when the guest is stuck.
    timeout -s KILL 12 qemu-system-aarch64 -machine virt -cpu cortex-a15 -m 256 \
        -display none -monitor none -serial stdio -nic none -no-reboot \
        -kernel "$input/vmlinuz" -initrd "$1.gz" \
        -append "console=ttyAMA0 quiet panic=1 trial=$2" </dev/null > serial 2>&1
}

run_trial() {
    # The outer monitor gets one attempt and never retries the trial.
    rc=0
    boot_guest "$1" "$2" || rc=$?
    tr -d '\r' < serial > log
    echo "Case $2 (emulator exit $rc)"
    cat log
    result=recovery
    expected='RAMBOOT trial pid=1
RAMBOOT decision=0
RAMBOOT done'
    if test "$rc" = 0 && test "$(grep '^RAMBOOT ' log)" = "$expected" &&
        grep -q 'reboot: Power down$' log && ! grep -q 'Kernel panic' log; then
        result=verified
    else
        boot_guest recovery none
        tr -d '\r' < serial > recovery.log
        cat recovery.log
        grep -qx 'RAMBOOT recovery pid=1' recovery.log
        grep -q 'reboot: Power down$' recovery.log
    fi
    test "$result" = "$3"
    case "$2" in
        hang|late-hang)
            test "$rc" != 0
            grep -qx 'RAMBOOT trial pid=1' log
            if test "$2" = late-hang; then grep -qx 'RAMBOOT decision=0' log; fi ;;
        no-init) grep -q 'Kernel panic' log ;;
        late-panic)
            test "$(grep '^RAMBOOT ' log)" = "$expected"
            grep -q 'Kernel panic' log ;;
        *) grep -qx "RAMBOOT decision=$4" log ;;
    esac
}

run_trial trial stock verified 0
run_trial trial disabled recovery 10
run_trial trial stalled recovery 124
run_trial missing missing recovery 1
run_trial no-init no-init recovery
run_trial trial hang recovery
run_trial trial late-hang recovery
run_trial trial late-panic recovery
sha256sum -c before
if test -d /out; then
    mkdir /out/qemu-virt
    cp trial.gz recovery.gz "$input/vmlinuz" /out/qemu-virt/
    cd /out/qemu-virt
    sha256sum trial.gz recovery.gz vmlinuz > SHA256SUMS
fi
