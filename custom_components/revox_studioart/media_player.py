"""Media player for Revox STUDIOART."""

from __future__ import annotations

import time
from datetime import datetime
from typing import Any

from homeassistant.components import media_source
from homeassistant.components.media_player import (
    ATTR_MEDIA_ANNOUNCE,
    ATTR_MEDIA_CONTENT_ID,
    ATTR_MEDIA_CONTENT_TYPE,
    ATTR_MEDIA_EXTRA,
    BrowseMedia,
    MediaPlayerDeviceClass,
    MediaPlayerEntity,
    MediaPlayerEntityFeature,
    MediaPlayerState,
    MediaType,
    async_process_play_media_url,
)
from homeassistant.const import ATTR_ENTITY_ID, STATE_UNAVAILABLE, STATE_UNKNOWN
from homeassistant.core import HomeAssistant, callback
from homeassistant.exceptions import HomeAssistantError, ServiceValidationError
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers.entity_platform import AddEntitiesCallback
from homeassistant.util import dt as dt_util

from .api import RevoxState
from .const import (
    DOMAIN,
    MANUFACTURER,
    SKIP_SOURCE_IDS,
    SOURCE_COMMANDS,
    SOURCE_ID_TO_NAME,
    SOURCE_IDS,
)
from .coordinator import RevoxConfigEntry, RevoxCoordinator
from .entity import RevoxEntity

# commands are serialized by the client's own connection lock
PARALLEL_UPDATES = 0

# The speaker's Sendspin player (ls9-player) in Music Assistant: its device
# carries the manufacturer and model from the player's client/hello.
MUSIC_ASSISTANT = "music_assistant"

# How long an optimistic play/pause state is shown before the device must have
# confirmed it; streaming sources can take a few seconds to transition.
PENDING_STATE_SECONDS = 6.0

# Volume to restore on unmute when the pre-mute level is unknown.
DEFAULT_UNMUTE_VOLUME = 20

# Canonical play states (see RevoxState.play_state).
_PLAY_STATES = {1: MediaPlayerState.PLAYING, 2: MediaPlayerState.PAUSED}

# Everything selectable: numeric-id sources (app mechanism) plus the
# documented ASCII sources. Names overlapping in both maps prefer the id.
SOURCE_LIST: list[str] = sorted(set(SOURCE_IDS) | set(SOURCE_COMMANDS))

SUPPORT = (
    MediaPlayerEntityFeature.VOLUME_SET
    | MediaPlayerEntityFeature.VOLUME_STEP
    | MediaPlayerEntityFeature.VOLUME_MUTE
    | MediaPlayerEntityFeature.SELECT_SOURCE
    | MediaPlayerEntityFeature.PLAY
    | MediaPlayerEntityFeature.PAUSE
    | MediaPlayerEntityFeature.PLAY_MEDIA
    | MediaPlayerEntityFeature.BROWSE_MEDIA
)

# Offered only while a source that honours them is active (see SKIP_SOURCE_IDS).
SKIP_SUPPORT = (
    MediaPlayerEntityFeature.NEXT_TRACK | MediaPlayerEntityFeature.PREVIOUS_TRACK
)


async def async_setup_entry(
    hass: HomeAssistant,
    entry: RevoxConfigEntry,
    async_add_entities: AddEntitiesCallback,
) -> None:
    async_add_entities([RevoxMediaPlayer(entry.runtime_data)])


