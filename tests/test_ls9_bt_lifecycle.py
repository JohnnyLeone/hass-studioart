"""Offline p3957 controller lifecycle. All I/O boundaries use synthetic data."""

import hashlib
import select
import shutil
import struct
import subprocess
import zlib
from pathlib import Path

import pytest
from ls9_boot_replay import StockRestore, dispatch, firmware, initrd_files, timeline

LIB = (
    Path(__file__).parents[1]
    / "fw/extractions/83_IMAGE_NETWORK.extracted/8402C0/squashfs-root/system/lib"
)


class Replay:
    """Map the two load segments of one pinned image and stub selected calls."""

    def __init__(self, name, sha, text_end, data_start, data_end):
        path = LIB / name
        if not path.is_file():
            pytest.skip("local LS9 firmware not extracted")
        uc = pytest.importorskip("unicorn")
        from unicorn import arm_const as arm

        data = path.read_bytes()
        assert hashlib.sha256(data).hexdigest() == sha
        self.arm = arm
        self.m = m = uc.Uc(uc.UC_ARCH_ARM, uc.UC_MODE_THUMB)
        m.mem_map(0, 0x2400000)
        m.mem_write(0, data[:text_end])
        m.mem_write(data_start, data[data_start - 0x1000 : data_end])
        self.stubs = {}
        self.redirects = {}

        def intercept(m, addr, size, ctx):
            if addr in self.redirects:
                m.reg_write(arm.UC_ARM_REG_PC, self.redirects[addr])
            elif addr in self.stubs:
                args = [m.reg_read(arm.UC_ARM_REG_R0 + i) for i in range(3)]
                result = self.stubs[addr](*args)
                m.reg_write(arm.UC_ARM_REG_R0, result or 0)
                m.reg_write(arm.UC_ARM_REG_PC, m.reg_read(arm.UC_ARM_REG_LR))

        m.hook_add(uc.UC_HOOK_CODE, intercept)

    def put(self, addr, value):
        self.m.mem_write(addr, struct.pack("<I", value))

    def word(self, addr):
        return struct.unpack("<I", self.m.mem_read(addr, 4))[0]

    def string(self, addr):
        return bytes(self.m.mem_read(addr, 80)).split(b"\0", 1)[0]

    def call(self, entry, *args, stop=0x2200000):
        arm, m = self.arm, self.m
        for i, arg in enumerate(args):
            m.reg_write(arm.UC_ARM_REG_R0 + i, arg)
        m.reg_write(arm.UC_ARM_REG_SP, 0x2300000)
        m.reg_write(arm.UC_ARM_REG_LR, 0x2200001)
        self.run(entry, stop)
        return m.reg_read(arm.UC_ARM_REG_R0)

    def run(self, entry, stop):
        self.m.emu_start(entry, stop, timeout=1_000_000, count=10000)
        assert self.m.reg_read(self.arm.UC_ARM_REG_PC) == stop


@pytest.fixture
def hal():
    return Replay(
        "hw/bluetooth.default.so",
        "9dc82582a5ecbe4bc91212037615438747eb27d291863cb0e71316bab4110106",
        0x1BBCA4,
        0x1BD508,
        0x1C35B0,
    )


def test_hal_requests_are_async(hal):
    h = hal
    h.put(0x1C02BC, 0x1C45B8)  # restricted mode
    h.put(0x1C02C0, 0x1C45B4)  # callbacks
    table = h.call(0x56A81)
    assert h.word(table) == 0x8C
    enable, disable, notify = (h.word(table + i) for i in (8, 12, 0x80))
    posts = []
    h.stubs[0x4C41C] = lambda *_: 0  # log
    h.redirects[0x4C4A0] = 0x89829  # stack_manager_get_interface
    h.stubs[0x132AE8] = lambda *args: posts.append(args)  # thread_post
    assert h.call(disable) == h.call(enable, 1) == 2
    h.put(0x1C45B4, 0x300000)
    h.put(0x1F3B94, 0x300100)
    h.call(notify, 1)
    assert posts == []
    assert h.call(disable) == 0
    assert h.call(enable, 1) == 0
    assert posts == [(0x300100, 0x89A69, 0), (0x300100, 0x89951, 0)]


@pytest.mark.parametrize("start_ok", [True, False])
def test_stack_shutdown_requests_config_save(hal, start_ok):
    """Run the actual module state transitions, including failed startup."""
    h = hal
    events = []
    config, state = 0x1BD700, 0x350000
    h.put(0x1F3B98, 1)  # initialized, stopped
    h.put(0x1F70E4, 0x360000)  # module registry
    h.put(state, 1)  # config initialized
    h.put(0x1C4A00, 0x320000)  # dummy config
    h.put(0x1C4A1C, 0x330000)  # dummy alarm

    def lookup(name, *_):
        module = h.string(name)
        events.append(module)
        if module == h.string(h.word(config)):
            return config
        assert module == b"controller_module"
        return 0x370000  # inert controller module

    h.redirects.update({0x4C6F8: 0x12EF61, 0x4C710: 0x12F075})  # start / shutdown
    h.stubs.update(
        {
            0x4C41C: lambda *_: 0,
            0x1319D0: lambda *_: 0x310000,  # future
            0x131A86: lambda *_: int(start_ok),
            0x160724: lambda *_: 0,
            0x4E534: lambda *_: events.append("enable"),
            0x4E54C: lambda *_: events.append("disable"),
            0x4C6BC: lookup,
            0x131DAA: lambda _, module, __: state if module == config else 0,
            0x4CB00: lambda *_: 0,
            0x1300A0: lambda *_: 0,  # cancel alarm
            0x4CAF4: lambda *_: 0,  # lock
            0x130EB8: lambda *_: 0x340000,  # clone
            0x5A2C8: lambda *_: 0,  # filter
            0x1311CC: lambda store, path, _: events.append((store, h.string(path))),
            0x130C5C: lambda *_: 0,  # free
            0x1603B4: lambda *_: 0,  # unlock
            0x131A40: lambda *_: 0,  # completed future
        }
    )
    h.call(0x89951, 0)
    if start_ok:
        assert h.word(state) == 2  # started
        h.call(0x89A69, 0)
    assert h.word(state) == 1
    assert events == [
        b"btif_config_module",
        "enable",
        "disable",
        b"btif_config_module",
        (0x340000, b"/data/misc/bluedroid/bt_config.conf"),
        b"controller_module",
    ]


@pytest.fixture
def app():
    return Replay(
        "libbluetooth.so",
        "dc711ebfa39885f199a684eae7ebdd2f0e4271e1bed9cb24e62e80d36e711747",
        0x20FD8,
        0x229D8,
        0x231EC,
    )


