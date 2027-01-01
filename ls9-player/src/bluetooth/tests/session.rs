//! Offline H4 peer. Every request enters through the receiver's packet API.
use super::{IPHONE, iphone_packet, rtp};
use crate::bluetooth::{
    controller::Info,
    host::{Error, Incoming, Session, State},
};
use crate::control::Control;

const PEER: [u8; 6] = [1, 2, 3, 4, 5, 6];
const HANDLE: u8 = 42;

#[test]
fn incoming_only_accepts_selected_acl_and_expires() {
    let request = [4, 4, 10, 1, 2, 3, 4, 5, 6, 0, 0, 0, 1];
    let info = Info {
        hci_version: 8,
        acl_bytes: 1021,
        acl_packets: 2,
    };
    assert!(Incoming::accept([9; 6], &request, 0).is_err());
    for n in 0..request.len() {
        assert!(Incoming::accept(PEER, &request[..n], 0).is_err());
    }
    for (status, ms) in [
        ([4, 15, 4, 0, 1, 9, 4], 10_000),
        ([4, 15, 4, 1, 1, 9, 4], 1),
    ] {
        let (mut link, _) = Incoming::accept(PEER, &request, 0).unwrap();
        assert!(link.event(&status, &info, 20, ms).is_err());
    }
}

fn new(bytes: u16) -> Session {
    let info = Info {
        hci_version: 8,
        acl_bytes: bytes,
        acl_packets: 1,
    };
    let request = [4, 4, 10, 1, 2, 3, 4, 5, 6, 0, 0, 0, 1];
    let (mut link, cmd) = Incoming::accept(PEER, &request, 0).unwrap();
    assert_eq!(cmd, [1, 9, 4, 7, 1, 2, 3, 4, 5, 6, 1]);
    assert!(
        link.event(&[4, 15, 4, 0, 1, 9, 4], &info, 20, 0)
            .unwrap()
            .is_none()
    );
    link.event(
        &[4, 3, 11, 0, HANDLE, 0, 1, 2, 3, 4, 5, 6, 1, 0],
        &info,
        20,
        0,
    )
    .unwrap()
    .unwrap()
}

fn event(s: &mut Session, code: u8, args: &[u8]) -> Result<(), Error> {
    let mut packet = vec![4, code, args.len() as u8];
    packet.extend(args);
    s.receive(&packet, 1, 123456)
}

fn command(s: &mut Session, op: u8, args: &[u8]) {
    let mut cmd = vec![1, op, 4, args.len() as u8];
    cmd.extend(args);
    assert_eq!(s.next_packet().unwrap(), cmd);
    assert_eq!(s.next_packet(), None);
    if matches!(op, 0x06 | 0x11 | 0x13) {
        event(s, 0x0f, &[0, 1, op, 4]).unwrap();
    } else {
        event(s, 0x0e, &[&[1, op, 4, 0][..], &PEER].concat()).unwrap();
    }
}

fn compare(s: &mut Session) {
    command(s, 0x11, &[HANDLE, 0]);
    event(s, 0x17, &PEER).unwrap();
    command(s, 0x0c, &PEER);
    event(s, 0x31, &PEER).unwrap();
    command(s, 0x2b, &[&PEER[..], &[1, 0, 1]].concat());
    event(s, 0x33, &[&PEER[..], &123456u32.to_le_bytes()].concat()).unwrap();
    assert_eq!(s.state(), State::Confirm(123456));
}

fn confirm(s: &mut Session) {
    compare(s);
    s.confirm(123456, true, 2).unwrap();
    command(s, 0x2c, &PEER);
    event(s, 0x36, &[&[0][..], &PEER].concat()).unwrap();
}

fn encrypted() -> Session {
    let mut s = new(1021);
    confirm(&mut s);
    event(&mut s, 0x18, &[&PEER[..], &[0; 16], &[8]].concat()).unwrap();
    event(&mut s, 6, &[0, HANDLE, 0]).unwrap();
    assert_eq!(s.state(), State::WaitingForEncryption);
    command(&mut s, 0x13, &[HANDLE, 0, 1]);
    event(&mut s, 8, &[0, HANDLE, 0, 2]).unwrap();
    assert_eq!(s.state(), State::Encrypted);
    s
}

fn fragment(s: &mut Session, flags: u8, data: &[u8]) -> Result<(), Error> {
    let mut packet = vec![2, HANDLE, flags];
    packet.extend((data.len() as u16).to_le_bytes());
    packet.extend(data);
    s.receive(&packet, 3, 123456)
}

