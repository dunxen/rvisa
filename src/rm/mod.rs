//! Resource Manager implementation.
//!
//! The Resource Manager is the entry point for all VISA operations.
//! It manages interface registration, session tracking, and resource discovery.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use parking_lot::RwLock;
use tokio::sync::mpsc;

use crate::error::{Error, Result};
use crate::interface::{Interface, SessionId};
use crate::resource::pattern::VisaPattern;
use crate::resource::types::{InterfaceType, ResourceAddress};
use crate::resource::parse_resource_string;
use crate::session::Session;
use crate::types::StatusCode;

/// The Default VISA Resource Manager.
///
/// This is the central coordination point for all VISA operations.
/// It manages interface registration, session tracking, and resource discovery.
///
/// # Example
///
/// ```rust,no_run
/// use rvisa::prelude::*;
///
/// #[tokio::main]
/// async fn main() -> rvisa::Result<()> {
///     let rm = DefaultRM::open().await?;
///
///     // Find all instruments
///     let mut finder = rm.find_resources("?*::INSTR").await?;
///     while let Some(rsrc) = finder.next().await {
///         println!("Found: {}", rsrc);
///     }
///
///     Ok(())
/// }
/// ```
pub struct DefaultRM {
    /// Session counter for generating unique session IDs.
    session_counter: AtomicU32,
    /// Registered interfaces by type.
    interfaces: RwLock<HashMap<InterfaceType, Arc<dyn Interface>>>,
    /// Active sessions by ID.
    sessions: RwLock<HashMap<SessionId, Arc<Session>>>,
}

impl DefaultRM {
    /// Open the default resource manager.
    ///
    /// This initializes the resource manager and registers all built-in interfaces.
    pub async fn open() -> Result<Arc<Self>> {
        let rm = Arc::new(Self {
            session_counter: AtomicU32::new(1),
            interfaces: RwLock::new(HashMap::new()),
            sessions: RwLock::new(HashMap::new()),
        });

        // Register built-in interfaces
        #[cfg(feature = "usb")]
        {
            rm.register_interface(Arc::new(crate::interface::usb::UsbInterface::new()));
        }

        #[cfg(feature = "tcpip")]
        {
            rm.register_interface(Arc::new(crate::interface::tcpip::TcpIpInterface::new()));
        }

        Ok(rm)
    }

    /// Register an interface with the resource manager.
    pub fn register_interface(&self, interface: Arc<dyn Interface>) {
        let mut interfaces = self.interfaces.write();
        interfaces.insert(interface.interface_type(), interface);
    }

    /// Unregister an interface.
    pub fn unregister_interface(&self, interface_type: InterfaceType) -> Option<Arc<dyn Interface>> {
        let mut interfaces = self.interfaces.write();
        interfaces.remove(&interface_type)
    }

    /// Get a registered interface.
    pub fn get_interface(&self, interface_type: InterfaceType) -> Option<Arc<dyn Interface>> {
        let interfaces = self.interfaces.read();
        interfaces.get(&interface_type).cloned()
    }

    /// Open a session to a resource.
    ///
    /// # Arguments
    /// * `resource_string` - VISA resource string (e.g., "USB0::0x1234::0x5678::SN::INSTR")
    ///
    /// # Returns
    /// * `Ok(Arc<Session>)` - Successfully opened session
    /// * `Err(Error)` - Error opening session
    pub async fn open_resource(&self, resource_string: &str) -> Result<Arc<Session>> {
        // Parse the resource string
        let address = parse_resource_string(resource_string)?;

        // Find the appropriate interface
        let interface_type = address.interface_type();
        let interface = self
            .get_interface(interface_type)
            .ok_or_else(|| {
                Error::new(StatusCode::ERROR_RSRC_NFOUND)
                    .with_context(format!("no interface registered for {:?}", interface_type))
            })?;

        // Generate a new session ID
        let session_id = SessionId::new(self.session_counter.fetch_add(1, Ordering::SeqCst));

        // Open the session through the interface
        let session = interface.open_session(session_id, address).await?;
        let session = Arc::new(session);

        // Track the session
        {
            let mut sessions = self.sessions.write();
            sessions.insert(session_id, session.clone());
        }

        Ok(session)
    }

