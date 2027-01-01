//! DACP: remote control of the AirPlay sender from the speaker.
//!
//! An AirPlay sender names its control server in the RTSP headers
//! (`DACP-ID`, `Active-Remote`) and announces it as
//! `iTunes_Ctrl_<DACP-ID>._dacp._tcp`. The receiver sends plain HTTP GETs
//! there: play, pause, next, previous, and the speaker's volume as
//! `dmcp.device-volume` in dB. Music Assistant runs such a server for each
//! AirPlay player. Requests go out on a worker thread so the audio loop
//! never waits for the network.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use crate::mdns;

/// A command for the sender.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Next,
    Previous,
    /// The speaker's volume in AirPlay dB (0 max, -30 lowest, -144 mute).
    Volume(f32),
}

impl Command {
    pub fn path(self) -> String {
        match self {
            Command::Play => "/ctrl-int/1/play".into(),
            Command::Pause => "/ctrl-int/1/pause".into(),
            Command::Next => "/ctrl-int/1/nextitem".into(),
            Command::Previous => "/ctrl-int/1/previtem".into(),
            Command::Volume(db) => format!("/ctrl-int/1/setproperty?dmcp.device-volume={db:.6}"),
        }
    }
}

/// The sender's control server, from its RTSP headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub id: String,
    pub active_remote: String,
    pub host: IpAddr,
}

impl Remote {
    fn service(&self) -> String {
        format!("iTunes_Ctrl_{}._dacp._tcp.local", self.id)
    }
}

pub enum Msg {
    Remote(Remote),
    Command(Command),
}

/// The speaker's 0-100 volume in AirPlay dB.
pub fn airplay_db(volume: u8) -> f32 {
    if volume == 0 {
        -144.0
    } else {
        f32::from(volume.min(100)) / 100.0 * 30.0 - 30.0
    }
}

fn request(remote: &Remote, port: u16, command: Command) -> std::io::Result<String> {
    let address = SocketAddr::new(remote.host, port);
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    // One write: the whole request in one segment.
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {address}\r\nActive-Remote: {}\r\nConnection: close\r\n\r\n",
        command.path(),
        remote.active_remote
    );
    stream.write_all(request.as_bytes())?;
    let mut head = [0u8; 64];
    let n = stream.read(&mut head)?;
    let line = String::from_utf8_lossy(&head[..n]);
    Ok(line.lines().next().unwrap_or_default().to_string())
}

fn worker(rx: &Receiver<Msg>, log: fn(&str)) {
    let mut remote: Option<Remote> = None;
    let mut port: Option<u16> = None;
    while let Ok(first) = rx.recv() {
        // A knob turn queues many volume commands, each a network round
        // trip: keep only the newest volume of what is waiting.
        let mut batch = vec![first];
        batch.extend(rx.try_iter());
        let last_volume = batch
            .iter()
            .rposition(|m| matches!(m, Msg::Command(Command::Volume(_))));
        for (i, msg) in batch.into_iter().enumerate() {
            if matches!(msg, Msg::Command(Command::Volume(_))) && Some(i) != last_volume {
                continue;
            }
            handle(msg, &mut remote, &mut port, log);
        }
    }
}

fn handle(msg: Msg, remote: &mut Option<Remote>, port: &mut Option<u16>, log: fn(&str)) {
    {
        match msg {
            Msg::Remote(r) => {
                if remote.as_ref() != Some(&r) {
                    log(&format!("dacp: sender offers remote control (id {})", r.id));
                    *remote = Some(r);
                    *port = None;
                }
            }
            Msg::Command(command) => {
                let Some(r) = remote.as_ref() else {
                    log(&format!("dacp: no remote control for {command:?}"));
                    return;
                };
                if port.is_none() {
                    *port = mdns::resolve_srv(&r.service(), Duration::from_secs(2))
                        .ok()
                        .flatten();
                    match *port {
                        Some(p) => log(&format!("dacp: control server on port {p}")),
                        None => {
                            log("dacp: the sender's control server did not answer");
                            return;
                        }
                    }
                }
                let Some(p) = *port else { return };
                match request(r, p, command) {
                    Ok(status) => log(&format!("dacp: {command:?}: {status}")),
                    Err(e) => {
                        log(&format!("dacp: {command:?} failed: {e}"));
                        // Look the server up again next time.
                        *port = None;
                    }
                }
            }
        }
    }
}

/// Start the worker; send it the remote and the commands.
pub fn start(log: fn(&str)) -> Sender<Msg> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || worker(&rx, log));
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn paths_and_volume_scale() {
        assert_eq!(Command::Pause.path(), "/ctrl-int/1/pause");
        assert_eq!(Command::Next.path(), "/ctrl-int/1/nextitem");
        assert_eq!(
            Command::Volume(-15.0).path(),
            "/ctrl-int/1/setproperty?dmcp.device-volume=-15.000000"
        );
        assert_eq!(airplay_db(100), 0.0);
        assert_eq!(airplay_db(50), -15.0);
        assert_eq!(airplay_db(0), -144.0);
    }

    #[test]
    fn request_sends_the_token_and_reads_the_status() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 512];
            while !got.ends_with(b"\r\n\r\n") {
                let n = s.read(&mut buf).unwrap();
                assert!(n > 0, "request ended early");
                got.extend_from_slice(&buf[..n]);
            }
            s.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
            String::from_utf8_lossy(&got).into_owned()
        });
        let remote = Remote {
            id: "ABC".into(),
            active_remote: "12345".into(),
            host: "127.0.0.1".parse().unwrap(),
        };
        let status = request(&remote, port, Command::Play).unwrap();
        assert_eq!(status, "HTTP/1.1 204 No Content");
        let sent = server.join().unwrap();
        assert!(sent.starts_with("GET /ctrl-int/1/play HTTP/1.1\r\n"));
        assert!(sent.contains("Active-Remote: 12345\r\n"));
    }
}
