//! AirPlay server builder and lifecycle.

use super::config::Ap1Advertisement;
use super::connection::RaopShared;
use super::types::*;
use crate::crypto::pairing::Pairing;
use crate::crypto::rsa::RsaKey;
use crate::error::{ServerError, ShairplayError};
use crate::net::mdns::AirPlayServiceInfo;
use crate::net::server::{BindConfig, HttpServer};
use std::sync::Arc;

const AIRPORT_KEY: &str = include_str!("../../airport.key");

fn airport_rsakey() -> Arc<RsaKey> {
    use std::sync::OnceLock;
    static KEY: OnceLock<Arc<RsaKey>> = OnceLock::new();
    KEY.get_or_init(|| {
        Arc::new(RsaKey::from_pem(AIRPORT_KEY).expect("built-in airport.key is invalid"))
    })
    .clone()
}

fn random_hwaddr() -> Vec<u8> {
    use rand::Rng;

    let mut hwaddr = [0u8; super::MAX_HWADDR_LEN];
    rand::rng().fill_bytes(&mut hwaddr);
    // Locally administered, unicast MAC address.
    hwaddr[0] = (hwaddr[0] | 0x02) & !0x01;
    hwaddr.to_vec()
}

fn derive_pi_from_hwaddr(hwaddr: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(hwaddr);
    let hash = hasher.finalize();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        hash[0],
        hash[1],
        hash[2],
        hash[3],
        hash[4],
        hash[5],
        (hash[6] & 0x0f) | 0x40, // version 4
        hash[7],
        (hash[8] & 0x3f) | 0x80, // variant 1
        hash[9],
        hash[10],
        hash[11],
        hash[12],
        hash[13],
        hash[14],
        hash[15]
    )
}

/// Builder for [`RaopServer`].
pub struct RaopServerBuilder {
    max_clients: usize,
    hwaddr: Option<Vec<u8>>,
    password: Option<String>,
    name: String,
    bind: BindConfig,
    pairing_store: Option<Arc<dyn PairingStore>>,
    mode: AirPlayMode,
    timed_delivery: bool,
    output_sample_rate: Option<u32>,
    output_max_channels: Option<u8>,
    model: Option<String>,
    mfi: Option<Arc<dyn crate::raop::MfiSigner>>,
    txt_overrides: Vec<(String, Option<String>)>,
    audio_buffer_size: u32,
    ap1_codecs: Option<Vec<Ap1Codec>>,
    ap1_encryption: Option<Vec<Ap1Encryption>>,
    pin: Option<String>,
}

impl Default for RaopServerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl RaopServerBuilder {
    /// Create a new builder with default settings.
    pub fn new() -> Self {
        Self {
            max_clients: 10,
            hwaddr: None,
            password: None,
            name: "Shairplay".to_string(),
            bind: BindConfig::default(),
            pairing_store: None,
            mode: AirPlayMode::default(),
            timed_delivery: false,
            output_sample_rate: None,
            output_max_channels: None,
            model: None,
            mfi: None,
            txt_overrides: Vec::new(),
            audio_buffer_size: 0x10_0000,
            ap1_codecs: None,
            ap1_encryption: None,
            pin: None,
        }
    }

    /// Set the maximum number of concurrent connections. Default: 10.
    pub fn max_clients(mut self, n: usize) -> Self {
        self.max_clients = n;
        self
    }
    /// Set the 6-byte hardware address for mDNS registration.
    pub fn hwaddr(mut self, addr: impl Into<Vec<u8>>) -> Self {
        self.hwaddr = Some(addr.into());
        self
    }
    /// Set an optional HTTP Digest authentication password.
    pub fn password(mut self, pw: impl Into<String>) -> Self {
        self.password = Some(pw.into());
        self
    }

    /// Set the RTSP listening port. Default: 5000.
    pub fn port(mut self, port: u16) -> Self {
        self.bind.port = port;
        self
    }
    /// Set full bind configuration (address, port, auto-sensing, IPv6).
    pub fn bind(mut self, config: BindConfig) -> Self {
        self.bind = config;
        self
    }

