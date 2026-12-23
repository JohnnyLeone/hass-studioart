//! The Sendspin session against a simulated server that speaks the real
//! wire protocol: cleartext init, Noise KKpsk2 as initiator, encrypted
//! JSON and binary messages.

use std::sync::{Arc, Mutex};

use ls9_player::b64;
use ls9_player::json::{self, Value};
use ls9_player::sendspin::clock::TimeFilter;
use ls9_player::sendspin::noise::{Identity, PROTOCOL, SENTINEL_PSK};
use ls9_player::sendspin::session::{Audio, Command, Config, Out, PcmFormat, Phase, Session};

fn quiet(_: &str) {}

struct Server {
    transport: snow::TransportState,
    session: Session,
    filter: Arc<Mutex<TimeFilter>>,
}

fn text(out: &Out) -> Value {
    let Out::Text(bytes) = out else {
        panic!("expected text, got {out:?}")
    };
    json::parse(std::str::from_utf8(bytes).unwrap()).unwrap()
}

impl Server {
    /// Run the handshake up to and including server/hello → client/hello.
    fn connect() -> (Server, Value) {
        Server::connect_with(Config::default())
    }

    fn connect_with(config: Config) -> (Server, Value) {
        let filter = Arc::new(Mutex::new(TimeFilter::default()));
        let identity = Identity::generate().unwrap();
        let mut session = Session::new(config, identity, Arc::clone(&filter), quiet);
        session.start();
        let out = session.take_out();
        let init = text(&out[0]);
        let Out::Text(client_init) = &out[0] else {
            unreachable!()
        };
        assert_eq!(
            init.get("type").and_then(Value::as_str),
            Some("client/init")
        );
        let p = init.get("payload").unwrap();
        assert_eq!(p.get("version").and_then(Value::as_i64), Some(1));
        assert_eq!(
            p.get("suite").and_then(Value::as_str),
            Some("25519_ChaChaPoly_SHA256")
        );
        let client_key =
            b64::decode_url(p.get("client_id").and_then(Value::as_str).unwrap()).unwrap();

        let server_keys = snow::Builder::new(PROTOCOL.parse().unwrap())
            .generate_keypair()
            .unwrap();
        let server_init = format!(
            r#"{{"type":"server/init","payload":{{"server_id":"{}","version":1}}}}"#,
            b64::encode_url(&server_keys.public)
        );
        session.on_text(server_init.as_bytes(), 0).unwrap();
        let prologue = [client_init.as_slice(), server_init.as_bytes()].concat();
        let mut hs = snow::Builder::new(PROTOCOL.parse().unwrap())
            .local_private_key(&server_keys.private)
            .unwrap()
            .remote_public_key(&client_key)
            .unwrap()
            .prologue(&prologue)
            .unwrap()
            .psk(2, &SENTINEL_PSK)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 512];
        let n = hs
            .write_message(
                br#"{"psk_id":"GFsV9tLaSQm9HcFWpKsgYQOr7wFTvNUtkmFwuVz3zoo","psk_category":"sn"}"#,
                &mut msg1,
            )
            .unwrap();
        let noise1 = format!(
            r#"{{"type":"noise/handshake","payload":{{"data":"{}"}}}}"#,
            b64::encode_url(&msg1[..n])
        );
        session.on_text(noise1.as_bytes(), 0).unwrap();
        let reply = text(&session.take_out()[0]);
        let data = reply
            .get("payload")
            .unwrap()
            .get("data")
            .and_then(Value::as_str)
            .unwrap();
        let mut payload = [0u8; 64];
        let n = hs
            .read_message(&b64::decode_url(data).unwrap(), &mut payload)
            .unwrap();
        assert_eq!(&payload[..n], b"{}");
        assert_eq!(session.phase(), Phase::AwaitHello);

