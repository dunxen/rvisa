//! Serial (RS-232, `ASRL`) interface.
//!
//! `ASRLn::INSTR` opens COMn on Windows and `/dev/ttyS<n-1>` elsewhere;
//! `ASRL/dev/ttyUSB0::INSTR` and `ASRLCOM3::INSTR` name a port directly.
//! Ports open at 9600 baud, 8 data bits, no parity, one stop bit and no
//! flow control; change these with the `ASRL_*` attributes.

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_serial::{
    ClearBuffer, DataBits, FlowControl, Parity, SerialPort, SerialPortBuilderExt, SerialStream,
    StopBits,
};

use crate::attribute::{self, AttrValue, asrl, attrs};
use crate::error::{Error, Result};
use crate::resource::types::{InterfaceType, ResourceAddress, SerialAddress};
use crate::session::{Session, SessionAttributes};
use crate::types::{StatusCode, ViAttr};

use super::{
    DeviceConnection, Interface, InterfaceCapabilities, ReadOutcome, ReadStatus, SessionId,
};

/// Default baud rate.
const DEFAULT_BAUD: u32 = 9600;

/// How much to read from the port at a time.
const RECV_CHUNK: usize = 4096;

/// Serial interface implementation.
#[derive(Debug, Default)]
pub struct SerialInterface;

impl SerialInterface {
    /// Create a new serial interface.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Interface for SerialInterface {
    fn interface_type(&self) -> InterfaceType {
        InterfaceType::Serial
    }

    async fn enumerate_resources(&self) -> Result<Vec<ResourceAddress>> {
        let ports = tokio::task::spawn_blocking(tokio_serial::available_ports)
            .await
            .map_err(|e| Error::new(StatusCode::ERROR_SYSTEM_ERROR).with_source(e))?
            .map_err(serial_error)?;
        Ok(ports
            .into_iter()
            .map(|port| ResourceAddress::Serial(address_for(&port.port_name)))
            .collect())
    }

    async fn open_session(
        &self,
        session_id: SessionId,
        address: ResourceAddress,
    ) -> Result<Session> {
        let ResourceAddress::Serial(serial) = &address else {
            return Err(Error::new(StatusCode::ERROR_INV_RSRC_NAME)
                .with_context("expected a serial address"));
        };
        let name = serial.system_port_name();
        let port = tokio_serial::new(&name, DEFAULT_BAUD)
            .data_bits(DataBits::Eight)
            .parity(Parity::None)
            .stop_bits(StopBits::One)
            .flow_control(FlowControl::None)
            .open_native_async()
            .map_err(|e| serial_error(e).with_context(format!("failed to open {name}")))?;
        tracing::debug!(port = name, "serial port opened");

        // Like VISA, reads end at the termination character (VI_ATTR_ASRL_END_IN
        // is VI_ASRL_END_TERMCHAR), and the termination character is '\n'.
        let attributes = SessionAttributes {
            term_char_enabled: true,
            ..SessionAttributes::default()
        };
        Ok(Session::with_attributes(
            session_id,
            address,
            Box::new(SerialConnection::new(port)),
            attributes,
        ))
    }

    fn name(&self) -> &'static str {
        "Serial"
    }

    fn capabilities(&self) -> InterfaceCapabilities {
        InterfaceCapabilities {
            async_io: true,
            srq: false,
            trigger: false,
            clear: true,
            max_transfer_size: 0,
        }
    }
}

/// The resource address for a port reported by the system.
fn address_for(port_name: &str) -> SerialAddress {
    let com_number = port_name
        .strip_prefix("COM")
        .and_then(|n| n.parse::<u16>().ok())
        .filter(|_| cfg!(windows));
    match com_number {
        Some(board) => SerialAddress {
            board,
            port_name: None,
            resource_class: crate::resource::types::ResourceClass::Instr,
        },
        None => SerialAddress {
            board: 0,
            port_name: Some(port_name.to_string()),
            resource_class: crate::resource::types::ResourceClass::Instr,
        },
    }
}

/// An open serial port.
#[derive(Debug)]
pub(crate) struct SerialConnection {
    port: SerialStream,
    /// Received bytes not yet returned by `read`.
    recv: Vec<u8>,
    /// `VI_ATTR_ASRL_END_IN`.
    end_in: u16,
}