    /// Set the AirPlay display name. Default: "Shairplay".
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Set a pairing store for persisting device keys across restarts.
    /// Without this, iPhones must re-pair on every server restart.
    pub fn pairing_store(mut self, store: Arc<dyn PairingStore>) -> Self {
        self.pairing_store = Some(store);
        self
    }

    /// Set the AirPlay protocol mode. Default: [`AirPlayMode::AirPlay2`].
    ///
    /// Use [`AirPlayMode::AirPlay1`] to advertise as a classic receiver even
    /// when the `ap2` feature is compiled in.
    pub fn mode(mut self, mode: AirPlayMode) -> Self {
        self.mode = mode;
        self
    }

    /// Set the desired output sample rate. The library resamples to this rate.
    /// Default: source native rate (no resampling).
    pub fn output_sample_rate(mut self, rate: u32) -> Self {
        self.output_sample_rate = Some(rate);
        self
    }

    /// Set the maximum output channels. Sources with more channels are mixed down.
    /// Sources with fewer channels are passed through (no upmixing).
    /// Default: pass through native channel count.
    pub fn output_max_channels(mut self, channels: u8) -> Self {
        self.output_max_channels = Some(channels);
        self
    }

    /// Set the hardware model advertised to senders (mDNS `model` and `am`,
    /// and the `/info` reply). Senders pick the device icon from it: an Apple
    /// TV model (the default, `AppleTV2,1`) shows a TV, while a non-Apple model
    /// such as `"Speaker1,1"` shows a speaker.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Answer `POST /auth-setup` with an Apple authentication coprocessor
    /// and advertise MFi authentication (feature bit 26, with the metadata
    /// bits 15 and 17 that certified speakers set). Senders then show the
    /// receiver as a certified speaker.
    pub fn mfi_signer(mut self, signer: Arc<dyn crate::raop::MfiSigner>) -> Self {
        self.mfi = Some(signer);
        self
    }

    /// Add or replace a TXT record of the `_airplay._tcp` service, e.g.
    /// `manufacturer`. Senders use some of these for presentation (the device
    /// icon); changing capability keys such as `features` can break streaming.
    pub fn txt_record(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.txt_overrides.push((key.into(), Some(value.into())));
        self
    }

    /// Leave a TXT record out of both mDNS services (`_airplay._tcp` and
    /// `_raop._tcp`).
    pub fn without_txt_record(mut self, key: impl Into<String>) -> Self {
        self.txt_overrides.push((key.into(), None));
        self
    }

    /// Set the AirPlay 2 buffered-audio window advertised to senders, in bytes of compressed audio.
    /// It controls how much encoded audio the sender may send ahead of playout; it does not set or
    /// bound the receiver's PCM buffer or total local memory use. Default: 1 MiB (about 33 s of
    /// 256 kb/s AAC).
    pub fn audio_buffer_size(mut self, bytes: u32) -> Self {
        self.audio_buffer_size = bytes;
        self
    }

    /// Hand AirPlay 2 audio to the session as soon as it is decoded, with timing.
    ///
    /// When enabled, the library no longer paces buffered (type 103) audio
    /// itself. Every frame reaches [`AudioSession::audio_frame`](crate::AudioSession::audio_frame)
    /// with its RTP timestamp, the sender's timing reference reaches
    /// [`AudioSession::audio_anchor`](crate::AudioSession::audio_anchor), and
    /// flushes reach [`AudioSession::audio_flush_range`](crate::AudioSession::audio_flush_range).
    /// For realtime (type 96) streams the control port stays open so the
    /// sender's sync packets can provide the anchor. Use with
    /// [`RaopServer::ptp_clock`] to map master time to local time.
    /// Default: off (the library delivers paced PCM).
    pub fn timed_delivery(mut self, enabled: bool) -> Self {
        self.timed_delivery = enabled;
        self
    }

