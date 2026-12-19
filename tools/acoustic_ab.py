"""A/B a STUDIOART toggle acoustically with stepped sine tones (macOS, ffmpeg).

The speaker plays a generated MP3 through its own ``cmd url`` player while the
Mac records it with a microphone. Each tone's level is measured with a narrow
band-pass filter over the whole recording, so no segmentation is needed. The
run alternates off/on/off/on and restores volume, Loudness and the toggle.

    python3 tools/acoustic_ab.py SPEAKER_IP --volume 20 --mic 0

List microphones with ``ffmpeg -f avfoundation -list_devices true -i ""``.
Keep the microphone, speaker and room unchanged during a run. The result is
a relative in-room level per tone, not a calibrated frequency response.
Recordings stay in a temporary directory unless ``--keep DIR`` is given.
A built-in laptop microphone is a weak sensor below about 100 Hz. Put it
close to the woofer and treat flagged rows as inconclusive.
"""

from __future__ import annotations

import argparse
import functools
import http.server
import importlib.util
import pathlib
import re
import shutil
import socket
import subprocess
import tempfile
import threading
import time

FREQS = (31, 40, 50, 63, 80, 100, 125, 160, 200, 250, 315, 500, 1000, 2000)
TONE_S, GAP_S = 1.2, 0.3


def _cli():
    path = pathlib.Path(__file__).with_name("revox_cli.py")
    spec = importlib.util.spec_from_file_location("revox_cli", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


FETCHED = threading.Event()
# Observed on A100 V44: playback started roughly 15 s after `cmd url`.
START_MARGIN_S = 30.0
NOISE_S = 6.0


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def do_GET(self) -> None:
        FETCHED.set()
        super().do_GET()

    def log_message(self, *args) -> None:
        pass


def local_ip_for(host: str) -> str:
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect((host, 9))
        return s.getsockname()[0]


def make_tones(path: pathlib.Path, level_db: float) -> float:
    """Write the stepped sine sequence and return its duration in seconds."""
    parts, inputs = [], []
    for i, freq in enumerate(FREQS):
        inputs += ["-f", "lavfi", "-i", f"sine=frequency={freq}:duration={TONE_S}"]
        inputs += ["-f", "lavfi", "-i", f"anullsrc=r=48000:cl=mono:d={GAP_S}"]
        fade = f"afade=t=in:d=0.02,afade=t=out:st={TONE_S - 0.02}:d=0.02"
        parts += [
            f"[{2 * i}]volume={level_db}dB,{fade}[t{i}]",
            f"[{2 * i + 1}]anull[g{i}]",
        ]
    chain = "".join(f"[t{i}][g{i}]" for i in range(len(FREQS)))
    graph = ";".join(parts) + f";{chain}concat=n={2 * len(FREQS)}:v=0:a=1[out]"
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-y",
            *inputs,
            "-filter_complex",
            graph,
            "-map",
            "[out]",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-b:a",
            "320k",
            str(path),
        ],
        check=True,
    )
    return len(FREQS) * (TONE_S + GAP_S)


def band_levels(wav: pathlib.Path) -> dict[int, float]:
    """RMS level in dBFS of a Q≈10 band around each tone frequency."""
    levels = {}
    for freq in FREQS:
        out = subprocess.run(
            [
                "ffmpeg",
                "-v",
                "info",
                "-i",
                str(wav),
                "-af",
                f"bandpass=f={freq}:width_type=q:w=10,bandpass=f={freq}:width_type=q:w=10,"
                "astats=measure_overall=RMS_level:measure_perchannel=none",
                "-f",
                "null",
                "-",
            ],
            capture_output=True,
            text=True,
            check=True,
        ).stderr
        match = re.findall(r"RMS level dB: (-?[\d.]+|-inf)", out)
        ok = match and match[-1] != "-inf"
        levels[freq] = float(match[-1]) if ok else float("-inf")
    return levels


