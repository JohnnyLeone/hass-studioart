#![cfg(feature = "sendspin")]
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
            // The next request goes out on the following tick.
            self.session.tick(now + 20_000).unwrap();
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
        &json::strings(&["player@v1", "controller@v1"])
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

    // An audio chunk shorter than 13 bytes: discarded outside a stream (as
    // binary data of an inactive role), a protocol error inside one.
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    assert!(s.send_raw(4, &[0; 5], 0).is_ok());
    s.send(START_16, 0);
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

fn chunk_ahead(timestamp: i64, send_ahead: u32, data: &[u8]) -> Vec<u8> {
    let mut body = timestamp.to_be_bytes().to_vec();
    body.extend_from_slice(&send_ahead.to_be_bytes());
    body.extend_from_slice(data);
    body
}

const START_16: &str = r#"{"type":"stream/start","payload":{"server_transmitted":5,"player":{"codec":"pcm","sample_rate":48000,"channels":2,"bit_depth":16}}}"#;

#[test]
fn chunks_measure_arrival_delay_and_lead_from_send_ahead() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(START_16, 1_400_000);
    // The burst that fills the buffer is no steady state: no delay sample.
    s.send_raw(4, &chunk_ahead(2_500_000, 900_000, &[0u8; 8]), 1_450_000)
        .unwrap();
    assert!(s.session.stats.delay.is_empty());
    // 10 s later: server clock is 1_000_005 µs ahead. Sent at server 12.5 s
    // (local 11_499_995), arrives at local 11_503_000: 3_005 µs on the way.
    // Plays at server 13 s (local 11_999_995): 496_995 µs of lead.
    s.send_raw(4, &chunk_ahead(13_000_000, 500_000, &[0u8; 8]), 11_503_000)
        .unwrap();
    // Saturated send_ahead values are no delay samples.
    s.send_raw(4, &chunk_ahead(13_000_100, 0, &[0u8; 8]), 11_503_100)
        .unwrap();
    s.send_raw(4, &chunk_ahead(13_000_200, u32::MAX, &[0u8; 8]), 11_503_200)
        .unwrap();
    let stats = &s.session.stats;
    assert_eq!((stats.chunks, stats.unmeasured, stats.bytes), (4, 2, 32));
    assert_eq!(stats.delay.len(), 1);
    let delay = stats.delay.max().unwrap();
    assert!((delay - 3_005).abs() <= 2, "{delay}");
    let lead = stats.lead.max().unwrap();
    assert!((lead - 496_995).abs() <= 2, "{lead}");
}

fn settable() -> Config {
    Config {
        output_delay_settable: true,
        output_delay_ms: 40,
        ..Config::default()
    }
}

#[test]
fn output_delay_is_reported_settable_and_validated() {
    let (mut s, _) = Server::connect_with(settable());
    let state = player_state(&s.activate_and_sync());
    assert_eq!(
        state.get("output_delay_ms").and_then(Value::as_i64),
        Some(40)
    );
    assert_eq!(
        state.get("supported_commands").unwrap(),
        &json::strings(&["set_output_delay"])
    );
    s.send(
        r#"{"type":"server/command","payload":{"player":{"command":"set_output_delay","output_delay_ms":120}}}"#,
        0,
    );
    assert_eq!(s.session.take_commands(), [Command::OutputDelay(120)]);
    let state = player_state(&s.receive());
    assert_eq!(
        state.get("output_delay_ms").and_then(Value::as_i64),
        Some(120)
    );
    // The output delay moves the lead of the chunks measured after it.
    s.send(START_16, 1_400_000);
    s.send_raw(4, &chunk_ahead(3_000_000, 500_000, &[0u8; 8]), 1_503_000)
        .unwrap();
    let lead = s.session.stats.lead.max().unwrap();
    assert!((lead - 376_995).abs() <= 2, "{lead}");

    let bad = r#"{"type":"server/command","payload":{"player":{"command":"set_output_delay","output_delay_ms":5001}}}"#;
    assert!(s.send_raw(0, bad.as_bytes(), 0).is_err());
}

