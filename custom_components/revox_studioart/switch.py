"""Switches for Revox STUDIOART (DSP / behaviour toggles).

The following toggles use binary set commands confirmed in the packet
capture of the StudioART app and partially verified on a live speaker (see
docs/PROTOCOL.md for the triplet table):

  * Loudness                  get 0x34 / set 0x36        (device-verified)
  * Aux-In trigger            set 0x9E INVERTED, state = Kleernet "DisAutoAux"
                              (device-verified; inversion handled in the client)
  * Aux-In high sensitivity   get 0x41 / set 0x43        (device-verified)
  * Switch L/R channel        set 0x62 (state = multi-room "LRreverse")
  * Auto power on             set 0x5B (state = device "AutoPowerOn")

Bass boost uses a targeted B100 write when paired and ASCII otherwise.
"""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Any

from homeassistant.components.switch import SwitchEntity, SwitchEntityDescription
from homeassistant.const import STATE_ON, EntityCategory
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.entity_platform import AddEntitiesCallback
from homeassistant.helpers.restore_state import RestoreEntity

from .api import RevoxState, RevoxStudioArtClient
from .coordinator import RevoxConfigEntry, RevoxCoordinator
from .entity import RevoxEntity

PARALLEL_UPDATES = 0


@dataclass(frozen=True, kw_only=True)
class RevoxSwitchDescription(SwitchEntityDescription):
    value: Callable[[RevoxState], bool | None]
    set_fn: Callable[[RevoxStudioArtClient, bool], Awaitable[None]]


# Entity names live in strings.json/translations under the translation_key.
# Categories: listening behaviour (aux trigger, loudness) is a control;
# setup-type settings (L/R swap, auto power on) are configuration.
SWITCHES: tuple[RevoxSwitchDescription, ...] = (
    RevoxSwitchDescription(
        key="aux_trigger",
        translation_key="aux_trigger",
        value=lambda st: st.aux_trigger,
        set_fn=lambda client, on: client.set_aux_trigger(on),
    ),
    RevoxSwitchDescription(
        key="aux_high_sens",
        translation_key="aux_trigger_high_sensitivity",
        value=lambda st: st.aux_high_sensitivity,
        set_fn=lambda client, on: client.set_aux_high_sensitivity(on),
    ),
    RevoxSwitchDescription(
        key="loudness",
        translation_key="loudness",
        value=lambda st: st.loudness,
        set_fn=lambda client, on: client.set_loudness(on),
    ),
    RevoxSwitchDescription(
        key="lr_swap",
        translation_key="switch_lr_channel",
        entity_category=EntityCategory.CONFIG,
        value=lambda st: st.lr_reverse,
        set_fn=lambda client, on: client.set_lr_swap(on),
    ),
    RevoxSwitchDescription(
        key="autopoweron",
        translation_key="auto_power_on",
        entity_category=EntityCategory.CONFIG,
        value=lambda st: st.auto_power_on,
        set_fn=lambda client, on: client.set_auto_power_on(on),
    ),
)


async def async_setup_entry(
    hass: HomeAssistant,
    entry: RevoxConfigEntry,
    async_add_entities: AddEntitiesCallback,
) -> None:
    coordinator = entry.runtime_data
    entities: list[SwitchEntity] = [RevoxSwitch(coordinator, desc) for desc in SWITCHES]
    entities.append(RevoxBassBoostSwitch(coordinator))
    async_add_entities(entities)


class RevoxSwitch(RevoxEntity, SwitchEntity):
    """A toggle with confirmed set command and device-reported state."""

    entity_description: RevoxSwitchDescription

    def __init__(
        self, coordinator: RevoxCoordinator, desc: RevoxSwitchDescription
    ) -> None:
        super().__init__(coordinator, desc.key)
        self.entity_description = desc
        # last commanded value, used while the device does not report state
        # (e.g. loudness before the first poll confirms it)
        self._optimistic: bool | None = None

    @property
    def is_on(self) -> bool | None:
        st = self.coordinator.data
        reported = None if st is None else self.entity_description.value(st)
        if reported is not None:
            return reported
        return self._optimistic

    async def _set(self, on: bool) -> None:
        await self.coordinator.async_command(
            self.entity_description.set_fn(self.coordinator.client, on)
        )
        self._optimistic = on
        self.async_write_ha_state()

    async def async_turn_on(self, **kwargs: Any) -> None:
        await self._set(True)

    async def async_turn_off(self, **kwargs: Any) -> None:
        await self._set(False)


class RevoxBassBoostSwitch(RevoxEntity, RestoreEntity, SwitchEntity):
    """Prefer speaker readback, retaining the fallback for older firmware."""

    _attr_translation_key = "bass_boost"
    _attr_entity_category = EntityCategory.CONFIG

    def __init__(self, coordinator: RevoxCoordinator) -> None:
        super().__init__(coordinator, "bassboost")
        self._state = False

    async def async_added_to_hass(self) -> None:
        await super().async_added_to_hass()
        if (last := await self.async_get_last_state()) is not None:
            self._state = last.state == STATE_ON
        self._state = self.is_on

    @callback
    def _handle_coordinator_update(self) -> None:
        self._state = self.is_on
        super()._handle_coordinator_update()

    @property
    def assumed_state(self) -> bool:
        st = self.coordinator.data
        return st is None or st.bass_boost is None

    @property
    def is_on(self) -> bool:
        st = self.coordinator.data
        if st is not None and st.bass_boost is not None:
            return st.bass_boost
        return self._state

    async def _set(self, on: bool) -> None:
        st = self.coordinator.data
        client = self.coordinator.client
        if st and any(p.get("type") == "B100" for p in st.paired):
            await self.coordinator.async_command(client.set_b100(st, "boost", int(on)))
        else:
            await self.coordinator.async_command(client.set_bass_boost(on))
        self._state = on
        self.async_write_ha_state()

    async def async_turn_on(self, **kwargs: Any) -> None:
        await self._set(True)

    async def async_turn_off(self, **kwargs: Any) -> None:
        await self._set(False)
