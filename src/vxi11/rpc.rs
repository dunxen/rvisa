//! ONC RPC version 2 (RFC 5531) clients over TCP, with record marking.
//!
//! Calls are cancel-safe: if a call's future is dropped, the next call first
//! finishes sending any part of the old request that was not sent, then
//! discards the old reply when it arrives (replies are matched by xid).

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::xdr::{Decoder, Encoder, malformed};
use crate::error::{Error, Result};
use crate::types::StatusCode;

/// Largest reply accepted, to bound memory use on a misbehaving server.
const MAX_REPLY: usize = 64 * 1024 * 1024;

/// Last-fragment bit of a record-marking header.
const LAST_FRAGMENT: u32 = 0x8000_0000;

const CALL: u32 = 0;
const REPLY: u32 = 1;
const MSG_ACCEPTED: u32 = 0;
const AUTH_NONE: u32 = 0;

/// The portmapper (RFC 1833, version 2), which maps RPC programs to ports.
pub(crate) mod portmap {
    pub const PROGRAM: u32 = 100_000;
    pub const VERSION: u32 = 2;
    pub const PORT: u16 = 111;
    pub const GETPORT: u32 = 3;
    pub const IPPROTO_TCP: u32 = 6;
}

/// An RPC client for one program and version on one TCP connection.
#[derive(Debug)]
pub(crate) struct RpcClient {
    stream: TcpStream,
    program: u32,
    version: u32,
    next_xid: u32,
    /// Request bytes not yet sent, from `out_pos` on.
    out: Vec<u8>,
    out_pos: usize,
    /// Received bytes not yet parsed into records.
    input: Vec<u8>,
}

impl RpcClient {
    pub async fn connect(host: &str, port: u16, program: u32, version: u32) -> Result<Self> {
        let stream = TcpStream::connect((host, port)).await.map_err(|e| {
            Error::new(StatusCode::ERROR_RSRC_NFOUND)
                .with_context(format!("failed to connect to {host} port {port}"))
                .with_source(e)
        })?;
        stream.set_nodelay(true)?;
        Ok(Self::new(stream, program, version))
    }

    pub fn new(stream: TcpStream, program: u32, version: u32) -> Self {
        Self {
            stream,
            program,
            version,
            // Start somewhere other than 0 so that replies to an earlier
            // connection are unlikely to match.
            next_xid: std::process::id().wrapping_mul(0x9E37_79B9),
            out: Vec::new(),
            out_pos: 0,
            input: Vec::new(),
        }
    }

    /// Call procedure `procedure` with XDR-encoded `args`, returning the
    /// XDR-encoded result.
    pub async fn call(&mut self, procedure: u32, args: &[u8]) -> Result<Vec<u8>> {
        // Finish sending an interrupted request; its reply is skipped below.
        self.flush().await?;

        let xid = self.next_xid;
        self.next_xid = self.next_xid.wrapping_add(1);
        let message = encode_call(xid, self.program, self.version, procedure, args);
        let len = u32::try_from(message.len())
            .ok()
            .filter(|&len| len < LAST_FRAGMENT)
            .ok_or_else(|| Error::new(StatusCode::ERROR_INV_LENGTH))?;
        self.out.clear();
        self.out
            .extend_from_slice(&(LAST_FRAGMENT | len).to_be_bytes());
        self.out.extend_from_slice(&message);
        self.out_pos = 0;
        self.flush().await?;

        loop {
            let record = self.read_record().await?;
            if let Some(result) = parse_reply(&record, xid)? {
                return Ok(result.to_vec());
            }
            tracing::trace!("discarding a stale RPC reply");
        }
    }

    async fn flush(&mut self) -> Result<()> {
        while self.out_pos < self.out.len() {
            let n = self.stream.write(&self.out[self.out_pos..]).await?;
            if n == 0 {
                return Err(conn_lost());
            }
            self.out_pos += n;
        }
        Ok(())
    }

    /// Read one record. Partial input stays buffered if the future is
    /// dropped.
    async fn read_record(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some((record, used)) = parse_record(&self.input)? {
                self.input.drain(..used);
                return Ok(record);
            }
            let mut chunk = [0u8; 16 * 1024];
            let n = self.stream.read(&mut chunk).await?;
            if n == 0 {
                return Err(conn_lost());
            }
            self.input.extend_from_slice(&chunk[..n]);
        }
    }
}