def record(mic: str, seconds: float, path: pathlib.Path) -> subprocess.Popen:
    return subprocess.Popen(
        [
            "ffmpeg",
            "-v",
            "error",
            "-y",
            "-f",
            "avfoundation",
            "-i",
            f":{mic}",
            "-t",
            f"{seconds:.1f}",
            "-ac",
            "1",
            "-ar",
            "48000",
            str(path),
        ],
    )


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("host")
    ap.add_argument("--volume", type=int, default=20, help="fixed test volume")
    ap.add_argument("--mic", default="0", help="avfoundation audio device index")
    ap.add_argument("--level", type=float, default=-12.0, help="tone level in dBFS")
    ap.add_argument("--cycles", type=int, default=2, help="off/on pairs")
    ap.add_argument("--settle", type=float, default=3.0, help="seconds to settle")
    ap.add_argument("--keep", type=pathlib.Path, help="directory to keep MP3 and WAVs")
    args = ap.parse_args()
    if not shutil.which("ffmpeg"):
        raise SystemExit("ffmpeg is required")
    if not 1 <= args.volume <= 50:
        raise SystemExit("--volume must be 1-50 for this test")

    cli = _cli()
    host = args.host
    work = pathlib.Path(tempfile.mkdtemp(prefix="studioart-ab-"))
    tones = work / "tones.mp3"
    duration = make_tones(tones, args.level)

    handler = functools.partial(_QuietHandler, directory=str(work))
    server = http.server.ThreadingHTTPServer(("0.0.0.0", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://{local_ip_for(host)}:{server.server_address[1]}/tones.mp3"

    status = cli.request(host, 2, 0x37, 0x38) or {}
    orig_volume = status.get("volume")
    orig_loud = cli.request(host, 2, 0x34, 0x35)
    boost = cli.request(host, 3, 0x10, 0x11)
    orig_boost = boost.get("value") if isinstance(boost, dict) else None
    print(f"before: volume={orig_volume} loudness={orig_loud} bass_boost={orig_boost}")

    noise_wav = work / "noise.wav"
    record(args.mic, NOISE_S, noise_wav).wait()
    noise = band_levels(noise_wav)

    results: dict[int, list[dict[int, float]]] = {0: [], 1: []}
    try:
        cli.send_bin(host, 2, 0x36, 0)
        cli.send_cmd(host, f"volume {args.volume}")
        for n in range(args.cycles):
            for state in (0, 1):
                cli.send_cmd(host, f"bassboost {state}")
                time.sleep(args.settle)
                rb = cli.request(host, 3, 0x10, 0x11)
                if not isinstance(rb, dict) or rb.get("value") != state:
                    raise SystemExit(f"bass boost readback {rb!r} != {state}")
                wav = work / f"rec-{n}-{state}.wav"
                proc = record(args.mic, duration + START_MARGIN_S, wav)
                time.sleep(1.0)
                FETCHED.clear()
                cli.send_cmd(host, f"url {url}")
                if not FETCHED.wait(20):
                    proc.terminate()
                    raise SystemExit("the speaker did not fetch the test file")
                proc.wait()
                lv = band_levels(wav)
                results[state].append(lv)
                print(
                    f"cycle {n + 1} bass_boost={state}: "
                    + " ".join(f"{f}:{v:.1f}" for f, v in lv.items())
                )
    finally:
        server.shutdown()
        if orig_boost in (0, 1):
            cli.send_cmd(host, f"bassboost {orig_boost}")
        if orig_loud in (0, 1):
            cli.send_bin(host, 2, 0x36, orig_loud)
        if isinstance(orig_volume, int):
            cli.send_cmd(host, f"volume {orig_volume}")
        if args.keep:
            args.keep.mkdir(parents=True, exist_ok=True)
            for f in work.iterdir():
                shutil.copy2(f, args.keep / f.name)
        shutil.rmtree(work, ignore_errors=True)

    print("\n  Hz  noise   off dB    on dB   on-off  spread(off)")
    for freq in FREQS:
        off = [r[freq] for r in results[0]]
        on = [r[freq] for r in results[1]]
        if float("-inf") in off + on:
            print(f"{freq:5d}  digital silence in a recording, no result")
            continue
        mo, mn = sum(off) / len(off), sum(on) / len(on)
        spread = max(off) - min(off)
        weak = "  below noise+10" if min(mo, mn) < noise[freq] + 10 else ""
        print(
            f"{freq:5d} {noise[freq]:6.1f} {mo:8.1f} {mn:8.1f} {mn - mo:+8.1f}"
            f" {spread:9.1f}{weak}"
        )
    print("\nTrust only rows clear of the noise flag. A difference well above")
    print("the off-run spread indicates an audible change.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