def bluetooth_reads(h, mode):
    """Replay instance() and initialize() up to the driver decision."""
    reads = []

    def get_item(key, dest, _):
        reads.append(key)
        value = {0x44: mode, 0x10: b"0", 0xB8: b"1"}[key]
        h.m.mem_write(dest, value + b"\0")
        return 0

    h.put(0x238E0, 0x300000)  # stack guard
    h.redirects[0xC3F4] = 0x110B5  # initialize
    h.redirects[0xC460] = 0x11809  # BtENVCheck
    h.stubs.update(
        {
            0xC3D0: lambda *_: 0x2000000,  # operator new
            0xC3E8: lambda ptr, *_: ptr,  # synthetic zeroed control object
            0xC490: get_item,
            0xC28C: lambda dest, val, n: h.m.mem_write(dest, bytes([val]) * n),
            0xC1D8: lambda *_: 0,  # log
            0xC46C: lambda *_: 0,  # fopen
            0x1199C: lambda *_: 0,  # format address
        }
    )
    h.call(0x10F75, stop=0x11368 if mode == b"0" else 0x11230)
    return reads


@pytest.mark.parametrize("mode", [b"0", b"3"])
def test_mode_reads_before_driver_selection(app, mode):
    expected = [0x44] if mode == b"0" else [0x44, 0x10, 0xB8, 0x44]
    assert bluetooth_reads(app, mode) == expected


def test_ble_peer_starts_before_mode_check(app):
    """instance() runs both constructors, which start the BLE peer thread."""
    h = app
    for slot, target in {
        0x238DC: 0x94F6F0,
        0x238FC: 0x22A6C,
        0x23900: 0x229F0,
        0x23904: 0x22B50,
        0x23908: 0x22B60,
        0x2395C: 0x230E4,
        0x23960: 0x2308C,
        0x23964: 0x2314C,
        0x23968: 0x230F4,
        0x2396C: 0x2307C,
        0x23970: 0x23024,
    }.items():
        h.put(slot, target)
    heap = iter(range(0x2000000, 0x2010000, 0x1000))
    threads = []
    h.redirects.update({0xC3E8: 0x10FB9, 0xC454: 0x17CDD})
    h.stubs.update(
        {
            0xC1D8: lambda *_: 0,
            0xC3D0: lambda *_: next(heap),
            0xC424: lambda *_: next(heap),
            0xC448: lambda ptr, *_: ptr,  # audio control
            0xCA3C: lambda obj, name, _: threads.append((obj, h.string(name))),
            **dict.fromkeys((0xC400, 0xC40C, 0xC418, 0xC430, 0xC43C), lambda *_: 0),
        }
    )
    h.call(0x10F75, stop=0xC3F4)  # initialize() reads the mode later
    assert [name for _, name in threads] == [b"BleSocket", b"BleControllerSocket"]
    assert h.word(threads[1][0]) == 0x23100  # vtable holding threadLoop 0x191e0


def test_adapter_state_callback_reinitializes_audio_profiles(app):
    h = app
    control, table, profile = 0x2000000, 0x2001000, 0x2002000
    h.put(0x94F6D8, control)
    h.put(control + 0xBC, table)
    h.put(control + 0x11F, 1)
    h.put(control + 0x6C, 0x2003000)  # GATT
    h.put(0x984360, 43)  # local BLE fd
    h.put(0x94F6F0, 0x2004000)  # local socket handler
    h.put(table + 0x54, 0x2100001)
    h.put(profile + 4, 0x2100101)
    profiles = []
    initialized = []

    def get_profile(name, *_):
        profiles.append(h.string(name))
        return profile

    h.stubs.update(
        {
            0xC1D8: lambda *_: 0,
            0xC628: lambda *_: 0,  # SetLocalDeviceName
            0x2100000: get_profile,
            0x2100100: lambda *_: initialized.append(profiles[-1]),
        }
    )
    # Resolve UpdateBtAdapterState through the image's PLT.
    h.redirects[0xC8BC] = 0x15BB1
    callback = h.word(0x24198 + 4)
    for state in (0, 1):
        h.call(callback, state)
        assert h.m.mem_read(control + 0x11F, 1) == bytes([state])
        assert h.word(control + 0x6C) == 0x2003000
        assert h.word(0x984360) == 43
        assert h.word(0x94F6F0) == 0x2004000
        assert (
            profiles
            == initialized
            == ([b"a2dp_sink", b"avrcp_ctrl", b"avrcp"] if state else [])
        )


def test_ble_local_worker_with_adapter_off(app):
    """Bound the real receive loop at its next read, including EOF."""
    h = app
    worker, control, buffer = 0x2000000, 0x2001000, 0x2002000
    h.put(worker + 0x70, control)
    h.put(0x94F6D8, control)
    h.put(0x23988, buffer)
    alloc = iter([0x2010000, 0x2011000])
    connects, reads, appended = [], [], []
    sizes = iter((0, -1, 2))

    def receive(fd, buf, size):
        assert (fd, buf, size) == (43, buffer, 0x40A)
        reads.append(fd)
        h.m.mem_write(buf, b"ok")
        return next(sizes)

    h.stubs.update(
        {
            0xC1D8: lambda *_: 0,
            0xCF1C: lambda *_: 43,  # socket
            0xCF28: lambda fd, path, _: connects.append((fd, h.string(path))),
            0xC3D0: lambda *_: next(alloc),
            0xD078: lambda *_: 0,  # thread setup
            0xD084: lambda *_: 0,  # pthread_create
            0xD090: lambda *_: 0,  # detach
            0xD09C: lambda *_: 0,  # thread destructor
            0xCFA0: receive,
            0x103E4: lambda dst, *_: h.put(dst, 0),  # dummy string
            0xD0C0: lambda dst, count, byte: appended.append(byte),
        }
    )
    h.redirects[0xD030] = 0xF439  # SetCharacteristicValue
    assert h.m.mem_read(0xF438, 2) == b"\x70\x47"  # bx lr
    assert h.call(0x191E1, worker) == 1
    assert h.word(0x984360) == 43
    assert h.word(control + 0x11F) == 0
    h.call(0x19305, worker, control, stop=0x19346)
    for _ in range(3):
        h.run(0x19347, 0x19352)
        h.run(0x19353, 0x19346)
    assert connects == [(43, b"/data/misc/bluedroid/.ble_sys_ctrl")]
    assert reads == [43, 43, 43]
    assert bytes(appended) == b"ok"


