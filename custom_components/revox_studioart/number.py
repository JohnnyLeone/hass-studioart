"""Max-volume limit and paired B100 controls for Revox STUDIOART."""

from __future__ import annotations

from homeassistant.components.number import NumberEntity, NumberMode, RestoreNumber
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.entity_platform import AddEntitiesCallback

from .coordinator import RevoxConfigEntry, RevoxCoordinator
from .entity import RevoxEntity

PARALLEL_UPDATES = 0


async def async_setup_entry(
    hass: HomeAssistant,
    entry: RevoxConfigEntry,
    async_add_entities: AddEntitiesCallback,
) -> None:
    coordinator = entry.runtime_data
    async_add_entities([RevoxMaxVolume(coordinator)])
    added = False

    @callback
    def discover_subwoofer() -> None:
        nonlocal added
        if not added and coordinator.data and coordinator.data.b100:
            added = True
            async_add_entities(
                [
                    RevoxB100Number(coordinator, key)
                    for key in ("gain", "phase", "cross")
                ]
            )

    entry.async_on_unload(coordinator.async_add_listener(discover_subwoofer))
    discover_subwoofer()


class RevoxB100Number(RevoxEntity, NumberEntity):
    """Translate gain and phase, preserving the uncalibrated crossover code."""

    _attr_mode = NumberMode.SLIDER
    _attr_entity_category = EntityCategory.CONFIG

    def __init__(self, coordinator: RevoxCoordinator, key: str) -> None:
        super().__init__(coordinator, f"b100_{key}")
        self._key = key
        self._attr_translation_key = f"b100_{key}"
        self._attr_native_unit_of_measurement = {"gain": "dB", "phase": "°"}.get(key)
        self._attr_native_min_value = -6 if key == "gain" else 0
        self._attr_native_max_value = {"gain": 6, "phase": 180, "cross": 100}[key]
        self._attr_native_step = 1.8 if key == "phase" else 1
        self._attr_entity_registry_enabled_default = key != "cross"

    @property
    def available(self) -> bool:
        return super().available and self.native_value is not None

    @property
    def native_value(self) -> float | None:
        st = self.coordinator.data
        if self._key == "cross" and not (st and st.has_v44_controller):
            return None
        sub = st.b100 if st else None
        raw = sub.get(self._key) if sub else None
        if type(raw) is not int or not 0 <= raw <= (12 if self._key == "gain" else 100):
            return None
        return self.native_min_value + round(raw * self.native_step, 1)

    async def async_set_native_value(self, value: float) -> None:
        raw = round((value - self.native_min_value) / self.native_step)
        await self.coordinator.async_command(
            self.coordinator.client.set_b100(self.coordinator.data, self._key, raw)
        )


class RevoxMaxVolume(RevoxEntity, RestoreNumber):
    """Prefer the controller's limit and restore the last value as a fallback."""

    _attr_translation_key = "max_volume_limit"
    _attr_native_min_value = 1
    _attr_native_max_value = 100
    _attr_native_step = 1
    _attr_mode = NumberMode.SLIDER
    _attr_entity_category = EntityCategory.CONFIG

    def __init__(self, coordinator: RevoxCoordinator) -> None:
        super().__init__(coordinator, "maxvolume")
        self._value: float = 100

    async def async_added_to_hass(self) -> None:
        await super().async_added_to_hass()
        data = await self.async_get_last_number_data()
        if data is not None and data.native_value is not None:
            self._value = data.native_value
        self._value = self.native_value

    @callback
    def _handle_coordinator_update(self) -> None:
        self._value = self.native_value
        super()._handle_coordinator_update()

    @property
    def assumed_state(self) -> bool:
        st = self.coordinator.data
        return st is None or st.max_volume is None

    @property
    def native_value(self) -> float:
        st = self.coordinator.data
        if st is not None and st.max_volume is not None:
            return st.max_volume
        return self._value

    async def async_set_native_value(self, value: float) -> None:
        await self.coordinator.async_command(
            self.coordinator.client.set_max_volume(int(value))
        )
        self._value = value if self.assumed_state else self.native_value
        self.async_write_ha_state()