impl SerialConnection {
    pub(crate) fn new(port: SerialStream) -> Self {
        Self {
            port,
            recv: Vec::new(),
            end_in: asrl::END_TERMCHAR,
        }
    }

    fn take(&mut self, buffer: &mut [u8], n: usize, status: ReadStatus) -> ReadOutcome {
        buffer[..n].copy_from_slice(&self.recv[..n]);
        self.recv.drain(..n);
        ReadOutcome { count: n, status }
    }
}

#[async_trait]
impl DeviceConnection for SerialConnection {
    async fn write(&mut self, data: &[u8], _end: bool) -> Result<usize> {
        self.port.write_all(data).await?;
        self.port.flush().await?;
        Ok(data.len())
    }

    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        // A serial line has no END indicator of its own: a read ends at the
        // termination character (reported as END when VI_ATTR_ASRL_END_IN
        // says so) or when the buffer is full.
        loop {
            let window = self.recv.len().min(buffer.len());
            if let Some(t) = term_char
                && let Some(i) = self.recv[..window].iter().position(|&b| b == t)
            {
                let status = if self.end_in == asrl::END_TERMCHAR {
                    ReadStatus::End
                } else {
                    ReadStatus::TermChar
                };
                return Ok(self.take(buffer, i + 1, status));
            }
            if self.recv.len() >= buffer.len() {
                return Ok(self.take(buffer, buffer.len(), ReadStatus::MaxCount));
            }
            // Read into a local buffer: if this future is dropped, nothing
            // has been added to `recv`.
            let mut chunk = [0u8; RECV_CHUNK];
            let n = self.port.read(&mut chunk).await?;
            if n == 0 {
                return Err(Error::new(StatusCode::ERROR_CONN_LOST)
                    .with_context("the serial port was closed"));
            }
            self.recv.extend_from_slice(&chunk[..n]);
        }
    }

    fn supports_term_char(&self) -> bool {
        true
    }

    async fn close(&mut self) -> Result<()> {
        Ok(())
    }

    async fn clear(&mut self) -> Result<()> {
        self.recv.clear();
        self.port.clear(ClearBuffer::All).map_err(serial_error)
    }

    async fn get_attribute(&mut self, attr: ViAttr) -> Result<AttrValue> {
        let p = &self.port;
        let value = match attr {
            attrs::ASRL_BAUD => AttrValue::U32(p.baud_rate().map_err(serial_error)?),
            attrs::ASRL_DATA_BITS => AttrValue::U16(match p.data_bits().map_err(serial_error)? {
                DataBits::Five => 5,
                DataBits::Six => 6,
                DataBits::Seven => 7,
                DataBits::Eight => 8,
            }),
            attrs::ASRL_PARITY => AttrValue::U16(match p.parity().map_err(serial_error)? {
                Parity::None => asrl::PAR_NONE,
                Parity::Odd => asrl::PAR_ODD,
                Parity::Even => asrl::PAR_EVEN,
            }),
            attrs::ASRL_STOP_BITS => AttrValue::U16(match p.stop_bits().map_err(serial_error)? {
                StopBits::One => asrl::STOP_ONE,
                StopBits::Two => asrl::STOP_TWO,
            }),
            attrs::ASRL_FLOW_CNTRL => {
                AttrValue::U16(match p.flow_control().map_err(serial_error)? {
                    FlowControl::None => asrl::FLOW_NONE,
                    FlowControl::Software => asrl::FLOW_XON_XOFF,
                    FlowControl::Hardware => asrl::FLOW_RTS_CTS,
                })
            }
            attrs::ASRL_AVAIL_NUM => {
                let pending = p.bytes_to_read().map_err(serial_error)? as usize;
                AttrValue::U32(u32::try_from(pending + self.recv.len()).unwrap_or(u32::MAX))
            }
            attrs::ASRL_END_IN => AttrValue::U16(self.end_in),
            attrs::ASRL_END_OUT => AttrValue::U16(asrl::END_NONE),
            _ => return Err(attribute::not_supported(attr)),
        };
        Ok(value)
    }

    async fn set_attribute(&mut self, attr: ViAttr, value: &AttrValue) -> Result<()> {
        let unsupported = || attribute_state(attr, value);
        let p = &mut self.port;
        match attr {
            attrs::ASRL_BAUD => p.set_baud_rate(value.as_u32(attr)?),
            attrs::ASRL_DATA_BITS => p.set_data_bits(match value.as_u16(attr)? {
                5 => DataBits::Five,
                6 => DataBits::Six,
                7 => DataBits::Seven,
                8 => DataBits::Eight,
                _ => return Err(unsupported()),
            }),
            attrs::ASRL_PARITY => p.set_parity(match value.as_u16(attr)? {
                asrl::PAR_NONE => Parity::None,
                asrl::PAR_ODD => Parity::Odd,
                asrl::PAR_EVEN => Parity::Even,
                _ => return Err(unsupported()),
            }),
            attrs::ASRL_STOP_BITS => p.set_stop_bits(match value.as_u16(attr)? {
                asrl::STOP_ONE => StopBits::One,
                asrl::STOP_TWO => StopBits::Two,
                _ => return Err(unsupported()),
            }),
            attrs::ASRL_FLOW_CNTRL => p.set_flow_control(match value.as_u16(attr)? {
                asrl::FLOW_NONE => FlowControl::None,
                asrl::FLOW_XON_XOFF => FlowControl::Software,
                asrl::FLOW_RTS_CTS => FlowControl::Hardware,
                _ => return Err(unsupported()),
            }),
            attrs::ASRL_END_IN => {
                self.end_in = match value.as_u16(attr)? {
                    v @ (asrl::END_NONE | asrl::END_TERMCHAR) => v,
                    _ => return Err(unsupported()),
                };
                return Ok(());
            }
            attrs::ASRL_END_OUT => {
                return match value.as_u16(attr)? {
                    asrl::END_NONE => Ok(()),
                    _ => Err(unsupported()),
                };
            }
            attrs::ASRL_AVAIL_NUM => return Err(attribute::read_only(attr)),
            _ => return Err(attribute::not_supported(attr)),
        }
        .map_err(serial_error)
    }
}