@pytest.mark.parametrize("busy", [False, True])
def test_vendor_reopen_and_bind_callback(busy):
    h = Replay(
        "libbt-vendor.so",
        "16335cdb24e09d92938bcf76e1caaa4f75d3821ed7585e65b38bfc5333e87588",
        0x27EC,
        0x3DD8,
        0x3008,
    )
    h.put(0x3F88, 0x300000)  # stack guard
    h.put(0x400C, 0x310000)  # callback table
    h.put(0x310004, 0x320001)
    h.put(0x4010, 0)  # hci0
    h.put(0x330000, 16)  # EBUSY
    operation = h.word(0x3DE4 + 8)
    channels = 0x340000
    sockets = iter(range(40, 44))
    binds, closed, results = [], [], []

    def socket(*args):
        assert args == (31, 3, 1)
        return next(sockets)

    def bind(fd, address, size):
        family, device, channel = struct.unpack("<HHH", h.m.mem_read(address, size))
        assert family == 31
        binds.append((fd, device, channel))
        return -1 if busy and channel == 1 and fd == 42 else 0

    def poll(fds, *_):
        h.m.mem_write(fds + 6, b"\x01\x00")
        return 1

    def read(fd, buf, size):
        reply = struct.pack("<HHHHBHH", 1, 65535, 7, 3, 0, 1, 0)  # hci0 present
        assert size >= len(reply)
        h.m.mem_write(buf, reply)
        return len(reply)

    h.stubs.update(
        {
            0x91C: lambda *_: 0,
            0x934: lambda *_: 0x330000,  # errno
            0x9AC: lambda *_: 0,  # strerror
            0x964: socket,
            0x970: bind,
            0x97C: lambda fd, buf, size: size,
            0x988: poll,
            0x994: read,
            0x9A0: lambda fd, *_: closed.append(fd),
            0x320000: lambda status, *_: results.append(status),
        }
    )
    for fd in (40, 42):
        assert h.call(operation, 3, channels) == 1
        assert struct.unpack("<4I", h.m.mem_read(channels, 16)) == (fd,) * 4
        assert h.call(operation, 1, 0) == 0
        assert h.call(operation, 4, 0) == h.call(operation, 4, 0) == 0
        assert h.word(0x4004) == 0xFFFFFFFF
    assert binds == [(41, 65535, 3), (40, 0, 1), (43, 65535, 3), (42, 0, 1)]
    assert results == [0, int(busy)]
    assert closed == [41, 40, 43, 42]


@pytest.fixture
def env_items():
    h = Replay(
        "libenvitems.so",
        "31d6f29eff9f58afbb79f601353cc3bd461b61df8170dd876b7d8939ab0d8273",
        0x77DC,
        0x8F2C,
        0x9004,
    )
    h.put(0x9DB0, 0x15000)
    return h


def get_mode(h, code, value):
    """Run BnEnvItems::onTransact with fake parcels and a read-only store."""
    service, table, name, request, response = range(0x10000, 0x15000, 0x1000)
    h.put(service, table)
    h.put(table + (0x10 if code == 1 else 0x18), 0x16001)
    h.m.mem_write(name, b"BT_CONTROLLER\0")
    calls, reply = [], []

    def getter(obj, key, out):
        calls.append((obj, key))
        if value is None:
            return -1
        h.m.mem_write(h.word(out), value + b"\0")
        return 0

    h.stubs.update(
        {
            0x43D0: lambda *_: name,  # readCString
            0x43F4: lambda *_: 0x44,  # readInt32
            0x16000: getter,
            0x4400: lambda *_: 0,  # log
            0x440C: lambda dest, status, _: reply.append((dest, status)),
            0x4430: lambda dest, string, _: reply.append((dest, h.string(string))),
        }
    )
    result = h.call(0x4C3D, service, code, request, response)
    assert calls == [(service, name if code == 1 else 0x44)]
    if value is None:
        assert result == 0xFFFFFFFF and not reply
        return None
    assert result == 0 and reply == [(response, 0), (response, value)]
    return reply[1][1]


@pytest.mark.parametrize("code", [1, 2])
@pytest.mark.parametrize("value", [b"3", b"0", None])
def test_local_bt_mode_getters(env_items, code, value):
    assert get_mode(env_items, code, value) == value


@pytest.mark.parametrize("failure", [None, "load", "parse", "register"])
def test_libre_env_readiness(failure):
    """Can the local service announce itself before its getters work?"""
    h = Replay(
        "../bin/LibreEnv",
        "acfdfadce8bcc8d0eae15e655b81f4e2826ecbe69622fc8dd8c9864de8da8642",
        0x7DE0,
        0x97C0,
        0xA804,
    )
    manager, table, obj, value, out = range(0x10000, 0x15000, 0x1000)
    h.put(manager, table)
    h.put(table + 0x18, 0x15001)
    h.put(obj + 4, table)
    h.put(0xDFC0, 0x44)  # expose the first 68 entries of the original name table
    h.put(0xABF4 + 0x44 * 0x34 + 12, value)
    h.m.mem_write(value, b"3\0")
    calls = []

    def register(service, name, binder):
        assert service == manager and h.word(binder) == obj + 4
        calls.append(h.string(h.word(name)))
        return -1 if failure == "register" else 0

    def copy(dst, src, _):
        h.m.mem_write(dst, h.string(src) + b"\0")
        return dst

    h.stubs.update(
        {
            0x2478: lambda *_: 0,  # signal
            0x2484: lambda *_: 0,  # logging
            0x3F78: lambda *_: -1 if failure == "load" else 0,
            0x4854: lambda *_: -1 if failure == "parse" else 0,
            0x2568: lambda *_: 0,  # free
            0x24CC: lambda dst, *_: h.put(dst, manager),
            0x24D8: lambda dst, name, _: h.put(dst, name),  # stand-in String16
            0x24E4: lambda *_: obj,
            0x49B0: lambda *_: obj,
            0x24F0: lambda *_: 0,
            0x15000: register,
            0x24A8: lambda *_: 0,
            0x24FC: lambda *_: 0,
            0x2490: lambda *_: 0,
            0x249C: lambda *_: calls.append("start pool"),
            0x24B4: lambda *_: 0,
            0x2538: lambda a, b, _: int(h.string(a) != h.string(b)),
            0x25F8: lambda *_: 0,  # lock
            0x2604: lambda *_: 0,  # unlock
            0x255C: copy,
        }
    )
    h.call(0x2B51, stop=0x24C0)  # stop at joinThreadPool
    assert calls == [b"libre.EnvItems", "start pool"]
    # Call the local implementations directly, even if publication failed.
    ready = failure not in ("load", "parse")
    assert h.word(0xABE4) == int(ready)
    name = h.word(0xA014 + 0x43 * 8 + 4)
    assert h.string(name) == b"BT_CONTROLLER"
    for entry, key in [(0x4A21, name), (0x4A4B, 0x44)]:
        h.put(out, out + 4)
        h.put(out + 4, 0)
        assert h.call(entry, obj, key, out) == (0 if ready else 0xFFFFFFFF)
        assert h.string(out + 4) == (b"3" if ready else b"")


def set_stock(h, saved, commit):
    """Stop at a synthetic store. No Binder driver, device or flash access."""
    service, table, value, request, response = range(0x10000, 0x15000, 0x1000)
    h.put(service, table)
    h.put(table + 0x1C, 0x16001)
    assert saved == b"3"
    h.m.mem_write(value, saved + b"\0")
    calls, reply = [], []

    def store(obj, key, data):
        assert (obj, key, h.string(data)) == (service, 0x44, saved)
        calls.append(key)
        return commit(key, h.string(data))

    h.stubs.update(
        {
            0x43F4: lambda *_: 0x44,
            0x43D0: lambda *_: value,
            0x16000: store,
            0x440C: lambda dest, rc, _: reply.append((dest, rc)),
        }
    )
    result = h.call(0x4C3D, service, 4, request, response)
    assert calls == [0x44] and len(reply) == 1 and reply[0][0] == response
    return result, reply[0][1]


