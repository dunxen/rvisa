//! VXI-11 (TCP/IP instrument protocol, `TCPIP::host[::name]::INSTR`).
//!
//! VXI-11 runs ONC RPC over TCP. The client asks the instrument's
//! portmapper for the port of the core channel, opens a link to a device
//! ("inst0" unless the resource string names another, such as "gpib0,5"
//! behind a LAN/GPIB gateway), and then reads and writes through RPC calls.
//! The device enforces the I/O timeout, so a timed-out read leaves the
//! connection in step.

pub(crate) mod rpc;
pub(crate) mod xdr;

#[cfg(test)]
mod tests;

use std::time::Duration;

use async_trait::async_trait;

use crate::error::{Error, Result};
use crate::interface::{DeviceConnection, ReadOutcome, ReadStatus};
use crate::types::StatusCode;
use rpc::RpcClient;
use xdr::{Decoder, Encoder};

/// Core channel program.
pub(crate) const DEVICE_CORE: u32 = 0x0607AF;
/// Abort channel program.
const DEVICE_ASYNC: u32 = 0x0607B0;
pub(crate) const VERSION: u32 = 1;

/// Core channel procedures.
mod proc {
    pub const CREATE_LINK: u32 = 10;
    pub const DEVICE_WRITE: u32 = 11;
    pub const DEVICE_READ: u32 = 12;
    pub const DEVICE_READSTB: u32 = 13;
    pub const DEVICE_TRIGGER: u32 = 14;
    pub const DEVICE_CLEAR: u32 = 15;
    pub const DESTROY_LINK: u32 = 23;
    /// On the abort channel.
    pub const DEVICE_ABORT: u32 = 1;
}

/// `Device_Flags` bits.
mod flags {
    pub const END: u32 = 0x08;
    pub const TERMCHRSET: u32 = 0x80;
}

/// `device_read` reason bits. (REQCNT, 0x01, means the request size was
/// reached.)
mod reason {
    pub const CHR: u32 = 0x02;
    pub const END: u32 = 0x04;
}

/// The LAN device name used when the resource string has none.
pub const DEFAULT_DEVICE_NAME: &str = "inst0";

/// How long to wait for the portmapper, the abort channel and link teardown.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// A link to a VXI-11 device.
#[derive(Debug)]
pub struct Vxi11Connection {
    host: String,
    core: RpcClient,
    link: u32,
    abort_port: u16,
    max_recv_size: usize,
    /// Device-side I/O timeout in milliseconds.
    io_timeout_ms: u32,
    /// A call whose future was dropped before its reply arrived.
    interrupted: bool,
}

impl Vxi11Connection {
    /// Open a link to `device` (such as "inst0") on `host`.
    pub async fn connect(host: &str, device: &str) -> Result<Self> {
        Self::connect_via(host, rpc::portmap::PORT, device).await
    }

    /// Like [`connect`](Self::connect), with the portmapper on another port.
    pub(crate) async fn connect_via(host: &str, portmap_port: u16, device: &str) -> Result<Self> {
        let port = rpc::get_port(host, portmap_port, DEVICE_CORE, VERSION, CONTROL_TIMEOUT).await?;
        let mut core = RpcClient::connect(host, port, DEVICE_CORE, VERSION).await?;

        let client_id = std::process::id() as i32;
        let args = Encoder::new()
            .i32(client_id)
            .bool(false) // lockDevice
            .u32(0) // lock_timeout
            .string(device)
            .finish();
        let reply = core.call(proc::CREATE_LINK, &args).await?;
        let mut d = Decoder::new(&reply);
        check(d.i32()?, "create_link")?;
        let link = d.u32()?;
        let abort_port = d.u32()? as u16;
        // Some devices report 0; any write size then has to be accepted.
        let max_recv_size = match d.u32()? {
            0 => usize::MAX,
            n => n as usize,
        };
        tracing::debug!(host, device, link, max_recv_size, "VXI-11 link created");

        Ok(Self {
            host: host.to_string(),
            core,
            link,
            abort_port,
            max_recv_size,
            io_timeout_ms: 2000,
            interrupted: false,
        })
    }

    /// Call a core procedure, aborting a call that was interrupted first.
    async fn call(&mut self, procedure: u32, args: &[u8]) -> Result<Vec<u8>> {
        if self.interrupted {
            self.abort().await;
        }
        self.interrupted = true;
        let reply = self.core.call(procedure, args).await;
        self.interrupted = false;
        reply
    }

    /// Ask the device to abort the operation in progress, so that the
    /// interrupted call's reply comes back promptly. Best effort: if this
    /// fails, the next call still waits for (and discards) that reply.
    async fn abort(&mut self) {
        let host = self.host.clone();
        let (port, link) = (self.abort_port, self.link);
        let abort = async {
            let mut channel = RpcClient::connect(&host, port, DEVICE_ASYNC, VERSION).await?;
            let reply = channel
                .call(proc::DEVICE_ABORT, &Encoder::new().u32(link).finish())
                .await?;
            check(Decoder::new(&reply).i32()?, "device_abort")
        };
        match tokio::time::timeout(CONTROL_TIMEOUT, abort).await {
            Ok(Ok(())) => tracing::debug!(link, "aborted interrupted VXI-11 call"),
            Ok(Err(err)) => tracing::debug!(link, %err, "VXI-11 abort failed"),
            Err(_) => tracing::debug!(link, "VXI-11 abort timed out"),
        }
    }

