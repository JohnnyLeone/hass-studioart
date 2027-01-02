"""Integration tests: setup, entities, services and the config flow."""

from __future__ import annotations

from ipaddress import ip_address

import pytest
import voluptuous as vol
from homeassistant.components.media_player import (
    DATA_COMPONENT,
    MediaPlayerEntityFeature,
)
from homeassistant.config_entries import SOURCE_USER, SOURCE_ZEROCONF, ConfigEntryState
from homeassistant.const import CONF_HOST, CONF_PORT, STATE_UNAVAILABLE
from homeassistant.core import HomeAssistant
from homeassistant.data_entry_flow import FlowResultType
from homeassistant.exceptions import HomeAssistantError, ServiceValidationError
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers.service_info.zeroconf import ZeroconfServiceInfo
from pytest_homeassistant_custom_component.common import (
    MockConfigEntry,
    async_mock_service,
)

from custom_components.revox_studioart.api import RevoxError
from custom_components.revox_studioart.const import DOMAIN
from custom_components.revox_studioart.diagnostics import (
    async_get_config_entry_diagnostics,
)

from .conftest import HOST, PARTNER, SERIAL, make_state

# Every unique id the integration has shipped. Changing one orphans the
# user's entity (and its history), so this list must only ever grow.
EXPECTED_UNIQUE_IDS = {
    f"{SERIAL}_{key}"
    for key in (
        "media_player",
        "aux_trigger",
        "aux_high_sens",
        "loudness",
        "lr_swap",
        "autopoweron",
        "bassboost",
        "channel",
        "poweronsrc",
        "kleernet_band",
        "wifi_ssid",
        "wifi_rssi",
        "wifi_signal_dbm",
        "last_sample_rate",
        "multiroom_mode",
        "auto_firmware_updates",
        "wake",
        "standby_now",
        "ip",
        "brightness",
        "standby_remaining",
        "battery",
        "paired_speaker",
        "paired_battery",
        "maxvolume",
        "battery_charging",
        "paired_battery_charging",
        "kleernet_paired",
        "restart",
        "identify_paired",
        "kleernet_pair_mode",
        "kleernet_unpair",
    )
}


async def _setup(hass: HomeAssistant, entry: MockConfigEntry) -> None:
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()


def _entity_id(hass: HomeAssistant, platform: str, key: str) -> str:
    entity_id = er.async_get(hass).async_get_entity_id(
        platform, DOMAIN, f"{SERIAL}_{key}"
    )
    assert entity_id is not None, key
    return entity_id


async def test_setup_creates_all_entities_with_stable_ids(hass, client, entry):
    await _setup(hass, entry)
    assert entry.state is ConfigEntryState.LOADED
    client.start_events.assert_called_once()

    registry = er.async_get(hass)
    unique_ids = {
        e.unique_id for e in er.async_entries_for_config_entry(registry, entry.entry_id)
    }
    assert unique_ids == EXPECTED_UNIQUE_IDS

    await hass.config_entries.async_unload(entry.entry_id)
    await hass.async_block_till_done()
    assert entry.state is ConfigEntryState.NOT_LOADED
    client.stop_events.assert_awaited()


async def test_setup_retries_when_speaker_unreachable(hass, client, entry):
    client.async_get_state.side_effect = RevoxError("down")
    entry.add_to_hass(hass)
    await hass.config_entries.async_setup(entry.entry_id)
    assert entry.state is ConfigEntryState.SETUP_RETRY


async def test_entity_states(hass, client, entry):
    await _setup(hass, entry)
    player = hass.states.get(_entity_id(hass, "media_player", "media_player"))
    assert player.state == "idle"
    assert player.attributes["source"] == "Bluetooth"
    assert player.attributes["volume_level"] == 0.3
    assert hass.states.get(_entity_id(hass, "select", "poweronsrc")).state == (
        "Bluetooth"
    )
    assert hass.states.get(_entity_id(hass, "sensor", "battery")).state == "64"
    assert hass.states.get(_entity_id(hass, "sensor", "paired_battery")).state == "80"
    assert hass.states.get(_entity_id(hass, "sensor", "paired_speaker")).state == (
        "Buero2"
    )
    unpair = hass.states.get(_entity_id(hass, "button", "kleernet_unpair"))
    assert unpair.attributes["target_serial"] == "SAAD11958"


async def test_media_player_attributes_stay_lean(hass, client, entry):
    """Values with their own entity must not be repeated as attributes."""
    await _setup(hass, entry)
    player = hass.states.get(_entity_id(hass, "media_player", "media_player"))
    assert player.attributes["raw_source_index"] == 19
    for dropped in ("battery", "wifi_rssi", "paired_details", "ddms_state"):
        assert dropped not in player.attributes


async def test_unconfirmed_settings_are_assumed_state(hass, client, entry):
    await _setup(hass, entry)
    for platform, key in (("switch", "bassboost"), ("number", "maxvolume")):
        state = hass.states.get(_entity_id(hass, platform, key))
        assert state.attributes["assumed_state"] is True, key
    # a switch the speaker reports back is not
    loudness = hass.states.get(_entity_id(hass, "switch", "loudness"))
    assert "assumed_state" not in loudness.attributes


