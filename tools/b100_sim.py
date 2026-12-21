"""Offline 48 kHz B100 V15 signal model. No device I/O or audio playback."""

import argparse
import csv
import json
import math
import struct
import wave
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, fields, replace
from itertools import chain, repeat, zip_longest
from pathlib import Path
from typing import NamedTuple

if __package__:
    from . import b100_dsp as dsp
    from . import b100_fixed as fx
else:
    import b100_dsp as dsp
    import b100_fixed as fx

FS = dsp.FS
IMAGE = Path(__file__).resolve().parents[1] / "fw/b100/B100_V15_firmware.bin"


@dataclass(frozen=True)
class Settings:
    master: str = "A100"
    cross: int = 14
    phase: int = 0
    volume: int = 60
    gain_db: int = 0
    loudness: bool = False
    muted: bool = False
    aux_cross: int = 70
    aux_phase: int = 0
    aux_volume: int = 50

    def __post_init__(self):
        if self.master not in ("A100", "S100"):
            raise ValueError("master must be A100 or S100")
        for key in ("loudness", "muted"):
            if type(getattr(self, key)) is not bool:
                raise ValueError(f"{key} must be a boolean")
        for key in ("cross", "phase", "volume", "aux_cross", "aux_phase", "aux_volume"):
            value = getattr(self, key)
            if type(value) is not int or not 0 <= value <= 100:
                raise ValueError(f"{key} must be an integer from 0 to 100")
        if type(self.gain_db) is not int or abs(self.gain_db) > 12:
            raise ValueError("gain_db must be an integer from -12 to 12")


def quantize(value):
    """Approximate the MCU coefficient conversion at 5.23 resolution."""
    return math.floor(value * (1 << 23) + 0.5) / (1 << 23)


def cutoff(code):
    return math.floor(40 * 1.0162**code + 0.5)


def lowpass(hz):
    k = math.tan(math.pi * hz / FS)
    d = 1 + k / 0.707 + k * k
    b = k * k / d
    coeff = (b, 2 * b, b, 2 * (1 - k * k) / d, -(1 - k / 0.707 + k * k) / d)
    return tuple(map(quantize, coeff))


class Filter:
    """Direct form I keeps the actual sample history across coefficient changes."""

    def __init__(self, coefficients):
        self.coefficients = coefficients
        self.x1 = self.x2 = self.y1 = self.y2 = 0.0

    def step(self, x):
        b0, b1, b2, a1, a2 = self.coefficients
        y = b0 * x + b1 * self.x1 + b2 * self.x2 + a1 * self.y1 + a2 * self.y2
        self.x2, self.x1 = self.x1, x
        self.y2, self.y1 = self.y1, y
        return y


def first_order(b0, b1, a1):
    return b0, b1, 0, a1, 0


class Detector:
    """Instant peak capture, retriggerable hold and linear-in-dB decay."""

    def __init__(self, curve):
        self.curve = curve
        self.remaining = 0
        self.level = -90.0
        self.gain = curve.gains[0]

    def step(self, x):
        peak = 20 * math.log10(abs(x)) if x else -math.inf
        if not self.remaining:
            self.level = max(-90, self.level - self.curve.decay_db_s / FS)
        if peak >= self.level:
            self.level = peak
            self.remaining = self.curve.hold_samples
        elif self.remaining:
            self.remaining -= 1
        self.gain = self.curve.gain(self.level)
        return x * self.gain