    /// The `Device_GenericParms` of readstb, trigger and clear.
    fn generic_params(&self) -> Vec<u8> {
        Encoder::new()
            .u32(self.link)
            .u32(0) // flags
            .u32(0) // lock_timeout
            .u32(self.io_timeout_ms)
            .finish()
    }

    async fn generic(&mut self, procedure: u32, what: &str) -> Result<Vec<u8>> {
        let args = self.generic_params();
        let reply = self.call(procedure, &args).await?;
        check(Decoder::new(&reply).i32()?, what)?;
        Ok(reply)
    }
}

#[async_trait]
impl DeviceConnection for Vxi11Connection {
    async fn write(&mut self, data: &[u8], end: bool) -> Result<usize> {
        let mut sent: usize = 0;
        loop {
            let chunk = &data[sent..data.len().min(sent.saturating_add(self.max_recv_size))];
            let last = sent + chunk.len() == data.len();
            let args = Encoder::new()
                .u32(self.link)
                .u32(self.io_timeout_ms)
                .u32(0) // lock_timeout
                .u32(if end && last { flags::END } else { 0 })
                .opaque(chunk)
                .finish();
            let reply = self.call(proc::DEVICE_WRITE, &args).await?;
            let mut d = Decoder::new(&reply);
            check(d.i32()?, "device_write")?;
            let size = (d.u32()? as usize).min(chunk.len());
            sent += size;
            if sent == data.len() {
                return Ok(sent);
            }
            if size == 0 {
                return Err(
                    Error::new(StatusCode::ERROR_IO).with_context("the device accepted no data")
                );
            }
        }
    }

    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        let request = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        let args = Encoder::new()
            .u32(self.link)
            .u32(request)
            .u32(self.io_timeout_ms)
            .u32(0) // lock_timeout
            .u32(if term_char.is_some() {
                flags::TERMCHRSET
            } else {
                0
            })
            .u32(term_char.unwrap_or(0).into())
            .finish();
        let reply = self.call(proc::DEVICE_READ, &args).await?;
        let mut d = Decoder::new(&reply);
        check(d.i32()?, "device_read")?;
        let why = d.u32()?;
        let data = d.opaque()?;
        if data.len() > buffer.len() {
            return Err(Error::new(StatusCode::ERROR_IO)
                .with_context("the device returned more data than requested"));
        }
        buffer[..data.len()].copy_from_slice(data);
        let status = if why & reason::END != 0 {
            ReadStatus::End
        } else if why & reason::CHR != 0 {
            ReadStatus::TermChar
        } else {
            // REQCNT, or no reason: the message continues.
            ReadStatus::MaxCount
        };
        Ok(ReadOutcome {
            count: data.len(),
            status,
        })
    }

    fn supports_term_char(&self) -> bool {
        true
    }

    fn set_io_timeout(&mut self, timeout: Option<Duration>) -> bool {
        self.io_timeout_ms = timeout.map_or(u32::MAX, |d| {
            u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
        });
        true
    }

    async fn close(&mut self) -> Result<()> {
        let args = Encoder::new().u32(self.link).finish();
        let destroy = self.call(proc::DESTROY_LINK, &args);
        match tokio::time::timeout(CONTROL_TIMEOUT, destroy).await {
            Ok(reply) => check(Decoder::new(&reply?).i32()?, "destroy_link"),
            Err(_) => Err(Error::new(StatusCode::ERROR_TMO)
                .with_context("no reply to destroy_link; the connection is closed anyway")),
        }
    }

    async fn clear(&mut self) -> Result<()> {
        self.generic(proc::DEVICE_CLEAR, "device_clear")
            .await
            .map(drop)
    }

    async fn trigger(&mut self) -> Result<()> {
        self.generic(proc::DEVICE_TRIGGER, "device_trigger")
            .await
            .map(drop)
    }

    async fn read_stb(&mut self) -> Result<u8> {
        let reply = self.generic(proc::DEVICE_READSTB, "device_readstb").await?;
        let mut d = Decoder::new(&reply);
        d.i32()?;
        Ok(d.u32()? as u8)
    }
}

/// Map a VXI-11 `Device_ErrorCode` to a VISA error.
fn check(code: i32, what: &str) -> Result<()> {
    let (status, meaning) = match code {
        0 => return Ok(()),
        1 => (StatusCode::ERROR_NSUP_OPER, "syntax error"),
        3 => (StatusCode::ERROR_RSRC_NFOUND, "device not accessible"),
        4 => (StatusCode::ERROR_INV_OBJECT, "invalid link identifier"),
        5 => (StatusCode::ERROR_INV_PARAMETER, "parameter error"),
        6 => (StatusCode::ERROR_NSUP_OPER, "channel not established"),
        8 => (StatusCode::ERROR_NSUP_OPER, "operation not supported"),
        9 => (StatusCode::ERROR_ALLOC, "out of resources"),
        11 => (
            StatusCode::ERROR_RSRC_LOCKED,
            "device locked by another link",
        ),
        12 => (StatusCode::ERROR_SESN_NLOCKED, "no lock held by this link"),
        15 => (StatusCode::ERROR_TMO, "I/O timeout"),
        17 => (StatusCode::ERROR_IO, "I/O error"),
        21 => (StatusCode::ERROR_INV_RSRC_NAME, "invalid address"),
        23 => (StatusCode::ERROR_ABORT, "aborted"),
        29 => (StatusCode::ERROR_NSUP_OPER, "channel already established"),
        _ => (StatusCode::ERROR_IO, "unknown error"),
    };
    Err(Error::new(status).with_context(format!("VXI-11 {what} failed: {meaning} ({code})")))
}
