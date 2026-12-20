"""Experimental integer execution of B100 V15. See docs/HARDWARE.md for assumptions."""

import math
import struct

ONE = 1 << 23
LIMIT = 16 * ONE
DB_STEP = 10 * math.log10(2)


def pcm(word):
    """ADAU1701 output clipper, signed 1.23."""
    return min(ONE - 1, max(-ONE, word))


def q(value):
    return round(value * ONE)


def f32(value):
    return struct.unpack("<f", struct.pack("<f", value))[0]


def level_word(db, scale=1.0):
    # V15 0x6248 and 0x660C use single precision followed by 0x471C.
    # Host pow approximates the MCU's powf. The final conversion truncates.
    amplitude = f32(10 ** f32(f32(db) / 20))
    return int(f32(amplitude * f32(scale)) * ONE)


class Arithmetic:
    """Signed 5.23 data RAM stores from a wide accumulator with 46 fractional bits."""

    def __init__(self, wrap=False, nearest=False):
        self.wrap = wrap
        self.bias = ONE // 2 if nearest else 0
        self.overflows = 0

    def store(self, acc):
        word = (acc + self.bias) >> 23
        if -LIMIT <= word < LIMIT:
            return word
        self.overflows += 1
        if self.wrap:
            return (word + LIMIT) % (2 * LIMIT) - LIMIT
        return -LIMIT if word < 0 else LIMIT - 1


class Section:
    """E201/F201 store pair. Keep the low product bits in feedback only."""

    def __init__(self, alu, stage):
        self.alu = alu
        self.stage = stage
        self.previous = None
        self.x1 = self.x2 = self.y1 = self.y2 = 0

    def step(self, x):
        if self.previous is not self.stage.coefficients:
            self.previous = self.stage.coefficients
            self.coeff = tuple(map(q, self.previous))
        b0, b1, b2, a1, a2 = self.coeff
        acc = b0 * x + b1 * self.x1 + b2 * self.x2
        acc += (a1 * self.y1 + a2 * self.y2) >> 23
        y = self.alu.store(acc)
        self.x2, self.x1 = self.x1, x
        self.y2, self.y1 = self.y1, acc if y == (acc + self.alu.bias) >> 23 else y * ONE
        return y


class Slew:
    """High word drives the difference, low word carries the remainder."""

    def __init__(self, initial, rate):
        self.acc = initial * ONE
        self.rate = rate

    def step(self, target):
        self.acc += (target - (self.acc >> 23)) * self.rate
        return self.acc >> 23


class Loudness:
    """Execute PC 362-430 on the actual words with inferred A/B accumulator rules."""

    def __init__(self, alu, words, p, initial, contour):
        self.alu = alu
        self.program = words[362:431]
        self.p = p
        self.contour = contour
        self.ram = [0] * 0xBF
        self.ram[0xB7] = math.isqrt(initial * ONE)
        self.control = Slew(initial, ONE >> 12)  # PC 353-361, inferred ROM 114
        self.weight = 0

    def step(self, x, target):
        d = self.ram
        d[0x8E] = x
        d[0xB9] = self.control.step(target)
        # Delay slots immediately below each previous frame's store.
        for i in (0xB6, 0xAC, 0xB0, 0xAE, 0xB2, 0xA8, 0xAA):
            d[i] = d[i + 1]
        a = b = latch = 0
        for addr, operand, op in self.program:
            if op == 1:
                continue
            if op == 0xC001:
                latch = d[addr]
                continue
            if op == 0xE201:
                d[addr] = self.alu.store(a)
                continue
            if op == 0xE401:
                d[addr] = self.alu.store(b)
                if addr == 0xA5:
                    self.weight = d[addr]
                continue
            if op == 0x2027:  # PC 372, conditional zero after 1 - g
                a = max(0, a)
                continue
            value = ONE if addr == 0x1FFE else d[addr]
            if operand == 0x7FF:
                factor = latch
            elif operand == 0x108:
                factor = ONE
            elif operand == 0x10D:
                factor = ONE >> 5
            elif 0x200 <= operand < 0x600:
                factor = self.p[operand - 0x200]
            else:
                raise ValueError(f"Unknown Loudness operand {operand:#x}")
            product = value * factor
            if op == 0x2001:
                a = product
            elif op == 0x2201:
                if self.contour or addr not in (0xB4, 0xB5):
                    a += product
            elif op == 0x2241:
                a -= product
            elif op == 0x4001:
                b = product
            elif op == 0x2449:
                a = b - product
            else:
                raise ValueError(f"Unknown Loudness operation {op:#x}")
        return d[0xBE]


def log_level(x):
    """Idealized log of x²/4, one octave of power per table interval."""
    power = x * x
    exponent = power.bit_length() - 1
    if exponent < 16:
        return 0
    if exponent >= 48:
        return ONE
    # log2(power) - 16 in Q18. Extract successive fractional bits by
    # squaring a normalized mantissa. The DSP log approximation is unknown.
    mantissa = power << (63 - exponent)
    level = exponent - 16
    for _ in range(18):
        mantissa = (mantissa * mantissa) >> 63
        bit = mantissa >> 64
        mantissa >>= bit
        level = (level << 1) | bit
    return level


