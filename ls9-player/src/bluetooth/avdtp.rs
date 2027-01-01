//! SBC and AAC endpoints sharing one active stream. The transport must
//! associate both L2CAP channels with the same peer and drop this session
//! on signalling disconnect. No vendor Bluetooth calls.
use super::{
    MediaError, SBC_CAPABILITIES, SbcConfig, SbcStream,
    aac::{self, AacStream},
};
use crate::playout::Playout;

const DISCOVER: u8 = 1;
const GET_CAPABILITIES: u8 = 2;
const SET_CONFIGURATION: u8 = 3;
const GET_CONFIGURATION: u8 = 4;
const RECONFIGURE: u8 = 5;
const OPEN: u8 = 6;
const START: u8 = 7;
const CLOSE: u8 = 8;
const SUSPEND: u8 = 9;
const ABORT: u8 = 10;
const GET_ALL_CAPABILITIES: u8 = 12;
const SBC: u8 = 1 << 2;
const AAC: u8 = 2 << 2;
const TRANSPORT: u8 = 1;
const CODEC: u8 = 7;

const BAD_LENGTH: u8 = 0x11;
const BAD_SEID: u8 = 0x12;
const IN_USE: u8 = 0x13;
const BAD_CATEGORY: u8 = 0x17;
const INVALID_CAPABILITIES: u8 = 0x1a;
const UNSUPPORTED: u8 = 0x29;
const BAD_STATE: u8 = 0x31;

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub enum State {
    #[default]
    Idle,
    Configured,
    Opening,
    Open,
    Streaming,
    Closing,
}

#[derive(Default)]
pub struct Sink {
    state: State,
    selected: Option<Vec<u8>>,
    stream: Option<Stream>,
    /// Dedicated Bluetooth queue. Suspend/abort cannot flush another source.
    pub output: Playout,
}

enum Stream {
    Sbc(Box<SbcStream>),
    Aac(AacStream),
}

fn capabilities(codec: &[u8]) -> Vec<u8> {
    let mut result = vec![TRANSPORT, 0, CODEC, codec.len() as u8];
    result.extend(codec);
    result
}

// Parse all length-delimited categories before changing the endpoint.
fn selection(mut fields: &[u8], reconfigure: bool, endpoint: u8) -> Result<Vec<u8>, (u8, u8)> {
    let mut transport = false;
    let mut codec = None;
    while let [category, len, rest @ ..] = fields {
        let (body, next) = rest
            .split_at_checked(*len as usize)
            .ok_or((*category, BAD_LENGTH))?;
        fields = next;
        match *category {
            TRANSPORT if !reconfigure && !transport && body.is_empty() => transport = true,
            CODEC if codec.is_none() => {
                let valid = match endpoint {
                    SBC => SbcConfig::parse(body).is_ok(),
                    AAC => aac::Config::parse(body).is_some(),
                    _ => false,
                };
                if !valid {
                    return Err((CODEC, UNSUPPORTED));
                }
                codec = Some(body.to_vec());
            }
            TRANSPORT | CODEC => return Err((*category, INVALID_CAPABILITIES)),
            _ => return Err((*category, BAD_CATEGORY)),
        }
    }
    if !fields.is_empty() {
        return Err((fields[0], BAD_LENGTH));
    }
    if !transport && !reconfigure {
        return Err((TRANSPORT, INVALID_CAPABILITIES));
    }
    codec.ok_or((CODEC, INVALID_CAPABILITIES))
}

impl Sink {
    pub fn state(&self) -> State {
        self.state
    }

    /// One complete, single-packet command. Ignore non-commands and
    /// signalling fragments. Preserve the initiator's transaction label.
    pub fn signal(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let [tag, signal, data @ ..] = packet else {
            return None;
        };
        if tag & 15 != 0 {
            return None;
        }
        let id = signal & 63;
        let mut reply = vec![*tag, id];
        match self.command(id, data) {
            Ok(body) => {
                reply[0] |= 2;
                reply.extend(body);
            }
            Err((_, 0)) => reply[0] |= 1, // general reject for unknown signal
            Err((category, error)) => {
                reply[0] |= 3;
                match id {
                    SET_CONFIGURATION | RECONFIGURE => reply.push(category),
                    START | SUSPEND => reply.push(data.first().copied().unwrap_or(0) & 0xfc),
                    _ => {}
                }
                reply.push(error);
            }
        }
        Some(reply)
    }