/// Encode an RPC call message (without record marking).
pub(crate) fn encode_call(
    xid: u32,
    program: u32,
    version: u32,
    procedure: u32,
    args: &[u8],
) -> Vec<u8> {
    Encoder::new()
        .u32(xid)
        .u32(CALL)
        .u32(2)
        .u32(program)
        .u32(version)
        .u32(procedure)
        .u32(AUTH_NONE)
        .u32(0)
        .u32(AUTH_NONE)
        .u32(0)
        .bytes(args)
        .finish()
}

/// Find the port of an RPC program through the portmapper on `host`.
pub(crate) async fn get_port(
    host: &str,
    portmap_port: u16,
    program: u32,
    version: u32,
    timeout: Duration,
) -> Result<u16> {
    let lookup = async {
        let mut pm =
            RpcClient::connect(host, portmap_port, portmap::PROGRAM, portmap::VERSION).await?;
        let args = Encoder::new()
            .u32(program)
            .u32(version)
            .u32(portmap::IPPROTO_TCP)
            .u32(0)
            .finish();
        let reply = pm.call(portmap::GETPORT, &args).await?;
        Decoder::new(&reply).u32()
    };
    let port = tokio::time::timeout(timeout, lookup).await.map_err(|_| {
        Error::new(StatusCode::ERROR_TMO).with_context(format!("no portmapper reply from {host}"))
    })??;
    match u16::try_from(port) {
        Ok(port) if port != 0 => Ok(port),
        _ => Err(
            Error::new(StatusCode::ERROR_RSRC_NFOUND).with_context(format!(
                "{host} has no RPC program {program:#x} version {version}"
            )),
        ),
    }
}

/// Split one complete record off the front of `input`, returning it and the
/// number of bytes it used.
fn parse_record(input: &[u8]) -> Result<Option<(Vec<u8>, usize)>> {
    let mut record = Vec::new();
    let mut pos = 0;
    loop {
        let Some(header) = input.get(pos..pos + 4) else {
            return Ok(None);
        };
        let header = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let len = (header & !LAST_FRAGMENT) as usize;
        if record.len() + len > MAX_REPLY {
            return Err(malformed("reply too large"));
        }
        let Some(fragment) = input.get(pos + 4..pos + 4 + len) else {
            return Ok(None);
        };
        record.extend_from_slice(fragment);
        pos += 4 + len;
        if header & LAST_FRAGMENT != 0 {
            return Ok(Some((record, pos)));
        }
    }
}

/// The result of the reply to call `xid`, or `None` for another call's reply.
pub(crate) fn parse_reply(record: &[u8], xid: u32) -> Result<Option<&[u8]>> {
    let mut d = Decoder::new(record);
    if d.u32()? != xid {
        return Ok(None);
    }
    if d.u32()? != REPLY {
        return Err(malformed("expected a reply"));
    }
    if d.u32()? != MSG_ACCEPTED {
        return Err(Error::new(StatusCode::ERROR_IO).with_context("RPC call was rejected"));
    }
    let _verifier_flavor = d.u32()?;
    d.opaque()?;
    match d.u32()? {
        0 => Ok(Some(d.rest())),
        stat => {
            let reason = match stat {
                1 => "program unavailable",
                2 => "program version mismatch",
                3 => "procedure unavailable",
                4 => "garbage arguments",
                _ => "system error",
            };
            let code = match stat {
                1..=3 => StatusCode::ERROR_NSUP_OPER,
                _ => StatusCode::ERROR_IO,
            };
            Err(Error::new(code).with_context(format!("RPC call failed: {reason}")))
        }
    }
}

fn conn_lost() -> Error {
    Error::new(StatusCode::ERROR_CONN_LOST).with_context("connection closed by the instrument")
}

/// A minimal RPC server for tests.
#[cfg(test)]
pub(crate) mod server {
    use super::*;

    /// A decoded call.
    #[derive(Debug)]
    pub struct Call {
        pub xid: u32,
        pub program: u32,
        pub procedure: u32,
        pub args: Vec<u8>,
    }