fn attribute_state(attr: ViAttr, value: &AttrValue) -> Error {
    Error::new(StatusCode::ERROR_NSUP_ATTR_STATE)
        .with_context(format!("{value} is not a supported value for {attr:?}"))
}

fn serial_error(e: tokio_serial::Error) -> Error {
    use std::io::ErrorKind as Io;
    use tokio_serial::ErrorKind as K;
    let status = match e.kind() {
        K::NoDevice | K::Io(Io::NotFound) => StatusCode::ERROR_RSRC_NFOUND,
        K::Io(Io::PermissionDenied) => StatusCode::ERROR_NPERMISSION,
        K::InvalidInput => StatusCode::ERROR_NSUP_ATTR_STATE,
        _ => StatusCode::ERROR_IO,
    };
    Error::new(status).with_context(e.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::resource::types::ResourceClass;

    /// A session on one end of a pseudo-terminal, and the other end.
    fn pair() -> (Session, SerialStream) {
        let (ours, device) = SerialStream::pair().unwrap();
        let address = ResourceAddress::Serial(SerialAddress {
            board: 0,
            port_name: Some("/dev/pts/test".into()),
            resource_class: ResourceClass::Instr,
        });
        let attributes = SessionAttributes {
            term_char_enabled: true,
            ..SessionAttributes::default()
        };
        let session = Session::with_attributes(
            SessionId::new(1),
            address,
            Box::new(SerialConnection::new(ours)),
            attributes,
        );
        (session, device)
    }

    /// Answer `*IDN?` once, in two pieces.
    async fn answer_once(mut device: SerialStream) -> SerialStream {
        let mut buf = Vec::new();
        while !buf.ends_with(b"\n") {
            let mut chunk = [0u8; 64];
            let n = device.read(&mut chunk).await.unwrap();
            buf.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(buf, b"*IDN?\n");
        device.write_all(b"FAKE,SER").await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        device.write_all(b"IAL,0,1.0\nnext\n").await.unwrap();
        device
    }

    #[tokio::test]
    async fn query_over_a_pty() {
        let (session, device) = pair();
        let device = tokio::spawn(answer_once(device));
        assert_eq!(session.query("*IDN?").await.unwrap(), "FAKE,SERIAL,0,1.0\n");
        device.await.unwrap();
        // The next line stays buffered for the next read.
        assert_eq!(session.read_string().await.unwrap(), "next\n");
    }

    #[tokio::test]
    async fn end_in_controls_the_read_status() {
        let (session, mut device) = pair();
        device.write_all(b"a\nb\n").await.unwrap();
        let mut buf = [0u8; 16];
        let a = session.read(&mut buf).await.unwrap();
        assert_eq!((&buf[..a.count], a.status), (&b"a\n"[..], ReadStatus::End));

        session
            .set_attribute(attrs::ASRL_END_IN, asrl::END_NONE)
            .await
            .unwrap();
        let b = session.read(&mut buf).await.unwrap();
        assert_eq!(
            (&buf[..b.count], b.status),
            (&b"b\n"[..], ReadStatus::TermChar)
        );

        let err = session
            .set_attribute(attrs::ASRL_END_IN, asrl::END_BREAK)
            .await
            .unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR_STATE);
    }

    #[tokio::test]
    async fn read_times_out_without_a_terminator() {
        let (session, mut device) = pair();
        session.set_timeout(50).await;
        device.write_all(b"partial").await.unwrap();
        let err = session.read_string().await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_TMO);
        // The bytes received so far are kept.
        device.write_all(b" line\n").await.unwrap();
        assert_eq!(session.read_string().await.unwrap(), "partial line\n");
    }

    #[tokio::test]
    async fn port_settings() {
        let (session, mut device) = pair();
        let get = async |attr| session.get_attribute(attr).await.unwrap();
        // On macOS every settings change also sets the baud rate with the
        // IOSSIOSPEED ioctl, which pseudo-terminals reject with ENOTTY, so
        // valid settings can only be applied on other systems.
        if cfg!(not(any(target_os = "macos", target_os = "ios"))) {
            session
                .set_attribute(attrs::ASRL_BAUD, 115_200u32)
                .await
                .unwrap();
            assert_eq!(get(attrs::ASRL_BAUD).await, AttrValue::U32(115_200));
            // A pseudo-terminal accepts, but ignores, the character size,
            // parity and stop bits, so only check that they are accepted.
            for (attr, value) in [
                (attrs::ASRL_DATA_BITS, 7u16),
                (attrs::ASRL_PARITY, asrl::PAR_EVEN),
                (attrs::ASRL_STOP_BITS, asrl::STOP_TWO),
                (attrs::ASRL_FLOW_CNTRL, asrl::FLOW_NONE),
            ] {
                session.set_attribute(attr, value).await.unwrap();
            }
        }

        for (attr, bad) in [
            (attrs::ASRL_DATA_BITS, 9u16),
            (attrs::ASRL_PARITY, asrl::PAR_MARK),
            (attrs::ASRL_STOP_BITS, asrl::STOP_ONE5),
            (attrs::ASRL_FLOW_CNTRL, asrl::FLOW_DTR_DSR),
        ] {
            let err = session.set_attribute(attr, bad).await.unwrap_err();
            assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR_STATE, "{attr:?}");
        }

        // The session holds the master end of the pseudo-terminal, and macOS
        // does not report waiting bytes on a master. (The slave end would,
        // but macOS cannot wait for data on the master end, which the fake
        // instrument then needs.)
        if cfg!(not(any(target_os = "macos", target_os = "ios"))) {
            device.write_all(b"xyz").await.unwrap();
            // Wait for the bytes to cross the pseudo-terminal.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            while get(attrs::ASRL_AVAIL_NUM).await != AttrValue::U32(3)
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(get(attrs::ASRL_AVAIL_NUM).await, AttrValue::U32(3));
            session.clear().await.unwrap();
            assert_eq!(get(attrs::ASRL_AVAIL_NUM).await, AttrValue::U32(0));
        }
    }

    #[test]
    fn enumerated_names() {
        let a = address_for("/dev/ttyUSB0");
        assert_eq!(
            ResourceAddress::Serial(a).to_resource_string(),
            "ASRL/dev/ttyUSB0::INSTR"
        );
    }
}
