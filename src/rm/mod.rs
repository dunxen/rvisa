//! Resource Manager implementation.
//!
//! The Resource Manager is the entry point for all VISA operations.
//! It manages interface registration, session tracking, and resource discovery.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::RwLock;
use tokio::sync::mpsc;

use crate::attribute::Timeout;
use crate::error::{Error, Result};
use crate::interface::{Interface, SessionId};
use crate::resource::parse_resource_string;
use crate::resource::pattern::VisaPattern;
use crate::resource::types::{InterfaceType, ResourceAddress};
use crate::session::{LockTable, Session};
use crate::types::{StatusCode, ViAccessMode};

/// Options for [`DefaultRM::open_resource_with`] (the `accessMode` and
/// `openTimeout` parameters of `viOpen`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenOptions {
    /// [`NoLock`](ViAccessMode::NoLock) or
    /// [`ExclusiveLock`](ViAccessMode::ExclusiveLock). Other modes are not
    /// supported.
    pub access_mode: ViAccessMode,
    /// How long to wait for the connection to be established (and, with
    /// `ExclusiveLock`, for the lock). Defaults to 5 seconds.
    pub open_timeout: Timeout,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            access_mode: ViAccessMode::NoLock,
            open_timeout: Timeout::Milliseconds(5000),
        }
    }
}

/// The Default VISA Resource Manager.
///
/// This is the central coordination point for all VISA operations.
/// It manages interface registration, session tracking, and resource discovery.
///
/// Sessions are tracked weakly: a session is closed and its device released
/// when the last `Arc<Session>` is dropped, or when it is closed explicitly.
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
    /// Sessions opened through this resource manager.
    sessions: RwLock<HashMap<SessionId, Weak<Session>>>,
    /// Exclusive locks held by those sessions.
    locks: Arc<LockTable>,
}

impl DefaultRM {
    /// Open the default resource manager.
    ///
    /// This initializes the resource manager and registers all built-in interfaces.
    pub async fn open() -> Result<Arc<Self>> {
        let rm = Arc::new(Self::empty());

        // Register built-in interfaces
        #[cfg(feature = "usb")]
        {
            rm.register_interface(Arc::new(crate::interface::usb::UsbInterface::new()));
        }

        #[cfg(feature = "tcpip")]
        {
            rm.register_interface(Arc::new(crate::interface::tcpip::TcpIpInterface::new()));
        }

        #[cfg(feature = "serial")]
        {
            rm.register_interface(Arc::new(crate::interface::serial::SerialInterface::new()));
        }

        Ok(rm)
    }

    /// A resource manager with no interfaces registered.
    fn empty() -> Self {
        Self {
            session_counter: AtomicU32::new(1),
            interfaces: RwLock::new(HashMap::new()),
            sessions: RwLock::new(HashMap::new()),
            locks: Arc::default(),
        }
    }

    /// Register an interface with the resource manager.
    pub fn register_interface(&self, interface: Arc<dyn Interface>) {
        let mut interfaces = self.interfaces.write();
        interfaces.insert(interface.interface_type(), interface);
    }

    /// Unregister an interface.
    pub fn unregister_interface(
        &self,
        interface_type: InterfaceType,
    ) -> Option<Arc<dyn Interface>> {
        let mut interfaces = self.interfaces.write();
        interfaces.remove(&interface_type)
    }

    /// Get a registered interface.
    pub fn get_interface(&self, interface_type: InterfaceType) -> Option<Arc<dyn Interface>> {
        let interfaces = self.interfaces.read();
        interfaces.get(&interface_type).cloned()
    }

    /// Open a session to a resource with the default [`OpenOptions`].
    ///
    /// # Arguments
    /// * `resource_string` - VISA resource string (e.g., "USB0::0x1234::0x5678::SN::INSTR")
    pub async fn open_resource(&self, resource_string: &str) -> Result<Arc<Session>> {
        self.open_resource_with(resource_string, OpenOptions::default())
            .await
    }