async def test_url_stream_and_wifi_signal(hass, client, entry):
    client.async_get_state.return_value = make_state(source=31, play_state=1)
    await _setup(hass, entry)
    player = hass.states.get(_entity_id(hass, "media_player", "media_player"))
    assert player.attributes["source"] == "URL stream"
    assert "URL stream" not in player.attributes["source_list"]
    await entry.runtime_data.async_refresh()
    enabled = client.async_get_state.await_args.kwargs["enabled"]
    assert "wifi_signal_dbm" in enabled
    assert not enabled.intersection({"multiroom_mode", "auto_firmware_updates"})
    callback = client.start_events.call_args.args[0]
    callback({"wifi_signal_dbm": -67})
    signal = hass.states.get(_entity_id(hass, "sensor", "wifi_signal_dbm"))
    assert signal.state == "-67"
    assert signal.attributes["unit_of_measurement"] == "dBm"
    assert hass.states.get(_entity_id(hass, "sensor", "wifi_rssi")).state == "Good"


async def test_opt_in_v44_controls_and_diagnostics(hass, client, entry):
    client.async_get_state.return_value = make_state(
        mcu_type=1,
        multiroom_mode=False,
        auto_firmware_updates=True,
        last_sample_rate=48000,
    )
    await _setup(hass, entry)
    registry = er.async_get(hass)
    for platform, key in (
        ("binary_sensor", "multiroom_mode"),
        ("binary_sensor", "auto_firmware_updates"),
        ("sensor", "last_sample_rate"),
        ("button", "wake"),
        ("button", "standby_now"),
    ):
        entity_id = _entity_id(hass, platform, key)
        assert registry.async_get(entity_id).disabled
        registry.async_update_entity(entity_id, disabled_by=None)
    await hass.config_entries.async_reload(entry.entry_id)
    await hass.async_block_till_done()
    await entry.runtime_data.async_refresh()
    enabled = client.async_get_state.await_args.kwargs["enabled"]
    assert {"multiroom_mode", "auto_firmware_updates"} <= enabled
    for key, value in (("multiroom_mode", "off"), ("auto_firmware_updates", "on")):
        assert hass.states.get(_entity_id(hass, "binary_sensor", key)).state == value
    assert (
        hass.states.get(_entity_id(hass, "sensor", "last_sample_rate")).state == "48000"
    )
    for key in ("wake", "standby_now"):
        command = getattr(client, key)
        command.assert_not_awaited()
        await hass.services.async_call(
            "button",
            "press",
            {"entity_id": _entity_id(hass, "button", key)},
            blocking=True,
        )
        command.assert_awaited_once_with()
    client.restart.assert_not_awaited()
    entry.runtime_data.async_set_updated_data(make_state(mcu_type=2))
    for key in ("wake", "standby_now"):
        assert (
            hass.states.get(_entity_id(hass, "button", key)).state == STATE_UNAVAILABLE
        )


async def test_diagnostics_redact_signed_media_links(hass, client, entry):
    url = "https://example.invalid/audio?authSig=PRIVATE"
    client.async_get_state.return_value = make_state(
        media_image_url=url, raw={"playback": {"url": url, "albumUrl": url}}
    )
    await _setup(hass, entry)
    diagnostics = await async_get_config_entry_diagnostics(hass, entry)
    assert "PRIVATE" not in str(diagnostics)


async def test_max_volume_readback_and_fallback(hass, client, entry):
    await _setup(hass, entry)
    entity_id = _entity_id(hass, "number", "maxvolume")
    client.async_get_state.return_value = make_state(max_volume=42)
    await entry.runtime_data.async_refresh()
    assert "maxvolume" in client.async_get_state.await_args.kwargs["enabled"]
    assert float(hass.states.get(entity_id).state) == 42
    assert "assumed_state" not in hass.states.get(entity_id).attributes
    client.async_get_state.return_value = make_state(max_volume=None)
    await entry.runtime_data.async_refresh()
    assert float(hass.states.get(entity_id).state) == 42
    assert hass.states.get(entity_id).attributes["assumed_state"] is True
    client.set_max_volume.assert_not_awaited()