#[test]
fn output_delay_is_not_offered_unless_it_can_be_kept() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(
        r#"{"type":"server/command","payload":{"player":{"command":"set_output_delay","output_delay_ms":120}}}"#,
        0,
    );
    assert!(s.session.take_commands().is_empty());
}

#[test]
fn experimental_lead_requires_idle_and_is_connection_local() {
    let (mut s, _) = Server::connect();
    assert!(!s.session.trial_lead(1750).unwrap());
    s.activate_and_sync();
    let lead = |v: &[Value]| {
        player_state(v)
            .get("required_lead_time_ms")
            .and_then(Value::as_i64)
    };
    for bad in [-1, 0, 249, 2001] {
        assert!(!s.session.trial_lead(bad).unwrap());
    }
    assert!(s.receive().is_empty());
    assert!(s.session.trial_lead(1750).unwrap());
    assert_eq!(lead(&s.receive()), Some(1750));
    s.send(START_16, 1_400_000);
    assert!(!s.session.trial_lead(1500).unwrap());
    s.session.set_running(true).unwrap();
    assert_eq!(lead(&s.receive()), Some(250));
    s.send(
        r#"{"type":"stream/end","payload":{"roles":["player"]}}"#,
        2_000_000,
    );
    assert_eq!(lead(&s.receive()), Some(1750));
    assert!(s.session.trial_lead(1500).unwrap());
    assert_eq!(lead(&s.receive()), Some(1500));
    let (mut fresh, _) = Server::connect();
    assert_eq!(lead(&fresh.activate_and_sync()), Some(1250));
}

#[test]
fn lead_time_drops_while_the_output_runs_and_returns_after() {
    let (mut s, _) = Server::connect();
    let state = player_state(&s.activate_and_sync());
    let lead = |v: &Value| v.get("required_lead_time_ms").and_then(Value::as_i64);
    assert_eq!(lead(&state), Some(1250));
    assert_eq!(
        state.get("min_buffer_ms").and_then(Value::as_i64),
        Some(300)
    );
    s.session.set_running(true).unwrap();
    assert_eq!(lead(&player_state(&s.receive())), Some(250));
    // No repeat for an unchanged state.
    s.session.set_running(true).unwrap();
    assert!(s.receive().is_empty());
    s.session.set_running(false).unwrap();
    assert_eq!(lead(&player_state(&s.receive())), Some(1250));
}

#[test]
fn min_buffer_follows_a_quiet_network_down_after_a_minute() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(START_16, 1_400_000);
    let mut reported = Vec::new();
    // 110 s of chunks every 20 ms, 2 ms on the way, answering time bursts.
    let mut now = 1_500_000;
    while now < 111_500_000 {
        let server_now = now + 1_000_005;
        s.send_raw(
            4,
            &chunk_ahead(server_now + 500_000, 502_000, &[0u8; 8]),
            now,
        )
        .unwrap();
        s.session.tick(now).unwrap();
        for v in s.receive() {
            match kind(&v) {
                "client/time" => {
                    let t1 = v
                        .get("payload")
                        .unwrap()
                        .get("client_transmitted")
                        .and_then(Value::as_i64)
                        .unwrap();
                    let reply = format!(
                        r#"{{"type":"server/time","payload":{{"client_transmitted":{t1},"server_received":{},"server_transmitted":{}}}}}"#,
                        t1 + 1_000_200,
                        t1 + 1_000_210
                    );
                    s.send(&reply, t1 + 400);
                }
                "client/state" => reported.push(
                    v.get("payload")
                        .unwrap()
                        .get("player")
                        .unwrap()
                        .get("min_buffer_ms")
                        .and_then(Value::as_i64)
                        .unwrap(),
                ),
                _ => {}
            }
        }
        now += 20_000;
    }
    // Samples from 10 s after the start, settled after 30 s of them, then
    // the lower value held 60 s.
    assert_eq!(reported, [150]);
    assert_eq!(s.session.min_buffer_ms(), 150);
}