        let mut server = Server {
            transport: hs.into_transport_mode().unwrap(),
            session,
            filter,
        };
        server.send(
            r#"{"type":"server/hello","payload":{"name":"Music Assistant"}}"#,
            0,
        );
        let hello = server.receive();
        assert_eq!(hello.len(), 1);
        (server, hello[0].clone())
    }

    fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; plain.len() + 16];
        let n = self.transport.write_message(plain, &mut out).unwrap();
        out.truncate(n);
        out
    }

    fn send_raw(&mut self, kind: u8, body: &[u8], now: i64) -> Result<(), String> {
        let sealed = self.seal(&[&[kind], body].concat());
        self.session.on_binary(&sealed, now).map_err(|e| e.0)
    }

    fn send(&mut self, json_text: &str, now: i64) {
        self.send_raw(0, json_text.as_bytes(), now).unwrap();
    }

    /// Decrypt everything the client sent since the last call.
    fn receive(&mut self) -> Vec<Value> {
        let mut got = Vec::new();
        for out in self.session.take_out() {
            match out {
                Out::Binary(sealed) => {
                    let mut plain = vec![0u8; sealed.len()];
                    let n = self.transport.read_message(&sealed, &mut plain).unwrap();
                    assert_eq!(plain[0], 0, "client sends JSON only");
                    got.push(json::parse(std::str::from_utf8(&plain[1..n]).unwrap()).unwrap());
                }
                Out::Close => got.push(json::parse(r#"{"type":"<close>","payload":{}}"#).unwrap()),
                Out::Text(_) => panic!("cleartext after the handshake"),
            }
        }
        got
    }

    /// Activate for playback and answer one burst of time requests with
    /// a server clock 1 s ahead.
    fn activate_and_sync(&mut self) -> Vec<Value> {
        self.send(
            r#"{"type":"server/activate","payload":{"activities":["playback"],"active_roles":["player@v1"]}}"#,
            1_000,
        );
        let mut now = 1_000;
        let mut sent = self.receive();
        let mut all = Vec::new();
        for _ in 0..8 {
            assert_eq!(kind(&sent[0]), "client/time");
            let t1 = sent[0]
                .get("payload")
                .unwrap()
                .get("client_transmitted")
                .and_then(Value::as_i64)
                .unwrap();
            now = t1 + 400;
            let reply = format!(
                r#"{{"type":"server/time","payload":{{"client_transmitted":{t1},"server_received":{},"server_transmitted":{}}}}}"#,
                t1 + 1_000_200,
                t1 + 1_000_210
            );
            self.send(&reply, now);
            sent = self.receive();
            all.extend(sent.iter().cloned());
        }
        let _ = now;
        all
    }
}

fn kind(v: &Value) -> &str {
    v.get("type").and_then(Value::as_str).unwrap_or("")
}

fn chunk(timestamp: i64, data: &[u8]) -> Vec<u8> {
    let mut body = timestamp.to_be_bytes().to_vec();
    body.extend_from_slice(&50_000u32.to_be_bytes());
    body.extend_from_slice(data);
    body
}

#[test]
fn client_hello_offers_pcm_24_and_16_bit_at_48_khz_unpaired() {
    let (_, hello) = Server::connect();
    assert_eq!(kind(&hello), "client/hello");
    let p = hello.get("payload").unwrap();
    assert_eq!(
        p.get("supported_roles").unwrap(),
        &json::strings(&["player@v1"])
    );
    let support = p.get("player@v1_support").unwrap();
    let formats = support
        .get("supported_formats")
        .and_then(Value::as_array)
        .unwrap();
    let depths: Vec<i64> = formats
        .iter()
        .map(|f| f.get("bit_depth").and_then(Value::as_i64).unwrap())
        .collect();
    assert_eq!(depths, [24, 16]);
    assert!(formats.iter().all(
        |f| f.get("sample_rate").and_then(Value::as_i64) == Some(48_000)
            && f.get("codec").and_then(Value::as_str) == Some("pcm")
    ));
    assert!(
        support
            .get("buffer_capacity")
            .and_then(Value::as_i64)
            .unwrap()
            > 0
    );
    assert!(
        p.get("supported_pair_methods")
            .unwrap()
            .get("pairing_psk")
            .is_some()
    );
    assert_eq!(
        p.get("unpaired_access")
            .unwrap()
            .get("enabled")
            .and_then(Value::as_bool),
        Some(true)
    );
}

#[test]
fn time_sync_burst_feeds_the_filter_then_state_is_sent() {
    let (mut s, _) = Server::connect();
    let sent = s.activate_and_sync();
    let state = sent
        .iter()
        .find(|v| kind(v) == "client/state")
        .expect("client/state after the burst");
    let p = state.get("payload").unwrap();
    assert_eq!(p.get("available").and_then(Value::as_bool), Some(true));
    let player = p.get("player").unwrap();
    assert_eq!(
        player.get("supported_commands").unwrap(),
        &Value::Array(vec![])
    );
    assert!(
        player
            .get("required_lead_time_ms")
            .and_then(Value::as_i64)
            .unwrap()
            > 0
    );
    let filter = s.filter.lock().unwrap();
    assert_eq!(filter.count, 1);
    // Server clock 1 s ahead, symmetric 200 µs path.
    assert!(
        (filter.offset - 1_000_005.0).abs() < 10.0,
        "{}",
        filter.offset
    );
}

#[test]
fn stream_messages_and_audio_become_player_events() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(
        r#"{"type":"group/update","payload":{"playback_state":"playing","group_id":"GFsV9tLaSQm9HcFWpKsgYQOr7wFTvNUtkmFwuVz3zoo","group_name":"Kitchen"}}"#,
        2_000_000,
    );
    s.send(
        r#"{"type":"stream/start","payload":{"server_transmitted":5,"player":{"codec":"pcm","sample_rate":48000,"channels":2,"bit_depth":24}}}"#,
        2_000_000,
    );
    let pcm = [1u8; 6 * 4]; // four 24-bit stereo frames
    s.send_raw(4, &chunk(3_500_000, &pcm), 2_000_100).unwrap();
    // A fragmented chunk: [flags=first][orig=4][data...], then [flags=last][data...].
    let whole = chunk(3_600_000, &[2u8; 12]);
    let mut first = vec![0b10, 4];
    first.extend_from_slice(&whole[..10]);
    s.send_raw(1, &first, 2_000_200).unwrap();
    let mut last = vec![0b01];
    last.extend_from_slice(&whole[10..]);
    s.send_raw(1, &last, 2_000_300).unwrap();
    s.send(
        r#"{"type":"stream/clear","payload":{"server_transmitted":6,"from_timestamp":3600000}}"#,
        2_000_400,
    );
    s.send(
        r#"{"type":"stream/end","payload":{"roles":["player"]}}"#,
        2_000_500,
    );
    // Chunks after the end are discarded.
    s.send_raw(4, &chunk(3_700_000, &pcm), 2_000_600).unwrap();

    let format = PcmFormat {
        sample_rate: 48_000,
        channels: 2,
        bit_depth: 24,
    };
    assert_eq!(
        s.session.take_audio(),
        [
            Audio::Start(format),
            Audio::Chunk {
                timestamp: 3_500_000,
                format,
                data: pcm.to_vec()
            },
            Audio::Chunk {
                timestamp: 3_600_000,
                format,
                data: vec![2u8; 12]
            },
            Audio::Clear {
                from: Some(3_600_000)
            },
            Audio::End,
        ]
    );
}