class InputPath:
    def __init__(self, params, wireless):
        self.wireless = wireless
        self.mix = params[int(wireless)]
        i = 0x21 if wireless else 0x02
        self.filters = [Filter(first_order(*params[i : i + 3]))]
        self.filters.extend(Filter(params[j : j + 5]) for j in (i + 3, i + 8, i + 13))
        self.filters.extend((Filter(None), Filter(None)))
        self.allpass = Filter(None)
        self.phase = self.hz = 0
        self.mute = 1.0
        self.mute_step = params[0x43]

    def tune(self, cross, phase):
        hz = cutoff(cross)
        if hz != self.hz:
            self.filters[-1].coefficients = self.filters[-2].coefficients = lowpass(hz)
        if phase != self.phase or hz != self.hz:
            self.hz = hz
            self.phase = phase
            angle = 0.014 * self.phase + 0.0873
            pole = quantize(math.exp(-2 * math.pi * hz * math.tan(angle) / FS))
            self.allpass.coefficients = first_order(pole, -1, pole)

    def move_phase(self, cross, target):
        if self.phase != target:
            self.tune(cross, self.phase + max(-2, min(2, target - self.phase)))

    def step(self, sample, preamp, muted=False):
        if isinstance(sample, tuple):
            sample = (sample[0] + sample[1]) * self.mix
        x = sample * preamp
        for stage in self.filters:
            x = stage.step(x)
        if self.wireless:
            self.mute += (float(not muted) - self.mute) * self.mute_step
            x *= self.mute
        shifted = self.allpass.step(x)
        if not self.phase:
            return x
        return -x if self.phase == 100 and not self.wireless else shifted


class Loudness:
    """PC 353-427. Identical mono-fed branches collapse to one filter pair."""

    def __init__(self, p, contour):
        self.contour = contour
        self.low = Filter(first_order(p[0x4B] * p[0x50], 0, p[0x51]))
        self.high = Filter(first_order(p[0x4C] * p[0x4D], p[0x4C] * p[0x4E], p[0x4F]))
        self.mix = 2 * p[0x53]
        self.control = self.root = 0.0

    def step(self, x, target, enabled):
        # Inferred ROM constants and second-accumulator operations, not an ISA emulator.
        self.control += (target - self.control) / 4096
        self.root += (self.control - self.root * self.root) / 32
        filtered = self.low.step(x) + self.high.step(x)
        if not enabled:
            return x
        weight = self.root * (1 - self.control) if self.contour else 0
        return self.mix * (self.control * x + weight * filtered)


class Frame(NamedTuple):
    wireless: float
    aux: float
    phase_out: float
    loudness_out: float
    main_gain: float
    loudness_control: float
    mixer: float
    wide_peak_db: float
    wide_gain: float
    wide_out: float
    band_in: float
    band_peak_db: float
    band_gain: float
    output: float
    inverted: float

    @property
    def pcm(self):
        """Signed 24-bit port words, with each polarity clipped independently."""
        return fx.pcm(fx.q(self.output)), fx.pcm(fx.q(self.inverted))