fn send(s: &mut Session, cid: u16, data: &[u8]) {
    let mut body = (data.len() as u16).to_le_bytes().to_vec();
    body.extend(cid.to_le_bytes());
    body.extend(data);
    // Split even the L2CAP header. Finish large packets over several ACLs.
    fragment(s, 0x20, &body[..3]).unwrap();
    for part in body[3..].chunks(127) {
        fragment(s, 0x10, part).unwrap();
    }
}

fn read(s: &mut Session, cid: u16) -> Vec<u8> {
    let mut data = vec![];
    loop {
        let packet = s.next_packet().expect("missing ACL packet");
        assert_eq!(
            &packet[..3],
            &[2, HANDLE, if data.is_empty() { 0x20 } else { 0x10 }]
        );
        assert_eq!(
            u16::from_le_bytes([packet[3], packet[4]]) as usize,
            packet.len() - 5
        );
        assert!(s.next_packet().is_none(), "one ACL credit only");
        event(s, 0x13, &[1, HANDLE, 0, 1, 0]).unwrap();
        data.extend_from_slice(&packet[5..]);
        if data.len() >= 4 && data.len() == 4 + u16::from_le_bytes([data[0], data[1]]) as usize {
            break;
        }
    }
    assert_eq!(&data[2..4], &cid.to_le_bytes());
    data[4..].to_vec()
}

fn connect(s: &mut Session, psm: u8, peer: u8, mtu: u16) -> u16 {
    send(s, 1, &[2, 17, 4, 0, psm, 0, peer, 0]);
    let response = read(s, 1);
    let local = response[4];
    assert_eq!(response, [3, 17, 8, 0, local, 0, peer, 0, 0, 0, 0, 0]);
    let request = read(s, 1);
    assert_eq!(request, [4, request[1], 8, 0, peer, 0, 0, 0, 1, 2, 0, 4]);
    let [a, b] = mtu.to_le_bytes();
    send(s, 1, &[4, 18, 8, 0, local, 0, 0, 0, 1, 2, a, b]);
    assert_eq!(read(s, 1), [5, 18, 6, 0, peer, 0, 0, 0, 0, 0]);
    send(s, 1, &[5, request[1], 6, 0, local, 0, 0, 0, 0, 0]);
    local.into()
}

#[test]
fn encrypted_phone_to_stereo_and_cleanup() {
    let mut s = encrypted();
    let signal = connect(&mut s, 25, 81, 672);
    send(&mut s, signal, &[0, 1]);
    assert_eq!(read(&mut s, 81), [2, 1, 4, 8, 8, 8]);
    send(
        &mut s,
        signal,
        &[0x10, 3, 4, 8, 1, 0, 7, 6, 0, 0, IPHONE[2], IPHONE[3], 2, 53],
    );
    assert_eq!(read(&mut s, 81), [0x12, 3]);
    send(&mut s, signal, &[0x20, 6, 4]);
    assert_eq!(read(&mut s, 81), [0x22, 6]);
    let media = connect(&mut s, 25, 82, 672);
    send(&mut s, signal, &[0x30, 7, 4]);
    assert_eq!(read(&mut s, 81), [0x32, 7]);
    let packet = rtp(65535, 0, &iphone_packet(8));
    send(&mut s, media, &packet);
    assert!(s.output().queued_frames() > 1024);
    let mut pcm = vec![];
    s.output().render(1024, 123456, &mut pcm);
    assert_eq!(s.output().stats.silent_frames, 0);
    assert!(pcm.iter().any(|&v| v != 0));
    send(&mut s, signal, &[0x40, 9, 4]);
    assert_eq!(read(&mut s, 81), [0x42, 9]);
    assert_eq!(s.output().queued_frames(), 0);
    send(&mut s, signal, &[0x50, 7, 4]);
    assert_eq!(read(&mut s, 81), [0x52, 7]);
    send(&mut s, media, &packet);
    send(&mut s, 1, &[6, 11, 4, 0, signal as u8, 0, 81, 0]);
    assert_eq!(read(&mut s, 1), [7, 11, 4, 0, signal as u8, 0, 81, 0]);
    let teardown = read(&mut s, 1);
    assert_eq!(&teardown[4..], &[82, 0, media as u8, 0]);
    assert_eq!(s.output().queued_frames(), 0);
    send(&mut s, media, &packet);
    assert_eq!(s.output().queued_frames(), 0);
    connect(&mut s, 25, 81, 672);
    event(&mut s, 5, &[0, HANDLE, 0, 19]).unwrap();
    assert_eq!(s.state(), State::Closed);
    assert_eq!(s.next_packet(), None);
    // Media still in flight after the close is dropped, not a failure.
    let late = [2, HANDLE, 0x20, 4, 0, 0, 0, 0x41, 0];
    assert_eq!(s.receive(&late, 1, 123456), Ok(()));
}

