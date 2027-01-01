"""Offline LS9 and USB timing tests. No access to the speaker required."""

import runpy
from pathlib import Path

import pytest

tool = runpy.run_path(str(Path(__file__).parents[1] / "tools/playback_timing.py"))
events = tool["events"]
align = tool["align"]
report = tool["report"]


def test_airplay_uses_original_deadline_and_only_calibrated_events():
    usb = [
        "sync 2000 0 1000000",
        "usb 1200000 a100_unmute",
        "sync 2000 2000000 3000000",
    ]
    player = [
        "airplay2: stage=setup unix_us=999999",
        "airplay2: stage=claim unix_us=1810000",
        "airplay2: first_block_margin_us=-65000 dac_us=2065000",
        "airplay2: first_block_margin_us=100000 dac_us=2700000",
    ]
    lines = list(tool["airplay_report"](player, usb))
    assert [line.split() for line in lines[1:]] == [
        ["-190.00", "claim"],
        ["+0.00", "first", "frame", "due"],
        ["+65.00", "first", "DAC", "block"],
        ["+200.00", "USB", "a100_unmute"],
        ["+700.00", "first", "DAC", "block"],
        ["+800.00", "first", "frame", "due"],
    ]
    with pytest.raises(ValueError, match="No AirPlay"):
        list(tool["airplay_report"](player[:2], usb))


def test_usb_allowlist():
    assert list(events(b"[130.250] DSPD amp mute:0\r")) == ["amp_unmute"]
    assert list(events(b"DSP20E Mute:1")) == ["dsp_mute"]
    assert list(events(b"D83 A100  unmute\r")) == ["a100_unmute"]
    assert list(events(b"D83 B100 mute")) == ["b100_mute"]
    assert list(events(b"DSP20E Volume:0 28\r")) == ["volume=28"]
    assert list(events(b"ID:024d")) == ["power_024d"]
    assert list(events(b"[130.250] standby\r")) == ["standby"]
    assert list(events(b"[130.250] Libre rst\r")) == ["libre_reset"]
    assert list(events(b"LS9 Reboot OK\r")) == ["ls9_ready"]
    assert list(events(b"ID:0233 Wakeup from 1;")) == ["wake_request", "wake"]
    assert list(events(b"touch ext:1 LIBRE_BT_PLAY_PAUSE")) == [
        "touch_wake",
        "play_pause",
    ]
    assert not list(events(b"standby timer 30"))
    assert not list(events(b"D83 B100 sync info, network and device identifiers"))


def test_v44_reset_markers():
    assert list(events(b"[0.002] CSR:16\r")) == ["reset_cause=16"]
    assert list(events(b"reset and reboot system...\r")) == ["mcu_external_reset"]
    assert list(events(b"NVIC reboot system...")) == ["mcu_system_reset"]
    assert list(events(b"reboot system...")) == ["mcu_power_reset"]
    assert list(events(b"Reset the Libre Module\r")) == ["mcu_factory_request"]
    for data in (b"CSR:256", b"CSR:1234", b"CSR:16 private", b"other reboot system..."):
        assert not list(events(data))


def test_interpolates_clock_drift_without_extrapolation():
    lines = [
        "sync 2500 1000 10000000",
        "usb 500 amp_unmute",
        "usb 501000 a100_unmute",
        "sync 3000 1001000 11000100",
        "usb 1001001 amp_mute",
    ]
    assert align(lines) == (10000000, 11000100, 1.5, [(10500050, "a100_unmute")])


@pytest.mark.parametrize(
    "bad",
    [
        "sync 2000 0 10000000",
        "sync 2000 5000000 18000000",
        "sync 80000 5000000 15000000",
    ],
)
def test_rejects_bad_clock_pairs(bad):
    with pytest.raises(ValueError):
        align(["sync 2000 0 10000000", bad])


def test_multiple_starts_and_late_pcm():
    lines = [
        "0.001 startup_cmd unix_us=10900000 command=play",
        '0.061 sendspin: activated, activities ["playback"], roles ["player@v1"]',
        "0.101 startup id=11000000 us=0 begin mode=idle",
        "2.010 startup id=11000000 us=1909000 pcm out_us=2000000 skipped_frames=480",
        "2.011 startup id=11000000 us=1910000 signal out_us=2001000",
        "5.101 startup id=14000000 us=0 begin mode=resume",
        "5.200 startup id=14000000 us=99000 pcm out_us=200000 skipped_frames=0",
    ]
    usb = [
        "sync 2000 0 10000000",
        "usb 1650000 amp_unmute",
        "usb 1800000 a100_unmute",
        "sync 2000 5000000 15000000",
    ]
    result = "\n".join(report(lines, usb))
    assert "-100.00  LS9 play request" in result
    assert "-40.00  playback activated (60 ms after play)" in result
    assert "PCM minus USB amp_unmute +1350.00 ms" in result
    assert "PCM minus USB a100_unmute +1200.00 ms" in result
    assert "Signal minus USB a100_unmute +1201.00 ms" in result
    assert result.count("WARNING") == 1
    assert "Readiness unknown" in result
    assert result.count("play request") == 1


