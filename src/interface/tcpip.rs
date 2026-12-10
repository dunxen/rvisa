//! TCP/IP interface implementation.

use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::error::{Error, Result};
use crate::resource::types::{InterfaceType, ResourceAddress, ResourceClass};
use crate::session::Session;
use crate::types::StatusCode;

use super::{DeviceConnection, Interface, InterfaceCapabilities, SessionId};

/// TCP/IP Interface implementation.
///
/// Supports both raw SOCKET connections and INSTR resources.
#[derive(Debug)]
pub struct TcpIpInterface {
    /// Default port for SOCKET connections.
    default_port: u16,
}

impl TcpIpInterface {
    /// Create a new TCP/IP interface.
    pub fn new() -> Self {
        Self {
            default_port: 5025, // SCPI raw socket default
        }
    }

    /// Set the default port.
    pub fn with_default_port(mut self, port: u16) -> Self {
        self.default_port = port;
        self
    }
}

impl Default for TcpIpInterface {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Interface for TcpIpInterface {
    fn interface_type(&self) -> InterfaceType {
        InterfaceType::TcpIp
    }

    async fn enumerate_resources(&self) -> Result<Vec<ResourceAddress>> {
        // TCP/IP resources typically cannot be enumerated automatically
        // Would require network scanning or mDNS/DNS-SD discovery
        Ok(Vec::new())
    }

    async fn open_session(
        &self,
        session_id: SessionId,
        address: ResourceAddress,
    ) -> Result<Session> {
        let tcp_addr = match address {
            ResourceAddress::TcpIp(ref addr) => addr,
            _ => {
                return Err(Error::new(StatusCode::ERROR_INV_RSRC_NAME)
                    .with_context("Expected TCP/IP address"));
            }
        };

        let connection: Box<dyn DeviceConnection> = match tcp_addr.resource_class {
            ResourceClass::Socket => {
                let port = tcp_addr.port.unwrap_or(self.default_port);
                let conn = TcpSocketConnection::connect(&tcp_addr.host, port).await?;
                Box::new(conn)
            }
            ResourceClass::Instr => {
                // For INSTR, use the default port
                let conn = TcpSocketConnection::connect(&tcp_addr.host, self.default_port).await?;
                Box::new(conn)
            }
            _ => {
                return Err(
                    Error::new(StatusCode::ERROR_NSUP_OPER).with_context(format!(
                        "Resource class {:?} not supported for TCP/IP",
                        tcp_addr.resource_class
                    )),
                );
            }
        };

        Ok(Session::new(session_id, address, connection))
    }

    fn name(&self) -> &'static str {
        "TCP/IP"
    }

    fn capabilities(&self) -> InterfaceCapabilities {
        InterfaceCapabilities {
            async_io: true,
            srq: false,
            trigger: false,
            clear: false,
            max_transfer_size: 0,
        }
    }
}

/// Raw TCP socket connection.
struct TcpSocketConnection {
    stream: TcpStream,
}

impl std::fmt::Debug for TcpSocketConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TcpSocketConnection")
            .finish_non_exhaustive()
    }
}

impl TcpSocketConnection {
    async fn connect(host: &str, port: u16) -> Result<Self> {
        // Only used for messages; connect with (host, port) so that IPv6
        // literals don't need brackets.
        let addr = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        let stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((host, port)))
            .await
            .map_err(|_| Error::new(StatusCode::ERROR_TMO).with_context("connection timeout"))?
            .map_err(|e| {
                Error::new(StatusCode::ERROR_RSRC_NFOUND)
                    .with_context(format!("failed to connect to {}", addr))
                    .with_source(e)
            })?;

        // Disable Nagle's algorithm for lower latency
        stream.set_nodelay(true)?;

        Ok(Self { stream })
    }
}

#[async_trait]
impl DeviceConnection for TcpSocketConnection {
    async fn write(&mut self, data: &[u8]) -> Result<usize> {
        let n = self.stream.write(data).await?;
        self.stream.flush().await?;
        Ok(n)
    }

    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let n = self.stream.read(buffer).await?;
        Ok(n)
    }

    async fn close(&mut self) -> Result<()> {
        self.stream.shutdown().await?;
        Ok(())
    }
}
