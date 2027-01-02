"""Ordinary LS9 p3957 boot. Only init's Thumb parser and dispatcher execute.

All commands are intercepted. Shell text is data, never passed to a shell.
Optional callbacks run the synthetic Binder supervisor and handler replays.
"""

import hashlib
import shlex
import zlib
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

SCRIPTS = (
    (
        "init.rc",
        "7446098f2b04cb2e0e4898033fe5f274d05bf19a10734a86a0f82260fbd63527",
    ),
    (
        "sbin/mount_partition.sh",
        "190d791c60ccfe6e9ec82232c3608f1b210e5c985a8142a7855970783f0396b1",
    ),
    (
        "sbin/run_amp.sh",
        "673c36b3c48aeb2c75f0dabb7ddd795f0b4f1d5507348c70e6c1ac4c053195e1",
    ),
    (
        "sbin/unmute_audio.sh",
        "7619ac86e6ebedbf0a1a64592228b4855a8d1c67e552361c64a17b3515201fa1",
    ),
    (
        "sbin/boot_complete.sh",
        "9593a3b8410b048c7fc90f924aa05da2a208235e8188ff8424502126a5123384",
    ),
    (
        "system/bin/init_modules.sh",
        "85580dc8a795964ec8fa750cf3906bcaadc7d60170755b97ec37204e09867cd4",
    ),
    (
        "system/bin/copy.sh",
        "8912ba11d470474b50b9e3a376219d5f995a7c81119561f79541146b190ae1fd",
    ),
    (
        "system/bin/check_bin.sh",
        "075efcf0c9126ce66ebebe26968c01bd970901101ede8b0c1cd10ccb4c696a20",
    ),
    (
        "system/bin/startup.sh",
        "70545c02136313db438648ea70cc7dbf7fd667bbfd9a95c25e31fdd285c3b2e1",
    ),
    (
        "etc/watchdog.conf.in",
        "153bee684b0f3f9d1569d958a1fcaf33d366995d01e181d16c189641870f2f1f",
    ),
)


def initrd_files(stream, offset):
    """Compare newc members in memory only. Do not extract or execute them."""
    stream.seek(offset)
    inflate = zlib.decompressobj(31)
    data = inflate.decompress(stream.read(0x360000), 8 * 1024 * 1024)
    assert inflate.eof
    files = {}
    pos = 0
    while True:
        assert data[pos : pos + 6] == b"070701"
        size = int(data[pos + 54 : pos + 62], 16)
        length = int(data[pos + 94 : pos + 102], 16)
        pos += 110
        assert length and pos + length <= len(data) and not data[pos + length - 1]
        name = data[pos : pos + length - 1]
        pos = (pos + length + 3) & ~3
        if name == b"TRAILER!!!":
            assert not any(data[pos:])
            return files
        assert name not in files and pos + size <= len(data)
        files[name] = hashlib.sha256(data[pos : pos + size]).digest()
        pos = (pos + size + 3) & ~3


def firmware(root):
    scripts = {}
    for path, digest in SCRIPTS:
        data = (root / path).read_bytes()
        assert hashlib.sha256(data).hexdigest() == digest, path
        scripts["/" + path] = data
    return scripts


def dispatch(h, rc):
    """Run the actual normal-boot queue construction and execute_one_command."""
    h.m.mem_write(0x20000, rc + b"\n\0")
    heap = iter(range(0x30000, 0x1000000, 0x400))

    def alloc(*_):
        return next(heap)

    def copy(dst, src, n):
        h.m.mem_write(dst, bytes(h.m.mem_read(src, n)))
        return dst

    def number(addr, _, base):
        return int(h.string(addr), base or 10)

    def compare(a, b, n):
        return int(h.string(a)[:n] != h.string(b)[:n])

    def read_rc(path, *_):
        assert h.string(path) == b"/init.rc"
        return 0x20000

    h.put(0xEDAC, 0x25020)  # stack guard
    h.put(0x25000, 0x25100)
    for char in range(128):
        if chr(char).isalnum():
            h.m.mem_write(0x25100 + 2 * char, b"\x08")  # glibc _ISalnum
    h.stubs.update(
        {
            0x5910: lambda *_: 0,  # initial properties
            0x5D8C: read_rc,
            0x5BF0: lambda *_: 0,  # uid/gid lookup
            0x8944: lambda *_: 0,  # logging
            0x2178: lambda *_: 0,  # vprintf
            0x20B8: lambda *_: 0x25000,
            0x1CB0: lambda *_: 0x25010,
            0x1FA4: alloc,
            0x1CC8: alloc,
            0x1CD4: copy,
            0x1F14: lambda a, *_: copy(alloc(), a, len(h.string(a)) + 1),
            0x1C98: lambda a, *_: len(h.string(a)),
            0x1E0C: lambda a, b, _: int(h.string(a) != h.string(b)),
            0x1E18: compare,
            0x1F68: compare,
            0x1D28: lambda *_: 0,
            0x1DDC: number,
            0x1E48: number,
        }
    )
    h.m.reg_write(h.arm.UC_ARM_REG_R5, 1)  # ordinary boot
    h.m.reg_write(h.arm.UC_ARM_REG_SP, 0x2300000)
    h.m.emu_start(0x3E13, 0x3F24, timeout=5_000_000, count=2_000_000)
    assert h.m.reg_read(h.arm.UC_ARM_REG_PC) == 0x3F24

    def nodes(head):
        p = h.word(head)
        seen = set()
        while p != head:
            assert p and p not in seen
            seen.add(p)
            yield p
            p = h.word(p)

    def string(slot):
        return bytes(h.m.mem_read(h.word(slot), 256)).split(b"\0", 1)[0].decode()

    services = {}
    for p in nodes(0xF530):
        services[string(p + 8)] = (
            string(p + 0xEC),
            string(p + 0xF0) if h.word(p + 0xF0) else "",
        )
    actions = []
    expected = []
    commands = []

    def capture(argc, argv, _):
        # Built-ins use argc zero, but still have a name in argv[0].
        assert argv == expected[len(commands)]
        commands.append(tuple(string(argv + 4 * i) for i in range(max(argc, 1))))

    for entry in nodes(0xF540):
        action = entry - 8
        actions.append((len(expected), string(action + 28)))
        for cmd in nodes(action + 32):
            expected.append(cmd + 16)
            h.stubs[h.word(cmd + 8) & ~1] = capture
    for _ in expected:
        h.call(0x3B55)
    assert len(commands) == len(expected) == 100
    assert h.word(0xF540) == 0xF540
    return services, dict(actions), commands