class B100:
    """Stateful V15 model. Settings start settled, audio histories empty."""

    def __init__(
        self,
        image: bytes,
        settings=Settings(),
        *,
        contour=True,
        tick=48,
        fixed=False,
        strict_peak=False,
        wrap=False,
        nearest=False,
        log_model="ideal",
    ):
        if log_model not in fx.LOG_MODELS:
            raise ValueError(f"Unknown log model {log_model}")
        if (strict_peak or wrap or nearest or log_model != "ideal") and not fixed:
            raise ValueError("Detector and arithmetic overrides require --fixed")
        self.fixed = None
        words, raw, self.volumes = dsp.read_image(image)
        self.p = p = [dsp.fixed(v) for v in raw]
        self.wireless = InputPath(p, True)
        self.aux = InputPath(p, False)
        self.loudness = Loudness(p, contour)
        self.wide = Detector(dsp.peak_block(words, raw, 451))
        self.band_filter = Filter(p[0x7F:0x84])
        self.band = Detector(dsp.peak_block(words, raw, 505))
        if type(tick) is not int or tick < 1:
            raise ValueError("phase tick must be at least one sample")
        self.tick = tick
        self.index = 0
        self.settings = settings
        self.configure()
        self.wireless.tune(settings.cross, settings.phase)
        self.aux.tune(settings.aux_cross, settings.aux_phase)
        self.wireless.mute = float(not settings.muted)
        self.main = self.main_target
        self.aux_gain = self.aux_target
        self.loudness.control = self.contour_target
        self.loudness.root = math.sqrt(self.contour_target)
        if fixed:
            self.fixed = fx.Fixed(
                self,
                words,
                strict=strict_peak,
                wrap=wrap,
                nearest=nearest,
                log_model=log_model,
            )

    def configure(self, **changes):
        """Update controls without resetting audio or detector state."""
        self.settings = s = replace(self.settings, **changes)
        self.wireless.tune(s.cross, self.wireless.phase)
        self.aux.tune(s.aux_cross, self.aux.phase)
        self.preamp = self.p[0x15 if s.master == "A100" else 0x14]
        self.trim = quantize(0.17 * 10 ** (s.gain_db / 20))
        main, control = dsp.loudness(self.volumes[s.volume], s.loudness)
        aux_db = self.volumes[s.aux_volume] - 100
        self.levels_db = main, control, aux_db
        self.main_target = quantize(10 ** (main / 20)) if s.volume else 0.0
        self.contour_target = quantize(10 ** (control / 20)) if s.volume else 0.0
        self.aux_target = quantize(10 ** (aux_db / 20)) if s.aux_volume else 0.0
        if self.fixed:
            self.fixed.configure()

    def sample(self, wireless=0.0, aux=0.0) -> Frame:
        """Advance one sample. Each input is mono or a (left, right) tuple."""
        s, p = self.settings, self.p
        if self.index % self.tick == 0:
            self.wireless.move_phase(s.cross, s.phase)
            self.aux.move_phase(s.aux_cross, s.aux_phase)
        self.index += 1
        if self.fixed:
            return Frame(*self.fixed.step(wireless, aux))
        self.main += (self.main_target - self.main) * p[0x58]
        self.aux_gain += (self.aux_target - self.aux_gain) * p[0x45]
        phase = self.wireless.step(wireless, self.preamp, s.muted)
        loud = self.loudness.step(phase, self.contour_target, s.loudness)
        radio = loud * p[0x56] * self.main * self.trim
        line = self.aux.step(aux, 1.0) * self.aux_gain
        mixer = line * p[0x5A] + radio * p[0x5B]
        wide = self.wide.step(mixer)
        band = self.band_filter.step(wide)
        out = wide - band + self.band.step(band)
        return Frame(
            radio,
            line,
            phase,
            loud,
            self.main,
            self.loudness.control,
            mixer,
            self.wide.level,
            self.wide.gain,
            wide,
            band,
            self.band.level,
            self.band.gain,
            out,
            p[0xAA] * out,
        )


@contextmanager
def wav_source(path, *, reference_length=None):
    if path is None:
        yield (), 0
        return
    with wave.open(str(path), "rb") as wav:
        if reference_length is not None and (
            wav.getsampwidth() != 3 or wav.getnframes() != reference_length
        ):
            raise ValueError(
                f"{path}: expected {reference_length} frames of 24-bit PCM"
            )
        yield wav_frames(wav, path), wav.getnframes()


def wav_frames(wav, path):
    channels, width, rate, count, *_ = wav.getparams()
    if channels not in (1, 2) or width not in (2, 3, 4) or rate != FS or not count:
        raise ValueError(
            f"{path}: expected nonempty 48 kHz mono/stereo 16/24/32-bit PCM"
        )

    def frames():
        scale = 1 << (8 * width - 1)
        remaining = count
        while remaining:
            data = wav.readframes(min(4096, remaining))
            if not data or len(data) % (channels * width):
                raise ValueError(f"{path}: truncated audio")
            remaining -= len(data) // (channels * width)
            for values in struct.iter_unpack("<" + f"{width}s" * channels, data):
                decoded = tuple(
                    int.from_bytes(v, "little", signed=True) / scale for v in values
                )
                yield decoded if channels == 2 else decoded[0]

    return frames()


@dataclass
class Comparison:
    """Compare one aligned output port in signed 24-bit units."""

    mismatches: int = 0
    largest: int = 0
    first: int | None = None

    def update(self, n, actual, expected):
        error = abs(actual - fx.q(expected))
        if error:
            if self.first is None:
                self.first = n
            self.mismatches += 1
            self.largest = max(self.largest, error)