fn activate_controller(s: &mut Server, roles: &str) {
    s.send(
        &format!(
            r#"{{"type":"server/activate","payload":{{"activities":["playback"],"active_roles":{roles}}}}}"#
        ),
        2_000_000,
    );
}

fn sent_commands(sent: &[Value]) -> Vec<String> {
    sent.iter()
        .filter(|v| kind(v) == "client/command")
        .map(|v| {
            v.get("payload")
                .unwrap()
                .get("controller")
                .unwrap()
                .get("command")
                .and_then(Value::as_str)
                .unwrap()
                .to_string()
        })
        .collect()
}

#[test]
fn speaker_controls_go_to_the_server_through_the_controller_role() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    // Controller role not active yet: nothing is sent.
    assert!(!s.session.controller_command("pause").unwrap());
    activate_controller(&mut s, r#"["player@v1","controller@v1"]"#);
    s.receive();
    // Active, but no server/state yet: the server accepts nothing so far.
    assert!(!s.session.controller_command("pause").unwrap());
    s.send(
        r#"{"type":"server/state","payload":{"controller":{"supported_commands":["play","pause","next","previous","stop","volume"],"volume":30,"muted":false,"repeat":"off","shuffle":false}}}"#,
        2_000_000,
    );
    assert!(s.session.controller_command("pause").unwrap());
    assert!(s.session.controller_command("play").unwrap());
    assert!(
        !s.session.controller_command("switch").unwrap(),
        "not offered"
    );
    assert_eq!(sent_commands(&s.receive()), ["pause", "play"]);

    // A newer state narrows the commands.
    s.send(
        r#"{"type":"server/state","payload":{"controller":{"supported_commands":["play"],"volume":30,"muted":false,"repeat":"off","shuffle":false}}}"#,
        2_000_000,
    );
    assert!(!s.session.controller_command("pause").unwrap());
    // Removing the role discards its state.
    activate_controller(&mut s, r#"["player@v1"]"#);
    s.receive();
    assert!(!s.session.controller_command("play").unwrap());
    assert!(sent_commands(&s.receive()).is_empty());
}

#[test]
fn the_resend_after_a_timed_clear_gives_no_delay_samples() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(START_16, 1_400_000);
    // Steady: a 3 ms sample.
    s.send_raw(4, &chunk_ahead(13_000_000, 500_000, &[0u8; 8]), 11_503_000)
        .unwrap();
    assert_eq!(s.session.stats.delay.len(), 1);
    // An announcement: clear from a time on, then the resent audio queues
    // behind itself for over a second.
    s.send(
        r#"{"type":"stream/clear","payload":{"server_transmitted":5,"from_timestamp":14000000}}"#,
        11_600_000,
    );
    s.send_raw(
        4,
        &chunk_ahead(14_000_000, 2_000_000, &[0u8; 8]),
        12_900_000,
    )
    .unwrap();
    assert_eq!(s.session.stats.delay.len(), 1, "burst not sampled");
    // Ten seconds later samples count again.
    s.send_raw(4, &chunk_ahead(23_200_000, 500_000, &[0u8; 8]), 21_703_000)
        .unwrap();
    assert_eq!(s.session.stats.delay.len(), 2);
}

#[test]
fn every_activation_is_handed_to_the_caller_for_admission() {
    let (mut s, _) = Server::connect();
    assert_eq!(s.session.take_activation(), None);
    s.activate_and_sync();
    assert_eq!(
        s.session.take_activation(),
        Some(vec!["playback".to_string()])
    );
    assert_eq!(s.session.take_activation(), None);
    s.send(
        r#"{"type":"server/activate","payload":{"activities":[]}}"#,
        2_000_000,
    );
    assert_eq!(s.session.take_activation(), Some(vec![]));
    assert_eq!(s.session.server_id().len(), 43);
    // A rejected connection says why and closes.
    s.receive();
    s.session.reject();
    let sent = s.receive();
    let goodbye = sent.iter().find(|v| kind(v) == "client/goodbye").unwrap();
    assert_eq!(
        goodbye
            .get("payload")
            .unwrap()
            .get("reason")
            .and_then(Value::as_str),
        Some("concurrent_attempt")
    );
    assert_eq!(kind(sent.last().unwrap()), "<close>");
}