@dataclass
class StockRestore:
    """One pending trial on one simulated store. Keep across replayed boots."""

    saved: bytes
    read_pair: Callable[[], tuple[bytes | None, bytes | None]]
    write: Callable[[bytes], tuple[int, int] | None]
    pending: bool = True

    def once(self):
        if not self.pending or self.saved != b"3":
            return "blocked"
        # Consume before dispatch. An interruption must not authorize a retry.
        self.pending = False
        try:
            pair = self.read_pair()
        except TimeoutError:
            return "blocked"
        if pair != (b"0", b"0"):
            return "blocked"
        try:
            reply = self.write(self.saved)
        except TimeoutError:
            reply = None
        if reply is None:
            return "unconfirmed"
        return "acknowledged" if reply == (0, 0) else "rejected"


def timeline(
    root,
    scripts,
    plan,
    supervise=None,
    handler=None,
    *,
    restore=None,
    stale=False,
    missing=(),
):
    """Model init plus its script branches on a virtual millisecond clock.

    Only explicit waits, sleeps and the measured supervisor consume time.
    Service requests do not imply readiness. No path is used as a host command.
    """
    services, actions, commands = plan
    if restore is not None and supervise is None:
        raise ValueError("restoration requires supervised readback")
    events = []
    ready = {}
    if stale:
        ready.update({"/data/wifi/up": 0, "/data/wifi/copied.conf": 0})

    def event(t, name):
        events.append((t, name))

    def decision(t):
        event(t, "supervisor")
        status, duration = supervise()
        t += duration
        if status == 0 and restore is not None:
            restore.pending = False
        elif status == 10 and restore is not None:
            outcome = restore.once()
            event(t, f"restore {outcome}")
            if outcome in ("acknowledged", "unconfirmed"):
                # One new bounded check. Never feed a second 10 back into restore.
                status, duration = supervise()
                t += duration
                event(t, f"readback {status}")
        event(t, f"decision {status}")
        return t, status

    def request(t, path):
        # /bin points at /system/bin in the image, never at the host's /bin.
        path = (
            path.replace("/bin/", "/system/bin/", 1)
            if path.startswith("/bin/")
            else path
        )
        image = root / path.lstrip("/")
        if image.is_symlink() and image.readlink().is_absolute():
            image = root / str(image.readlink()).lstrip("/")
        label = Path(path).name
        if path in missing or not image.is_file():
            event(t, f"absent {label}")
            return
        event(t, label)
        if label == "MessageBoxHandler" and handler:
            handler()

    def start(t, name):
        binary, arg = services[name]
        if binary == "/bin/sh":
            script(t, arg)  # asynchronous branch, don't advance init's clock
        else:
            request(t, binary)

    def script(t, path):
        event(t, Path(path).name)
        if path == "/system/bin/check_bin.sh":
            # Assume existing settings and name. No copy operations.
            return t
        for line in scripts[path].decode().splitlines():
            words = shlex.split(line, comments=True)
            if not words:
                continue
            cmd, *args = words
            if cmd == "sleep":
                if path == "/system/bin/startup.sh" and args == ["2"] and supervise:
                    t, status = decision(t)
                    if status != 0:
                        event(t, "hold simulated launcher")
                        return t
                else:
                    t += int(args[0]) * 1000
            elif cmd == "start":
                start(t, args[0])
            elif cmd == "./check_bin.sh":
                script(t, "/system/bin/check_bin.sh")
            elif cmd == "echo" and args[-1].startswith("/data/wifi/"):
                event(t, args[-1])
                ready.setdefault(args[-1], t)
            elif cmd.startswith(("./", "/bin/")) or cmd == "firstboot":
                request(t, "/system/bin/" + Path(cmd).name)
            elif cmd in ("insmod", "mount"):
                event(t, f"{cmd} {args[-1]}")
            else:
                assert cmd in {"echo", "cd", "chmod", "chown", "mkdir", "export"}
        return t

    now = 0
    for index, (cmd, *args) in enumerate(commands):
        if index in actions:
            event(now, actions[index])
        if cmd == "start":
            start(now, args[0])
        elif cmd == "exec":
            if args[0] == "/bin/sh":
                now = script(now, args[1])
            elif args[0] == "/bin/sleep":
                now += int(args[1]) * 1000
            else:
                event(now, args[0])
        elif cmd in ("wait", "wait_for_coldboot_done"):
            target = args[0] if args else "coldboot"
            deadline = (now // 1000 + 5) * 1000
            available = deadline if target in missing else ready.get(target, now)
            if available >= deadline:
                now = deadline
                event(now, f"timeout {target}")
            else:
                now = max(now, available)
        # Other dispatched setup commands have no modeled duration or side effects.
    return sorted(events, key=lambda e: e[0])
