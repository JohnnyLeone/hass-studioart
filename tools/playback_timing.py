"""Align LS9 startup markers with receive-only A100 USB events. Python 3.12+."""

from __future__ import annotations

import argparse
import os
import re
import select
import subprocess
import termios
import time
import tty
from bisect import bisect_right
from contextlib import contextmanager
from dataclasses import dataclass
from itertools import pairwise
from pathlib import Path

# Keep only playback and recovery events. Never persist raw controller lines.
EVENTS = re.compile(
    rb"DSPD\s+amp\s+mute\s*:\s*(?P<amp>[01])"
    rb"|DSP20E\s+Mute\s*:\s*(?P<dsp>[01])"
    rb"|DSP20E\s+Volume\s*:\s*\d+\s+(?P<volume>\d{1,3})\b"
    rb"|D83\s+(?P<radio>[AB]100)\s+(?P<action>unmute|mute)\b"
    rb"|\bID:\s*(?P<request>024d|0233)\b"
    rb"|(?P<wake>\bWakeup from \d+\b)"
    rb"|(?P<play_pause>\bLIBRE_BT_PLAY_PAUSE\b)"
    rb"|(?P<touch_wake>\btouch ext:1\b)"
    rb"|(?P<libre_reset>\bLibre rst\b)"
    rb"|(?P<ls9_ready>\bLS9 Reboot OK\b)"
    rb"|^\s*(?:\[[^]]+\]\s*)?(?:CSR:\s*(?P<reset_cause>\d{1,3})"
    rb"|(?P<mcu_external_reset>reset and reboot system\.\.\.)"
    rb"|(?P<mcu_system_reset>NVIC reboot system\.\.\.)"
    rb"|(?P<mcu_power_reset>reboot system\.\.\.)"
    rb"|(?P<mcu_factory_request>Reset the Libre Module))\s*$"
    rb"|(?P<standby>^\s*(?:\[[^]]+\]\s*)?standby\s*;?\s*$)",
    re.IGNORECASE,
)


def events(line: bytes):
    for match in EVENTS.finditer(line):
        if match["radio"]:
            yield (match["radio"] + b"_" + match["action"]).decode().lower()
        elif match["volume"]:
            yield f"volume={int(match['volume'])}"
        elif match["request"]:
            yield (
                "power_024d" if match["request"].lower() == b"024d" else "wake_request"
            )
        elif match["wake"] or match["standby"]:
            yield "wake" if match["wake"] else "standby"
        elif match["play_pause"] or match["touch_wake"]:
            yield "play_pause" if match["play_pause"] else "touch_wake"
        elif match["reset_cause"]:
            cause = int(match["reset_cause"])
            if cause <= 255:
                yield f"reset_cause={cause}"
        elif match["amp"] or match["dsp"]:
            name = "amp" if match["amp"] else "dsp"
            yield name + ("_mute" if match[name] == b"1" else "_unmute")
        else:
            # Fixed marker names only. Neither a request nor LS9 ready proves a reboot.
            yield match.lastgroup


def micros():
    return time.monotonic_ns() // 1000