#[test]
fn a_player_role_activated_later_gets_its_state_at_once() {
    let (mut s, _) = Server::connect();
    // First activation without roles (playback not approved yet).
    s.send(
        r#"{"type":"server/activate","payload":{"activities":[],"active_roles":[]}}"#,
        1_000,
    );
    // Clock sync runs anyway.
    let mut sent = s.receive();
    for _ in 0..8 {
        let t1 = sent[0]
            .get("payload")
            .unwrap()
            .get("client_transmitted")
            .and_then(Value::as_i64)
            .unwrap();
        let reply = format!(
            r#"{{"type":"server/time","payload":{{"client_transmitted":{t1},"server_received":{},"server_transmitted":{}}}}}"#,
            t1 + 1_000_200,
            t1 + 1_000_210
        );
        s.send(&reply, t1 + 400);
        s.session.tick(t1 + 20_000).unwrap();
        sent = s.receive();
    }
    assert!(sent.iter().all(|v| kind(v) != "client/state"));
    // Approved: the player role arrives in the middle of a burst gap.
    s.send(
        r#"{"type":"server/activate","payload":{"activities":["playback"],"active_roles":["player@v1"]}}"#,
        300_000,
    );
    assert!(
        s.receive().iter().any(|v| kind(v) == "client/state"),
        "state at once, not after the next burst"
    );
}

#[test]
fn removing_the_player_role_forgets_the_stream_and_its_running_state() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(START_16, 1_400_000);
    s.session.set_running(true).unwrap();
    s.receive();
    s.session.take_audio();

    activate_controller(&mut s, r#"["controller@v1"]"#);
    assert_eq!(s.session.take_audio(), [Audio::Deactivate]);
    s.session.set_running(true).unwrap(); // Late update from the audio thread.
    activate_controller(&mut s, r#"["player@v1"]"#);
    let state = player_state(&s.receive());
    assert_eq!(
        state.get("required_lead_time_ms").and_then(Value::as_i64),
        Some(1250)
    );
    // Audio from the old stream cannot play before a new stream/start.
    s.send_raw(4, &chunk(3_500_000, &[1; 4]), 2_000_100)
        .unwrap();
    assert!(s.session.take_audio().is_empty());
}

#[test]
fn stream_end_raises_the_lead_time_before_the_next_start() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(START_16, 1_400_000);
    s.session.set_running(true).unwrap();
    s.receive();
    s.send(
        r#"{"type":"stream/end","payload":{"roles":["player"]}}"#,
        2_000_000,
    );
    let state = player_state(&s.receive());
    assert_eq!(
        state.get("required_lead_time_ms").and_then(Value::as_i64),
        Some(1250)
    );
}

#[test]
fn time_requests_are_stamped_when_sent_not_when_the_reply_arrived() {
    let (mut s, _) = Server::connect();
    s.send(
        r#"{"type":"server/activate","payload":{"activities":["playback"],"active_roles":["player@v1"]}}"#,
        1_000,
    );
    let sent = s.receive();
    let t1 = sent[0]
        .get("payload")
        .unwrap()
        .get("client_transmitted")
        .and_then(Value::as_i64)
        .unwrap();
    let reply = format!(
        r#"{{"type":"server/time","payload":{{"client_transmitted":{t1},"server_received":{},"server_transmitted":{}}}}}"#,
        t1 + 1_000_200,
        t1 + 1_000_210
    );
    s.send(&reply, t1 + 400);
    assert!(s.receive().is_empty(), "nothing sent from the reply itself");
    s.session.tick(t1 + 5_000).unwrap();
    let next = s.receive();
    assert_eq!(kind(&next[0]), "client/time");
    assert_eq!(
        next[0]
            .get("payload")
            .unwrap()
            .get("client_transmitted")
            .and_then(Value::as_i64),
        Some(t1 + 5_000)
    );
}