    /// Open a session to a resource (`viOpen`).
    ///
    /// With [`ViAccessMode::ExclusiveLock`], the session takes an exclusive
    /// lock on the resource as it opens; this fails with
    /// `VI_ERROR_RSRC_LOCKED` if another session holds one.
    pub async fn open_resource_with(
        &self,
        resource_string: &str,
        options: OpenOptions,
    ) -> Result<Arc<Session>> {
        match options.access_mode {
            ViAccessMode::NoLock | ViAccessMode::ExclusiveLock => {}
            mode => {
                return Err(Error::new(StatusCode::ERROR_NSUP_OPER)
                    .with_context(format!("access mode {mode:?} is not supported")));
            }
        }

        // Parse the resource string
        let address = parse_resource_string(resource_string)?;

        // Fail early rather than connect to a resource that is locked.
        let key = address.to_resource_string().to_ascii_uppercase();
        if options.access_mode == ViAccessMode::ExclusiveLock && self.locks.holder(&key).is_some() {
            return Err(Error::new(StatusCode::ERROR_RSRC_LOCKED)
                .with_context(format!("{key} is locked by another session")));
        }

        // Find the appropriate interface
        let interface_type = address.interface_type();
        let interface = self.get_interface(interface_type).ok_or_else(|| {
            Error::new(StatusCode::ERROR_RSRC_NFOUND)
                .with_context(format!("no interface registered for {:?}", interface_type))
        })?;

        // Generate a new session ID
        let session_id = SessionId::new(self.session_counter.fetch_add(1, Ordering::SeqCst));

        // Open the session through the interface
        let open = interface.open_session(session_id, address);
        let mut session = match options.open_timeout.as_duration() {
            None => open.await?,
            Some(limit) => tokio::time::timeout(limit, open).await.map_err(|_| {
                Error::new(StatusCode::ERROR_TMO)
                    .with_context(format!("timed out opening {resource_string}"))
            })??,
        };
        session.set_lock_table(self.locks.clone());
        tracing::debug!(
            session = session_id.raw(),
            resource = resource_string,
            "session opened"
        );
        let session = Arc::new(session);
        if options.access_mode == ViAccessMode::ExclusiveLock {
            session.lock_exclusive()?;
        }

        // Track the session, forgetting ones that have been dropped.
        {
            let mut sessions = self.sessions.write();
            sessions.retain(|_, s| s.strong_count() > 0);
            sessions.insert(session_id, Arc::downgrade(&session));
        }

        Ok(session)
    }

    /// Close a session (`viClose`). Unknown or already-closed sessions are
    /// ignored.
    pub async fn close(&self, session_id: SessionId) -> Result<()> {
        let session = self
            .sessions
            .write()
            .remove(&session_id)
            .and_then(|s| s.upgrade());

        if let Some(session) = session {
            session.close().await?;
        }

        Ok(())
    }