#[test]
fn configure_requires_two_directions_and_a_matching_identifier() {
    let mut s = encrypted();
    send(&mut s, 1, &[2, 1, 4, 0, 25, 0, 88, 0]);
    let local = read(&mut s, 1)[4];
    let request = read(&mut s, 1)[1];
    send(&mut s, 1, &[4, 2, 8, 0, local, 0, 0, 0, 1, 2, 20, 0]);
    assert_eq!(
        read(&mut s, 1),
        [5, 2, 10, 0, 88, 0, 0, 0, 1, 0, 1, 2, 48, 0]
    );
    send(&mut s, 1, &[4, 3, 4, 0, local, 0, 0, 0]);
    assert_eq!(read(&mut s, 1), [5, 3, 6, 0, 88, 0, 0, 0, 0, 0]);
    send(&mut s, 1, &[5, request + 1, 6, 0, local, 0, 0, 0, 0, 0]);
    send(&mut s, local.into(), &[0, 1]);
    assert_eq!(s.next_packet(), None);
    send(&mut s, 1, &[5, request, 6, 0, local, 0, 0, 0, 0, 0]);
    send(&mut s, local.into(), &[0, 1]);
    assert_eq!(read(&mut s, 88), [2, 1, 4, 8, 8, 8]);
    s.tick(20_000);
    assert_eq!(s.state(), State::Encrypted);
}

#[test]
fn abandoned_channel_or_media_open_releases_the_link() {
    for media in [false, true] {
        let mut s = encrypted();
        if media {
            let cid = connect(&mut s, 25, 81, 672);
            send(
                &mut s,
                cid,
                &[0x10, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53],
            );
            assert_eq!(read(&mut s, 81), [0x12, 3]);
            send(&mut s, cid, &[0x20, 6, 4]);
            assert_eq!(read(&mut s, 81), [0x22, 6]);
        } else {
            send(&mut s, 1, &[2, 1, 4, 0, 25, 0, 88, 0]);
        }
        s.tick(10_003);
        assert_eq!(s.state(), State::Closed);
        command(&mut s, 6, &[HANDLE, 0, 19]);
        assert_eq!(s.next_packet(), None);
    }
}

#[test]
fn controller_limits_and_channel_rejection_recover_cleanly() {
    let mut s = encrypted();
    assert_eq!(fragment(&mut s, 0x10, &[1, 2]), Err(Error::Packet));
    assert_eq!(fragment(&mut s, 0x20, &[1, 4, 1, 0]), Err(Error::Packet));
    assert_eq!(
        event(&mut s, 0x13, &[1, HANDLE, 0, 1, 0]),
        Err(Error::Packet)
    );
    send(&mut s, 1, &[2, 1, 4, 0, 5, 0, 64, 0]);
    assert_eq!(read(&mut s, 1), [3, 1, 8, 0, 0, 0, 64, 0, 2, 0, 0, 0]);
    connect(&mut s, 23, 77, 672);
    for _ in 0..16 {
        s.control(Control::Pause).unwrap();
    }
    assert_eq!(s.control(Control::Next), Err(Error::Backpressure));
    event(&mut s, 5, &[0, HANDLE, 0, 19]).unwrap();
    assert_eq!(s.next_packet(), None);
}

