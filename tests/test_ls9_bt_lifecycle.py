"""Offline p3957 controller lifecycle. All I/O boundaries use synthetic data."""

import hashlib
import struct
from pathlib import Path

import pytest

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


@pytest.mark.parametrize(("code", "slot"), [(1, 0x10), (2, 0x18)])
@pytest.mark.parametrize("value", [b"3", b"0", None])
def test_local_bt_mode_getters(env_items, code, slot, value):
    """Run BnEnvItems::onTransact with fake parcels and a read-only store."""
    h = env_items
    service, table, name, request, response = range(0x10000, 0x15000, 0x1000)
    h.put(service, table)
    h.put(table + slot, 0x16001)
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
    else:
        assert result == 0 and reply == [(response, 0), (response, value)]


@pytest.mark.parametrize("status", [0, 1, -1])
def test_local_restore_dispatch_only(env_items, status):
    """Stop at a synthetic store. No Binder driver, device or flash access."""
    h = env_items
    service, table, value, request, response = range(0x10000, 0x15000, 0x1000)
    h.put(service, table)
    h.put(table + 0x1C, 0x16001)
    h.m.mem_write(value, b"3\0")
    calls = []

    def store(obj, key, data):
        calls.append((obj, key, h.string(data)))
        return status

    h.stubs.update(
        {
            0x43F4: lambda *_: 0x44,
            0x43D0: lambda *_: value,
            0x16000: store,
            0x440C: lambda dest, rc, _: calls.append((dest, rc)),
        }
    )
    result = h.call(0x4C3D, service, 4, request, response)
    assert calls == [(service, 0x44, b"3"), (response, status & 0xFFFFFFFF)]
    assert result == (0xFFFFFFFF if status < 0 else 0)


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
