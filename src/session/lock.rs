//! Exclusive resource locks, shared by the sessions of one resource manager.

use std::collections::HashMap;

use parking_lot::Mutex;

use crate::error::{Error, Result};
use crate::interface::SessionId;
use crate::types::StatusCode;

/// Which session, if any, holds the exclusive lock on each resource.
///
/// Locks are keyed by canonical resource string and only coordinate sessions
/// opened through the same [`DefaultRM`](crate::DefaultRM): they don't
/// extend to other processes.
#[derive(Debug, Default)]
pub(crate) struct LockTable {
    held: Mutex<HashMap<String, SessionId>>,
}

impl LockTable {
    /// Take the exclusive lock on `resource` for `session`. Taking a lock the
    /// session already holds succeeds.
    pub fn acquire(&self, resource: &str, session: SessionId) -> Result<()> {
        let mut held = self.held.lock();
        match held.get(resource) {
            Some(holder) if *holder != session => Err(locked(resource)),
            _ => {
                held.insert(resource.to_string(), session);
                Ok(())
            }
        }
    }

    /// Release `session`'s lock on `resource`.
    pub fn release(&self, resource: &str, session: SessionId) -> Result<()> {
        let mut held = self.held.lock();
        if held.get(resource) == Some(&session) {
            held.remove(resource);
            Ok(())
        } else {
            Err(Error::new(StatusCode::ERROR_SESN_NLOCKED)
                .with_context("this session does not hold a lock on the resource"))
        }
    }

    /// Release `session`'s lock on `resource`, if it holds one.
    pub fn release_if_held(&self, resource: &str, session: SessionId) {
        let _ = self.release(resource, session);
    }

    /// Fail if another session holds the lock on `resource`.
    pub fn check(&self, resource: &str, session: SessionId) -> Result<()> {
        match self.held.lock().get(resource) {
            Some(holder) if *holder != session => Err(locked(resource)),
            _ => Ok(()),
        }
    }

    /// The session holding the lock on `resource`, if any.
    pub fn holder(&self, resource: &str) -> Option<SessionId> {
        self.held.lock().get(resource).copied()
    }
}

fn locked(resource: &str) -> Error {
    Error::new(StatusCode::ERROR_RSRC_LOCKED)
        .with_context(format!("{resource} is locked by another session"))
}