    /// Close every session opened through this resource manager.
    pub async fn close_all(&self) -> Result<()> {
        let sessions: Vec<_> = self.sessions.write().drain().map(|(_, s)| s).collect();
        let mut first_error = None;
        for session in sessions.iter().filter_map(Weak::upgrade) {
            if let Err(e) = session.close().await {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// The sessions opened through this resource manager that are still alive.
    pub fn sessions(&self) -> Vec<Arc<Session>> {
        self.sessions
            .read()
            .values()
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// Find resources matching a pattern (viFindRsrc equivalent).
    ///
    /// Interfaces that fail to enumerate are skipped (the failure is logged
    /// with `tracing`), so one broken backend doesn't hide the others.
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
                let resources = match interface.enumerate_resources().await {
                    Ok(resources) => resources,
                    Err(err) => {
                        tracing::warn!(interface = interface.name(), %err, "resource discovery failed");
                        continue;
                    }
                };
                for resource in resources {
                    let resource_string = resource.to_resource_string();
                    if pattern_clone.matches(&resource_string) && tx.send(resource).await.is_err() {
                        // Receiver dropped, stop enumeration
                        return;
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

    /// Get the number of sessions that are still alive.
    pub fn active_session_count(&self) -> usize {
        self.sessions
            .read()
            .values()
            .filter(|s| s.strong_count() > 0)
            .count()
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
        self.receiver.recv().await.inspect(|_| {
            self.count += 1;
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use parking_lot::Mutex;

    use super::*;
    use crate::interface::mock::{MockDevice, MockHandle};

    /// A GPIB "interface" whose devices are mocks.
    #[derive(Default)]
    struct FakeGpib {
        opened: Mutex<Vec<MockHandle>>,
        open_delay: Option<Duration>,
        fail_enumerate: bool,
    }

    impl std::fmt::Debug for FakeGpib {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("FakeGpib")
        }
    }

    #[async_trait]
    impl Interface for FakeGpib {
        fn interface_type(&self) -> InterfaceType {
            InterfaceType::Gpib
        }

        async fn enumerate_resources(&self) -> Result<Vec<ResourceAddress>> {
            if self.fail_enumerate {
                return Err(Error::new(StatusCode::ERROR_SYSTEM_ERROR));
            }
            Ok(vec![
                parse_resource_string("GPIB0::5::INSTR")?,
                parse_resource_string("GPIB0::7::INSTR")?,
            ])
        }

        async fn open_session(
            &self,
            session_id: SessionId,
            address: ResourceAddress,
        ) -> Result<Session> {
            if let Some(delay) = self.open_delay {
                tokio::time::sleep(delay).await;
            }
            let (dev, state) = MockDevice::responding(|_| b"OK\n".to_vec());
            self.opened.lock().push(state);
            Ok(Session::new(session_id, address, Box::new(dev)))
        }

        fn name(&self) -> &'static str {
            "fake GPIB"
        }
    }

    fn rm_with(gpib: FakeGpib) -> (DefaultRM, Arc<FakeGpib>) {
        let rm = DefaultRM::empty();
        let gpib = Arc::new(gpib);
        rm.register_interface(gpib.clone());
        (rm, gpib)
    }

    #[tokio::test]
    async fn sessions_are_tracked_weakly() {
        let (rm, _) = rm_with(FakeGpib::default());
        let a = rm.open_resource("GPIB0::5::INSTR").await.unwrap();
        let b = rm.open_resource("gpib::7::instr").await.unwrap();
        assert_ne!(a.id(), b.id());
        assert_eq!(rm.active_session_count(), 2);

        drop(b);
        assert_eq!(rm.active_session_count(), 1);
        assert_eq!(rm.sessions().len(), 1);
        assert_eq!(a.query("*IDN?").await.unwrap(), "OK\n");
    }

    #[tokio::test]
    async fn close_closes_the_device() {
        let (rm, gpib) = rm_with(FakeGpib::default());
        let a = rm.open_resource("GPIB0::5::INSTR").await.unwrap();
        let b = rm.open_resource("GPIB0::7::INSTR").await.unwrap();

        rm.close(a.id()).await.unwrap();
        assert!(gpib.opened.lock()[0].lock().closed);
        assert!(a.is_closed().await);
        assert_eq!(rm.active_session_count(), 1);
        // Closing again, or closing an unknown id, is harmless.
        rm.close(a.id()).await.unwrap();

        rm.close_all().await.unwrap();
        assert!(gpib.opened.lock()[1].lock().closed);
        assert!(b.is_closed().await);
        assert_eq!(rm.active_session_count(), 0);
    }

    #[tokio::test]
    async fn exclusive_open() {
        let (rm, _) = rm_with(FakeGpib::default());
        let exclusive = OpenOptions {
            access_mode: ViAccessMode::ExclusiveLock,
            ..Default::default()
        };
        let a = rm
            .open_resource_with("GPIB0::5::INSTR", exclusive)
            .await
            .unwrap();

        let err = rm
            .open_resource_with("GPIB0::5::INSTR", exclusive)
            .await
            .unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_RSRC_LOCKED);

        // A plain open succeeds but can't do I/O while the lock is held.
        let b = rm.open_resource("GPIB0::5::INSTR").await.unwrap();
        let err = b.query("*IDN?").await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_RSRC_LOCKED);
        // Other resources are unaffected.
        let c = rm
            .open_resource_with("GPIB0::7::INSTR", exclusive)
            .await
            .unwrap();
        assert_eq!(c.query("*IDN?").await.unwrap(), "OK\n");

        drop(a);
        assert_eq!(b.query("*IDN?").await.unwrap(), "OK\n");
    }

    #[tokio::test]
    async fn unsupported_access_mode() {
        let (rm, _) = rm_with(FakeGpib::default());
        let options = OpenOptions {
            access_mode: ViAccessMode::SharedLock,
            ..Default::default()
        };
        let err = rm
            .open_resource_with("GPIB0::5::INSTR", options)
            .await
            .unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_OPER);
    }

    #[tokio::test(start_paused = true)]
    async fn open_timeout() {
        let (rm, _) = rm_with(FakeGpib {
            open_delay: Some(Duration::from_secs(10)),
            ..Default::default()
        });
        let options = OpenOptions {
            open_timeout: Timeout::Milliseconds(100),
            ..Default::default()
        };
        let err = rm
            .open_resource_with("GPIB0::5::INSTR", options)
            .await
            .unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_TMO);
        assert_eq!(rm.active_session_count(), 0);

        // With no limit, the slow open completes.
        let options = OpenOptions {
            open_timeout: Timeout::Infinite,
            ..Default::default()
        };
        rm.open_resource_with("GPIB0::5::INSTR", options)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn missing_interface() {
        let (rm, _) = rm_with(FakeGpib::default());
        let err = rm.open_resource("ASRL1::INSTR").await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_RSRC_NFOUND);
    }

    #[tokio::test]
    async fn find_resources_skips_failing_interfaces() {
        let (rm, _) = rm_with(FakeGpib::default());
        let mut found = rm.find_resources("GPIB?*::7::INSTR").await.unwrap();
        let mut all = Vec::new();
        while let Some(r) = found.next().await {
            all.push(r.to_resource_string());
        }
        assert_eq!(all, ["GPIB0::7::INSTR"]);

        let (rm, _) = rm_with(FakeGpib {
            fail_enumerate: true,
            ..Default::default()
        });
        let mut found = rm.find_resources("?*").await.unwrap();
        assert_eq!(found.next().await, None);
    }
}
