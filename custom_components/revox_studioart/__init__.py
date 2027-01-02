"""The Revox STUDIOART integration."""

from __future__ import annotations

import homeassistant.helpers.config_validation as cv
import voluptuous as vol
from homeassistant.config_entries import ConfigEntryState
from homeassistant.const import CONF_HOST, CONF_PORT, Platform
from homeassistant.core import HomeAssistant, ServiceCall
from homeassistant.exceptions import ServiceValidationError
from homeassistant.helpers.typing import ConfigType

from .api import STANDBY_MINUTES, RevoxStudioArtClient
from .const import DEFAULT_PORT, DOMAIN, UNPAIR_SETTLE_SECONDS
from .coordinator import RevoxConfigEntry, RevoxCoordinator

PLATFORMS: list[Platform] = [
    Platform.MEDIA_PLAYER,
    Platform.SWITCH,
    Platform.SELECT,
    Platform.SENSOR,
    Platform.BINARY_SENSOR,
    Platform.NUMBER,
    Platform.BUTTON,
]

CONFIG_SCHEMA = cv.config_entry_only_config_schema(DOMAIN)

SERVICE_SEND_COMMAND = "send_command"
SERVICE_START_STANDBY_TIMER = "start_standby_timer"
SERVICE_CANCEL_STANDBY_TIMER = "cancel_standby_timer"
SERVICE_UNPAIR_SPEAKER = "unpair_speaker"

# all three bin_* fields or none
_BIN = "binary set"
_BIN_MSG = "bin_group, bin_cmd and bin_value must be given together"
_SEND_SCHEMA = vol.All(
    vol.Schema(
        {
            vol.Required("entry_id"): cv.string,
            vol.Optional("ascii"): cv.string,  # "volume 40" -> `cmd volume 40`
            vol.Optional("raw"): cv.string,  # "SETLEFT" -> "SETLEFT\r\n"
            vol.Inclusive("bin_group", _BIN, msg=_BIN_MSG): vol.All(
                vol.Coerce(int), vol.Range(min=0, max=65535)
            ),
            vol.Inclusive("bin_cmd", _BIN, msg=_BIN_MSG): vol.All(
                vol.Coerce(int), vol.Range(min=0, max=255)
            ),
            vol.Inclusive("bin_value", _BIN, msg=_BIN_MSG): vol.All(
                vol.Coerce(int), vol.Range(min=0, max=255)
            ),
        }
    ),
    cv.has_at_least_one_key("ascii", "raw", "bin_group"),
)

_TIMER_SCHEMA = vol.Schema(
    {
        vol.Required("entry_id"): cv.string,
        vol.Required("minutes"): vol.All(
            vol.Any(int, str), vol.Coerce(int), vol.In(STANDBY_MINUTES)
        ),
    }
)

# Unpair a Kleernet partner. `serial` is optional: with a single speaker bound
# (the normal case) it is looked up from the device, so nothing is hardcoded.
# A B100 is only unpaired when its serial is given.
_UNPAIR_SCHEMA = vol.Schema(
    {
        vol.Required("entry_id"): cv.string,
        vol.Optional("serial"): cv.string,
    }
)