#[test]
fn avrcp_capabilities_and_disconnect_drop_the_old_subscription() {
    let mut s = encrypted();
    let cid = connect(&mut s, 23, 77, 672);
    send(
        &mut s,
        cid,
        &[0x20, 17, 14, 1, 72, 0, 0, 25, 88, 16, 0, 0, 1, 3],
    );
    assert_eq!(
        read(&mut s, 77),
        [0x22, 17, 14, 12, 72, 0, 0, 25, 88, 16, 0, 0, 3, 3, 1, 13]
    );
    send(
        &mut s,
        cid,
        &[
            0x30, 17, 14, 3, 72, 0, 0, 25, 88, 49, 0, 0, 5, 13, 0, 0, 0, 0,
        ],
    );
    read(&mut s, 77);
    send(&mut s, 1, &[6, 11, 4, 0, cid as u8, 0, 77, 0]);
    read(&mut s, 1);
    let new_cid = connect(&mut s, 23, 78, 672);
    s.set_volume(44).unwrap();
    assert_eq!(s.next_packet(), None);
    for op in [0x41, 0xc1] {
        send(&mut s, new_cid, &[0, 17, 14, 0, 72, 124, op, 0]);
        assert_eq!(read(&mut s, 78), [2, 17, 14, 9, 72, 124, op, 0]);
    }
    assert_eq!(s.volume(), 45);
}

#[test]
fn pairing_is_explicit_timed_and_bound_to_one_peer() {
    for reject in [false, true] {
        let mut s = new(32);
        compare(&mut s);
        assert_eq!(s.confirm(123455, true, 4), Err(Error::Pairing));
        assert_eq!(s.next_packet(), None);
        if reject {
            s.confirm(123456, false, 5).unwrap();
        } else {
            s.tick(30_000);
        }
        assert_eq!(s.state(), State::Closed);
        assert_eq!(s.confirm(123456, true, 30_001), Err(Error::Pairing));
        command(&mut s, 0x2d, &PEER);
        command(&mut s, 6, &[HANDLE, 0, 19]);
    }
    let mut s = new(32);
    command(&mut s, 0x11, &[HANDLE, 0]);
    assert_eq!(event(&mut s, 0x31, &[9; 6]), Err(Error::Pairing));
    assert_eq!(s.state(), State::Closed);
}

#[test]
fn reject_legacy_unauthenticated_or_unencrypted_audio() {
    let mut s = new(32);
    command(&mut s, 0x11, &[HANDLE, 0]);
    for psm in [23, 25] {
        send(&mut s, 1, &[2, 1, 4, 0, psm, 0, 64, 0]);
        assert_eq!(read(&mut s, 1), [3, 1, 8, 0, 0, 0, 64, 0, 3, 0, 0, 0]);
    }
    assert_eq!(event(&mut s, 0x16, &PEER), Err(Error::Pairing));
    let mut s = new(32);
    confirm(&mut s);
    assert_eq!(
        event(&mut s, 0x18, &[&PEER[..], &[0; 16], &[4]].concat()),
        Err(Error::Pairing)
    );
    assert_eq!(s.state(), State::Closed);
    let mut s = encrypted();
    connect(&mut s, 23, 78, 672);
    s.control(Control::Pause).unwrap();
    assert_eq!(event(&mut s, 8, &[0, HANDLE, 0, 0]), Err(Error::Pairing));
    command(&mut s, 6, &[HANDLE, 0, 19]);
    assert!(s.control(Control::Resume).is_err());
}

#[test]
fn sdp_search_attributes_and_continuation_across_acl_fragments() {
    let mut s = new(7);
    command(&mut s, 0x11, &[HANDLE, 0]);
    let channel = connect(&mut s, 1, 76, 48);
    send(
        &mut s,
        channel,
        &[2, 0, 1, 0, 8, 0x35, 3, 0x19, 0x11, 0x0b, 0, 5, 0],
    );
    assert_eq!(
        read(&mut s, 76),
        [3, 0, 1, 0, 9, 0, 1, 0, 1, 0, 1, 0x11, 0x0b, 0]
    );
    send(
        &mut s,
        channel,
        &[
            4, 0, 2, 0, 12, 0, 1, 0x11, 0x0b, 0, 32, 0x35, 3, 9, 3, 17, 0,
        ],
    );
    assert_eq!(
        read(&mut s, 76),
        [5, 0, 2, 0, 11, 0, 8, 0x35, 6, 9, 3, 17, 9, 0, 1, 0]
    );
    let mut token = vec![0];
    let mut result = vec![];
    for i in 0..32 {
        let mut request = vec![
            6,
            0,
            i,
            0,
            14 + token.len() as u8,
            0x35,
            3,
            0x19,
            0x10,
            2,
            0,
            17,
            0x35,
            5,
            10,
            0,
            0,
            255,
            255,
        ];
        request.extend(&token);
        send(&mut s, channel, &request);
        let reply = read(&mut s, 76);
        assert_eq!(&reply[..3], &[7, 0, i]);
        assert!(reply.len() <= 48);
        let n = reply[6] as usize;
        assert!(n <= 17);
        result.extend_from_slice(&reply[7..7 + n]);
        token = reply[7 + n..].to_vec();
        if token == [0] {
            break;
        }
    }
    assert_eq!(token, [0]);
    for id in [0x0b, 0x0c, 0x0f] {
        assert!(result.windows(3).any(|w| w == [0x19, 0x11, id]));
    }
    send(
        &mut s,
        channel,
        &[
            6, 0, 99, 0, 17, 0x35, 3, 0x19, 0x10, 2, 0, 17, 0x35, 5, 10, 0, 0, 255, 255, 2, 0, 17,
        ],
    );
    assert_eq!(read(&mut s, 76), [1, 0, 99, 0, 2, 0, 5]);
}

