//! BR/EDR SDP server, Core Vol 3 Part B. Static records, one continuation
//! per SDP channel. All multibyte fields here are big endian.
const AUDIO: u16 = 0x110b;
const TARGET: u16 = 0x110c;
const REMOTE: u16 = 0x110e;
const CONTROLLER: u16 = 0x110f;
const SERVICES: [u16; 3] = [AUDIO, TARGET, CONTROLLER];

fn word(v: u16) -> Vec<u8> {
    let [a, b] = v.to_be_bytes();
    vec![9, a, b]
}
fn uuid(v: u16) -> Vec<u8> {
    let [a, b] = v.to_be_bytes();
    vec![0x19, a, b]
}
fn seq(data: Vec<u8>) -> Vec<u8> {
    let [a, b] = (data.len() as u16).to_be_bytes();
    let mut out = if a == 0 {
        vec![0x35, b]
    } else {
        vec![0x36, a, b]
    };
    out.extend(data);
    out
}
fn handle(service: u16) -> u32 {
    0x10000 + u32::from(service)
}

fn descriptors(service: u16) -> (u16, u16, u16, u16, u16) {
    // PSM, transport, version, profile, profile version
    if service == AUDIO {
        (0x19, 0x19, 0x0102, 0x110d, 0x0102)
    } else {
        (0x17, 0x17, 0x0104, REMOTE, 0x0104)
    }
}

fn matches(service: u16, pattern: &[u16]) -> bool {
    let (_, transport, _, profile, _) = descriptors(service);
    pattern
        .iter()
        .all(|id| [service, 0x1002, 0x100, transport, profile].contains(id))
}

fn record(service: u16, attrs: &[(u16, u16)]) -> Vec<u8> {
    let (psm, transport, version, profile, pv) = descriptors(service);
    let mut classes = uuid(service);
    if service == CONTROLLER {
        classes.extend(uuid(REMOTE));
    }
    let mut data = vec![];
    for (id, value) in [
        (
            0,
            [vec![10], handle(service).to_be_bytes().to_vec()].concat(),
        ),
        (1, seq(classes)),
        (
            4,
            seq([
                seq([uuid(0x100), word(psm)].concat()),
                seq([uuid(transport), word(version)].concat()),
            ]
            .concat()),
        ),
        (5, seq(uuid(0x1002))),
        (9, seq(seq([uuid(profile), word(pv)].concat()))),
        (0x311, word(if service == TARGET { 2 } else { 1 })),
    ] {
        if attrs.iter().any(|&(a, b)| (a..=b).contains(&id)) {
            data.extend(word(id));
            data.extend(value);
        }
    }
    seq(data)
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], u16> {
    let (data, tail) = input.split_at_checked(n).ok_or(3u16)?;
    *input = tail;
    Ok(data)
}
fn number(input: &mut &[u8]) -> Result<u16, u16> {
    let b = take(input, 2)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}
fn sequence<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], u16> {
    let len = match take(input, 1)?[0] {
        0x35 => take(input, 1)?[0].into(),
        0x36 => number(input)?.into(),
        _ => return Err(3),
    };
    take(input, len)
}

fn search(input: &mut &[u8]) -> Result<Vec<u16>, u16> {
    let mut list = sequence(input)?;
    let mut pattern = vec![];
    let mut known = true;
    while !list.is_empty() {
        if pattern.len() == 12 {
            return Err(3);
        }
        let kind = take(&mut list, 1)?[0];
        if matches!(kind, 0x1a | 0x1c) {
            known &= number(&mut list)? == 0;
        } else if kind != 0x19 {
            return Err(3);
        }
        pattern.push(number(&mut list)?);
        if kind == 0x1c {
            known &=
                take(&mut list, 12)? == [0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5f, 0x9b, 0x34, 0xfb];
        }
    }
    if pattern.is_empty() {
        return Err(3);
    }
    Ok(SERVICES
        .into_iter()
        .filter(|&s| known && matches(s, &pattern))
        .collect())
}

fn attributes(input: &mut &[u8]) -> Result<Vec<(u16, u16)>, u16> {
    let mut list = sequence(input)?;
    let mut ranges = vec![];
    while !list.is_empty() {
        let tag = take(&mut list, 1)?[0];
        let first = number(&mut list)?;
        let last = match tag {
            9 => first,
            10 => number(&mut list)?,
            _ => return Err(3),
        };
        if first > last || ranges.last().is_some_and(|&(_, end)| end >= first) {
            return Err(3);
        }
        ranges.push((first, last));
    }
    if ranges.is_empty() {
        return Err(3);
    }
    Ok(ranges)
}

#[derive(Default)]
pub(super) struct Server {
    pending: Option<(u8, Vec<u8>, u16)>,
}

impl Server {
    pub fn reply(&mut self, packet: &[u8], mtu: usize) -> Option<Vec<u8>> {
        let [id, a, b, c, d, body @ ..] = packet else {
            return None;
        };
        let result = if body.len() != u16::from_be_bytes([*c, *d]) as usize {
            Err(4)
        } else {
            self.request(*id, body, mtu)
        };
        let (kind, data) = match result {
            Ok(data) => (*id + 1, data),
            Err(code) => (1, code.to_be_bytes().to_vec()),
        };
        let mut reply = vec![kind, *a, *b];
        reply.extend((data.len() as u16).to_be_bytes());
        reply.extend(data);
        Some(reply)
    }

    fn request(&mut self, id: u8, body: &[u8], mtu: usize) -> Result<Vec<u8>, u16> {
        let mut input = body;
        let services = match id {
            2 | 6 => search(&mut input)?,
            4 => {
                let raw = take(&mut input, 4)?;
                vec![
                    SERVICES
                        .into_iter()
                        .find(|&s| handle(s).to_be_bytes() == raw)
                        .ok_or(2u16)?,
                ]
            }
            _ => return Err(3),
        };
        let limit = number(&mut input)? as usize;
        if id == 2 {
            // Three handles fit even in the minimum 48-byte L2CAP MTU.
            if limit == 0 {
                return Err(3);
            }
            if input != [0] {
                return Err(5);
            }
            let n = services.len().min(limit) as u16;
            let mut out = n.to_be_bytes().repeat(2);
            for s in services.into_iter().take(limit) {
                out.extend(handle(s).to_be_bytes());
            }
            out.push(0);
            return Ok(out);
        }
        if limit < 7 {
            return Err(3);
        }
        let ranges = attributes(&mut input)?;
        let query = &body[..body.len() - input.len()];
        let start = match input {
            [0] => 0,
            [2, a, b]
                if self.pending.as_ref().is_some_and(|(kind, q, offset)| {
                    *kind == id && q == query && *offset == u16::from_be_bytes([*a, *b])
                }) =>
            {
                u16::from_be_bytes([*a, *b]) as usize
            }
            _ => return Err(5),
        };
        let mut data = vec![];
        for s in services {
            let entry = record(s, &ranges);
            if id == 4 || entry.len() > 2 {
                data.extend(entry);
            }
        }
        if id == 6 {
            data = seq(data);
        }
        let end = data.len().min(start + limit.min(mtu - 10));
        let mut out = ((end - start) as u16).to_be_bytes().to_vec();
        out.extend(&data[start..end]);
        self.pending = if end < data.len() {
            out.push(2);
            out.extend((end as u16).to_be_bytes());
            Some((id, query.to_vec(), end as u16))
        } else {
            out.push(0);
            None
        };
        Ok(out)
    }
}