    /// Set the AP1 codecs advertised in the `_raop._tcp` `cn` TXT record.
    ///
    /// The receiver auto-detects the actual codec per connection from the SDP,
    /// so this only affects discovery and negotiation. The supplied order is
    /// preserved. By default, PCM and ALAC are advertised (`cn=0,1`). Empty or
    /// duplicate lists are rejected by [`build`](Self::build).
    ///
    /// When the `ap2` feature is enabled, also select
    /// `AirPlayMode::AirPlay1`. AP2 has a separate, fixed capability profile.
    pub fn advertise_codecs(mut self, codecs: impl Into<Vec<Ap1Codec>>) -> Self {
        self.ap1_codecs = Some(codecs.into());
        self
    }

    /// Set the AP1 encryption/auth modes advertised in the `et` TXT record.
    ///
    /// The receiver auto-dispatches on what a sender actually negotiates, so
    /// this only affects discovery and negotiation. The supplied order is
    /// preserved. The interoperability-focused default advertises unencrypted
    /// transport only (`et=0`); pass [`Ap1Encryption::Rsa`] and/or
    /// `Ap1Encryption::FairPlay` (feature `fairplay`) to opt into encrypted AP1
    /// transport. Empty or
    /// duplicate lists are rejected by [`build`](Self::build).
    ///
    /// When the `ap2` feature is enabled, also select
    /// `AirPlayMode::AirPlay1`. AP2 has a separate, fixed capability profile.
    pub fn advertise_encryption(mut self, encryption: impl Into<Vec<Ap1Encryption>>) -> Self {
        self.ap1_encryption = Some(encryption.into());
        self
    }

    /// Require normal HomeKit pair-setup with this one-time PIN.
    ///
    /// Without a PIN, AP2 uses the shairport-sync-style transient pairing
    /// profile. Setting a PIN changes mDNS/GET /info status flags so clients
    /// perform persistent M1-M6 pair-setup and later use pair-verify.
    pub fn pin(mut self, pin: impl Into<String>) -> Self {
        self.pin = Some(pin.into());
        self
    }

    /// Build the server with the given audio handler.
    pub fn build(self, handler: Arc<dyn AudioHandler>) -> Result<RaopServer, ShairplayError> {
        if self.max_clients == 0 {
            return Err(ServerError::MaxClients(0).into());
        }
        if let Some(password) = self.password.as_ref()
            && password.len() > super::MAX_PASSWORD_LEN
        {
            return Err(ServerError::InvalidPassword(password.len()).into());
        }
        if self.mode == AirPlayMode::AirPlay2
            && (self.ap1_codecs.is_some() || self.ap1_encryption.is_some())
        {
            return Err(ServerError::InvalidConfiguration(
                "AP1 advertisement options require AirPlayMode::AirPlay1",
            )
            .into());
        }
        let ap1_advertisement = Ap1Advertisement::try_new(self.ap1_codecs, self.ap1_encryption)?;
        let rsakey = airport_rsakey();
        let pairing = Arc::new(Pairing::generate()?);
        let hwaddr = match self.hwaddr {
            Some(addr) if addr.len() == super::MAX_HWADDR_LEN => addr,
            Some(addr) => return Err(ServerError::InvalidHwAddr(addr.len()).into()),
            None => random_hwaddr(),
        };

        let pairing_id = derive_pi_from_hwaddr(&hwaddr);
        let device_id = crate::util::hwaddr_airplay(&hwaddr);
        let airplay_name = self.name.clone();

        let pairing_store: Arc<dyn PairingStore> = self
            .pairing_store
            .unwrap_or_else(|| Arc::new(MemoryPairingStore::default()));
        // Resolve the accessory's long-term identity once: reuse a persisted seed
        // if the store has one, otherwise generate a random seed and hand it back
        // for persistence. (A store with no identity persistence — e.g. the default
        // in-memory one — yields a fresh identity each start; persist it via
        // `PairingStore::load_identity`/`save_identity` to avoid re-pairing.)
        let identity_seed = pairing_store.load_identity().unwrap_or_else(|| {
            let seed = crate::crypto::pairing_homekit::generate_identity_seed();
            pairing_store.save_identity(seed);
            seed
        });

        let shared = Arc::new(RaopShared {
            ptp_clock: crate::net::ptp::PtpClock::new(),
            timed_delivery: self.timed_delivery,
            rsakey,
            pairing,
            hwaddr: hwaddr.clone(),
            password: self.password.unwrap_or_default(),
            handler,
            pairing_store,
            identity_seed,
            output_sample_rate: self.output_sample_rate,
            output_max_channels: self.output_max_channels,
            model: self
                .model
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| crate::raop::config::GLOBAL_MODEL.to_string()),
            mfi: self.mfi,
            audio_buffer_size: self.audio_buffer_size,
            pin: self.pin,
            pairing_id,
            device_id,
            airplay_name,
            active_audio: std::sync::Mutex::new(None),
        });