#[test]
fn avrcp_keys_volume_and_no_notification_echo() {
    let mut s = encrypted();
    let cid = connect(&mut s, 23, 77, 672);
    let notify = [
        0x30, 17, 14, 3, 0x48, 0, 0, 25, 88, 49, 0, 0, 5, 13, 0, 0, 0, 0,
    ];
    send(&mut s, cid, &notify);
    assert_eq!(
        read(&mut s, 77),
        [0x32, 17, 14, 15, 0x48, 0, 0, 25, 88, 49, 0, 0, 2, 13, 25]
    );
    send(
        &mut s,
        cid,
        &[0x40, 17, 14, 0, 0x48, 0, 0, 25, 88, 80, 0, 0, 1, 64],
    );
    assert_eq!(s.volume(), 50);
    assert_eq!(
        read(&mut s, 77),
        [0x42, 17, 14, 9, 0x48, 0, 0, 25, 88, 80, 0, 0, 1, 64]
    );
    s.set_volume(50).unwrap();
    assert_eq!(s.next_packet(), None);
    s.set_volume(100).unwrap();
    assert_eq!(
        read(&mut s, 77),
        [0x32, 17, 14, 13, 0x48, 0, 0, 25, 88, 49, 0, 0, 2, 13, 127]
    );
    s.set_volume(0).unwrap();
    assert_eq!(s.next_packet(), None);
    for (key, op) in [
        (Control::Pause, 70),
        (Control::Resume, 68),
        (Control::Next, 75),
        (Control::Previous, 76),
        (Control::Stop, 69),
    ] {
        s.control(key).unwrap();
        for action in [op, op | 128] {
            let mut packet = read(&mut s, 77);
            assert_eq!(&packet[1..], &[17, 14, 0, 0x48, 124, action, 0]);
            packet[0] |= 2;
            packet[3] = 9;
            send(&mut s, cid, &packet);
        }
        assert_eq!(s.next_packet(), None);
    }
}

#[test]
fn aac_signalling_and_fragmented_media_over_acl() {
    use super::aac::{SET, STEREO, elements, packet};
    let mut s = encrypted();
    let signal = connect(&mut s, 25, 81, 672);
    send(&mut s, signal, &SET);
    assert_eq!(read(&mut s, 81), [2, 3]);
    send(&mut s, signal, &[0, 6, 8]);
    assert_eq!(read(&mut s, 81), [2, 6]);
    let media = connect(&mut s, 25, 82, 672);
    send(&mut s, signal, &[0, 7, 8]);
    assert_eq!(read(&mut s, 81), [2, 7]);
    let mut seq = 65535u16;
    for (i, frame) in elements(STEREO).into_iter().enumerate() {
        let ts = i as u32 * 1024;
        let before = s.output().queued_frames();
        let (first, last) = frame.split_at(frame.len() / 2);
        send(&mut s, media, &rtp(seq, ts, first));
        assert_eq!(s.output().queued_frames(), before);
        send(&mut s, media, &packet(seq.wrapping_add(1), ts, last));
        assert!(s.output().queued_frames() > before);
        seq = seq.wrapping_add(2);
    }
    let mut pcm = Vec::new();
    s.output().render(4096, 123456, &mut pcm);
    assert_eq!(s.output().stats.silent_frames, 0);
    assert!(pcm.iter().any(|&v| v != 0));
    send(&mut s, signal, &[0, 9, 8]);
    assert_eq!(read(&mut s, 81), [2, 9]);
    assert_eq!(s.output().queued_frames(), 0);
}