class Peak:
    """PC 451-494 or 505-548. Envelope and counter remain integer words."""

    def __init__(self, alu, words, params, pc, strict=False):
        self.alu = alu
        base = words[pc + 34].operand - 0x200
        self.table = params[base : base + 33]
        self.timing = words[pc + 12 : pc + 26]
        self.params = params
        self.data = [0] * 256
        self.start = self.timing[2].data
        self.strict = strict
        self.level = self.remaining = 0
        self.gain = self.table[0]

    def step(self, x):
        # PC 463-476. Only operations ending in 9 set comparison flags.
        d, start = self.data, self.start
        d[start], d[start + 2], d[start + 7] = self.level, self.remaining, log_level(x)
        a = flag = 0
        for addr, operand, op in self.timing:
            if op == 0x2009:
                a = flag = d[addr]
            elif op == 0x2001:
                a = self.params[operand - 0x200] if addr == 0x1FFE else d[addr]
            elif op == 0xE201:
                d[addr] = a
            elif op == 0x2267:
                if flag <= 0:
                    a -= self.params[operand - 0x200]
            elif op == 0x2249:
                a -= d[addr]
                flag = a
            elif op == 0xE227:
                if flag < 0 or (flag == 0 and not self.strict):
                    d[addr] = a
            elif op == 0x2241:
                a -= 1  # D1FFF, inferred integer one
            elif op == 0xE226:
                if flag > 0:
                    d[addr] = a
            elif op != 1:
                raise ValueError(f"Unknown detector operation {op:#x}")
        self.level, self.remaining = d[start + 1], d[start + 3]
        i, fraction = divmod(self.level << 5, ONE)
        lo = self.table[i]
        hi = self.table[min(32, i + 1)]
        self.gain = self.alu.store(lo * ONE + (hi - lo) * fraction)
        return self.alu.store(x * self.gain)

    @property
    def db(self):
        return (32 * self.level / ONE - 30) * DB_STEP


class Path:
    def __init__(self, alu, path):
        self.alu = alu
        self.path = path
        self.filters = [Section(alu, stage) for stage in path.filters]
        self.allpass = Section(alu, path.allpass)
        self.mute = Slew(q(path.mute), q(path.mute_step))

    def step(self, sample, preamp, muted=False):
        if isinstance(sample, tuple):
            total = pcm(q(sample[0])) + pcm(q(sample[1]))
            x = self.alu.store(total * q(self.path.mix))
        else:
            x = pcm(q(sample))
        x = self.alu.store(x * preamp)
        for stage in self.filters:
            x = stage.step(x)
        if self.path.wireless:
            x = self.alu.store(x * self.mute.step(0 if muted else ONE))
        shifted = self.allpass.step(x)
        if not self.path.phase:
            return x
        if self.path.phase == 100 and not self.path.wireless:
            return self.alu.store(-x * ONE)
        return shifted


class Fixed:
    """Integer backend for the simulator. The parent owns control and phase updates."""

    def __init__(self, model, words, *, strict=False, wrap=False, nearest=False):
        self.model = model
        self.alu = alu = Arithmetic(wrap, nearest)
        self.p = p = list(map(q, model.p))
        self.configure()
        self.radio = Path(alu, model.wireless)
        self.line = Path(alu, model.aux)
        self.main = Slew(self.main_target, p[0x58])
        self.aux = Slew(self.aux_target, p[0x45])
        self.loud = Loudness(alu, words, p, self.control, model.loudness.contour)
        self.wide = Peak(alu, words, p, 451, strict)
        self.band = Peak(alu, words, p, 505, strict)
        self.resonator = Section(alu, model.band_filter)

    def configure(self):
        s = self.model.settings
        main, control, aux = self.model.levels_db
        self.main_target = level_word(main) if s.volume else 0
        self.control = level_word(control) if s.volume and s.loudness else 0
        self.aux_target = level_word(aux) if s.aux_volume else 0
        self.trim = level_word(s.gain_db, 0.17)
        self.p[0x54], self.p[0x55] = (0, ONE) if s.loudness else (ONE, 0)

    def step(self, wireless, aux):
        s, p, store = self.model.settings, self.p, self.alu.store
        phase = self.radio.step(wireless, q(self.model.preamp), s.muted)
        loud = self.loud.step(phase, self.control)
        main = self.main.step(self.main_target)
        radio = store(store(store(loud * p[0x56]) * main) * self.trim)
        line = store(self.line.step(aux, ONE) * self.aux.step(self.aux_target))
        mixer = store(line * p[0x5A] + radio * p[0x5B])
        wide = self.wide.step(mixer)
        band = self.resonator.step(wide)
        processed = self.band.step(band)
        out = store(wide * p[0xA7] + band * p[0xA8] + processed * p[0xA9])
        inverted = store(out * p[0xAA])
        return (
            radio / ONE,
            line / ONE,
            phase / ONE,
            loud / ONE,
            main / ONE,
            self.loud.ram[0xB9] / ONE,
            mixer / ONE,
            self.wide.db,
            self.wide.gain / ONE,
            wide / ONE,
            band / ONE,
            self.band.db,
            self.band.gain / ONE,
            out / ONE,
            inverted / ONE,
        )
