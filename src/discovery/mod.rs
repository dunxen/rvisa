//! Finding LAN instruments.
//!
//! [`discover_lan`] combines two methods:
//!
//! - **VXI-11 broadcast**: a UDP portmapper request for the VXI-11 core
//!   channel, broadcast on the local network. Every VXI-11 instrument
//!   answers, giving `TCPIP0::<address>::inst0::INSTR`.
//! - **mDNS / DNS-SD** (as LXI instruments advertise themselves): a query
//!   for the `_vxi-11._tcp`, `_hislip._tcp` and `_scpi-raw._tcp` services,
//!   giving VXI-11, HiSLIP and raw socket resources.
//!
//! Both wait for answers for the whole timeout. The broadcast goes to
//! 255.255.255.255, which reaches the network of the default route.

mod dns;

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;

use crate::error::Result;
use crate::resource::types::{ResourceAddress, ResourceClass, TcpIpAddress};
use crate::vxi11::rpc::{self, portmap};
use crate::vxi11::xdr::{Decoder, Encoder};
use dns::RData;

const VXI11_SERVICE: &str = "_vxi-11._tcp.local";
const HISLIP_SERVICE: &str = "_hislip._tcp.local";
const SCPI_RAW_SERVICE: &str = "_scpi-raw._tcp.local";

/// Find VXI-11, HiSLIP and raw-socket instruments on the local network,
/// waiting `timeout` for answers.
///
/// Failures of either method (no network, for example) are logged and
/// leave that method's results out.
pub async fn discover_lan(timeout: Duration) -> Vec<ResourceAddress> {
    let broadcast = SocketAddr::from((Ipv4Addr::BROADCAST, portmap::PORT));
    let mdns = SocketAddr::from((Ipv4Addr::new(224, 0, 0, 251), 5353));
    let (vxi11, lxi) = tokio::join!(
        vxi11_broadcast(broadcast, timeout),
        mdns_browse(mdns, timeout)
    );

    let mut found = BTreeSet::new();
    let mut out = Vec::new();
    let vxi11 = vxi11.unwrap_or_else(|err| {
        tracing::warn!(%err, "VXI-11 broadcast discovery failed");
        Vec::new()
    });
    let lxi = lxi.unwrap_or_else(|err| {
        tracing::warn!(%err, "mDNS discovery failed");
        Vec::new()
    });
    let vxi11 = vxi11
        .into_iter()
        .map(|ip| tcpip(ip.to_string(), Some("inst0"), None));
    for address in lxi.into_iter().chain(vxi11) {
        if found.insert(address.to_resource_string().to_ascii_lowercase()) {
            out.push(address);
        }
    }
    out
}

fn tcpip(host: String, device: Option<&str>, port: Option<u16>) -> ResourceAddress {
    ResourceAddress::TcpIp(TcpIpAddress {
        board: 0,
        host,
        lan_device_name: device.map(str::to_string),
        port,
        resource_class: if port.is_some() {
            ResourceClass::Socket
        } else {
            ResourceClass::Instr
        },
    })
}

/// Send a portmapper GETPORT request for the VXI-11 core channel to
/// `target` (normally a broadcast address) and return the addresses that
/// answer with a port.
pub(crate) async fn vxi11_broadcast(target: SocketAddr, timeout: Duration) -> Result<Vec<IpAddr>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    socket.set_broadcast(true)?;
    let xid = std::process::id() ^ 0x5658_4931;
    let args = Encoder::new()
        .u32(crate::vxi11::DEVICE_CORE)
        .u32(crate::vxi11::VERSION)
        .u32(portmap::IPPROTO_TCP)
        .u32(0)
        .finish();
    let call = rpc::encode_call(
        xid,
        portmap::PROGRAM,
        portmap::VERSION,
        portmap::GETPORT,
        &args,
    );
    socket.send_to(&call, target).await?;

    let mut found = Vec::new();
    collect(&socket, timeout, |data, from| {
        let has_core = matches!(
            rpc::parse_reply(data, xid),
            Ok(Some(result)) if Decoder::new(result).u32().is_ok_and(|port| port != 0)
        );
        if has_core && !found.contains(&from.ip()) {
            found.push(from.ip());
        }
    })
    .await?;
    Ok(found)
}

/// Query `target` (normally the mDNS group) for instrument services and
/// return the resources they describe.
pub(crate) async fn mdns_browse(
    target: SocketAddr,
    timeout: Duration,
) -> Result<Vec<ResourceAddress>> {
    // Sending from a port other than 5353 makes this a "legacy unicast"
    // query (RFC 6762 section 6.7): responders answer this socket directly,
    // so there's no need to share port 5353 with the system's responder.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let services = [VXI11_SERVICE, HISLIP_SERVICE, SCPI_RAW_SERVICE];
    socket.send_to(&dns::query(&services), target).await?;

    let mut records = Vec::new();
    collect(&socket, timeout, |data, _| {
        if let Some(r) = dns::parse_response(data) {
            records.extend(r);
        }
    })
    .await?;
    Ok(resolve(&records))
}

/// Receive datagrams on `socket` until `timeout` has passed.
async fn collect(
    socket: &UdpSocket,
    timeout: Duration,
    mut handle: impl FnMut(&[u8], SocketAddr),
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = vec![0u8; 9000];
    loop {
        match tokio::time::timeout_at(deadline, socket.recv_from(&mut buf)).await {
            Err(_) => return Ok(()),
            Ok(Ok((n, from))) => handle(&buf[..n], from),
            // ICMP errors from earlier sends can surface here; keep waiting.
            Ok(Err(err)) => tracing::trace!(%err, "discovery receive error"),
        }
    }
}