#[test]
fn audio_is_discarded_until_the_operator_approves_playback() {
    let (mut s, _) = Server::connect();
    // An unapproved unpaired client: activated with no activities or roles.
    s.send(
        r#"{"type":"server/activate","payload":{"activities":[],"active_roles":[]}}"#,
        1_000,
    );
    assert_eq!(kind(&s.receive()[0]), "client/time");
    s.send(
        r#"{"type":"stream/start","payload":{"server_transmitted":5,"player":{"codec":"pcm","sample_rate":48000,"channels":2,"bit_depth":16}}}"#,
        2_000,
    );
    s.send_raw(4, &chunk(9, &[0; 4]), 3_000).unwrap();
    assert!(s.session.take_audio().is_empty());
}

#[test]
fn pairing_requests_get_a_pair_abort() {
    let (mut s, _) = Server::connect();
    s.send(
        r#"{"type":"server/activate","payload":{"activities":["pairing"],"active_roles":[],"pairing":{"method":"pairing_psk"}}}"#,
        1_000,
    );
    let sent = s.receive();
    let abort = sent
        .iter()
        .find(|v| kind(v) == "pair/abort")
        .expect("pair/abort");
    assert_eq!(
        abort
            .get("payload")
            .unwrap()
            .get("reason")
            .and_then(Value::as_str),
        Some("method_not_supported")
    );
}

