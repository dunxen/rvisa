//! Just enough of the DNS wire format (RFC 1035) for mDNS service browsing.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub(crate) const TYPE_A: u16 = 1;
pub(crate) const TYPE_PTR: u16 = 12;
pub(crate) const TYPE_AAAA: u16 = 28;
pub(crate) const TYPE_SRV: u16 = 33;
const CLASS_IN: u16 = 1;
/// The "unicast response requested" bit of an mDNS question's class.
const QU: u16 = 0x8000;

/// The data of a resource record this module understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RData {
    Ptr(String),
    Srv { port: u16, target: String },
    Addr(IpAddr),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    pub name: String,
    pub data: RData,
}

/// Build a query for the PTR records of each service, such as
/// `_hislip._tcp.local`.
pub(crate) fn query(services: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    // ID 0, standard query, `services.len()` questions.
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(services.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for service in services {
        encode_name(&mut out, service);
        out.extend_from_slice(&TYPE_PTR.to_be_bytes());
        out.extend_from_slice(&(CLASS_IN | QU).to_be_bytes());
    }
    out
}

fn encode_name(out: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        let label = &label.as_bytes()[..label.len().min(63)];
        out.push(label.len() as u8);
        out.extend_from_slice(label);
    }
    out.push(0);
}

/// Parse the answer, authority and additional records of a response.
/// Returns `None` for anything malformed.
pub(crate) fn parse_response(msg: &[u8]) -> Option<Vec<Record>> {
    let count = |i: usize| -> Option<usize> {
        Some(u16::from_be_bytes([*msg.get(i)?, *msg.get(i + 1)?]) as usize)
    };
    let flags = count(2)?;
    if flags & 0x8000 == 0 {
        return None; // a query, not a response
    }
    let questions = count(4)?;
    let records = count(6)? + count(8)? + count(10)?;

    let mut pos = 12;
    for _ in 0..questions {
        pos = read_name(msg, pos)?.1 + 4;
    }
    let mut out = Vec::with_capacity(records);
    for _ in 0..records {
        let (name, after) = read_name(msg, pos)?;
        let header = msg.get(after..after + 10)?;
        let rtype = u16::from_be_bytes([header[0], header[1]]);
        let len = u16::from_be_bytes([header[8], header[9]]) as usize;
        let start = after + 10;
        let rdata = msg.get(start..start + len)?;
        let data = match rtype {
            TYPE_PTR => RData::Ptr(read_name(msg, start)?.0),
            TYPE_SRV if len >= 6 => RData::Srv {
                port: u16::from_be_bytes([rdata[4], rdata[5]]),
                target: read_name(msg, start + 6)?.0,
            },
            TYPE_A if len == 4 => {
                RData::Addr(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]).into())
            }
            TYPE_AAAA if len == 16 => {
                let bytes: [u8; 16] = rdata.try_into().ok()?;
                RData::Addr(Ipv6Addr::from(bytes).into())
            }
            _ => RData::Other,
        };
        out.push(Record { name, data });
        pos = start + len;
    }
    Some(out)
}

/// Read a possibly compressed name at `pos`, returning it (lowercase,
/// without the trailing dot) and the position after it.
fn read_name(msg: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut end = None;
    // Bound the pointer chasing so a loop can't hang us.
    for _ in 0..128 {
        let len = *msg.get(pos)? as usize;
        match len {
            0 => {
                let end = end.unwrap_or(pos + 1);
                return Some((labels.join("."), end));
            }
            l if l & 0xC0 == 0xC0 => {
                let target = ((l & 0x3F) << 8) | *msg.get(pos + 1)? as usize;
                end.get_or_insert(pos + 2);
                pos = target;
            }
            l if l < 64 => {
                let label = msg.get(pos + 1..pos + 1 + l)?;
                labels.push(String::from_utf8_lossy(label).to_ascii_lowercase());
                pos += 1 + l;
            }
            _ => return None,
        }
    }
    None
}