@contextmanager
def serial(port):
    fd = os.open(port, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
    with os.fdopen(fd, "rb", buffering=0):
        old = termios.tcgetattr(fd)
        settings = termios.tcgetattr(fd)
        tty.cfmakeraw(settings)
        settings[2] |= termios.CLOCAL | termios.CREAD
        settings[4] = settings[5] = termios.B115200
        termios.tcsetattr(fd, termios.TCSANOW, settings)
        try:
            yield fd
        finally:
            termios.tcsetattr(fd, termios.TCSANOW, old)


def capture(port, command, seconds, stop_file=None):
    """Timestamp complete USB lines even while waiting for the clock reply."""
    with (
        serial(port) as fd,
        subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0
        ) as clock,
    ):
        try:
            pending = b""
            reply = b""
            until = micros() + int(seconds * 1e6)
            while True:
                finish = micros() >= until or (stop_file and stop_file.exists())
                best = None
                for _ in range(7):
                    sent = micros()
                    clock.stdin.write(b"\n")
                    while b"\n" not in reply:
                        left = 5 - (micros() - sent) / 1e6
                        if left <= 0:
                            raise TimeoutError("No reply from ls9-player clock")
                        ready = select.select([fd, clock.stdout], [], [], left)[0]
                        now = micros()
                        if clock.stdout in ready:
                            part = os.read(clock.stdout.fileno(), 256)
                            if not part:
                                raise EOFError("Clock command stopped")
                            reply += part
                        if fd in ready:
                            pending = read_usb(fd, pending, now)
                    line, reply = reply.split(b"\n", 1)
                    sample = (now - sent, (now + sent) // 2, int(line))
                    if best is None or sample < best:
                        best = sample
                # Shortest round trip minimizes network and scheduling jitter.
                print("sync", *best, flush=True)
                if finish:
                    return
                wake = min(until, micros() + 5_000_000)
                while (left := wake - micros()) > 0:
                    if select.select([fd], [], [], left / 1e6)[0]:
                        pending = read_usb(fd, pending, micros())
        finally:
            clock.stdin.close()
            try:
                clock.wait(timeout=2)
            except subprocess.TimeoutExpired:
                clock.terminate()


def read_usb(fd, pending, now):
    data = os.read(fd, 4096)
    if not data:
        raise EOFError("USB disconnected")
    *lines, pending = (pending + data).split(b"\n")
    for line in lines:
        for event in events(line):
            print("usb", now, event, flush=True)
    return pending[-4096:]


@dataclass(frozen=True)
class Anchor:
    host: int
    speaker: int
    rtt: int


def align(lines):
    """Interpolate between measured clock pairs. Never extrapolate or bridge jumps."""
    anchors, usb = [], []
    for line in lines:
        match line.split():
            case ["sync", rtt, host, speaker]:
                anchors.append(Anchor(int(host), int(speaker), int(rtt)))
            case ["usb", host, event]:
                usb.append((int(host), event))
            case _:
                raise ValueError("Unexpected USB log format")
    if len(anchors) < 2:
        raise ValueError("Need at least two clock samples")
    for a, b in pairwise(anchors):
        span = b.host - a.host
        drift = b.speaker - a.speaker - span
        if not 0 < span <= 15_000_000 or abs(drift) > 10_000 + (a.rtt + b.rtt) // 2:
            raise ValueError("Clock jump or missing sync interval. Repeat capture.")
    error = max(a.rtt for a in anchors) / 2000
    if error > 20:
        raise ValueError("Clock round trip exceeds 40 ms. Repeat capture.")
    mapped = []
    for host, event in usb:
        i = bisect_right(anchors, host, key=lambda a: a.host)
        if 0 < i < len(anchors):
            a, b = anchors[i - 1 : i + 1]
            at = a.speaker + (host - a.host) * (b.speaker - a.speaker) // (
                b.host - a.host
            )
            mapped.append((at, event))
    return anchors[0].speaker, anchors[-1].speaker, error, mapped


def starts(lines):
    groups, commands, activations = {}, [], {}
    pending = None
    lead = None
    wake = None
    for line in lines:
        if m := re.search(r"\bstartup_lead unix_us=\d+ ms=(\d+) accepted=true\b", line):
            lead = m[1]
        elif m := re.search(
            r"\bstartup_wake unix_us=(\d+) trigger=(play|activation) "
            r"sent=(true|false)\b",
            line,
        ):
            wake = (int(m[1]), {"trigger": m[2], "sent": m[3]})
        elif "sendspin: connection admitted" in line or "supervisor: child " in line:
            lead = None
            pending = None
            wake = None
        elif m := re.search(
            r"\bstartup_cmd unix_us=(\d+) command=(play|pause)\b", line
        ):
            commands.append((int(m[1]), m[2]))
            # Existing activation lines only have the player's elapsed
            # seconds. Relate them to the last command in this process.
            stamp = re.match(r"\s*(\d+\.\d+)\s", line)
            pending = (int(m[1]), float(stamp[1])) if stamp and m[2] == "play" else None
        elif pending and (
            m := re.match(
                r'^\s*(\d+\.\d+) sendspin: activated, activities \[[^\]]*"playback"',
                line,
            )
        ):
            request, stamp = pending
            elapsed = round((float(m[1]) - stamp) * 1e6)
            if 0 <= elapsed <= 10_000_000:
                activations[request] = request + elapsed
            pending = None
        if m := re.search(r"\bstartup id=(\d+) us=(-?\d+) (\w+)(.*)", line):
            fields = dict(re.findall(r"(\w+)=([\w.-]+)", m[4]))
            if m[3] == "begin":
                pending = None
                if lead and fields.get("mode") == "idle":
                    fields["last_requested_ms"] = lead
                if wake and 0 <= int(m[1]) - wake[0] <= 10_000_000:
                    groups.setdefault(int(m[1]), {})["wake"] = (
                        wake[0] - int(m[1]),
                        wake[1],
                    )
                wake = None
            groups.setdefault(int(m[1]), {})[m[3]] = (int(m[2]), fields)
    return sorted(groups.items()), commands, activations