#[test]
fn chunks_sent_faster_than_real_time_give_no_delay_samples() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(START_16, 1_400_000);
    // 25 ms chunks (1200 frames) sent 25 ms apart: steady, sampled.
    let pcm = vec![0u8; 1200 * 4];
    let mut sent = 12_000_000i64; // server transmit time
    let mut now = 11_500_000i64; // after the 10 s settling window
    for _ in 0..4 {
        s.send_raw(4, &chunk_ahead(sent + 500_000, 500_000, &pcm), now)
            .unwrap();
        sent += 25_000;
        now += 25_000;
    }
    assert_eq!(s.session.stats.delay.len(), 4);
    // A refill without any clear: chunks 2 ms apart queue up behind each
    // other; none of them is a delay sample.
    for i in 0..10 {
        s.send_raw(
            4,
            &chunk_ahead(sent + 9_000_000, 9_000_000, &pcm),
            now + i * 30_000,
        )
        .unwrap();
        sent += 2_000;
    }
    assert_eq!(
        s.session.stats.delay.len(),
        5,
        "only the first of the burst"
    );
    // Back to real time.
    sent += 25_000;
    s.send_raw(
        4,
        &chunk_ahead(sent + 500_000, 500_000, &pcm),
        now + 400_000,
    )
    .unwrap();
    assert_eq!(s.session.stats.delay.len(), 6);
}

#[test]
fn a_held_output_reports_the_held_lead() {
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    let lead = |sent: &[Value]| {
        player_state(sent)
            .get("required_lead_time_ms")
            .and_then(Value::as_i64)
    };
    s.session.set_held(true).unwrap();
    assert_eq!(lead(&s.receive()), Some(900), "held: only the unmute");
    s.session.set_running(true).unwrap();
    assert_eq!(lead(&s.receive()), Some(250), "running wins");
    s.session.set_running(false).unwrap();
    assert_eq!(lead(&s.receive()), Some(900), "still held");
    s.session.set_held(false).unwrap();
    assert_eq!(lead(&s.receive()), Some(1250), "released: idle lead");
    // The held lead never exceeds the idle lead.
    assert!(s.session.trial_lead(900).unwrap());
    s.receive();
    s.session.set_held(true).unwrap();
    assert_eq!(lead(&s.receive()), Some(900));
}

#[test]
fn a_hold_during_a_pause_without_playback_is_reported_when_playback_returns() {
    // Music Assistant's pause: playback is removed, then the stream ends,
    // then the audio thread reports the held output.
    let (mut s, _) = Server::connect();
    s.activate_and_sync();
    s.send(START_16, 1_400_000);
    s.session.set_running(true).unwrap();
    s.receive();
    activate_controller(&mut s, r#"["player@v1","controller@v1"]"#);
    s.send(
        r#"{"type":"server/activate","payload":{"activities":[]}}"#,
        2_000_000,
    );
    s.session.set_running(false).unwrap();
    s.session.set_held(true).unwrap();
    s.receive();
    // Resume: playback returns, and the fresh state carries the held lead.
    s.send(
        r#"{"type":"server/activate","payload":{"activities":["playback"]}}"#,
        3_000_000,
    );
    let state = player_state(&s.receive());
    assert_eq!(
        state.get("required_lead_time_ms").and_then(Value::as_i64),
        Some(900)
    );
}

#[test]
fn a_format_that_only_matches_after_truncation_is_refused() {
    for (field, wrong) in [
        ("\"sample_rate\":48000", "\"sample_rate\":4295015296"),
        ("\"channels\":2", "\"channels\":65538"),
        ("\"bit_depth\":16", "\"bit_depth\":65552"),
    ] {
        let (mut s, _) = Server::connect();
        s.activate_and_sync();
        let start = START_16.replace(field, wrong);
        assert!(s.send_raw(0, start.as_bytes(), 0).is_err(), "{wrong}");
    }
}