/// Turn DNS-SD records into resource addresses.
fn resolve(records: &[dns::Record]) -> Vec<ResourceAddress> {
    let mut srv = HashMap::new();
    let mut addrs: HashMap<&str, Vec<IpAddr>> = HashMap::new();
    for r in records {
        match &r.data {
            RData::Srv { port, target } => {
                srv.insert(r.name.as_str(), (*port, target.as_str()));
            }
            RData::Addr(ip) => addrs.entry(r.name.as_str()).or_default().push(*ip),
            _ => {}
        }
    }

    let mut out = Vec::new();
    for r in records {
        let RData::Ptr(instance) = &r.data else {
            continue;
        };
        let Some(&(port, target)) = srv.get(instance.as_str()) else {
            continue;
        };
        // Prefer an IPv4 address, then any address, then the host name.
        let ips = addrs.get(target).map(Vec::as_slice).unwrap_or_default();
        let host = ips
            .iter()
            .find(|ip| ip.is_ipv4())
            .or(ips.first())
            .map_or_else(|| target.to_string(), IpAddr::to_string);
        let address = match r.name.as_str() {
            VXI11_SERVICE => tcpip(host, Some("inst0"), None),
            HISLIP_SERVICE if port == crate::hislip::DEFAULT_PORT => {
                tcpip(host, Some("hislip0"), None)
            }
            HISLIP_SERVICE => tcpip(host, Some(&format!("hislip0,{port}")), None),
            SCPI_RAW_SERVICE => tcpip(host, None, Some(port)),
            _ => continue,
        };
        out.push(address);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::dns::build;
    use super::*;

    fn strings(addresses: &[ResourceAddress]) -> Vec<String> {
        let mut s: Vec<_> = addresses.iter().map(|a| a.to_resource_string()).collect();
        s.sort();
        s
    }

    #[tokio::test]
    async fn vxi11_broadcast_finds_portmappers_with_a_core_channel() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, from) = server.recv_from(&mut buf).await.unwrap();
            let call = &buf[..n];
            let xid = u32::from_be_bytes(call[..4].try_into().unwrap());
            // Program, version and procedure of the call, then the args.
            assert_eq!(&call[12..24], &[0, 1, 0x86, 0xA0, 0, 0, 0, 2, 0, 0, 0, 3]);
            assert_eq!(&call[40..44], &[0, 0x06, 0x07, 0xAF]);
            let stale = rpc::server::reply(xid ^ 1, &[0, 0, 0x10, 0], 1);
            let good = rpc::server::reply(xid, &[0, 0, 0x10, 0], 1);
            // Over UDP there's no record marking: drop the 4-byte header.
            server.send_to(&stale[4..], from).await.unwrap();
            server.send_to(&good[4..], from).await.unwrap();
            server.send_to(b"junk", from).await.unwrap();
        });
        let found = vxi11_broadcast(target, Duration::from_millis(200))
            .await
            .unwrap();
        assert_eq!(found, [IpAddr::from([127, 0, 0, 1])]);
    }

    #[tokio::test]
    async fn mdns_browse_resolves_services() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, from) = server.recv_from(&mut buf).await.unwrap();
            assert!(buf[..n].windows(7).any(|w| w == b"_hislip"));
            let srv = |port, target: &str| RData::Srv {
                port,
                target: target.into(),
            };
            // The scope advertises all three services; its address comes
            // in a second packet. The meter has no address record.
            let first = build::response(&[
                (VXI11_SERVICE, RData::Ptr("Scope._vxi-11._tcp.local".into())),
                (
                    HISLIP_SERVICE,
                    RData::Ptr("Scope._hislip._tcp.local".into()),
                ),
                (
                    SCPI_RAW_SERVICE,
                    RData::Ptr("Scope._scpi-raw._tcp.local".into()),
                ),
                ("Scope._vxi-11._tcp.local", srv(111, "scope.local")),
                ("Scope._hislip._tcp.local", srv(4880, "scope.local")),
                ("Scope._scpi-raw._tcp.local", srv(5025, "scope.local")),
            ]);
            let second = build::response(&[
                ("scope.local", RData::Addr("fe80::1".parse().unwrap())),
                ("scope.local", RData::Addr("192.168.1.20".parse().unwrap())),
                (
                    HISLIP_SERVICE,
                    RData::Ptr("Meter._hislip._tcp.local".into()),
                ),
                ("Meter._hislip._tcp.local", srv(4881, "meter.local")),
                // A PTR with no SRV record is ignored.
                (VXI11_SERVICE, RData::Ptr("Ghost._vxi-11._tcp.local".into())),
            ]);
            server.send_to(&first, from).await.unwrap();
            server.send_to(&second, from).await.unwrap();
        });
        let found = mdns_browse(target, Duration::from_millis(200))
            .await
            .unwrap();
        assert_eq!(
            strings(&found),
            [
                "TCPIP0::192.168.1.20::5025::SOCKET",
                "TCPIP0::192.168.1.20::hislip0::INSTR",
                "TCPIP0::192.168.1.20::inst0::INSTR",
                "TCPIP0::meter.local::hislip0,4881::INSTR",
            ]
        );
        // Every result parses back.
        for s in strings(&found) {
            s.parse::<ResourceAddress>().unwrap();
        }
    }
}