    /// Read one call from `stream`, or `None` at end of stream.
    pub async fn read_call(stream: &mut TcpStream, input: &mut Vec<u8>) -> Option<Call> {
        loop {
            if let Some((record, used)) = parse_record(input).unwrap() {
                input.drain(..used);
                let mut d = Decoder::new(&record);
                let xid = d.u32().unwrap();
                assert_eq!(d.u32().unwrap(), CALL);
                assert_eq!(d.u32().unwrap(), 2);
                let program = d.u32().unwrap();
                let _version = d.u32().unwrap();
                let procedure = d.u32().unwrap();
                for _ in 0..2 {
                    d.u32().unwrap();
                    d.opaque().unwrap();
                }
                let args = d.rest().to_vec();
                return Some(Call {
                    xid,
                    program,
                    procedure,
                    args,
                });
            }
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => input.extend_from_slice(&chunk[..n]),
            }
        }
    }

    /// Encode a successful reply to `xid`, split into `fragments` fragments.
    pub fn reply(xid: u32, result: &[u8], fragments: usize) -> Vec<u8> {
        let body = Encoder::new()
            .u32(xid)
            .u32(REPLY)
            .u32(MSG_ACCEPTED)
            .u32(AUTH_NONE)
            .u32(0)
            .u32(0)
            .bytes(result)
            .finish();
        let size = body.len().div_ceil(fragments.max(1)).max(1);
        let mut out = Vec::new();
        let chunks: Vec<_> = body.chunks(size).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let last = if i + 1 == chunks.len() {
                LAST_FRAGMENT
            } else {
                0
            };
            out.extend_from_slice(&(last | chunk.len() as u32).to_be_bytes());
            out.extend_from_slice(chunk);
        }
        out
    }

    /// Encode a reply with a non-zero accept status.
    pub fn error_reply(xid: u32, accept_stat: u32) -> Vec<u8> {
        let body = Encoder::new()
            .u32(xid)
            .u32(REPLY)
            .u32(MSG_ACCEPTED)
            .u32(AUTH_NONE)
            .u32(0)
            .u32(accept_stat)
            .finish();
        let mut out = (LAST_FRAGMENT | body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&body);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::server::*;
    use super::*;
    use tokio::net::TcpListener;

    async fn pair() -> (RpcClient, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (client, server) = tokio::join!(
            RpcClient::connect("127.0.0.1", port, 0x0607AF, 1),
            listener.accept()
        );
        (client.unwrap(), server.unwrap().0)
    }

    #[tokio::test]
    async fn call_skips_stale_and_fragmented_replies() {
        let (mut client, mut server) = pair().await;
        let srv = tokio::spawn(async move {
            let mut input = Vec::new();
            let call = read_call(&mut server, &mut input).await.unwrap();
            assert_eq!((call.program, call.procedure), (0x0607AF, 11));
            assert_eq!(call.args, [0, 0, 0, 42]);
            // A reply to some other call, then the real one in 3 fragments.
            let mut out = reply(call.xid.wrapping_sub(1), b"old!", 1);
            out.extend(reply(call.xid, &[0, 0, 0, 7], 3));
            server.write_all(&out).await.unwrap();
            server
        });
        let result = client
            .call(11, &Encoder::new().u32(42).finish())
            .await
            .unwrap();
        assert_eq!(result, [0, 0, 0, 7]);
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn accept_errors_and_lost_connections() {
        let (mut client, mut server) = pair().await;
        let srv = tokio::spawn(async move {
            let mut input = Vec::new();
            let call = read_call(&mut server, &mut input).await.unwrap();
            server.write_all(&error_reply(call.xid, 3)).await.unwrap();
            read_call(&mut server, &mut input).await.unwrap();
            // Close without replying.
        });
        let err = client.call(99, &[]).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_OPER);
        let err = client.call(1, &[]).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_CONN_LOST);
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn interrupted_call_does_not_desync() {
        let (mut client, mut server) = pair().await;
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let srv = tokio::spawn(async move {
            let mut input = Vec::new();
            let first = read_call(&mut server, &mut input).await.unwrap();
            let second = read_call(&mut server, &mut input).await.unwrap();
            wait.await.unwrap();
            let mut out = reply(first.xid, b"1st!", 1);
            out.extend(reply(second.xid, b"2nd!", 1));
            server.write_all(&out).await.unwrap();
            server
        });
        // The first call gives up before its reply arrives.
        let timed_out = tokio::time::timeout(Duration::from_millis(50), client.call(1, &[])).await;
        assert!(timed_out.is_err());
        let second = client.call(2, &[]);
        release.send(()).unwrap();
        assert_eq!(second.await.unwrap(), b"2nd!");
        srv.await.unwrap();
    }

    #[test]
    fn partial_records_wait_for_more_input() {
        let full = server::reply(5, b"data", 2);
        for cut in 0..full.len() {
            assert!(
                parse_record(&full[..cut]).unwrap().is_none(),
                "cut at {cut}"
            );
        }
        let (record, used) = parse_record(&full).unwrap().unwrap();
        assert_eq!(used, full.len());
        assert_eq!(parse_reply(&record, 5).unwrap().unwrap(), b"data");
        assert_eq!(parse_reply(&record, 6).unwrap(), None);
    }
}