#[test]
fn protocol_errors_close_the_connection() {
    // A format we never offered.
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    let bad_start = r#"{"type":"stream/start","payload":{"server_transmitted":5,"player":{"codec":"pcm","sample_rate":44100,"channels":2,"bit_depth":16}}}"#;
    assert!(s.send_raw(0, bad_start.as_bytes(), 0).is_err());
    assert_eq!(kind(s.receive().last().unwrap()), "<close>");

    // An audio chunk shorter than 13 bytes.
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    assert!(s.send_raw(4, &[0; 5], 0).is_err());

    // A bad group id.
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    let bad_group = r#"{"type":"group/update","payload":{"playback_state":"playing","group_id":"short","group_name":"x"}}"#;
    assert!(s.send_raw(0, bad_group.as_bytes(), 0).is_err());

    // A stray continuation fragment.
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    assert!(s.send_raw(1, &[0b01, 1, 2], 0).is_err());

    // Tampered ciphertext.
    let (mut s, _) = Server::connect();
    let mut sealed = s.seal(b"\0{}");
    sealed[0] ^= 1;
    assert!(s.session.on_binary(&sealed, 0).is_err());
}

#[test]
fn volume_from_the_speaker_is_reported_read_only() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.session.set_volume(44).unwrap();
    let sent = s.receive();
    let player = sent[0].get("payload").unwrap().get("player").unwrap();
    assert_eq!(player.get("volume").and_then(Value::as_i64), Some(44));
    assert_eq!(
        player.get("supported_commands").unwrap(),
        &Value::Array(vec![])
    );
    // The same value again sends nothing.
    s.session.set_volume(44).unwrap();
    assert!(s.receive().is_empty());
}

fn controlled() -> Config {
    Config {
        name: "Küche".into(),
        mac_address: Some("00:11:22:33:44:55".into()),
        controls: true,
        ..Config::default()
    }
}

fn player_state(sent: &[Value]) -> Value {
    sent.iter()
        .rev()
        .find(|v| kind(v) == "client/state")
        .expect("client/state")
        .get("payload")
        .unwrap()
        .get("player")
        .unwrap()
        .clone()
}

#[test]
fn hello_carries_the_speaker_name_and_mac_address() {
    let (_, hello) = Server::connect_with(controlled());
    let p = hello.get("payload").unwrap();
    assert_eq!(p.get("name").and_then(Value::as_str), Some("Küche"));
    let info = p.get("device_info").unwrap();
    assert_eq!(
        info.get("mac_address").and_then(Value::as_str),
        Some("00:11:22:33:44:55")
    );
    assert_eq!(
        info.get("manufacturer").and_then(Value::as_str),
        Some("Revox")
    );
    // Without a MAC address the field is left out.
    let (_, hello) = Server::connect();
    let info = hello.get("payload").unwrap().get("device_info").unwrap();
    assert!(info.get("mac_address").is_none());
}

#[test]
fn volume_and_mute_are_offered_once_the_volume_is_known() {
    let (mut s, _) = Server::connect_with(controlled());
    let sent = s.activate_and_sync();
    // Volume unknown yet: no commands offered.
    assert_eq!(
        player_state(&sent).get("supported_commands").unwrap(),
        &Value::Array(vec![])
    );
    s.session.set_volume_state(30, false).unwrap();
    let state = player_state(&s.receive());
    assert_eq!(
        state.get("supported_commands").unwrap(),
        &json::strings(&["volume", "mute"])
    );
    assert_eq!(state.get("volume").and_then(Value::as_i64), Some(30));
    assert_eq!(state.get("muted").and_then(Value::as_bool), Some(false));

    s.send(
        r#"{"type":"server/command","payload":{"player":{"command":"volume","volume":45}}}"#,
        0,
    );
    s.send(
        r#"{"type":"server/command","payload":{"player":{"command":"mute","mute":true}}}"#,
        0,
    );
    assert_eq!(
        s.session.take_commands(),
        [Command::Volume(45), Command::Mute(true)]
    );
    s.session.set_volume_state(45, true).unwrap();
    let state = player_state(&s.receive());
    assert_eq!(
        (
            state.get("volume").and_then(Value::as_i64),
            state.get("muted").and_then(Value::as_bool)
        ),
        (Some(45), Some(true))
    );
}

#[test]
fn commands_not_offered_are_ignored_and_bad_values_close() {
    // Read-only player: a volume command is ignored.
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.session.set_volume(20).unwrap();
    s.send(
        r#"{"type":"server/command","payload":{"player":{"command":"volume","volume":45}}}"#,
        0,
    );
    assert!(s.session.take_commands().is_empty());

    let (mut s, _) = Server::connect_with(controlled());
    s.activate_and_sync();
    s.session.set_volume_state(30, false).unwrap();
    let bad = r#"{"type":"server/command","payload":{"player":{"command":"volume","volume":101}}}"#;
    assert!(s.send_raw(0, bad.as_bytes(), 0).is_err());
}