@pytest.mark.parametrize("status", [0, 1, -1])
def test_local_restore_dispatch_only(env_items, status):
    result, reply = set_stock(env_items, b"3", lambda *_: status)
    assert reply == status & 0xFFFFFFFF
    assert result == (0xFFFFFFFF if status < 0 else 0)


def test_env_setter_hides_failed_flash_write():
    """LibreEnv updates its RAM copy first and ignores the flash result."""
    h = Replay(
        "../bin/LibreEnv",
        "acfdfadce8bcc8d0eae15e655b81f4e2826ecbe69622fc8dd8c9864de8da8642",
        0x7DE0,
        0x97C0,
        0x9804,
    )
    item, old, new, out = 0xABF4 + 0x44 * 0x34, 0x10000, 0x11000, 0x12000
    h.put(0xDFC0, 254)  # item count
    h.put(0xABE4, 1)  # ready
    h.put(0xABEC, 0x20000)  # base of the active sector
    h.put(0xAB98, 1)  # sector header present
    h.put(0xABA0, 0x1000)  # next free slot
    h.put(item, 0x20800)
    h.put(item + 0xC, old)
    h.m.mem_write(old, b"0\0")
    h.m.mem_write(new, b"3\0")
    h.put(out, out + 0x100)
    heap = iter(range(0x20000, 0x30000, 0x100))
    writes = []

    def copy(dst, src, _):
        h.m.mem_write(dst, h.string(src) + b"\0")
        return dst

    def flash(offset, data, size):
        writes.append((offset, bytes(h.m.mem_read(data, size))))
        return -1

    h.stubs.update(
        {
            0x2484: lambda *_: 0,  # log
            0x2538: lambda a, b, _: int(h.string(a) != h.string(b)),
            0x2544: lambda a, *_: len(h.string(a)),
            0x2550: lambda *_: next(heap),
            0x255C: copy,
            0x2568: lambda *_: 0,
            0x25F8: lambda *_: 0,
            0x2604: lambda *_: 0,
            0x2F28: flash,
        }
    )
    assert h.call(0x4A53, 0, 0x44, new) == 0
    assert writes == [(0x1000, b"\x44\xfe3\0"), (0x801, b"\xfc")]
    assert h.call(0x4A4B, 0, 0x44, out) == 0
    assert h.string(out + 0x100) == b"3"
    # The only positive result means the value was already set.
    assert h.call(0x4A53, 0, 0x44, new) == 1
    assert len(writes) == 2


@pytest.mark.parametrize("update", [False, True])
def test_firstboot_status_branch(update):
    """Regular startup versus the one-shot post-update path with synthetic I/O."""
    h = Replay(
        "../bin/firstboot",
        "665c17edef4360a9d7b374bd602ddb8b32e0441c1a3e9f5c1a1f5fc03c748e78",
        0x3E20,
        0x5D1C,
        0x5008,
    )
    buf, flag = 0x10000, 0x13000
    h.put(0x5EEC, flag)
    h.put(flag, 99)
    calls = []

    def read(fd, dst, size):
        assert (fd, dst, size) == (10, buf, 0xB10)
        h.put(dst + 0x18, 0x626F6F74 if update else 0)
        return size

    def open_status(label, *_):
        calls.append(h.string(label))
        return 10

    h.stubs.update(
        {
            0x19D4: open_status,
            0x115C: read,
            0x1144: lambda *_: 0,
            0x1048: lambda *_: 0,
            0x1168: lambda *_: calls.append("copy_firmware"),
            0x1770: lambda addr, *_: calls.append(("status", h.word(addr + 0x18))),
            0x1174: lambda *_: calls.append("thread"),
        }
    )
    assert h.call(0x1811, buf) == 0
    assert h.word(flag) == int(update)
    assert calls == [b"fw_stat"] + (
        ["copy_firmware", ("status", 0), "thread"] if update else []
    )


@pytest.fixture(scope="module")
def boot_checker(tmp_path_factory):
    compiler = shutil.which("cc")
    if not compiler:
        pytest.skip("no native C compiler")
    source = Path(__file__).with_name("ls9_bt_boot.c")
    binary = tmp_path_factory.mktemp("boot-check") / "check"
    subprocess.run(
        [compiler, "-std=c11", "-Wall", "-Wextra", source, "-o", binary], check=True
    )
    return binary


def supervise(binary, samples):
    run = subprocess.run(
        [binary, "--supervise"],
        env={"SIMULATED_READS": samples},
        capture_output=True,
        text=True,
        timeout=6,
    )
    return run.returncode, int(run.stdout.split("elapsed_ms=")[-1])


def supervise_store(binary, read):
    """Answer the child reader's requests from the emulated store as they arrive."""
    with subprocess.Popen(
        [binary, "--supervise"],
        env={"SIMULATED_READS": "@@"},
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,  # reader requests and supervisor report
        bufsize=0,
    ) as proc:
        codes = []
        while True:
            assert select.select([proc.stdout], [], [], 5)[0]
            line = proc.stdout.readline()
            if line.startswith(b"rehearsal "):
                break
            assert line.startswith(b"read ")
            codes.append(int(line.split()[1]))
            assert codes == [1, 2, 1, 2][: len(codes)]
            value = read(codes[-1])
            proc.stdin.write(value if value is not None else b"\0")
        status = proc.wait(timeout=5)
        if status in (0, 10):
            assert len(codes) == 4
        return status, int(line.split(b"elapsed_ms=")[-1])


def test_boot_check_readiness(boot_checker):
    """Run the reader with a synthetic service and clock, without firmware."""
    subprocess.run([boot_checker], check=True, timeout=5)

    # Real fork, monotonic clock and waitpid. Only Binder and the child's
    # secondary alarm are fake, so a stuck read requires the parent deadline.
    for samples, status in [
        ("--33", 0),
        ("00", 10),
        ("3-", 1),
        ("30", 1),
        ("?", 1),
        ("-----------", 1),
        ("!", 1),
        ("x", 1),
        ("~", 124),
    ]:
        code, elapsed = supervise(boot_checker, samples)
        assert code == status, samples
        if status == 124:
            assert elapsed >= 2500
        else:
            assert 2000 <= elapsed < 2500