@pytest.mark.parametrize("already_paired", [False, True])
async def test_b100_controls_follow_pairing(hass, client, entry, already_paired):
    sub = {"type": "B100", "ID": "TESTSUB01", "gain": 4, "phase": 25, "boost": 0}
    state = make_state(paired=[*make_state().paired, sub], bass_boost=False)
    if already_paired:
        client.async_get_state.return_value = state
    await _setup(hass, entry)
    client.async_get_state.return_value = state
    await entry.runtime_data.async_refresh()
    await hass.async_block_till_done()
    gain = _entity_id(hass, "number", "b100_gain")
    phase = _entity_id(hass, "number", "b100_phase")
    boost = _entity_id(hass, "switch", "bassboost")
    assert float(hass.states.get(gain).state) == -2
    assert float(hass.states.get(phase).state) == 45
    for entity, value, key, raw in ((gain, -1, "gain", 5), (phase, 90, "phase", 50)):
        await hass.services.async_call(
            "number", "set_value", {"entity_id": entity, "value": value}, blocking=True
        )
        client.set_b100.assert_awaited_with(state, key, raw)
    await hass.services.async_call(
        "switch", "turn_on", {"entity_id": boost}, blocking=True
    )
    client.set_b100.assert_awaited_with(state, "boost", 1)
    client.set_bass_boost.assert_not_awaited()
    client.async_get_state.return_value = make_state()
    await entry.runtime_data.async_refresh()
    assert hass.states.get(gain).state == STATE_UNAVAILABLE
    assert hass.states.get(phase).state == STATE_UNAVAILABLE
    assert await hass.config_entries.async_unload(entry.entry_id)


async def test_b100_crossover_is_opt_in_and_tracks_readback(hass, client, entry):
    sub = {"type": "B100", "ID": "TESTSUB01", "cross": 14, "boost": 0}
    state = make_state(mcu_type=1, paired=[sub])
    client.async_get_state.return_value = state
    await _setup(hass, entry)
    entity_id = _entity_id(hass, "number", "b100_cross")
    registry = er.async_get(hass)
    assert registry.async_get(entity_id).disabled
    registry.async_update_entity(entity_id, disabled_by=None)
    await hass.config_entries.async_reload(entry.entry_id)
    await hass.async_block_till_done()
    reading = hass.states.get(entity_id)
    assert float(reading.state) == 50
    assert reading.attributes["unit_of_measurement"] == "Hz"
    assert reading.attributes["code"] == 14
    assert (reading.attributes["min"], reading.attributes["max"]) == (40, 200)
    client.set_b100.assert_not_awaited()
    await hass.services.async_call(
        "number", "set_value", {"entity_id": entity_id, "value": 79}, blocking=True
    )
    client.set_b100.assert_awaited_once_with(state, "cross", 42)
    client.set_bass_boost.assert_not_awaited()
    for raw, hz in ((42, 79), (70, 123), (14, 50)):
        client.async_get_state.return_value = make_state(
            mcu_type=1, paired=[{**sub, "cross": raw}]
        )
        await entry.runtime_data.async_refresh()
        reading = hass.states.get(entity_id)
        assert (float(reading.state), reading.attributes["code"]) == (hz, raw)
    client.async_get_state.return_value = make_state(mcu_type=2, paired=[sub])
    await entry.runtime_data.async_refresh()
    assert hass.states.get(entity_id).state == STATE_UNAVAILABLE


async def test_bass_boost_uses_device_readback(hass, client, entry):
    client.async_get_state.return_value = make_state(bass_boost=True)
    await _setup(hass, entry)
    switch = _entity_id(hass, "switch", "bassboost")
    assert hass.states.get(switch).state == "on"
    assert "assumed_state" not in hass.states.get(switch).attributes
    client.async_get_state.return_value = make_state(bass_boost=False)
    await entry.runtime_data.async_refresh()
    assert hass.states.get(switch).state == "off"


def _device(registry, entry):
    """The speaker's device, with the lookup the running Home Assistant has."""
    if hasattr(registry, "async_get_device_by_identifier"):
        return registry.async_get_device_by_identifier((DOMAIN, SERIAL), entry.entry_id)
    return registry.async_get_device(identifiers={(DOMAIN, SERIAL)})


async def test_device_registry_follows_firmware_and_name(hass, client, entry):
    await _setup(hass, entry)
    registry = dr.async_get(hass)
    device = _device(registry, entry)
    assert device.sw_version == "V3957 / Controller V44"

    client.async_get_state.return_value = make_state(
        firmware_ls9="V4001", name="Kitchen"
    )
    await entry.runtime_data.async_refresh()
    await hass.async_block_till_done()
    device = _device(registry, entry)
    assert device.sw_version == "V4001 / Controller V44"
    assert device.name == "Kitchen"

    # A change in the radio firmware alone should refresh the device card.
    client.async_get_state.return_value = make_state(
        firmware_ls9="V4001", name="Kitchen", firmware_kleernet="V3"
    )
    await entry.runtime_data.async_refresh()
    device = _device(registry, entry)
    assert device.sw_version == "V4001 / Controller V44 / Kleernet V3"

    # a poll without firmware (e.g. mid-update) leaves the card alone
    client.async_get_state.return_value = make_state(firmware_ls9=None)
    await entry.runtime_data.async_refresh()
    device = _device(registry, entry)
    assert device.sw_version == "V4001 / Controller V44 / Kleernet V3"


async def test_battery_holds_last_soc_while_charging(hass, client, entry):
    await _setup(hass, entry)
    coordinator = entry.runtime_data
    battery = _entity_id(hass, "sensor", "battery")

    coordinator.async_set_updated_data(make_state(battery=None, battery_charging=True))
    await hass.async_block_till_done()
    state = hass.states.get(battery)
    assert state.state == "64"
    assert state.attributes["charging"] is True
    assert state.attributes["soc_is_last_known"] is True