        let mut httpd = HttpServer::new(shared.clone(), self.max_clients);
        httpd.set_bind_config(self.bind.clone());

        Ok(RaopServer {
            shared,
            httpd,
            bind: self.bind,
            name: self.name,
            hwaddr,
            ap1_advertisement,
            txt_overrides: self.txt_overrides,
            mode: self.mode,
        })
    }
}

/// The main AirPlay/RAOP server.
///
/// Listens for RTSP connections, handles pairing and encryption,
/// decodes audio, and delivers f32 PCM samples via [`AudioSession`].
/// Automatically registers mDNS services for network discovery.
pub struct RaopServer {
    shared: Arc<RaopShared>,
    httpd: HttpServer,
    bind: BindConfig,
    name: String,
    hwaddr: Vec<u8>,
    ap1_advertisement: Ap1Advertisement,
    txt_overrides: Vec<(String, Option<String>)>,
    mode: AirPlayMode,
}

impl RaopServer {
    /// Create a new server builder.
    pub fn builder() -> RaopServerBuilder {
        RaopServerBuilder::new()
    }

    /// Start the server: bind ports and begin accepting connections. Publish
    /// [`service_info`](Self::service_info) with the application's mDNS
    /// responder to make the receiver discoverable.
    pub async fn start(&mut self) -> Result<(), ShairplayError> {
        let _actual_port = self.httpd.start(self.bind.port).await?;

        // AirPlay 2 PTP sink: accept the sender's clock on 319/320 so it doesn't
        // stall the buffered-audio start. No-op if the ports can't be bound.
        if self.mode == AirPlayMode::AirPlay2 {
            crate::net::ptp::spawn_ptp_sink(self.shared.ptp_clock.clone()).await;
        }

        Ok(())
    }

    /// Whether the server is currently running.
    pub fn is_running(&self) -> bool {
        self.httpd.is_running()
    }

    /// Stop the server: close all listeners.
    pub async fn stop(&mut self) {
        self.httpd.stop().await;
    }

    /// The sender's PTP clock as followed by this server: maps PTP master time
    /// (as in `SETRATEANCHORTI`) to the local wall clock. Empty until a sender
    /// streams with PTP timing.
    pub fn ptp_clock(&self) -> crate::net::ptp::PtpClock {
        self.shared.ptp_clock.clone()
    }

    /// Get the mDNS service info for this server.
    pub fn service_info(&self) -> AirPlayServiceInfo {
        {
            if self.mode == AirPlayMode::AirPlay2 {
                let (_, vk) =
                    crate::crypto::pairing_homekit::identity_keypair(&self.shared.identity_seed);
                let pk_hex: String = vk.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
                let pi = self.shared.pairing_id.clone();
                return AirPlayServiceInfo::new_airplay2(
                    &self.name,
                    self.httpd.port(),
                    &self.hwaddr,
                    !self.shared.password.is_empty(),
                    &pk_hex,
                    &pi,
                    self.shared.pin.is_some(),
                    self.shared.pairing_store.has_any_pairing(),
                )
                .with_extra_features(crate::net::features::mfi_features(
                    self.shared.mfi.is_some(),
                ))
                .with_model(&self.shared.model)
                .with_txt_overrides(&self.txt_overrides);
            }
        }
        AirPlayServiceInfo::new_with_ap1_advertisement(
            &self.name,
            self.httpd.port(),
            &self.hwaddr,
            !self.shared.password.is_empty(),
            &self.ap1_advertisement,
        )
        .with_model(&self.shared.model)
        .with_txt_overrides(&self.txt_overrides)
    }
}