@pytest.mark.parametrize(
    "code,report,expected",
    [
        (0, "stock", 0),
        (0, "stock probe_ms=1001 elapsed_ms=2000\nrehearsal check=disabled", 1),
        (0, "disabled", 1),
        (0, "", 1),  # ash can treat an empty executable as a successful script
        (1, "stock", 1),
        (10, "disabled", 10),
        (124, "timeout", 124),
        (42, "unknown", 1),
        (None, "", 1),
    ],
)
def test_bt_startup_rehearsal(tmp_path, code, report, expected):
    source = Path(__file__).parents[1] / "tools/ssclient/bt_startup_rehearsal.sh"
    script = shutil.copy(source, tmp_path)
    if code is not None:
        check = tmp_path / "check"
        body = (
            '#!/bin/sh\n[ "$1" = --supervise ] || exit 2\n'
            f'echo "rehearsal check={report} probe_ms=1001 elapsed_ms=2000"\n'
            f"exit {code}\n"
        )
        check.write_text(body if report else "")
        check.chmod(0o700)
    sleep = tmp_path / "sleep"
    sleep.write_text('#!/bin/sh\necho "sleep $1"\n')
    sleep.chmod(0o700)
    run = subprocess.run(
        ["/bin/sh", script],
        env={"PATH": str(tmp_path)},
        capture_output=True,
        text=True,
        timeout=5,
    )
    assert run.returncode == expected
    assert ("stock verified" in run.stdout) == (expected == 0)
    lines = run.stdout.splitlines()
    assert "LibreEnv" in lines[0] and lines[1] == "sleep 3"
    assert "luci_service" in lines[2]
    if report:
        assert f"check={report}" in run.stdout


def test_stock_boot_watchdog_inputs():
    """Check the shipped files without running scripts or opening a watchdog."""
    root = LIB.parents[1]
    if not (root / "init.rc").is_file():
        pytest.skip("local LS9 firmware not extracted")

    scripts = firmware(root)

    def directives(path):
        data = scripts[path]
        return [line.split("#")[0].strip() for line in data.decode().splitlines()]

    init = directives("/init.rc")
    i = init.index("service watchdog /bin/watchdog -F")
    assert init[i + 1 : i + 5] == [
        "socket watchdog stream 0660 root watchdog",
        "class service",
        "oneshot",
        "disabled",
    ]
    assert "start watchdog" not in init
    boot = [line for line in init[init.index("on boot") + 1 :] if line]
    i = boot.index("wait /data/wifi/up")
    assert boot[i + 1] == "start debuggerd"
    assert i < boot.index("start startup_ls6") < boot.index("start boot_complete")
    modules = directives("/system/bin/init_modules.sh")
    assert modules.count("sleep 1") == 5
    assert 'echo "TEST" >> /data/wifi/up' in modules
    complete = directives("/sbin/boot_complete.sh")
    assert [line for line in complete if line] == [
        "sleep 2",
        'echo "bootupdone" > /data/wifi/bootup_complete',
    ]
    assert "service startup_ls6 /bin/sh /system/bin/startup.sh" in init
    startup = directives("/system/bin/startup.sh")
    assert not any("watchdog" in line for line in startup)
    active = [line for line in startup if line]
    i = active.index("./LibreEnv &")
    assert active[i : i + 9] == [
        "./LibreEnv &",
        "./wifiloader &",
        "sleep 3",
        "./yani_service &",
        "./luci_service &",
        "sleep 2",
        "./mediaserver &",
        "./LSDeviceService &",
        "./MessageBoxHandler &",
    ]
    assert active.index("./servicemanager &") < i
    assert active.count("./MessageBoxHandler &") == 1
    template = directives("/etc/watchdog.conf.in")
    settings = dict(
        tuple(part.strip() for part in line.split("=", 1))
        for line in template
        if "=" in line
    )
    assert settings["test-binary"] == "/bin/health_check"
    assert settings["watchdog-device"] == "/dev/watchdog"
    assert "repair-binary" not in settings
    assert not (root / "system/bin/health_check").exists()


@pytest.fixture
def boot_init():
    return Replay(
        "../../init",
        "1294c18e5eebe463a00230b07be2d8bcc09e8e9f98c85f25c2142844d6173436",
        0xCCD4,
        0xE670,
        0xE54C,
    )


def test_saved_ls9_boot_targets():
    fw = Path(__file__).parents[1] / "fw"
    if not (LIB.parents[1] / "init").is_file():
        pytest.skip("local LS9 firmware not extracted")
    archives = []
    for path, offset in (
        ("a100-mtd-20261219/mtd7_bootimgs.bin", 0x4E0000),
        ("a100-recovery-20261231/mtd8_bootimgs_B.bin", 0x4E0000),
        ("83_IMAGE_NETWORK", 0x4E00C0),
    ):
        if not (fw / path).is_file():
            pytest.skip("local LS9 boot headers unavailable")
        with (fw / path).open("rb") as stream:
            header = stream.read(4096)
            archives.append(initrd_files(stream, offset))
        assert (
            b"root=/dev/mtdblock9 rootfstype=squashfs rw "
            b"root_part_name=rootfs init=/sbin/init " in header
        )
    assert archives[0] == archives[1] == archives[2]
    assert len(archives[0]) == 53 and b"init.sh" in archives[0]
    assert not {b"init", b"./init", b"linuxrc", b"sbin/init"}.intersection(archives[0])
    assert (LIB.parents[1] / "sbin/init").readlink() == Path("../init")


def test_ls9_stock_image_coverage():
    """Compare complete private backups with only the declared p3957 regions."""
    fw = Path(__file__).parents[1] / "fw"
    first = fw / "a100-mtd-20261219"
    second = fw / "a100-recovery-20261231"
    update = fw / "83_IMAGE_NETWORK"
    if not all(
        p.is_file() for p in (update, first / "SHA256SUMS", second / "SHA256SUMS")
    ):
        pytest.skip("local LS9 update or backups unavailable")

    def saved(folder, name):
        manifest = (folder / "SHA256SUMS").read_text().splitlines()
        hashes = {path: digest for digest, path in (line.split() for line in manifest)}
        data = (folder / name).read_bytes()
        assert hashlib.sha256(data).hexdigest() == hashes[name]
        return data

    layout = saved(second, "proc_mtd.txt")
    assert layout.splitlines()[8:11] == [
        b'mtd7: 00a00000 00020000 "bootimgs"',
        b'mtd8: 00a00000 00020000 "bootimgs_B"',
        b'mtd9: 02800000 00020000 "rootfs"',
    ]
    slot_a = saved(first, "mtd7_bootimgs.bin")
    slot_b = saved(second, "mtd8_bootimgs_B.bin")
    assert len(slot_a) == len(slot_b) == 10 * 1024**2 and slot_a != slot_b
    root = saved(second, "mtd9_rootfs.bin")
    assert len(root) == 40 * 1024**2 and root.startswith(b"hsqs")
    with update.open("rb") as stream:
        header = stream.read(192)
        assert header[:4] == bytes.fromhex("f1a3add2") and header[28] == 2
        assert struct.unpack_from("<I", header, 8)[0] == 3957
        for offset, label, start, backup in [
            (64, b"bootimgs", 129, slot_a),
            (128, b"rootfs", 289, root),
        ]:
            assert header[offset : offset + 16].rstrip(b"\0") == label
            size, crc = struct.unpack_from("<I4xI", header, offset + 16)
            block, count = struct.unpack_from("<H2xH", header, offset + 40)
            assert block == start and count * 0x20000 == len(backup)
            assert 0 < size <= len(backup)
            payload = stream.read(size)
            assert zlib.crc32(payload) == crc and payload == backup[:size]
            if label == b"bootimgs":
                assert size == 0x840200 and payload != slot_b[:size]
                tail = backup[size:]
                assert len(tail) - tail.count(b"\xff") == 1532
            else:
                assert size == 0x17F3000
                assert backup.count(b"\xff", size) == len(backup) - size