def buffer_events(trace):
    """Distinguish a mid-stream gap from silence after the last source frame."""
    for key, (_, dry) in trace.items():
        if not key.startswith("dry"):
            continue
        out = int(dry["out_us"])
        refill = trace.get("refill" + key[3:])
        if refill:
            gap = (int(refill[1]["out_us"]) - out) / 1000
            yield f"Buffer refilled after {gap:.2f} ms of estimated output time."
        elif "ended" in trace:
            end, fields = trace["ended"]
            if dry.get("chunks") == fields.get("chunks") and "chunks" in dry:
                delta = (end - out) / 1000
                yield (
                    "Final drain. Stream end minus estimated empty output "
                    f"{delta:+.2f} ms. No later chunks."
                )
            else:
                yield "Buffer empty. Later chunks arrived without a recorded refill."
        else:
            yield "Buffer empty. Missing stream end or refill."


def airplay_report(ls9, capture_lines):
    """Use one timeline so overlapping handoffs don't misattribute USB events."""
    begin, end, error, usb = align(capture_lines)
    timeline = [(at, f"USB {event}") for at, event in usb]
    deadlines = []
    for line in ls9:
        if m := re.search(r"airplay2: stage=(\w+) unix_us=(\d+)", line):
            timeline.append((int(m[2]), m[1]))
        elif m := re.search(
            r"airplay2: first_block_margin_us=(-?\d+) dac_us=(\d+)", line
        ):
            dac = int(m[2])
            due = dac + int(m[1])
            if begin <= due < end and begin <= dac < end:
                deadlines.append(due)
                timeline.extend([(due, "first frame due"), (dac, "first DAC block")])
    if not deadlines:
        raise ValueError("No AirPlay deadline and first block within USB capture")
    zero = min(deadlines)
    yield (
        f"Clock half RTT ±{error:.2f} ms. USB times are host receipt. "
        "Milliseconds from the first scheduled frame."
    )
    for at, label in sorted(timeline, key=lambda event: event[0]):
        if begin <= at < end:
            yield f"{(at - zero) / 1000:+9.2f}  {label}"