async def test_partner_entities_unavailable_without_partner(hass, client, entry):
    client.async_get_state.return_value = make_state(paired=[])
    await _setup(hass, entry)
    for platform, key in (
        ("sensor", "paired_speaker"),
        ("sensor", "paired_battery"),
        ("binary_sensor", "paired_battery_charging"),
        ("button", "kleernet_unpair"),
    ):
        state = hass.states.get(_entity_id(hass, platform, key))
        assert state.state == STATE_UNAVAILABLE, key
    paired = hass.states.get(_entity_id(hass, "binary_sensor", "kleernet_paired"))
    assert paired.state == "off"


async def test_commands_reach_the_client(hass, client, entry):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")

    await hass.services.async_call(
        "media_player",
        "volume_set",
        {"entity_id": player, "volume_level": 0.42},
        blocking=True,
    )
    client.set_volume.assert_awaited_once_with(42)

    await hass.services.async_call(
        "media_player",
        "select_source",
        {"entity_id": player, "source": "Analog IN"},
        blocking=True,
    )
    client.select_source_id.assert_awaited_once_with(25)

    await hass.services.async_call(
        "select",
        "select_option",
        {"entity_id": _entity_id(hass, "select", "kleernet_band"), "option": "5.8 GHz"},
        blocking=True,
    )
    client.set_kleernet_band.assert_awaited_once_with(3)

    await hass.services.async_call(
        "switch",
        "turn_on",
        {"entity_id": _entity_id(hass, "switch", "loudness")},
        blocking=True,
    )
    client.set_loudness.assert_awaited_once_with(True)


async def test_unknown_source_is_rejected(hass, client, entry):
    await _setup(hass, entry)
    with pytest.raises(ServiceValidationError) as err:
        await hass.services.async_call(
            "media_player",
            "select_source",
            {
                "entity_id": _entity_id(hass, "media_player", "media_player"),
                "source": "Tape",
            },
            blocking=True,
        )
    assert err.value.translation_key == "unknown_source"
    assert 'Unknown source "Tape"' in str(err.value)


async def test_command_failure_is_a_readable_error(hass, client, entry):
    await _setup(hass, entry)
    client.set_bass_boost.side_effect = RevoxError("connection refused")
    switch = _entity_id(hass, "switch", "bassboost")
    with pytest.raises(HomeAssistantError, match="connection refused") as err:
        await hass.services.async_call(
            "switch", "turn_on", {"entity_id": switch}, blocking=True
        )
    assert err.value.translation_key == "command_failed"
    assert str(err.value) == f"Command to {HOST} failed: connection refused"
    # a failed command must not flip the optimistic state
    assert hass.states.get(switch).state == "off"


async def test_play_pause_is_optimistic(hass, client, entry):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    await hass.services.async_call(
        "media_player", "media_play", {"entity_id": player}, blocking=True
    )
    client.play.assert_awaited_once()
    assert hass.states.get(player).state == "playing"

    # once confirmed, a change made elsewhere shows immediately
    coordinator = entry.runtime_data
    coordinator.async_set_updated_data(make_state(play_state=1))
    coordinator.async_set_updated_data(make_state(play_state=2))
    await hass.async_block_till_done()
    assert hass.states.get(player).state == "paused"


# -- services ----------------------------------------------------------------


async def test_standby_timer(hass, client, entry):
    client.async_get_state.return_value = make_state(
        standby_timer=0, standby_remaining=0
    )
    await _setup(hass, entry)
    sensor = _entity_id(hass, "sensor", "standby_remaining")
    assert hass.states.get(sensor).state == "0"
    client.async_get_state.return_value = make_state(
        standby_timer=60, standby_remaining=59
    )
    await hass.services.async_call(
        DOMAIN,
        "start_standby_timer",
        {"entry_id": entry.entry_id, "minutes": "60"},
        blocking=True,
    )
    await hass.async_block_till_done()
    client.start_standby_timer.assert_awaited_once_with(60)
    state = hass.states.get(sensor)
    assert state.state == "59"
    assert state.attributes["delay_minutes"] == 60
    for minutes in (0, 15.5, 90, 65535):
        with pytest.raises(vol.Invalid):
            await hass.services.async_call(
                DOMAIN,
                "start_standby_timer",
                {"entry_id": entry.entry_id, "minutes": minutes},
                blocking=True,
            )
    client.start_standby_timer.assert_awaited_once()