#[cfg(test)]
mod rtsp_tests {
    use super::*;
    use crate::net::server::HttpdCallbacks;
    use crate::proto::http::{HttpRequest, HttpResponse};

    struct Sink;
    impl AudioHandler for Sink {
        fn audio_init(&self, _: AudioFormat) -> Box<dyn AudioSession> {
            panic!("control requests must not start audio")
        }
    }

    struct TestSigner(bool);
    impl MfiSigner for TestSigner {
        fn certificate(&self) -> Result<Vec<u8>, String> {
            Ok(vec![1, 2, 3])
        }
        fn sign(&self, data: &[u8]) -> Result<Vec<u8>, String> {
            assert_eq!(data.len(), 64);
            if self.0 {
                Ok(vec![4, 5])
            } else {
                Err("busy".into())
            }
        }
    }

    fn receiver(signer: Option<TestSigner>) -> RaopServer {
        let mut builder = RaopServer::builder();
        if let Some(chip) = signer {
            builder = builder.mfi_signer(Arc::new(chip));
        }
        builder.build(Arc::new(Sink)).unwrap()
    }

    fn request(server: &RaopServer, target: &str, body: &[u8]) -> HttpResponse {
        let addr = "127.0.0.1:7100".parse().unwrap();
        let mut conn = server.shared.clone().conn_init(addr, addr).unwrap();
        let response = conn.conn_request(&message(target, body));
        assert!(
            response
                .get_data()
                .windows(10)
                .any(|s| s == b"CSeq: 42\r\n")
        );
        response
    }