    /// Close a session.
    pub async fn close(&self, session_id: SessionId) -> Result<()> {
        let session = {
            let mut sessions = self.sessions.write();
            sessions.remove(&session_id)
        };

        if let Some(session) = session {
            session.close().await?;
        }

        Ok(())
    }

    /// Find resources matching a pattern (viFindRsrc equivalent).
    ///
    /// # Arguments
    /// * `pattern` - VISA pattern expression (e.g., "?*::INSTR", "USB?*INSTR")
    ///
    /// # Returns
    /// A FindList that can be used to iterate over matching resources.
    pub async fn find_resources(&self, pattern: &str) -> Result<FindList> {
        let compiled_pattern = VisaPattern::compile(pattern)?;

        // Create channel for streaming results
        let (tx, rx) = mpsc::channel(64);

        // Clone interfaces for the async task
        let interfaces: Vec<Arc<dyn Interface>> = {
            let interfaces = self.interfaces.read();
            interfaces.values().cloned().collect()
        };

        let pattern_clone = compiled_pattern.clone();

        // Spawn async task to enumerate all interfaces
        tokio::spawn(async move {
            for interface in interfaces {
                if let Ok(resources) = interface.enumerate_resources().await {
                    for resource in resources {
                        let resource_string = resource.to_resource_string();
                        if pattern_clone.matches(&resource_string) {
                            if tx.send(resource).await.is_err() {
                                // Receiver dropped, stop enumeration
                                return;
                            }
                        }
                    }
                }
            }
        });

        Ok(FindList::new(rx, compiled_pattern))
    }

    /// Parse a resource string without opening a session.
    ///
    /// Equivalent to viParseRsrc.
    pub fn parse_resource(
        &self,
        resource_string: &str,
    ) -> Result<(InterfaceType, u16, ResourceAddress)> {
        let address = parse_resource_string(resource_string)?;

        let interface_type = address.interface_type();
        let board = address.board();

        Ok((interface_type, board, address))
    }

    /// Get the number of active sessions.
    pub fn active_session_count(&self) -> usize {
        self.sessions.read().len()
    }

    /// List all registered interface types.
    pub fn registered_interfaces(&self) -> Vec<InterfaceType> {
        self.interfaces.read().keys().cloned().collect()
    }
}

impl std::fmt::Debug for DefaultRM {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DefaultRM")
            .field("session_count", &self.active_session_count())
            .field("interfaces", &self.registered_interfaces())
            .finish()
    }
}

/// Handle to a find operation result list.
pub struct FindList {
    /// Channel receiver for discovered resources.
    receiver: mpsc::Receiver<ResourceAddress>,
    /// Total count of resources found.
    count: usize,
    /// The pattern used for this find operation.
    pattern: VisaPattern,
}

impl FindList {
    /// Create a new find list with a receiver channel.
    pub(crate) fn new(receiver: mpsc::Receiver<ResourceAddress>, pattern: VisaPattern) -> Self {
        Self {
            receiver,
            count: 0,
            pattern,
        }
    }

    /// Get the next resource in the list (async).
    pub async fn next(&mut self) -> Option<ResourceAddress> {
        self.receiver.recv().await.map(|addr| {
            self.count += 1;
            addr
        })
    }

    /// Get the count of resources found so far.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Get the pattern used for this find.
    pub fn pattern(&self) -> &VisaPattern {
        &self.pattern
    }

    /// Collect all remaining resources into a Vec.
    pub async fn collect_all(&mut self) -> Vec<ResourceAddress> {
        let mut results = Vec::new();
        while let Some(addr) = self.next().await {
            results.push(addr);
        }
        results
    }
}

impl std::fmt::Debug for FindList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindList")
            .field("count", &self.count)
            .field("pattern", &self.pattern.original())
            .finish()
    }
}