@pytest.fixture
def boot_plan(boot_init):
    scripts = firmware(LIB.parents[1])
    plan = dispatch(boot_init, scripts["/init.rc"])
    services, actions, _ = plan
    assert len(services) == 41
    assert list(actions.values()) == [
        "early-init",
        "wait_for_coldboot_done",
        "keychord_init",
        "console_init",
        "init",
        "fs",
        "post-fs",
        "property_service_init",
        "signal_init",
        "check_startup",
        "boot",
        "queue_property_triggers",
    ]
    return LIB.parents[1], scripts, plan


def test_ls9_boot_timeline(boot_plan):
    stock = timeline(*boot_plan)
    for ms, name in stock:
        print(f"{ms:5} ms  {name}")
    times = {name: ms for ms, name in stock}
    assert times["firstboot"] < times["init_modules.sh"] < times["run_amp.sh"]
    assert times["servicemanager"] == 15000
    assert times["LibreEnv"] == 16000
    assert times["/data/wifi/bootup_complete"] == 17000
    assert times["luci_service"] == 19000
    assert times["MessageBoxHandler"] == 21000
    assert times["airplay_v2"] == 24000
    assert "watchdog" not in times
    assert "absent alexaVoice" in times
    assert "absent libreraat_app" in times
    assert "absent aplay" in times
    for stale, missing, expected in [
        (True, (), 16000),
        (False, ("/dev/crypto-cast",), 26000),
        (True, ("coldboot", "/dev/crypto-cast"), 26000),
    ]:
        trace = timeline(*boot_plan, stale=stale, missing=missing)
        assert (expected, "MessageBoxHandler") in trace


def replay_handler(app, mode, calls):
    # Enter the shared setup block and stop at BtSystemControl::instance.
    h = Replay(
        "../bin/MessageBoxHandler",
        "43cd88a2889588e94443bf6387207fcdb90511f7e1f6ae5ac11e9cd75fec93e5",
        0x23A68,
        0x25328,
        0x26004,
    )
    h.m.reg_write(h.arm.UC_ARM_REG_R11, 0x300000)
    h.stubs[0xD6CC] = lambda *_: calls.append("listener setup")
    h.call(0x10FB7, stop=0x9508)
    calls.extend(bluetooth_reads(app, mode))


@pytest.mark.parametrize(
    "samples,expected",
    [
        ("33", 0),
        ("--33", 0),
        ("00", 10),
        ("30", 1),
        ("-----------", 1),
        ("!", 1),
        ("~", 124),
    ],
)
def test_ls9_boot_supervised(boot_plan, boot_checker, app, samples, expected):
    calls = []

    def gate():
        status, duration = supervise(boot_checker, samples)
        calls.append(status)
        return status, duration

    def handler():
        assert calls == [0]
        replay_handler(app, samples[-1:].encode(), calls)

    # Also exercise a fast boot with both persistent markers already present.
    stale = samples == "--33"
    trace = timeline(*boot_plan, gate, handler, stale=stale)
    events = [name for _, name in trace]
    times = {name: ms for ms, name in trace}
    decision = f"decision {expected}"
    assert events.count("supervisor") == events.count(decision) == 1
    assert (
        events.index("luci_service")
        < events.index("supervisor")
        < events.index(decision)
    )
    assert events.index("/data/wifi/bootup_complete") < events.index(decision)
    assert times["supervisor"] == times["LibreEnv"] + 3000
    print(
        f"reads={samples} {decision} at {times[decision]} ms, "
        f"handler={times.get('MessageBoxHandler', 'held')}"
    )
    if expected:
        assert calls == [expected]
        assert "hold simulated launcher" in events
        assert "MessageBoxHandler" not in events
        assert "airplay_v2" not in events
    else:
        assert calls == [0, "listener setup", 0x44, 0x10, 0xB8, 0x44]
        assert events.count("MessageBoxHandler") == 1
        assert (
            events.index(decision)
            < events.index("mediaserver")
            < events.index("MessageBoxHandler")
        )
        assert events.index("MessageBoxHandler") < events.index("airplay_v2")
        earliest = 16000 if stale else 21000
        assert earliest <= times["MessageBoxHandler"] < earliest + 500


@pytest.mark.parametrize(
    "saved,pair",
    [
        (b"0", (b"0", b"0")),
        (b"", (b"0", b"0")),
        (b"3", (None, None)),
        (b"3", (b"3", b"3")),
        (b"3", (b"0", b"3")),
        (b"3", None),
    ],
)
def test_restore_requires_known_stock_and_current_disabled_pair(saved, pair):
    def read_pair():
        if pair is None:
            raise TimeoutError
        return pair

    trial = StockRestore(saved, read_pair, lambda _: pytest.fail("unexpected write"))
    assert trial.once() == "blocked"


def test_interrupted_restore_does_not_repeat():
    writes = []

    def interrupt(value):
        writes.append(value)
        raise InterruptedError

    trial = StockRestore(b"3", lambda: (b"0", b"0"), interrupt)
    with pytest.raises(InterruptedError):
        trial.once()
    assert trial.once() == "blocked"
    assert writes == [b"3"]


@pytest.mark.parametrize(
    "reply,apply,expected",
    [
        ((0, 0), True, True),
        (None, True, True),
        ((0, 0), False, False),
        ((0, 1), True, False),
        ((1, 0), True, False),
    ],
)
def test_restore_policy_without_firmware(tmp_path, reply, apply, expected):
    """Run the same decision in CI without a speaker or private firmware."""
    path = "/system/bin/startup.sh"
    plan = ({"startup_ls6": ("/bin/sh", path)}, {}, [("start", "startup_ls6")])
    scripts = {path: b"sleep 2\n./MessageBoxHandler &\n"}
    handler = tmp_path / "system/bin/MessageBoxHandler"
    handler.parent.mkdir(parents=True)
    handler.touch()  # request marker only
    mode = b"0"
    writes = []

    def gate():
        return (0 if mode == b"3" else 10), 2000

    def write(value):
        nonlocal mode
        writes.append(value)
        if apply:
            mode = value
        return reply

    trial = StockRestore(b"3", lambda: (mode, mode), write)
    trace = timeline(tmp_path, scripts, plan, gate, restore=trial)
    assert writes == [b"3"]
    launches = [ms for ms, name in trace if name == "MessageBoxHandler"]
    assert launches == ([4000] if expected else [])
    assert trial.once() == "blocked"