def report(ls9, capture_lines):
    begin, end, error, usb = align(capture_lines)
    traces, commands, activations = starts(ls9)
    yield f"Clock half RTT ±{error:.2f} ms. USB times are host receipt."
    matched = 0
    for i, (start, trace) in enumerate(traces):
        if not begin <= start < end or "begin" not in trace:
            continue
        matched += 1
        limit = min(
            end, start + 10_000_000, traces[i + 1][0] if i + 1 < len(traces) else end
        )
        mode = trace["begin"][1]["mode"]
        yield f"\n{start} {mode} (ms relative to stream start or full clear)"
        timeline = []
        last = traces[i - 1][0] if i else 0
        recent = [
            (t, cmd)
            for t, cmd in commands
            if max(last, start - 10_000_000) < t <= start
        ]
        request = recent[-1][0] if recent and recent[-1][1] == "play" else None
        if request is not None:
            timeline.append((request - start, "LS9 play request"))
            activated = activations.get(request)
            if activated is not None and activated <= start:
                wait = (activated - request) / 1000
                timeline.append(
                    (
                        activated - start,
                        f"playback activated ({wait:.0f} ms after play)",
                    )
                )
        for key, (us, fields) in trace.items():
            text = " ".join(f"{k}={v}" for k, v in fields.items())
            timeline.append((us, f"LS9 {key} {text}".rstrip()))
        pcm = trace.get("pcm", (None, {}))[1]
        signal = trace.get("signal", (None, {}))[1].get("out_us")
        if signal is not None:
            signal = int(signal)
        pause = next(
            (t for t, cmd in commands if start < t < limit and cmd == "pause"), None
        )
        if pause is not None and "ended" in trace:
            timeline.append((pause - start, "LS9 pause request"))
        if "out_us" in pcm:
            out = int(pcm["out_us"])
            timeline.append((out, "estimated PCM output"))
            # A standby A100 can briefly unmute the radio with the amp
            # still muted, then wake and cycle both mutes a second time.
            limit = min(limit, start + out + 1_500_000)
            if pause is not None:
                limit = min(limit, pause)
        else:
            out = None
        # Wake can precede stream/start. Only include earlier hardware
        # events when a recent power transition anchors this startup.
        since = start
        for at, event in reversed(usb):
            if at <= max(last, start - 15_000_000):
                break
            if at < start and event in ("standby", "wake", "wake_request"):
                since = at
                if event == "standby":
                    break
        markers = {}
        muted = set()
        for at, event in usb:
            if since <= at < limit:
                timeline.append((at - start, f"USB {event}"))
                if event.endswith("_unmute"):
                    markers[event] = at - start
                    muted.discard(event)
                elif event.endswith("_mute") and (out is None or at <= start + out):
                    name = event.removesuffix("_mute") + "_unmute"
                    markers.pop(name, None)
                    muted.add(name)
        for us, description in sorted(timeline):
            yield f"{us / 1000:+9.2f}  {description}"
        yield from buffer_events(trace)
        if request is not None and out is not None:
            yield f"Request to estimated PCM {(start + out - request) / 1000:.2f} ms"
        if out is None and "ended" in trace:
            yield "Stream ended before first source PCM. No output comparison."
        elif out is None or start + out >= limit:
            yield "Incomplete capture. No output comparison."
        else:
            if not markers:
                yield "No paired USB unmute observed. Readiness unknown."
            for name in sorted(muted - {"b100_unmute"}):
                yield f"WARNING no {name} after mute before PCM or during follow-up"
            for event, us in markers.items():
                yield f"PCM minus USB {event} {(out - us) / 1000:+.2f} ms"
                if signal is not None and signal != out and start + signal < limit:
                    yield f"Signal minus USB {event} {(signal - us) / 1000:+.2f} ms"
                if out - us <= error * 1000:
                    yield f"WARNING no clear margin before PCM for {event}"
        if int(pcm.get("skipped_frames", 0)) > 0:
            yield "WARNING first source frames missed"
        if int(pcm.get("skipped_frames", 0)) < 0:
            yield "WARNING timestamp order changed. Missing frames unknown."
    if not matched:
        raise ValueError("No startup overlaps calibrated USB capture")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    cap = sub.add_parser("capture")
    cap.add_argument("port")
    cap.add_argument("--seconds", type=float, default=90)
    cap.add_argument(
        "--stop-file",
        type=Path,
        help="Finish after one last clock sample when this file appears",
    )
    cap.add_argument("--clock", nargs=argparse.REMAINDER, required=True)
    show = sub.add_parser("report")
    show.add_argument("--airplay", action="store_true", help="Align AirPlay deadlines")
    show.add_argument("player", type=Path)
    show.add_argument("usb", type=Path)
    args = parser.parse_args()
    if args.action == "capture":
        if not args.clock or args.seconds <= 0:
            parser.error("Provide a positive duration and a clock command")
        capture(args.port, args.clock, args.seconds, args.stop_file)
    else:
        with args.player.open(errors="replace") as ls9, args.usb.open() as usb:
            reporter = airplay_report if args.airplay else report
            for result in reporter(ls9, usb):
                print(result)


if __name__ == "__main__":
    main()