async def test_cancel_standby_timer(hass, client, entry):
    client.async_get_state.return_value = make_state(
        standby_timer=60, standby_remaining=59
    )
    await _setup(hass, entry)
    sensor = _entity_id(hass, "sensor", "standby_remaining")
    assert hass.states.get(sensor).state == "59"
    client.async_get_state.return_value = make_state(
        standby_timer=0, standby_remaining=0
    )
    await hass.services.async_call(
        DOMAIN, "cancel_standby_timer", {"entry_id": entry.entry_id}, blocking=True
    )
    await hass.async_block_till_done()
    client.cancel_standby_timer.assert_awaited_once_with()
    client.start_standby_timer.assert_not_awaited()
    client.standby.assert_not_awaited()
    state = hass.states.get(sensor)
    assert state.state == "0"
    assert state.attributes["delay_minutes"] == 0


async def test_unpair_service_uses_the_bound_partner(hass, client, entry):
    await _setup(hass, entry)
    await hass.services.async_call(
        DOMAIN, "unpair_speaker", {"entry_id": entry.entry_id}, blocking=True
    )
    client.kleernet_unpair.assert_awaited_once_with("SAAD11958")


async def test_unpair_service_rejects_unknown_serial(hass, client, entry):
    await _setup(hass, entry)
    with pytest.raises(ServiceValidationError, match="SNOPE0000 is not paired"):
        await hass.services.async_call(
            DOMAIN,
            "unpair_speaker",
            {"entry_id": entry.entry_id, "serial": "SNOPE0000"},
            blocking=True,
        )
    client.kleernet_unpair.assert_not_awaited()


async def test_service_never_guesses_between_speakers(hass, client, entry):
    await _setup(hass, entry)
    other = MockConfigEntry(
        domain=DOMAIN, unique_id="SOTHER", data={CONF_HOST: "192.0.2.11"}
    )
    await _setup(hass, other)
    with pytest.raises(ServiceValidationError):
        await hass.services.async_call(
            DOMAIN, "unpair_speaker", {"entry_id": "bogus"}, blocking=True
        )
    client.kleernet_unpair.assert_not_awaited()


async def test_send_command_validation(hass, client, entry):
    await _setup(hass, entry)
    # nothing to send
    with pytest.raises(Exception, match="at least one"):
        await hass.services.async_call(
            DOMAIN, "send_command", {"entry_id": entry.entry_id}, blocking=True
        )
    # incomplete binary triple
    with pytest.raises(Exception, match="must be given together"):
        await hass.services.async_call(
            DOMAIN,
            "send_command",
            {"entry_id": entry.entry_id, "bin_group": 2},
            blocking=True,
        )
    await hass.services.async_call(
        DOMAIN,
        "send_command",
        {"entry_id": entry.entry_id, "bin_group": 2, "bin_cmd": 91, "bin_value": 1},
        blocking=True,
    )
    client.async_set_bin.assert_awaited_once_with(2, 91, 1)


# -- config flow -------------------------------------------------------------


async def test_user_flow(hass, client):
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": SOURCE_USER}
    )
    assert result["type"] is FlowResultType.FORM
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_HOST: HOST}
    )
    assert result["type"] is FlowResultType.CREATE_ENTRY
    assert result["result"].unique_id == SERIAL
    assert result["data"] == {CONF_HOST: HOST, CONF_PORT: 50007}


async def test_user_flow_cannot_connect(hass, client):
    client.async_get_state.side_effect = RevoxError("down")
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": SOURCE_USER}
    )
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_HOST: HOST}
    )
    assert result["errors"] == {"base": "cannot_connect"}


async def test_reconfigure_updates_host(hass, client, entry):
    await _setup(hass, entry)
    result = await entry.start_reconfigure_flow(hass)
    assert result["type"] is FlowResultType.FORM
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_HOST: "192.0.2.99"}
    )
    assert result["reason"] == "reconfigure_successful"
    assert entry.data[CONF_HOST] == "192.0.2.99"


async def test_reconfigure_refuses_a_different_speaker(hass, client, entry):
    await _setup(hass, entry)
    result = await entry.start_reconfigure_flow(hass)
    client.async_get_state.return_value = make_state(serial="SOTHER")
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_HOST: "192.0.2.99"}
    )
    assert result["reason"] == "wrong_device"
    assert entry.data[CONF_HOST] == HOST


def _discovery(host: str = HOST, model: str = "RevoxA100") -> ZeroconfServiceInfo:
    return ZeroconfServiceInfo(
        ip_address=ip_address(host),
        ip_addresses=[ip_address(host)],
        port=7000,
        hostname="Buero1.local.",
        type="_raop._tcp.local.",
        name="AABBCCDDEEFF@Buero1._raop._tcp.local.",
        properties={"am": model},
    )


async def test_zeroconf_discovery_and_confirm(hass, client):
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": SOURCE_ZEROCONF}, data=_discovery()
    )
    assert result["type"] is FlowResultType.FORM
    assert result["step_id"] == "confirm"
    result = await hass.config_entries.flow.async_configure(result["flow_id"], {})
    assert result["type"] is FlowResultType.CREATE_ENTRY
    assert result["title"] == "Buero1"
    assert result["result"].unique_id == SERIAL


async def test_zeroconf_ignores_other_airplay_devices(hass, client):
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": SOURCE_ZEROCONF}, data=_discovery(model="AppleTV6,2")
    )
    assert result["reason"] == "not_studioart"
    client.async_get_state.assert_not_awaited()