@pytest.mark.parametrize("status", [0, 1, 124])
def test_ls9_boot_no_restore_without_disabled_mode(boot_plan, status):
    def unexpected(*_):
        pytest.fail("unexpected settings access")

    trial = StockRestore(b"3", unexpected, unexpected)
    trace = timeline(*boot_plan, lambda: (status, 2000), restore=trial)
    assert any(name == "MessageBoxHandler" for _, name in trace) == (status == 0)
    if status == 0:
        assert trial.once() == "blocked"
    with pytest.raises(ValueError, match="supervised"):
        timeline(*boot_plan, restore=trial)


@pytest.mark.parametrize(
    "fault,outcome,final,no_luci",
    [
        ("none", "acknowledged", 0, False),
        ("lost reply", "unconfirmed", 0, False),
        ("lost request", "unconfirmed", 10, False),
        ("ignored", "acknowledged", 10, False),
        ("changed", "acknowledged", 1, False),
        ("readback mismatch", "acknowledged", 1, False),
        ("readback timeout", "acknowledged", 124, False),
        ("store error", "rejected", 10, False),
        ("none", "acknowledged", 0, True),
        ("lost reply", "unconfirmed", 0, True),
        ("ignored", "acknowledged", 10, True),
    ],
)
def test_ls9_boot_restore(
    boot_plan, boot_checker, env_items, app, fault, outcome, final, no_luci
):
    """Run both checks, the firmware setter and the handler on one simulated NV item."""
    items = {0x44: b"3", 0x10: b"0", 0xB8: b"1"}
    original = items.copy()
    writes, reads, calls = [], [], []

    def read(code):
        if fault == "changed" and writes and len(reads) == 8:
            items[0x44] = b"0"  # between the two readback rounds
        current = items[0x44]
        if fault == "readback mismatch" and writes and code == 2:
            current = b"0"
        value = get_mode(env_items, code, current)
        reads.append((code, value))
        return value

    def commit(key, value):
        writes.append((key, value))
        if fault == "store error":
            return 1  # dispatch succeeds; p3957 uses 1 for an unchanged value
        if fault != "ignored":
            items[key] = value
        return 0

    def write(value):
        if fault == "lost request":
            raise TimeoutError
        reply = set_stock(env_items, value, commit)
        return None if fault == "lost reply" else reply

    def gate():
        if fault == "readback timeout" and writes:
            result = supervise(boot_checker, "~")
        else:
            result = supervise_store(boot_checker, read)
        calls.append(result[0])
        return result

    def handler():
        assert calls == [10, 0]
        assert items == original
        replay_handler(app, items[0x44], calls)

    trial = StockRestore(items[0x44], lambda: (read(1), read(2)), write)
    items[0x44] = b"0"
    # A missing asynchronous LUCI binary must not prevent a local decision.
    missing = ("/system/bin/luci_service",) if no_luci else ()
    trace = timeline(*boot_plan, gate, handler, restore=trial, missing=missing)
    events = [name for _, name in trace]
    assert "sshd" not in events
    assert ("absent luci_service" in events) == no_luci
    assert ("luci_service" in events) != no_luci
    assert not trial.pending
    assert writes == ([] if fault == "lost request" else [(0x44, b"3")])
    assert reads[:6] == [(1, b"0"), (2, b"0")] * 3
    assert events.count(f"restore {outcome}") == 1
    assert events.count(f"decision {final}") == 1
    times = {name: ms for ms, name in trace}
    print(
        f"{fault} {outcome} {final=} handler={times.get('MessageBoxHandler', 'held')}"
    )
    if final:
        assert "hold simulated launcher" in events
        assert "MessageBoxHandler" not in events and "listener setup" not in calls
        assert trial.once() == "blocked"
        return

    assert reads[6:] == [(1, b"3"), (2, b"3")] * 2
    assert calls == [10, 0, "listener setup", 0x44, 0x10, 0xB8, 0x44]
    assert events.index("readback 0") < events.index("mediaserver")
    stock = timeline(*boot_plan)
    start = next(i for i, (_, name) in enumerate(stock) if name == "mediaserver")
    tail = stock[start:]
    resumed = trace[events.index("mediaserver") :]
    # Every remaining launch request must keep its stock order and spacing.
    delay = resumed[0][0] - tail[0][0]
    assert 2000 <= delay < 3000
    assert resumed == [(t + delay, name) for t, name in tail]

    # Replay the launch plan with the simulated setting retained or reverted.
    if fault == "lost reply":
        items[0x44] = b"0"
    again = timeline(*boot_plan, gate, restore=trial, stale=True, missing=missing)
    launched = [name for _, name in again]
    assert launched.count("MessageBoxHandler") == (fault == "none")
    assert launched.count("airplay_v2") == (fault == "none")
    assert writes == [(0x44, b"3")]


@pytest.mark.parametrize("prop_fd,signal_fd", [(3, 4), (-1, 4), (3, -1)])
def test_init_check_startup(boot_init, prop_fd, signal_fd):
    """An init failure precedes the boot trigger and any userspace guard."""
    h = boot_init
    removed = []
    h.stubs.update(
        {
            0x5A88: lambda *_: prop_fd,
            0x6F04: lambda *_: signal_fd,
            0x1E6C: lambda path, *_: removed.append(h.string(path)),
            0x8944: lambda *_: 0,
        }
    )
    if min(prop_fd, signal_fd) < 0:
        assert h.call(0x42F5, stop=0x1F80) == 1  # stop at exit(1)
        assert not removed
    else:
        assert h.call(0x42F5) == 0
        assert removed == [b"/dev/.booting"]


def init_exec_args(h, command, args):
    """Intercept child setup and stop at execve without executing the target."""
    for stub in (
        0x1D64,
        0x1D40,
        0x1EFC,
        0x86B4,
        0x3190,
        0x1C98,
        0x1CC8,
        0x1EB4,
        0x1ECC,
        0x3944,
        0x4344,
        0x1EC0,
    ):
        h.stubs[stub] = lambda *_: 0
    h.call(command, 2, args, stop=0x1D7C)
    argv = h.m.reg_read(h.arm.UC_ARM_REG_R1)
    assert h.word(argv) == h.m.reg_read(h.arm.UC_ARM_REG_R0)
    assert h.word(argv + 8) == 0
    return h.word(argv), h.word(argv + 4)