    fn command(&mut self, id: u8, data: &[u8]) -> Result<Vec<u8>, (u8, u8)> {
        let selected = self
            .selected
            .as_ref()
            .map(|codec| if codec[1] == 2 { AAC } else { SBC });
        if id == DISCOVER {
            if !data.is_empty() {
                return Err((0, BAD_LENGTH));
            }
            let sep = |id| id | (u8::from(selected == Some(id)) << 1);
            return Ok(vec![sep(SBC), 0x08, sep(AAC), 0x08]);
        }
        if !matches!(id, GET_CAPABILITIES..=ABORT | GET_ALL_CAPABILITIES) {
            return Err((0, 0));
        }
        let Some((&endpoint, rest)) = data.split_first() else {
            return Err((0, BAD_LENGTH));
        };
        let endpoint = endpoint & 0xfc;
        if !matches!(endpoint, SBC | AAC) {
            return Err((0, BAD_SEID));
        }
        if !matches!(id, SET_CONFIGURATION | RECONFIGURE) && !rest.is_empty() {
            return Err((0, BAD_LENGTH));
        }
        match id {
            GET_CAPABILITIES | GET_ALL_CAPABILITIES => {
                return Ok(capabilities(if endpoint == SBC {
                    &SBC_CAPABILITIES
                } else {
                    &aac::CAPABILITIES
                }));
            }
            SET_CONFIGURATION => {
                if self.state != State::Idle {
                    return Err((0, IN_USE));
                }
                let Some((&peer, fields)) = rest.split_first() else {
                    return Err((0, BAD_LENGTH));
                };
                if !(1..=62).contains(&(peer >> 2)) {
                    return Err((0, BAD_SEID));
                }
                self.selected = Some(selection(fields, false, endpoint)?);
                self.state = State::Configured;
            }
            _ if selected != Some(endpoint) => return Err((0, BAD_STATE)),
            GET_CONFIGURATION => {
                return self
                    .selected
                    .as_deref()
                    .map(capabilities)
                    .ok_or((0, BAD_STATE));
            }
            RECONFIGURE if self.state == State::Open => {
                self.selected = Some(selection(rest, true, endpoint)?)
            }
            OPEN if self.state == State::Configured => self.state = State::Opening,
            START if self.state == State::Open => {
                let codec = self.selected.as_deref().ok_or((0, BAD_STATE))?;
                self.stream = Some(if endpoint == SBC {
                    Stream::Sbc(Box::new(SbcStream::new(
                        SbcConfig::parse(codec).map_err(|_| (0, BAD_STATE))?,
                    )))
                } else {
                    Stream::Aac(AacStream::new(
                        aac::Config::parse(codec).ok_or((0, BAD_STATE))?,
                    ))
                });
                self.state = State::Streaming;
            }
            SUSPEND if self.state == State::Streaming => self.stop(State::Open),
            CLOSE if matches!(self.state, State::Open | State::Streaming) => {
                self.stop(State::Closing)
            }
            ABORT => self.disconnected(),
            _ => return Err((0, BAD_STATE)),
        }
        Ok(vec![])
    }

    /// Only the second channel from the configured peer completes OPEN.
    pub fn media_connected(&mut self) -> bool {
        if self.state != State::Opening {
            return false;
        }
        self.state = State::Open;
        true
    }

    pub fn media(&mut self, packet: &[u8], deadline: i64) -> Result<usize, MediaError> {
        match self.stream.as_mut().ok_or(MediaError::NotStreaming)? {
            Stream::Sbc(s) => s.push(packet, deadline, &mut self.output),
            Stream::Aac(s) => s.push(packet, deadline, &mut self.output),
        }
    }

    fn stop(&mut self, state: State) {
        self.stream = None;
        self.output.reset();
        self.state = state;
    }

    /// Unexpected loss, open timeout or completion of a requested close.
    pub fn disconnected(&mut self) {
        self.stop(State::Idle);
        self.selected = None;
    }
}