async def test_zeroconf_updates_host_of_known_speaker(hass, client, entry):
    await _setup(hass, entry)
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": SOURCE_ZEROCONF}, data=_discovery("192.0.2.77")
    )
    assert result["reason"] == "already_configured"
    assert entry.data[CONF_HOST] == "192.0.2.77"


async def test_zeroconf_cannot_connect(hass, client):
    client.async_get_state.side_effect = RevoxError("down")
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": SOURCE_ZEROCONF}, data=_discovery()
    )
    assert result["reason"] == "cannot_connect"


async def test_skip_buttons_follow_the_source(hass, client, entry):
    from homeassistant.components.media_player import MediaPlayerEntityFeature

    skip = MediaPlayerEntityFeature.NEXT_TRACK | MediaPlayerEntityFeature.PREVIOUS_TRACK
    client.async_get_state.return_value = make_state(source=19, play_state=1)
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    assert not hass.states.get(player).attributes["supported_features"] & skip

    client.async_get_state.return_value = make_state(source=4, play_state=1)
    await entry.runtime_data.async_refresh()
    await hass.async_block_till_done()
    assert hass.states.get(player).attributes["supported_features"] & skip == skip

    await hass.services.async_call(
        "media_player", "media_next_track", {"entity_id": player}, blocking=True
    )
    client.next_track.assert_awaited_once()
    await hass.services.async_call(
        "media_player", "media_previous_track", {"entity_id": player}, blocking=True
    )
    client.previous_track.assert_awaited_once()


async def test_dlna_source_is_display_only(hass, client, entry):
    client.async_get_state.return_value = make_state(source=2, play_state=1)
    await _setup(hass, entry)
    player = hass.states.get(_entity_id(hass, "media_player", "media_player"))
    assert player.attributes["source"] == "DLNA"
    assert "DLNA" not in player.attributes["source_list"]


async def test_paired_a100_and_b100_are_shown_and_unpaired_separately(
    hass, client, entry
):
    # The B100 listed first must not hide or replace the speaker partner.
    sub = {"type": "B100", "ID": "TESTSUB01", "version": 15, "channel": 3}
    state = make_state(paired=[sub, *make_state().paired])
    client.async_get_state.return_value = state
    await _setup(hass, entry)

    speaker = hass.states.get(_entity_id(hass, "sensor", "paired_speaker"))
    assert speaker.attributes["serial"] == PARTNER["ID"]
    assert speaker.attributes["all_paired"][0] == "B100"
    b100 = hass.states.get(_entity_id(hass, "sensor", "paired_b100"))
    assert b100.state == "B100"
    assert (b100.attributes["serial"], b100.attributes["version"]) == ("TESTSUB01", 15)
    paired = hass.states.get(_entity_id(hass, "binary_sensor", "kleernet_paired"))
    assert paired.attributes["partner_serial"] == PARTNER["ID"]
    assert paired.attributes["b100_serial"] == "TESTSUB01"

    unpair_speaker = _entity_id(hass, "button", "kleernet_unpair")
    unpair_b100 = _entity_id(hass, "button", "b100_unpair")
    assert hass.states.get(unpair_speaker).attributes["target_serial"] == PARTNER["ID"]
    assert hass.states.get(unpair_b100).attributes["target_serial"] == "TESTSUB01"
    for entity_id, serial in (
        (unpair_speaker, PARTNER["ID"]),
        (unpair_b100, "TESTSUB01"),
    ):
        client.kleernet_unpair.reset_mock()
        await hass.services.async_call(
            "button", "press", {"entity_id": entity_id}, blocking=True
        )
        client.kleernet_unpair.assert_awaited_once_with(serial)

    # The action defaults to the speaker partner, not the subwoofer.
    client.kleernet_unpair.reset_mock()
    await hass.services.async_call(
        DOMAIN, "unpair_speaker", {"entry_id": entry.entry_id}, blocking=True
    )
    client.kleernet_unpair.assert_awaited_once_with(PARTNER["ID"])

    # With only the B100 left, the speaker controls go unavailable.
    client.async_get_state.return_value = make_state(paired=[sub])
    await entry.runtime_data.async_refresh()
    assert hass.states.get(unpair_speaker).state == STATE_UNAVAILABLE
    assert hass.states.get(unpair_b100).state != STATE_UNAVAILABLE
    assert (
        hass.states.get(_entity_id(hass, "sensor", "paired_speaker")).state
        == STATE_UNAVAILABLE
    )
    client.async_get_state.return_value = make_state(paired=[])
    await entry.runtime_data.async_refresh()
    assert hass.states.get(unpair_b100).state == STATE_UNAVAILABLE
    assert (
        hass.states.get(_entity_id(hass, "sensor", "paired_b100")).state
        == STATE_UNAVAILABLE
    )


async def _media_player_call(hass, entity_id, service):
    await hass.services.async_call(
        "media_player", service, {"entity_id": entity_id}, blocking=True
    )