def test_no_false_success_for_truncated_capture():
    startup = [
        "startup id=11000000 us=0 begin mode=idle",
        "startup id=11000000 us=3000000 pcm out_us=4000000 skipped_frames=0",
    ]
    usb = [
        "sync 2000 0 10000000",
        "usb 1200000 amp_unmute",
        "sync 2000 2000000 12000000",
    ]
    result = "\n".join(report(startup, usb))
    assert "Incomplete capture" in result
    assert "PCM minus" not in result


def test_warns_when_unmute_arrives_after_the_first_source_frame():
    startup = [
        "startup id=11000000 us=0 begin mode=idle",
        "startup id=11000000 us=490000 pcm out_us=500000 skipped_frames=0",
    ]
    usb = [
        "sync 2000 0 10000000",
        "usb 1550000 a100_unmute",
        "sync 2000 2000000 12000000",
    ]
    result = "\n".join(report(startup, usb))
    assert "PCM minus USB a100_unmute -50.00 ms" in result
    assert "WARNING no clear margin" in result


def test_standby_wake_can_remute_after_a_false_early_unmute():
    lines = [
        "startup_lead unix_us=10200000 ms=1750 accepted=true",
        "startup_lead unix_us=10300000 ms=900 accepted=false",
        "startup id=11000000 us=0 begin mode=idle",
        "startup id=11000000 us=1640000 pcm out_us=1730000 skipped_frames=0",
    ]
    usb = [
        "sync 2000 0 10000000",
        "usb 1200000 amp_mute",
        "usb 1300000 a100_unmute",
        "usb 3040000 wake",
        "usb 3240000 amp_unmute",
        "usb 3350000 a100_mute",
        "usb 3450000 amp_mute",
        "usb 3770000 amp_unmute",
        "usb 3990000 a100_unmute",
        "sync 2000 5000000 15000000",
    ]
    result = "\n".join(report(lines, usb))
    assert "last_requested_ms=1750" in result
    assert "PCM minus USB a100_unmute -1260.00 ms" in result
    assert "PCM minus USB amp_unmute -1040.00 ms" in result
    assert result.count("WARNING") == 2


def test_explicit_wake_and_pause_bound_the_comparison():
    lines = [
        "startup id=12000000 us=0 begin mode=idle",
        "startup id=12000000 us=940000 pcm out_us=1000000 skipped_frames=0",
        "startup_cmd unix_us=13200000 command=pause",
    ]
    usb = [
        "sync 2000 0 10000000",
        "usb 500000 wake",
        "usb 800000 dsp_unmute",
        "usb 2500000 amp_mute",
        "usb 2800000 a100_unmute",
        "usb 3500000 amp_unmute",
        "sync 2000 5000000 15000000",
    ]
    result = "\n".join(report(lines, usb))
    assert "-1500.00  USB wake" in result
    assert "PCM minus USB dsp_unmute +2200.00 ms" in result
    assert "WARNING no amp_unmute" in result
    assert "PCM minus USB amp_unmute" not in result


def test_pause_before_pcm_and_connection_replacement():
    lines = [
        "startup_lead unix_us=10200000 ms=1750 accepted=true",
        "sendspin: connection admitted",
        "startup id=11000000 us=0 begin mode=idle",
        "startup_cmd unix_us=11772000 command=pause",
        "startup id=11000000 us=862000 ended",
    ]
    usb = ["sync 2000 0 10000000", "sync 2000 5000000 15000000"]
    result = "\n".join(report(lines, usb))
    assert "last_requested_ms" not in result
    assert "+772.00  LS9 pause request" in result
    assert "Stream ended before first source PCM" in result


def test_wake_and_last_chunk_drain_are_distinct_from_a_gap():
    lines = [
        "startup_wake unix_us=10980000 trigger=activation sent=true",
        "startup id=11000000 us=0 begin mode=idle",
        "startup id=11000000 us=1100000 pcm out_us=1200000 skipped_frames=0",
        "startup id=11000000 us=1300000 dry1 out_us=1380000 chunks=9",
        "startup id=11000000 us=1310000 refill1 out_us=1390000 chunks=10",
        "startup id=11000000 us=1400000 dry2 out_us=1480000 chunks=10",
        "startup id=11000000 us=1450000 ended chunks=10",
    ]
    usb = ["sync 2000 0 10000000", "sync 2000 5000000 15000000"]
    result = "\n".join(report(lines, usb))
    assert "-20.00  LS9 wake trigger=activation sent=true" in result
    assert "refilled after 10.00 ms" in result
    assert "estimated empty output -30.00 ms. No later chunks" in result
    assert result.count("Final drain") == 1
    assert "Final drain" not in "\n".join(report(lines[:-1], usb))
    lines[-1] = "startup id=11000000 us=1450000 ended chunks=11"
    assert "Later chunks arrived" in "\n".join(report(lines, usb))