async def async_setup(hass: HomeAssistant, config: ConfigType) -> bool:
    """Register the integration's services."""

    async def _handle_send(call: ServiceCall) -> None:
        coordinator = _resolve_coordinator(hass, call.data["entry_id"])
        client = coordinator.client
        data = call.data
        if "ascii" in data:
            await coordinator.async_command(client.async_send_cmd(data["ascii"]))
        if "raw" in data:
            await coordinator.async_command(client.async_send_raw_ascii(data["raw"]))
        if "bin_group" in data:
            await coordinator.async_command(
                client.async_set_bin(
                    data["bin_group"], data["bin_cmd"], data["bin_value"]
                )
            )

    async def _handle_timer(call: ServiceCall) -> None:
        coordinator = _resolve_coordinator(hass, call.data["entry_id"])
        await coordinator.async_command(
            coordinator.client.start_standby_timer(call.data["minutes"])
        )

    async def _handle_cancel_timer(call: ServiceCall) -> None:
        coordinator = _resolve_coordinator(hass, call.data["entry_id"])
        await coordinator.async_command(coordinator.client.cancel_standby_timer())

    async def _handle_unpair(call: ServiceCall) -> None:
        coordinator = _resolve_coordinator(hass, call.data["entry_id"])
        state = coordinator.data
        bound = [p["ID"] for p in (state.kleernet_partners if state else [])]

        serial = (call.data.get("serial") or "").strip().upper()
        if not serial:
            # Default to the bound speaker, but only when it is unambiguous.
            # A paired B100 is never the default and does not make the
            # speaker partner ambiguous.
            partner = state.unpair_speaker_target if state else None
            if partner is None:
                if bound and all(
                    p.get("type") == "B100" for p in state.kleernet_partners
                ):
                    raise ServiceValidationError(
                        translation_domain=DOMAIN,
                        translation_key="unpair_b100_needs_serial",
                        translation_placeholders={"paired": ", ".join(bound)},
                    )
                if bound:
                    raise ServiceValidationError(
                        translation_domain=DOMAIN,
                        translation_key="unpair_several_partners",
                        translation_placeholders={"paired": ", ".join(bound)},
                    )
                raise ServiceValidationError(
                    translation_domain=DOMAIN, translation_key="unpair_no_partner"
                )
            serial = partner["ID"]
        elif bound and serial not in bound:
            raise ServiceValidationError(
                translation_domain=DOMAIN,
                translation_key="unpair_serial_not_paired",
                translation_placeholders={"serial": serial, "paired": ", ".join(bound)},
            )

        await coordinator.async_command(
            coordinator.client.kleernet_unpair(serial), settle=UNPAIR_SETTLE_SECONDS
        )

    hass.services.async_register(
        DOMAIN, SERVICE_SEND_COMMAND, _handle_send, schema=_SEND_SCHEMA
    )
    hass.services.async_register(
        DOMAIN, SERVICE_START_STANDBY_TIMER, _handle_timer, schema=_TIMER_SCHEMA
    )
    hass.services.async_register(
        DOMAIN,
        SERVICE_CANCEL_STANDBY_TIMER,
        _handle_cancel_timer,
        schema=vol.Schema({vol.Required("entry_id"): cv.string}),
    )
    hass.services.async_register(
        DOMAIN, SERVICE_UNPAIR_SPEAKER, _handle_unpair, schema=_UNPAIR_SCHEMA
    )
    return True


def _resolve_coordinator(hass: HomeAssistant, entry_id: str) -> RevoxCoordinator:
    """Return the coordinator for ``entry_id``.

    An unknown id still resolves when exactly one speaker is loaded (the
    pre-0.10 behaviour, kept for old automations) — but never guesses between
    several, since a command such as unpair must not hit the wrong speaker.
    """
    entry = hass.config_entries.async_get_entry(entry_id)
    if entry is None or entry.domain != DOMAIN:
        loaded = hass.config_entries.async_loaded_entries(DOMAIN)
        if len(loaded) != 1:
            raise ServiceValidationError(
                translation_domain=DOMAIN,
                translation_key="invalid_config_entry",
                translation_placeholders={"entry_id": entry_id},
            )
        entry = loaded[0]
    if entry.state is not ConfigEntryState.LOADED:
        raise ServiceValidationError(
            translation_domain=DOMAIN,
            translation_key="entry_not_loaded",
            translation_placeholders={"name": entry.title},
        )
    return entry.runtime_data


async def async_setup_entry(hass: HomeAssistant, entry: RevoxConfigEntry) -> bool:
    """Set up Revox STUDIOART from a config entry."""
    host = entry.data[CONF_HOST]
    port = entry.data.get(CONF_PORT, DEFAULT_PORT)

    client = RevoxStudioArtClient(host, port)
    coordinator = RevoxCoordinator(hass, entry, client)
    await coordinator.async_config_entry_first_refresh()

    # live push updates from the speaker's event channel (port 7777); the
    # unload hook also runs if platform setup below fails
    coordinator.start_events()
    entry.async_on_unload(coordinator.async_stop_events)

    entry.runtime_data = coordinator
    await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)
    return True


async def async_unload_entry(hass: HomeAssistant, entry: RevoxConfigEntry) -> bool:
    """Unload a config entry."""
    return await hass.config_entries.async_unload_platforms(entry, PLATFORMS)