async def test_media_player_leaves_power_to_the_speaker(hass, client, entry):
    """No turn on/off, even with V44: the speaker handles standby itself."""
    for mcu_type in (1, 2):
        client.async_get_state.return_value = make_state(mcu_type=mcu_type)
        if mcu_type == 1:
            await _setup(hass, entry)
        else:
            entry.runtime_data.async_set_updated_data(make_state(mcu_type=2))
        state = hass.states.get(_entity_id(hass, "media_player", "media_player"))
        features = state.attributes["supported_features"]
        assert not features & MediaPlayerEntityFeature.TURN_ON
        assert not features & MediaPlayerEntityFeature.TURN_OFF
        # Toggles in the frontend: no assumed_state.
        assert "assumed_state" not in state.attributes


async def test_play_pause_toggle_and_both_actions(hass, client, entry):
    client.async_get_state.return_value = make_state(play_state=0)
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    await _media_player_call(hass, player, "media_play")
    client.play.assert_awaited_once_with()
    await _media_player_call(hass, player, "media_pause")
    client.pause.assert_awaited_once_with()
    await _media_player_call(hass, player, "media_play_pause")
    assert client.play.await_count == 2


TTS_URL = "http://192.0.2.1/api/tts_proxy/abc.mp3"


def _add_music_assistant_player(hass, name="Buero1", key="ls9"):
    """A Music Assistant media player as ls9-player's Sendspin player shows up."""
    ma_entry = MockConfigEntry(domain="music_assistant", title="Music Assistant")
    ma_entry.add_to_hass(hass)
    device = dr.async_get(hass).async_get_or_create(
        config_entry_id=ma_entry.entry_id,
        identifiers={("music_assistant", key)},
        manufacturer="Revox",
        model="STUDIOART A100",
        name=name,
    )
    entity = er.async_get(hass).async_get_or_create(
        "media_player", "music_assistant", key, device_id=device.id
    )
    return entity.entity_id


async def _play_media(hass, entity_id, **kwargs):
    """Call the entity's play_media; return the play_media calls it makes."""
    calls = async_mock_service(hass, "media_player", "play_media")
    entity = hass.data[DATA_COMPONENT].get_entity(entity_id)
    await entity.async_play_media("music", TTS_URL, **kwargs)
    return [dict(c.data) for c in calls]


async def test_announcement_goes_to_the_playing_sendspin_player(hass, client, entry):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    ma = _add_music_assistant_player(hass)
    hass.states.async_set(ma, "playing")

    extra = {"announce_volume": 40}
    calls = await _play_media(hass, player, announce=True, extra=extra)
    assert calls == [
        {
            "entity_id": ma,
            "media_content_id": TTS_URL,
            "media_content_type": "music",
            "announce": True,
            "extra": extra,
        }
    ]
    client.play_url.assert_not_awaited()


async def test_announcement_goes_to_an_idle_sendspin_player_too(hass, client, entry):
    """Idle or off: Music Assistant still plays its chime at its volume."""
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    ma = _add_music_assistant_player(hass)
    for idle in ("idle", "off", "paused"):
        hass.states.async_set(ma, idle)
        calls = await _play_media(hass, player, announce=True)
        assert [c["entity_id"] for c in calls] == [ma], idle
    client.play_url.assert_not_awaited()


async def test_announcement_plays_here_when_sendspin_is_unavailable(
    hass, client, entry
):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    ma = _add_music_assistant_player(hass)
    for gone in ("unavailable", "unknown"):
        hass.states.async_set(ma, gone)
        assert await _play_media(hass, player, announce=True) == []
    assert client.play_url.await_count == 2


async def test_plain_media_and_unclear_matches_play_here(hass, client, entry):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    ma = _add_music_assistant_player(hass)
    hass.states.async_set(ma, "playing")

    # Not an announcement: played on the speaker as asked.
    assert await _play_media(hass, player) == []
    client.play_url.assert_awaited_once_with(TTS_URL)

    # Two players that could be this speaker: no guessing.
    other = _add_music_assistant_player(hass, key="ls9-second")
    hass.states.async_set(other, "playing")
    assert await _play_media(hass, player, announce=True) == []
    assert client.play_url.await_count == 2

    # Another speaker's player is no match.
    er.async_get(hass).async_remove(other)
    renamed = _add_music_assistant_player(hass, name="Buero2", key="ls9-b2")
    hass.states.async_set(renamed, "playing")
    calls = await _play_media(hass, player, announce=True)
    assert [c["entity_id"] for c in calls] == [ma]


# -- state after errors and restarts -----------------------------------------


async def _mute(hass, entity_id, muted):
    await hass.services.async_call(
        "media_player",
        "volume_mute",
        {"entity_id": entity_id, "is_volume_muted": muted},
        blocking=True,
    )