@pytest.mark.parametrize("status", [None, 0, 10 << 8, 127 << 8, 9])
def test_init_startup_lifecycle(boot_init, boot_plan, status):
    """Check the parsed p3957 launch target or reap a simulated shell exit."""
    h = boot_init
    _, _, (services, _, commands) = boot_plan
    assert commands.count(("start", "startup_ls6")) == 1
    assert ("start", "sshd") not in commands
    assert services["startup_ls6"] == ("/bin/sh", "/system/bin/startup.sh")

    states, signals = [], []
    children = iter([101, 0])

    def waitpid(pid, dest, flags):
        assert (pid, flags) == (0xFFFFFFFF, 1)
        h.put(dest, status)
        return next(children)

    # Restore the real 'start' built-in intercepted by dispatch().
    start = h.word(0xF480)
    del h.stubs[start & ~1]
    h.stubs.update(
        {
            0x1E90: lambda _, path, buf: 0 if h.string(path) == b"/bin/sh" else -1,
            0x1D04: lambda *_: 0 if status is None else 101,  # fork
            0x5F8C: lambda *_: 23,  # clock
            0x59F0: lambda *_: 0,  # omit initial property publication
            0x3140: lambda name, state, _: states.append(
                (h.string(name), h.string(state))
            ),
            0x201C: lambda *_: 1,  # signal notification
            0x1D10: waitpid,
            0x1F38: lambda group, sig, _: signals.append((group, sig)),
            0x6F10: lambda *_: 0,  # omit diagnostic path formatting
        }
    )
    args = 0x1800000
    h.put(args + 4, args + 8)
    h.m.mem_write(args + 8, b"startup_ls6\0")
    if status is None:
        binary, script = init_exec_args(h, start, args)
        assert (h.string(binary), h.string(script)) == (
            b"/bin/sh",
            b"/system/bin/startup.sh",
        )
        return
    h.call(start, 2, args)
    svc = h.call(0x7F51, 101)  # real service lookup by pid
    assert svc and h.word(svc + 0x10) == 0x86  # running | oneshot, high bit retained
    h.call(0x6AF9)  # child-exit handler
    assert not signals
    assert h.word(svc + 0x14) == 0
    assert h.word(svc + 0x10) == 0x83  # disabled | oneshot, no restart
    assert states == [(b"startup_ls6", b"stopped")]


@pytest.mark.parametrize(
    "command,result,elapsed_ms,status",
    [
        ("wait", 0, 0, 0),
        ("wait", 1234, 1240, 0),
        ("wait", 5000, 4010, -1),
        ("exec", 0, 0, 0),
        ("exec", 1 << 8, 0, 1),
        ("exec", 10 << 8, 0, 10),
        ("exec", 14, 0, 14),  # SIGALRM
    ],
)
def test_init_command_then_start(boot_init, command, result, elapsed_ms, status):
    """Replay two boot commands in init with fake time and no real services."""
    h = boot_init
    action, first, start, path, service = range(0x20000, 0x25000, 0x1000)
    h.put(action + 32, first)  # command list head and tail
    h.put(action + 36, start)
    h.put(first, start)
    h.put(start, action + 32)
    handler = 0xF4C8 if command == "wait" else 0xF33C
    for cmd, slot, arg in [(first, handler, path), (start, 0xF480, service)]:
        h.put(cmd + 8, h.word(slot))
        h.put(cmd + 12, 2)
        h.put(cmd + 16, h.word(slot - 4))
        h.put(cmd + 20, arg)
    target = b"/data/wifi/up" if command == "wait" else b"/synthetic/check"
    h.m.mem_write(path, target + b"\0")
    h.m.mem_write(service, b"debuggerd\0")
    elapsed = 0
    calls = []

    def clock(kind, buf, _):
        assert kind == 1
        seconds, ms = divmod(990 + elapsed, 1000)
        h.put(buf, seconds)
        h.put(buf + 4, ms * 1_000_000)

    def stat(_, name, buf):
        assert name == path
        return 0 if elapsed >= result else -1

    def sleep(us, *_):
        nonlocal elapsed
        assert us == 10000
        elapsed += us // 1000

    def waitpid(pid, buf, options):
        assert (pid, options) == (123, 0)
        h.put(buf, result)
        calls.append("waitpid")
        return pid

    def log(_, fmt, label):
        if label == h.word(first + 16):
            calls.append((h.string(label), h.m.reg_read(h.arm.UC_ARM_REG_R3)))

    h.stubs.update(
        {
            0x823C: lambda *_: action,  # dequeue a synthetic boot action
            0x8944: log,
            0x1CC8: lambda *_: 0x25000,  # malloc
            0x1CD4: lambda dst, src, n: h.m.mem_write(dst, bytes(h.m.mem_read(src, n))),
            0x1CE0: lambda *_: 0,  # signal set
            0x1CEC: lambda *_: 0,
            0x1CF8: lambda *_: 0,
            0x1D04: lambda *_: 123,  # fork (parent only)
            0x1D10: waitpid,
            0x1D28: lambda *_: 0,  # free
            0x2100: clock,
            0x1E90: stat,
            0x2004: sleep,
            0x2E8A: lambda argc, args, _: calls.append(h.string(h.word(args + 4))),
        }
    )
    h.call(0x3B55)  # execute_one_command
    assert elapsed == elapsed_ms
    expected = ["waitpid"] if command == "exec" else []
    assert calls == [*expected, (command.encode(), status & 0xFFFFFFFF)]
    h.call(0x3B55)
    assert calls[-1] == b"debuggerd"


@pytest.mark.parametrize(
    "case", ["disabled", "explicit", "absent", "missing", "fork_error", "child"]
)
def test_init_oneshot_start(boot_init, case):
    """Use actual init dispatch with a synthetic service and stubbed OS calls."""
    h = boot_init
    head = 0xF530
    svc, name, group, binary, args, option = range(0x20000, 0x26000, 0x1000)
    h.put(0xEDAC, 0x26000)
    h.put(0xEDB0, 0x27000)
    h.put(head, head if case == "absent" else svc)
    h.put(svc, head)
    h.put(svc + 8, name)
    h.put(svc + 12, group)
    h.put(svc + 16, 3)  # disabled | oneshot
    h.put(svc + 0xEC, binary)
    h.put(svc + 0xF0, option)
    h.m.mem_write(name, b"bt_check\0")
    h.m.mem_write(group, b"service\0")
    h.m.mem_write(binary, b"/system/bin/bt_env_check\0")
    h.m.mem_write(option, b"--boot-check\0")
    h.put(args + 4, group if case == "disabled" else name)
    calls = []

    def stat(_, path, buf):
        calls.append(h.string(path))
        return -1 if case == "missing" else 0

    def fork(*_):
        calls.append("fork")
        return {"fork_error": -1, "child": 0}.get(case, 101)

    h.stubs.update(
        {
            0x1E0C: lambda a, b, _: int(h.string(a) != h.string(b)),
            0x8944: lambda *_: 0,  # log
            0x1E90: stat,
            0x1D04: fork,
            0x5F8C: lambda *_: 23,  # clock
            0x59F0: lambda *_: 0,  # property service unavailable
        }
    )
    command = h.word(0xF2E8 if case == "disabled" else 0xF480)
    if case == "child":
        assert init_exec_args(h, command, args) == (binary, option)
        return
    h.call(command, 2, args)
    if case in ("disabled", "absent"):
        assert not calls
    elif case == "missing":
        assert calls == [h.string(binary)]
    else:
        assert calls == [h.string(binary), "fork"]
        if case == "explicit":
            h.call(command, 2, args)
            assert calls.count("fork") == 1
    assert h.word(svc + 0x14) == (101 if case == "explicit" else 0)