    fn message(target: &str, body: &[u8]) -> HttpRequest {
        let header = format!(
            "{target} RTSP/1.0\r\nCSeq: 42\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let mut req = HttpRequest::new();
        req.add_data(&[header.as_bytes(), body].concat()).unwrap();
        req
    }

    #[test]
    fn stream_teardown_keeps_the_airplay_route_until_session_teardown() {
        use crate::raop::{
            buffered_audio::PlayoutCommand, connection::new_raop_connection, rtsp::dispatch,
        };
        let addr = "127.0.0.1:7100".parse().unwrap();
        let mut conn = new_raop_connection(receiver(None).shared.clone(), addr, addr);
        conn.is_ap2 = true;
        let (rt, mut realtime) = tokio::sync::mpsc::unbounded_channel();
        let (buf, mut buffered) = tokio::sync::mpsc::unbounded_channel();
        conn.realtime_cmd = Some(rt);
        conn.playout_cmd = Some(buf);
        let mut stream = plist::Dictionary::new();
        stream.insert("type".into(), 96i64.into());
        let mut dict = plist::Dictionary::new();
        dict.insert("streams".into(), plist::Value::Array(vec![stream.into()]));
        let mut body = Vec::new();
        plist::to_writer_binary(&mut body, &dict).unwrap();
        // Validate the entire list before stopping any stream.
        dict.get_mut("streams")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(plist::Dictionary::new().into());
        let mut malformed = Vec::new();
        plist::to_writer_binary(&mut malformed, &dict).unwrap();
        let bad = dispatch(&mut conn, &message("TEARDOWN /", &malformed));
        assert_eq!(bad.status_code(), 400);
        assert!(realtime.is_empty());
        let response = dispatch(&mut conn, &message("TEARDOWN /", &body));
        assert_eq!(response.status_code(), 200);
        assert!(!response.get_disconnect());
        assert!(!String::from_utf8_lossy(response.get_data()).contains("Connection: close"));
        assert!(matches!(realtime.try_recv(), Ok(PlayoutCommand::Stop)));
        assert!(buffered.is_empty());
        assert_eq!(
            dispatch(&mut conn, &message("GET /info", &[])).status_code(),
            200
        );
        assert!(dispatch(&mut conn, &message("TEARDOWN /", &[])).get_disconnect());
        assert!(matches!(buffered.try_recv(), Ok(PlayoutCommand::Stop)));
    }

    #[test]
    fn airplay_1_is_refused_with_timed_delivery() {
        use crate::raop::{connection::new_raop_connection, rtsp::dispatch};
        let sdp = b"v=0\r\nm=audio 0 RTP/AVP 96\r\na=rtpmap:96 AppleLossless\r\n";
        let addr = "127.0.0.1:7100".parse().unwrap();
        let timed = RaopServer::builder()
            .timed_delivery(true)
            .build(Arc::new(Sink))
            .unwrap();
        let mut conn = new_raop_connection(timed.shared.clone(), addr, addr);
        assert_eq!(
            dispatch(&mut conn, &message("ANNOUNCE rtsp://a/1", sdp)).status_code(),
            406
        );
        assert_eq!(
            dispatch(&mut conn, &message("SETUP rtsp://a/1", &[])).status_code(),
            406
        );
        let plain = receiver(None);
        let mut conn = new_raop_connection(plain.shared.clone(), addr, addr);
        assert_ne!(
            dispatch(&mut conn, &message("ANNOUNCE rtsp://a/1", sdp)).status_code(),
            406
        );
    }

    fn setup(
        conn: &mut crate::raop::handlers_ap1::RaopConnection,
        body: plist::Dictionary,
    ) -> Option<plist::Dictionary> {
        let mut bytes = Vec::new();
        plist::to_writer_binary(&mut bytes, &body).unwrap();
        let response = crate::raop::rtsp::dispatch(conn, &message("SETUP rtsp://a/1", &bytes));
        let wire = response.get_data();
        let start = wire.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
        plist::from_bytes(&wire[start..]).ok()
    }

    fn stream_setup(fields: Vec<(&str, plist::Value)>) -> plist::Dictionary {
        let stream: plist::Dictionary = fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let mut body = plist::Dictionary::new();
        body.insert("streams".into(), plist::Value::Array(vec![stream.into()]));
        body
    }

    fn port(dict: &plist::Dictionary, key: &str) -> u16 {
        let dict = match dict.get("streams") {
            Some(streams) => streams.as_array().unwrap()[0].as_dictionary().unwrap(),
            None => dict,
        };
        dict[key].as_unsigned_integer().unwrap() as u16
    }

    fn paired(server: &RaopServer) -> crate::raop::handlers_ap1::RaopConnection {
        let addr = "127.0.0.1:7100".parse().unwrap();
        let mut conn =
            crate::raop::connection::new_raop_connection(server.shared.clone(), addr, addr);
        conn.is_ap2 = true;
        conn.ap2_shared_secret = Some(vec![3; 32]);
        conn
    }

    #[tokio::test]
    async fn unaccepted_side_listeners_close_with_their_connection() {
        let server = receiver(None);
        let mut rc_only = plist::Dictionary::new();
        rc_only.insert("isRemoteControlOnly".into(), true.into());
        let rc_stream = stream_setup(vec![("type", 130i64.into()), ("seed", 1i64.into())]);
        for (body, key) in [
            (
                plist::Dictionary::from_iter([(
                    "timingProtocol".to_string(),
                    plist::Value::from("PTP"),
                )]),
                "eventPort",
            ),
            (rc_only, "eventPort"),
            (rc_stream, "dataPort"),
        ] {
            let mut conn = paired(&server);
            let port = port(&setup(&mut conn, body).unwrap(), key);
            assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_err());
            drop(conn);
            let mut closed = false;
            for _ in 0..200 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                    closed = true;
                    break;
                }
            }
            assert!(closed, "{key} listener outlived its connection");
        }
    }

    #[tokio::test]
    async fn implausible_alac_parameters_are_refused() {
        let server = RaopServer::builder()
            .timed_delivery(true)
            .output_sample_rate(48_000)
            .build(Arc::new(Sink))
            .unwrap();
        let mut conn = paired(&server);
        let key = || ("shk", plist::Value::Data(vec![1; 32]));
        for (kind, field, value) in [
            (96i64, "spf", 0x7fff_ffffi64),
            (96, "spf", 0),
            (96, "sr", 0),
            (96, "sr", 1),
            (103, "spf", 0x7fff_ffff),
        ] {
            let mut fields = vec![("type", kind.into()), key(), (field, value.into())];
            if kind == 103 {
                fields.push(("audioFormat", 0x0004_0000i64.into()));
            }
            assert!(
                setup(&mut conn, stream_setup(fields)).is_none(),
                "{kind} {field}={value}"
            );
        }
        // What senders use: 352 frames, and 4096 for buffered ALAC.
        for (kind, spf) in [(96i64, 352i64), (103, 352), (103, 4096)] {
            let fields = vec![
                ("type", kind.into()),
                key(),
                ("spf", spf.into()),
                ("audioFormat", 0x0004_0000i64.into()),
            ];
            assert!(setup(&mut conn, stream_setup(fields)).is_some());
        }
        // `spf` of a buffered AAC stream does not size an ALAC decoder.
        let aac = vec![
            ("type", 103i64.into()),
            key(),
            ("spf", 1024i64.into()),
            ("audioFormat", 0x0040_0000i64.into()),
        ];
        assert!(setup(&mut conn, stream_setup(aac)).is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auth_setup_returns_success_only_for_a_signed_response() {
        let path = "POST /auth-setup";
        let mut body = [1; 33];
        body[1..].copy_from_slice(
            x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from([7; 32])).as_bytes(),
        );
        assert_eq!(request(&receiver(None), path, &body).status_code(), 404);
        let failed = receiver(Some(TestSigner(false)));
        assert_eq!(request(&failed, path, &body).status_code(), 503);
        let working = receiver(Some(TestSigner(true)));
        assert_eq!(request(&working, path, &body[..32]).status_code(), 400);
        let response = request(&working, path, &body);
        assert_eq!(response.status_code(), 200);
        let wire = response.get_data();
        let header_end = wire.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
        assert_eq!(wire.len() - header_end, 40 + 3 + 2);
    }

    #[test]
    fn both_discovery_records_agree_with_info_on_mfi_support() {
        for enabled in [false, true] {
            let server = receiver(enabled.then_some(TestSigner(true)));
            let response = request(&server, "GET /info", &[]);
            let wire = response.get_data();
            let start = wire.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
            let info = plist::Value::from_reader(std::io::Cursor::new(&wire[start..])).unwrap();
            let bits = info.as_dictionary().unwrap()["features"]
                .as_unsigned_integer()
                .unwrap();
            assert_eq!(bits & (1 << 26) != 0, enabled);
            let expected = format!("0x{:X},0x{:X}", bits & 0xFFFF_FFFF, bits >> 32);
            let records = server.service_info();
            for (txt, key) in [(records.airplay_txt, "features"), (records.raop_txt, "ft")] {
                assert!(txt.contains(&(key.into(), expected.clone())));
            }
        }
    }
}

#[cfg(test)]
mod primitive_tests {
    use super::*;

    #[test]
    fn random_hwaddr_is_locally_administered_unicast_and_random() {
        let a = random_hwaddr();
        let b = random_hwaddr();
        assert_eq!(a.len(), super::super::MAX_HWADDR_LEN);
        for h in [&a, &b] {
            assert_eq!(h[0] & 0x02, 0x02, "locally administered bit");
            assert_eq!(h[0] & 0x01, 0x00, "unicast bit");
        }
        assert_ne!(a, b);
    }

    #[test]
    fn pairing_id_known_answer() {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"abc");
        let digest: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        assert_eq!(
            derive_pi_from_hwaddr(&[1, 2, 3, 4, 5, 6]),
            "7192385c-3c06-45de-95bb-9476ce1d9074"
        );
        assert_ne!(
            derive_pi_from_hwaddr(&[1, 2, 3, 4, 5, 7]),
            derive_pi_from_hwaddr(&[1, 2, 3, 4, 5, 6])
        );
    }
}