async def test_mute_and_unmute_restore_the_volume(hass, client, entry):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    client.async_get_state.return_value = make_state(volume=0)
    await _mute(hass, player, True)
    client.set_volume.assert_awaited_once_with(0)
    assert hass.states.get(player).attributes["is_volume_muted"] is True
    await _mute(hass, player, False)
    client.set_volume.assert_awaited_with(30)


async def test_unmute_leaves_an_unmuted_speaker_alone(hass, client, entry):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    await _mute(hass, player, False)
    client.set_volume.assert_not_awaited()


async def test_bass_boost_fallback_keeps_the_last_readback(hass, client, entry):
    client.async_get_state.return_value = make_state(bass_boost=True)
    await _setup(hass, entry)
    switch = _entity_id(hass, "switch", "bassboost")
    client.async_get_state.return_value = make_state(bass_boost=None)
    await entry.runtime_data.async_refresh()
    state = hass.states.get(switch)
    assert state.state == "on"
    assert state.attributes["assumed_state"] is True


async def test_battery_level_survives_a_restart_without_reading(hass, client, entry):
    await _setup(hass, entry)
    battery = _entity_id(hass, "sensor", "paired_battery")
    client.async_get_state.return_value = make_state(paired=[])
    await entry.runtime_data.async_refresh()
    assert hass.states.get(battery).state == STATE_UNAVAILABLE
    await hass.config_entries.async_reload(entry.entry_id)
    await hass.async_block_till_done()
    client.async_get_state.return_value = make_state(
        paired=[{**PARTNER, "battery": 254}]
    )
    await entry.runtime_data.async_refresh()
    state = hass.states.get(battery)
    assert state.state == "80"
    assert state.attributes["soc_is_last_known"] is True


async def test_push_does_not_hide_a_failed_poll(hass, client, entry):
    """The event port can stay up while the control port is gone."""
    await _setup(hass, entry)
    coordinator = entry.runtime_data
    battery = _entity_id(hass, "sensor", "battery")
    push = client.start_events.call_args.args[0]
    client.async_get_state.side_effect = RevoxError("down")
    await coordinator.async_refresh()
    assert hass.states.get(battery).state == STATE_UNAVAILABLE

    push({"wifi_signal_dbm": -67})
    assert not coordinator.last_update_success
    assert hass.states.get(battery).state == STATE_UNAVAILABLE

    client.async_get_state.side_effect = None
    await coordinator.async_refresh()
    assert hass.states.get(battery).state == "64"


async def test_push_updates_state_and_confirms_with_a_poll(hass, client, entry):
    await _setup(hass, entry)
    push = client.start_events.call_args.args[0]
    client.async_get_state.return_value = make_state(volume=40, source=25)
    push({"volume": 40, "_activity": True})
    player = _entity_id(hass, "media_player", "media_player")
    assert hass.states.get(player).attributes["volume_level"] == 0.4
    await hass.async_block_till_done()
    assert hass.states.get(player).attributes["source"] == "Analog IN"


async def test_failed_play_restores_the_real_state(hass, client, entry):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    client.play.side_effect = RevoxError("down")
    with pytest.raises(HomeAssistantError):
        await _media_player_call(hass, player, "media_play")
    assert hass.states.get(player).state == "idle"


async def test_diagnostics_redact_identity(hass, client, entry):
    client.async_get_state.return_value = make_state(
        raw={"device": {"Name": "Buero1", "IP": HOST, "SN": SERIAL, "SSID": "mynet"}}
    )
    await _setup(hass, entry)
    text = str(await async_get_config_entry_diagnostics(hass, entry))
    for private in ("Buero", HOST, SERIAL, PARTNER["ID"], "mynet", "AA:BB"):
        assert private not in text


async def test_quick_unmute_before_readback_still_restores(hass, client, entry):
    await _setup(hass, entry)
    player = _entity_id(hass, "media_player", "media_player")
    await entry.runtime_data.async_request_refresh()  # next refresh is deferred
    await _mute(hass, player, True)
    await _mute(hass, player, False)
    assert [c.args[0] for c in client.set_volume.await_args_list] == [0, 30]


@pytest.mark.parametrize("serials", [["TESTSUB01"], ["TESTSUB01", "TESTSUB02"]])
async def test_unpair_service_needs_a_serial_for_a_b100(hass, client, entry, serials):
    subs = [{"type": "B100", "ID": serial} for serial in serials]
    client.async_get_state.return_value = make_state(paired=subs)
    await _setup(hass, entry)
    for data in ({}, {"serial": " "}):
        with pytest.raises(ServiceValidationError, match="TESTSUB01") as err:
            await hass.services.async_call(
                DOMAIN,
                "unpair_speaker",
                {"entry_id": entry.entry_id, **data},
                blocking=True,
            )
        assert err.value.translation_key == "unpair_b100_needs_serial"
    client.kleernet_unpair.assert_not_awaited()

    await hass.services.async_call(
        DOMAIN,
        "unpair_speaker",
        {"entry_id": entry.entry_id, "serial": "TESTSUB01"},
        blocking=True,
    )
    client.kleernet_unpair.assert_awaited_once_with("TESTSUB01")