def stimulus(kind, hz, db, count):
    """Deterministic wireless test signal. No sound device is opened."""
    amplitude = 10 ** (db / 20)
    for i in range(count):
        if kind == "impulse":
            yield amplitude if i == 0 else 0.0
            continue
        cycles = hz * i / FS
        if kind == "sweep":
            # Integral of an exponential frequency ramp from 10 to 300 Hz.
            k = math.log(30) / count
            cycles = 10 * math.expm1(k * i) / (FS * k)
        scale = 1.0
        if kind == "burst":
            scale = 1.0 if 0.25 <= i / count < 0.55 else 0.01
        yield amplitude * scale * math.sin(2 * math.pi * cycles)


def schedule(path, settings, length):
    """Validate all control changes before opening output files."""
    events = {}
    if path is not None:
        rows = json.loads(path.read_text())
        if not isinstance(rows, list):
            raise ValueError("events must be a list of objects with a sample index")
        previous = -1
        for row in rows:
            if not isinstance(row, dict):
                raise ValueError("each event must be an object")
            index = row.pop("sample", None)
            if type(index) is not int or not previous < index < length:
                raise ValueError("sample indices must increase and be within the run")
            settings = replace(settings, **row)
            events[index] = row
            previous = index
    return events


def render(args):
    settings = Settings(**{f.name: getattr(args, f.name) for f in fields(Settings)})
    sim = B100(
        args.image.read_bytes(),
        settings,
        contour=not args.flat,
        tick=args.tick,
        fixed=args.fixed,
        strict_peak=args.strict_peak,
        wrap=args.wrap,
        nearest=args.nearest,
        log_model=args.log_model,
    )
    tail = round(args.tail * FS)
    with ExitStack() as stack:
        if args.wireless or args.aux:
            if args.stimulus:
                raise ValueError("use WAV inputs or a synthetic stimulus")
            radio, radio_length = stack.enter_context(wav_source(args.wireless))
            line, line_length = stack.enter_context(wav_source(args.aux))
            inputs = zip_longest(radio, line, fillvalue=0.0)
            length = max(radio_length, line_length)
        else:
            length = round(args.seconds * FS)
            if length < 1 or not 0 < args.hz < FS / 2 or not -160 <= args.db <= 0:
                raise ValueError("check duration, frequency and level (-160 to 0 dB)")
            radio = stimulus(args.stimulus or "burst", args.hz, args.db, length)
            inputs = zip(radio, repeat(0.0), strict=False)
        events = schedule(args.events, settings, length + tail)
        comparisons = []
        if args.reference:
            reference, _ = stack.enter_context(
                wav_source(args.reference, reference_length=length + tail)
            )
        writer = wav = None
        if args.csv:
            writer = csv.writer(stack.enter_context(args.csv.open("x", newline="")))
            columns = ("sample", "radio_in", "aux_in", *Frame._fields)
            if sim.fixed:
                columns += (
                    "pcm",
                    "pcm_inverted",
                    "root_q23",
                    "weight_q23",
                    "wide_hold",
                    "band_hold",
                    "store_overflows",
                    *fx.Capture._fields,
                    "wide_log_q23",
                    "band_log_q23",
                    "wide_fraction_q19",
                    "band_fraction_q19",
                )
            writer.writerow(columns)
        if args.wav:
            wav = stack.enter_context(
                wave.open(stack.enter_context(args.wav.open("xb")), "wb")
            )
            wav.setparams((1, 3, FS, length + tail, "NONE", ""))
        peak = 0.0
        clipped = 0
        pcm = bytearray()
        for n, (wireless, aux) in enumerate(chain(inputs, repeat((0.0, 0.0), tail))):
            if n in events:
                sim.configure(**events[n])
            frame = sim.sample(wireless, aux)
            if args.reference:
                expected = next(reference)
                ports = expected if isinstance(expected, tuple) else (expected,)
                if not comparisons:
                    comparisons = [Comparison() for _ in ports]
                actual = frame.pcm
                for i, value in enumerate(ports):
                    comparisons[i].update(n, actual[i], value)
            if writer:
                if isinstance(wireless, tuple):
                    wireless = sum(wireless) / 2
                if isinstance(aux, tuple):
                    aux = sum(aux) / 2
                row = (n, wireless, aux, *frame)
                if sim.fixed:
                    core = sim.fixed
                    row += (
                        *frame.pcm,
                        core.loud.ram[0xB7],
                        core.loud.weight,
                        core.wide.remaining,
                        core.band.remaining,
                        core.alu.overflows,
                        *core.capture(frame),
                        core.wide.measured,
                        core.band.measured,
                        core.wide.fraction >> 4,
                        core.band.fraction >> 4,
                    )
                writer.writerow(row)
            peak = max(peak, abs(frame.output))
            code = fx.q(frame.output)
            limited = fx.pcm(code)
            clipped += code != limited
            if wav:
                pcm.extend(limited.to_bytes(3, "little", signed=True))
                if len(pcm) >= 12288:
                    wav.writeframesraw(pcm)
                    pcm.clear()
        if wav:
            wav.writeframesraw(pcm)
    print(
        f"{sim.index} samples at {FS} Hz, peak {peak:.6g}, {clipped} outside PCM range"
    )
    if sim.fixed:
        print(
            f"Experimental fixed point, log {args.log_model}, "
            f"{sim.fixed.alu.overflows} data store overflows"
        )
    for i, result in enumerate(comparisons):
        print(
            f"Port {i + 1} matched {sim.index - result.mismatches}/{sim.index} samples"
        )
        if result.first is not None:
            print(
                f"First mismatch at sample {result.first}, "
                f"maximum error {result.largest} LSB"
            )
    return any(result.mismatches for result in comparisons)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--image", type=Path, default=IMAGE, help="extracted V15 MCU image"
    )
    parser.add_argument("--wireless", type=Path, help="wireless input WAV")
    parser.add_argument("--aux", type=Path, help="line input WAV")
    parser.add_argument("--stimulus", choices=("burst", "impulse", "tone", "sweep"))
    parser.add_argument("--seconds", type=float, default=1, help="generated duration")
    parser.add_argument("--hz", type=float, default=33, help="tone/burst frequency")
    parser.add_argument("--db", type=float, default=-1, help="generated peak dBFS")
    parser.add_argument(
        "--tail", type=float, default=0, help="seconds of trailing silence"
    )
    parser.add_argument("--tick", type=int, default=48, help="samples per phase update")
    parser.add_argument(
        "--fixed", action="store_true", help="experimental V15 integer model"
    )
    parser.add_argument(
        "--strict-peak", action="store_true", help="ignore equal peaks in fixed mode"
    )
    parser.add_argument(
        "--log-model",
        choices=fx.LOG_MODELS,
        default="ideal",
        help="candidate log instruction in fixed mode (default ideal)",
    )
    parser.add_argument(
        "--nearest", action="store_true", help="round 5.23 data stores in fixed mode"
    )
    parser.add_argument(
        "--wrap",
        action="store_true",
        help="wrap overflowing 28-bit stores in fixed mode",
    )
    parser.add_argument(
        "--events", type=Path, help="JSON list of sample-indexed changes"
    )
    parser.add_argument(
        "--flat", action="store_true", help="omit inferred Loudness boost"
    )
    parser.add_argument("--csv", type=Path, help="write sample trace")
    parser.add_argument("--wav", type=Path, help="write 24-bit mono PCM")
    parser.add_argument(
        "--reference", type=Path, help="check aligned 24-bit WAV, mono or both ports"
    )
    for field in fields(Settings):
        name, default = field.name, field.default
        kwargs = (
            {"action": "store_true"}
            if type(default) is bool
            else {"type": type(default)}
        )
        parser.add_argument(
            "--" + name.replace("_", "-"),
            default=default,
            help=f"initial {name.replace('_', ' ')} (default {default})",
            **kwargs,
        )
    args = parser.parse_args()
    if not math.isfinite(args.tail) or args.tail < 0 or not math.isfinite(args.seconds):
        parser.error("tail must be nonnegative and durations finite")
    try:
        if render(args):
            raise SystemExit(1)
    except (OSError, EOFError, ValueError, TypeError, wave.Error) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