/// Build responses for tests.
#[cfg(test)]
pub(crate) mod build {
    use super::*;

    pub fn response(records: &[(&str, RData)]) -> Vec<u8> {
        let mut out = vec![0, 0, 0x84, 0, 0, 0];
        out.extend_from_slice(&(records.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        for (name, data) in records {
            encode_name(&mut out, name);
            let (rtype, rdata) = match data {
                RData::Ptr(target) => {
                    let mut d = Vec::new();
                    encode_name(&mut d, target);
                    (TYPE_PTR, d)
                }
                RData::Srv { port, target } => {
                    let mut d = vec![0, 0, 0, 0];
                    d.extend_from_slice(&port.to_be_bytes());
                    encode_name(&mut d, target);
                    (TYPE_SRV, d)
                }
                RData::Addr(IpAddr::V4(ip)) => (TYPE_A, ip.octets().to_vec()),
                RData::Addr(IpAddr::V6(ip)) => (TYPE_AAAA, ip.octets().to_vec()),
                RData::Other => (16, b"\x05hello".to_vec()),
            };
            out.extend_from_slice(&rtype.to_be_bytes());
            out.extend_from_slice(&CLASS_IN.to_be_bytes());
            out.extend_from_slice(&120u32.to_be_bytes());
            out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            out.extend_from_slice(&rdata);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_layout() {
        let q = query(&["_hislip._tcp.local"]);
        assert_eq!(&q[4..6], &[0, 1]);
        assert_eq!(&q[12..20], b"\x07_hislip");
        assert_eq!(&q[q.len() - 4..], &[0, 12, 0x80, 1]);
    }

    #[test]
    fn parses_records() {
        let msg = build::response(&[
            (
                "_hislip._tcp.local",
                RData::Ptr("Scope._hislip._tcp.local".into()),
            ),
            (
                "Scope._hislip._tcp.local",
                RData::Srv {
                    port: 4880,
                    target: "scope.local".into(),
                },
            ),
            ("scope.local", RData::Addr("192.168.1.20".parse().unwrap())),
            ("scope.local", RData::Other),
        ]);
        let records = parse_response(&msg).unwrap();
        assert_eq!(records.len(), 4);
        assert_eq!(
            records[0].data,
            RData::Ptr("scope._hislip._tcp.local".into())
        );
        assert_eq!(
            records[1].data,
            RData::Srv {
                port: 4880,
                target: "scope.local".into()
            }
        );
        assert_eq!(records[3].data, RData::Other);
    }

    #[test]
    fn follows_compression_pointers() {
        // One question, "_vxi-11._tcp.local" at offset 12, and one answer
        // whose name and data both point back to it.
        let mut msg = vec![0, 0, 0x84, 0, 0, 1, 0, 1, 0, 0, 0, 0];
        encode_name(&mut msg, "_vxi-11._tcp.local");
        msg.extend_from_slice(&[0, 12, 0, 1]);
        msg.extend_from_slice(&[0xC0, 12]);
        msg.extend_from_slice(&[0, 12, 0, 1, 0, 0, 0, 120, 0, 7]);
        msg.extend_from_slice(&[4, b'D', b'e', b'v', b'1', 0xC0, 12]);
        let records = parse_response(&msg).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "_vxi-11._tcp.local");
        assert_eq!(
            records[0].data,
            RData::Ptr("dev1._vxi-11._tcp.local".into())
        );
    }

    #[test]
    fn rejects_malformed_messages() {
        assert!(parse_response(&[]).is_none());
        // A query rather than a response.
        assert!(parse_response(&query(&["_x._tcp.local"])).is_none());
        // A pointer loop.
        let mut msg = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        msg.extend_from_slice(&[0xC0, 12]);
        assert!(parse_response(&msg).is_none());
        // Truncated record data.
        let good = build::response(&[("a.local", RData::Addr("10.0.0.1".parse().unwrap()))]);
        assert!(parse_response(&good[..good.len() - 1]).is_none());
    }
}
