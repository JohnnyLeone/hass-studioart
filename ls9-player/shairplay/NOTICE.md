# shairplay (vendored, trimmed)

This folder is a modified copy of
[shairplay](https://github.com/metaneutrons/shairplay-rust) 0.13.0 by
Fabian Schmieder, taken from upstream commit `465250a` and changed for the
LS9 player in this repository. It is a separate library under its own
licence, not under the repository's MIT licence.

## Licence

- The library is licensed under the GNU Lesser General Public License,
  version 3 or later ([LICENSE](LICENSE)), which supplements the GNU General
  Public License, version 3 ([LICENSES/GPL-3.0.txt](LICENSES/GPL-3.0.txt)).
- `src/raop/config.rs` carries an upstream `GPL-3.0-only` header, unlike
  the rest of the crate.
- The FairPlay code (`src/crypto/fairplay*`, feature `fairplay`, on by
  default) rewrites a reference that upstream ships under the GPL-3.0; see
  [docs/fairplay-provenance.md](docs/fairplay-provenance.md).
- [LICENSES/Apache-2.0.txt](LICENSES/Apache-2.0.txt) comes with upstream's
  licence files.

The player links this library statically. Its complete source, this
library included, is in this repository, so the library can be modified and
the player rebuilt against it.

## Changes from upstream (2026-12-27)

Added:

- Following the sender's PTP master clock (`RaopServer::ptp_clock`,
  `PtpClock::local_time_for`).
- Timed frame delivery (`RaopServerBuilder::timed_delivery`):
  `AudioSession::audio_frame` with RTP timestamp and sequence number,
  `audio_anchor` (RTP to PTP master time) and `audio_flush_range`.
- Realtime streams: the control port stays open, the sender's sync packets
  become anchors, missing packets are requested again and reordered.
  The optional `audio_prepare` callback signals decoded audio arriving
  before the first timing anchor.
- Buffered streams decode ALAC as well as AAC, choosing the codec from the
  packet's SSRC or the SETUP `audioFormat`.
- Builder options `model`, `txt_record` and `without_txt_record`.
- Optional `MfiSigner` integration for the speaker's authentication
  coprocessor, including discovery, `/info` and `POST /auth-setup`.
- Optional callbacks for MFi response timing, AirPlay input format and
  setup, transport and playback timing markers.
- A stream-scoped callback for preparing timed buffered playback before
  the first packet, cancelled on pause, flush or disconnect.
- Stream-specific AirPlay 2 TEARDOWN handling and a callback reporting
  whether the sender ended a stream or the whole session.
- Hardening (2027-01-01): an empty UDP datagram no longer ends a realtime
  stream; realtime control packets count only from the sender's address;
  stopping a buffered stream also ends its accept and receive task; with
  timed delivery, AirPlay 1 ANNOUNCE and SETUP are refused (406), as that
  path cannot deliver timed audio.
- Hardening (2027-01-02): event and remote-control listeners close with
  their control connection, and an event channel ends on undecryptable
  data; audio packets are authenticated before they open a session or
  select a codec; an anchor received before the first buffered packet
  takes the stream's sample rate; implausible `spf` and `sr` values and
  malformed ALAC headers are refused.

Removed, to keep one platform (Linux) and AirPlay 2 audio:

- Video, screen mirroring and HLS (features `video`, `hls`).
- Diagnostic headers and the PipeWire `auth-setup` compatibility mode.
- macOS (Bonjour) and Windows support.
- mDNS publishing and interface scoping: the player publishes
  `RaopServer::service_info` with its own responder.
- Examples, integration tests, fuzzing, benchmarks and upstream tooling.

AirPlay 2 and resampling are always built; only `fairplay` remains a
feature. AirPlay 1 code is still present.
