"""Buttons for Revox STUDIOART."""

from __future__ import annotations

from typing import Any

from homeassistant.components.button import ButtonDeviceClass, ButtonEntity
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant, callback
from homeassistant.exceptions import HomeAssistantError
from homeassistant.helpers.entity_platform import AddEntitiesCallback

from .const import DOMAIN, UNPAIR_SETTLE_SECONDS
from .coordinator import RevoxConfigEntry, RevoxCoordinator
from .entity import RevoxEntity

PARALLEL_UPDATES = 0


async def async_setup_entry(
    hass: HomeAssistant,
    entry: RevoxConfigEntry,
    async_add_entities: AddEntitiesCallback,
) -> None:
    coordinator = entry.runtime_data
    async_add_entities(
        [
            RevoxRestartButton(coordinator),
            RevoxPowerButton(coordinator, "wake"),
            RevoxPowerButton(coordinator, "standby_now"),
            RevoxCheckP100Button(coordinator),
            RevoxKleernetPairModeButton(coordinator),
            RevoxKleernetUnpairButton(coordinator),
        ]
    )
    added = False

    @callback
    def discover_subwoofer() -> None:
        nonlocal added
        if not added and coordinator.data and coordinator.data.b100:
            added = True
            async_add_entities([RevoxKleernetUnpairButton(coordinator, b100=True)])

    entry.async_on_unload(coordinator.async_add_listener(discover_subwoofer))
    discover_subwoofer()


class RevoxPowerButton(RevoxEntity, ButtonEntity):
    """Opt-in V44 actions. The speaker has no reliable power state."""

    _attr_entity_registry_enabled_default = False

    def __init__(self, coordinator: RevoxCoordinator, key: str) -> None:
        super().__init__(coordinator, key)
        self._attr_translation_key = key
        self._command = {
            "wake": coordinator.client.wake,
            "standby_now": coordinator.client.standby_now,
        }[key]

    @property
    def available(self) -> bool:
        st = self.coordinator.data
        return super().available and st is not None and st.has_v44_controller

    async def async_press(self) -> None:
        if not self.available:
            raise HomeAssistantError(
                translation_domain=DOMAIN, translation_key="power_action_unavailable"
            )
        await self.coordinator.async_command(self._command())


class RevoxRestartButton(RevoxEntity, ButtonEntity):
    """Reboot the speaker (power action group 2 / 0x4D, value 2).

    Confirmed on the wire: the speaker acks with {"poweroff":1} and reboots
    (it drops off the network for a short while).
    """

    # explicit name: the device-class name would be localized by HA, while
    # all other entities carry the app's original (English) labels
    _attr_translation_key = "restart"
    _attr_device_class = ButtonDeviceClass.RESTART
    _attr_entity_category = EntityCategory.CONFIG

    def __init__(self, coordinator: RevoxCoordinator) -> None:
        super().__init__(coordinator, "restart")

    async def async_press(self) -> None:
        await self.coordinator.async_command(self.coordinator.client.restart())


class RevoxCheckP100Button(RevoxEntity, ButtonEntity):
    """ "Check P100" in the app: probe whether a wired P100 partner speaker
    is connected to the A100.

    Sends group 3 / 0x0F (confirmed on the wire, no reply). Independent of
    Kleernet pairing — the P100 is a wired passive speaker.
    """

    _attr_translation_key = "check_p100"
    _attr_entity_category = EntityCategory.DIAGNOSTIC

    def __init__(self, coordinator: RevoxCoordinator) -> None:
        # unique_id kept from the earlier "identify paired" incarnation so
        # the registry entry (and history) survives the rename
        super().__init__(coordinator, "identify_paired")

    async def async_press(self) -> None:
        await self.coordinator.async_command(self.coordinator.client.check_p100())


class RevoxKleernetPairModeButton(RevoxEntity, ButtonEntity):
    """Put the speaker into Kleernet pairing mode (group 3 / 0x01).

    The StudioART app sends this after unpairing; the partner reappeared about
    eleven seconds later with no further network traffic, so the bind itself
    runs over the Kleernet radio. The partner speaker may also need putting
    into pairing mode for it to complete.
    """

    _attr_translation_key = "kleernet_pair_mode"
    _attr_entity_category = EntityCategory.CONFIG

    def __init__(self, coordinator: RevoxCoordinator) -> None:
        super().__init__(coordinator, "kleernet_pair_mode")

    async def async_press(self) -> None:
        await self.coordinator.async_command(
            self.coordinator.client.kleernet_pair_mode()
        )


class RevoxKleernetUnpairButton(RevoxEntity, ButtonEntity):
    """Unpair a bound Kleernet partner (group 3 / 0x05 + serial).

    The serial is read from the device at press time (the ``ID`` field of the
    paired[] entry), never configured. The A100 firmware matches it against
    both stored partners: a B100 serial sends the B100 "clear pairing"
    message, a speaker serial the A100 one.

    One button targets the paired speaker (A100) and ignores a paired B100,
    so both can be paired at once. A second button, added when a B100 is
    seen, targets the subwoofer. Each is unavailable unless its target is
    unambiguous; the ``revox_studioart.unpair_speaker`` action takes an
    explicit ``serial`` for anything else.
    """

    _attr_entity_category = EntityCategory.CONFIG

    def __init__(self, coordinator: RevoxCoordinator, b100: bool = False) -> None:
        key = "b100_unpair" if b100 else "kleernet_unpair"
        super().__init__(coordinator, key)
        self._attr_translation_key = key
        self._b100 = b100

    @property
    def _partner(self) -> dict[str, Any] | None:
        """The partner this button unpairs; None when absent or ambiguous."""
        st = self.coordinator.data
        if st is None:
            return None
        return st.b100 if self._b100 else st.unpair_speaker_target

    @property
    def available(self) -> bool:
        return super().available and self._partner is not None

    @property
    def extra_state_attributes(self) -> dict[str, Any]:
        """Show which device this will unpair, so the button is not a mystery."""
        partner = self._partner
        if partner is None:
            return {}
        return {
            "target_name": partner.get("name") or partner.get("type"),
            "target_serial": partner["ID"],
        }

    async def async_press(self) -> None:
        partner = self._partner
        if partner is None:
            raise HomeAssistantError(
                translation_domain=DOMAIN, translation_key="unpair_ambiguous"
            )
        await self.coordinator.async_command(
            self.coordinator.client.kleernet_unpair(partner["ID"]),
            settle=UNPAIR_SETTLE_SECONDS,
        )