class RevoxMediaPlayer(RevoxEntity, MediaPlayerEntity):
    """A STUDIOART speaker as a media player."""

    _attr_name = None  # use the device name
    _attr_device_class = MediaPlayerDeviceClass.SPEAKER
    _attr_source_list = SOURCE_LIST

    def __init__(self, coordinator: RevoxCoordinator) -> None:
        super().__init__(coordinator, "media_player")
        self._last_source: str | None = None
        self._volume_before_mute: int | None = None
        self._mute_pending_until = 0.0  # muted, readback not seen yet
        # optimistic state shown after a play/pause command until the device
        # confirms it (push or poll) or the deadline passes — streaming
        # sources can take a few seconds to actually transition
        self._pending_state: MediaPlayerState | None = None
        self._pending_until = 0.0

    def _actual_state(self) -> MediaPlayerState:
        """The state as reported by the device, ignoring pending commands."""
        st = self.coordinator.data
        if st is None or not st.available:
            return MediaPlayerState.OFF
        # NB: the device's STBY flag is 1 even while actively playing, so it
        # cannot be used for the power state. Power stays with the speaker
        # itself (and the optional Wake / Standby now buttons).
        return _PLAY_STATES.get(st.play_state or 0, MediaPlayerState.IDLE)

    @property
    def state(self) -> MediaPlayerState:
        actual = self._actual_state()
        if self._pending_state is not None and time.monotonic() < self._pending_until:
            return self._pending_state
        return actual

    @callback
    def _handle_coordinator_update(self) -> None:
        # Drop the optimistic state once the device confirms it, so a later
        # change made elsewhere (e.g. pause in the app) shows immediately.
        if self._pending_state == self._actual_state():
            self._pending_state = None
        if self.is_volume_muted:
            self._mute_pending_until = 0.0
        super()._handle_coordinator_update()

    @property
    def volume_level(self) -> float | None:
        st = self.coordinator.data
        if st is None or st.volume is None:
            return None
        return max(0.0, min(1.0, st.volume / 100))

    @property
    def is_volume_muted(self) -> bool | None:
        st = self.coordinator.data
        if st is None or st.volume is None:
            return None
        return st.volume == 0

    @property
    def supported_features(self) -> MediaPlayerEntityFeature:
        st = self.coordinator.data
        features = SUPPORT
        if st is not None and st.source in SKIP_SOURCE_IDS:
            features |= SKIP_SUPPORT
        return features

    @property
    def source(self) -> str | None:
        st = self.coordinator.data
        if st is not None and st.source in SOURCE_ID_TO_NAME:
            return SOURCE_ID_TO_NAME[st.source]
        return self._last_source

    # -- now-playing metadata (playback JSON + PlayView pushes) -------------
    @property
    def _track(self) -> RevoxState | None:
        """The state, but only while a track is loaded.

        Artist/album/cover pushes outlive the track they belong to, so every
        metadata field is gated on a current title.
        """
        st = self.coordinator.data
        return st if st is not None and st.media_title else None

    @property
    def media_content_type(self) -> MediaType | None:
        return MediaType.MUSIC if self._track else None

    @property
    def media_title(self) -> str | None:
        return track.media_title if (track := self._track) else None

    @property
    def media_artist(self) -> str | None:
        return track.media_artist if (track := self._track) else None

    @property
    def media_album_name(self) -> str | None:
        return track.media_album if (track := self._track) else None

    @property
    def media_image_url(self) -> str | None:
        return track.media_image_url if (track := self._track) else None

    @property
    def media_duration(self) -> int | None:
        track = self._track
        if track is None or track.media_duration_ms is None:
            return None
        return round(track.media_duration_ms / 1000)

    @property
    def media_position(self) -> int | None:
        track = self._track
        if (
            track is None
            or track.media_position_ms is None
            or self.state not in (MediaPlayerState.PLAYING, MediaPlayerState.PAUSED)
        ):
            return None
        return round(track.media_position_ms / 1000)

    @property
    def media_position_updated_at(self) -> datetime | None:
        st = self.coordinator.data
        if st is None or st.media_position_ts is None or self.media_position is None:
            return None
        return dt_util.utc_from_timestamp(st.media_position_ts)

    @property
    def extra_state_attributes(self) -> dict[str, Any]:
        # Only the raw source id, which helps identify sources the
        # integration has no name for yet. Everything else that used to live
        # here (battery, Wi-Fi, pairing, ...) has its own entity; repeating it
        # as attributes wrote a new media-player history row on every change.
        st = self.coordinator.data
        return {"raw_source_index": st.source if st else None}

    # -- commands ----------------------------------------------------------
    async def async_set_volume_level(self, volume: float) -> None:
        await self.coordinator.async_command(
            self.coordinator.client.set_volume(round(volume * 100))
        )

    async def async_volume_up(self) -> None:
        await self.coordinator.async_command(self.coordinator.client.volume_up())

    async def async_volume_down(self) -> None:
        await self.coordinator.async_command(self.coordinator.client.volume_down())

    async def async_mute_volume(self, mute: bool) -> None:
        st = self.coordinator.data
        if mute:
            if st and st.volume:
                self._volume_before_mute = st.volume
            self._mute_pending_until = time.monotonic() + PENDING_STATE_SECONDS
            try:
                await self.coordinator.async_command(
                    self.coordinator.client.set_volume(0)
                )
            except HomeAssistantError:
                self._mute_pending_until = 0.0
                raise
        elif not (st and st.volume) or time.monotonic() < self._mute_pending_until:
            # Unmuting an audible speaker must leave its volume alone.
            restore = self._volume_before_mute or DEFAULT_UNMUTE_VOLUME
            await self.coordinator.async_command(
                self.coordinator.client.set_volume(restore)
            )
            self._mute_pending_until = 0.0

    async def async_select_source(self, source: str) -> None:
        client = self.coordinator.client
        if source in SOURCE_IDS:
            # numeric id, exactly like the app's Source tab
            command = client.select_source_id(SOURCE_IDS[source])
        elif source in SOURCE_COMMANDS:
            command = client.select_source(SOURCE_COMMANDS[source])
        else:
            raise ServiceValidationError(
                translation_domain=DOMAIN,
                translation_key="unknown_source",
                translation_placeholders={
                    "source": source,
                    "sources": ", ".join(SOURCE_LIST),
                },
            )
        await self.coordinator.async_command(command)
        self._last_source = source

    async def _play_pause(self, playing: bool) -> None:
        """Send play/pause and show the target state until confirmed.

        The optimistic state sticks until the device reports it (play-state
        pushes usually confirm within a second or two) or the deadline
        passes, so an early poll cannot flip the UI back and forth.
        """
        client = self.coordinator.client
        self._pending_state = (
            MediaPlayerState.PLAYING if playing else MediaPlayerState.PAUSED
        )
        self._pending_until = time.monotonic() + PENDING_STATE_SECONDS
        self.async_write_ha_state()
        try:
            # one extra poll shortly after, in case no push confirms it
            await self.coordinator.async_command(
                client.play() if playing else client.pause(), settle=1.5
            )
        except HomeAssistantError:
            self._pending_state = None
            self.async_write_ha_state()
            raise

    async def async_media_play(self) -> None:
        await self._play_pause(True)

    async def async_media_pause(self) -> None:
        await self._play_pause(False)

    async def async_media_next_track(self) -> None:
        await self.coordinator.async_command(
            self.coordinator.client.next_track(), settle=2.0
        )

    async def async_media_previous_track(self) -> None:
        await self.coordinator.async_command(
            self.coordinator.client.previous_track(), settle=2.0
        )

    def _music_assistant_player(self) -> str | None:
        """Return the speaker's Sendspin player in Music Assistant, if exactly one.

        Its device has manufacturer Revox, a STUDIOART model and the speaker's
        name, as the player reports them in its Sendspin hello.
        """
        st = self.coordinator.data
        if not st or not st.name:
            return None
        devices = dr.async_get(self.hass)
        matches = []
        for entry in er.async_get(self.hass).entities.values():
            if (
                entry.platform != MUSIC_ASSISTANT
                or entry.domain != "media_player"
                or entry.disabled_by
                or not entry.device_id
            ):
                continue
            device = devices.async_get(entry.device_id)
            if (
                device is not None
                and (device.manufacturer or "").lower() == MANUFACTURER.lower()
                and "STUDIOART" in (device.model or "").upper()
                and st.name in (device.name, device.name_by_user)
            ):
                matches.append(entry.entity_id)
        return matches[0] if len(matches) == 1 else None

    async def async_play_media(
        self, media_type: MediaType | str, media_id: str, **kwargs: Any
    ) -> None:
        """Play a URL (radio stream, TTS announcement, local media, ...).

        media-source references (e.g. from `tts.speak` or the media browser)
        are resolved to the HTTP URL served by Home Assistant; the speaker
        then streams it via the documented `cmd url`.

        An announcement goes to the speaker's Sendspin player in Music
        Assistant instead, whenever that player is available: Music
        Assistant plays its chime, applies its announcement volume and, while
        music plays, mixes the speech over it (lowered, then restored) as on
        every Sendspin speaker. Playing the URL here would take the output
        away from the Sendspin player, play no chime and keep the volume.
        """
        target = (
            self._music_assistant_player() if kwargs.get(ATTR_MEDIA_ANNOUNCE) else None
        )
        if target:
            state = self.hass.states.get(target)
            if state is not None and state.state not in (
                STATE_UNAVAILABLE,
                STATE_UNKNOWN,
            ):
                data: dict[str, Any] = {
                    ATTR_ENTITY_ID: target,
                    ATTR_MEDIA_CONTENT_ID: media_id,
                    ATTR_MEDIA_CONTENT_TYPE: media_type,
                    ATTR_MEDIA_ANNOUNCE: True,
                }
                if extra := kwargs.get(ATTR_MEDIA_EXTRA):
                    data[ATTR_MEDIA_EXTRA] = extra
                await self.hass.services.async_call(
                    "media_player",
                    "play_media",
                    data,
                    blocking=True,
                    context=self._context,
                )
                return
        if media_source.is_media_source_id(media_id):
            item = await media_source.async_resolve_media(
                self.hass, media_id, self.entity_id
            )
            media_id = item.url
        media_id = async_process_play_media_url(self.hass, media_id)
        if not media_id.startswith(("http://", "https://")):
            raise ServiceValidationError(
                translation_domain=DOMAIN,
                translation_key="unsupported_media_url",
                translation_placeholders={"url": media_id},
            )
        await self.coordinator.async_command(self.coordinator.client.play_url(media_id))

    async def async_browse_media(
        self,
        media_content_type: MediaType | str | None = None,
        media_content_id: str | None = None,
    ) -> BrowseMedia:
        """Browse Home Assistant media sources (TTS, local media, radio)."""
        return await media_source.async_browse_media(
            self.hass,
            media_content_id,
            content_filter=lambda item: item.media_content_type.startswith("audio/"),
        )
