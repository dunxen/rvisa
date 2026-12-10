//! A scripted message-based device for tests.

use std::collections::VecDeque;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;

use super::{DeviceConnection, ReadOutcome, ReadStatus};
use crate::error::Result;

type Responder = Box<dyn FnMut(&[u8]) -> Vec<Vec<u8>> + Send>;

/// Shared state of a [`MockDevice`], kept by the test to script and inspect it.
pub(crate) struct MockState {
    /// Every write, with its END flag.
    pub writes: Vec<(Vec<u8>, bool)>,
    /// Output queue: whole messages, each ending with END. The front message
    /// may be partly read already.
    pub output: VecDeque<Vec<u8>>,
    /// Produces the device's responses to a write.
    pub responder: Option<Responder>,
    /// Like IEEE 488.2 devices, discard unread output when a new message is
    /// written.
    pub clear_output_on_write: bool,
    /// Whether the device can stop reads on a termination character.
    pub supports_term_char: bool,
    /// Number of clear() calls.
    pub clears: usize,
    /// Whether close() has been called.
    pub closed: bool,
}

impl MockState {
    /// Queue a response message.
    pub fn push(&mut self, msg: impl Into<Vec<u8>>) {
        self.output.push_back(msg.into());
    }
}

pub(crate) type MockHandle = Arc<Mutex<MockState>>;

/// A [`DeviceConnection`] backed by [`MockState`].
///
/// Reads with nothing queued never complete, which lets tests exercise
/// timeouts. Each I/O call yields once so that concurrent callers interleave.
pub(crate) struct MockDevice {
    state: MockHandle,
}

impl MockDevice {
    pub fn new() -> (Self, MockHandle) {
        let state = Arc::new(Mutex::new(MockState {
            writes: Vec::new(),
            output: VecDeque::new(),
            responder: None,
            clear_output_on_write: true,
            supports_term_char: true,
            clears: 0,
            closed: false,
        }));
        (
            Self {
                state: state.clone(),
            },
            state,
        )
    }

    /// A device that answers every write with `f(write)` as one message.
    pub fn responding(f: impl FnMut(&[u8]) -> Vec<u8> + Send + 'static) -> (Self, MockHandle) {
        let (dev, state) = Self::new();
        let mut f = f;
        state.lock().responder = Some(Box::new(move |w| vec![f(w)]));
        (dev, state)
    }
}

#[async_trait]
impl DeviceConnection for MockDevice {
    async fn write(&mut self, data: &[u8], end: bool) -> Result<usize> {
        tokio::task::yield_now().await;
        let mut st = self.state.lock();
        st.writes.push((data.to_vec(), end));
        if st.clear_output_on_write {
            st.output.clear();
        }
        if let Some(mut responder) = st.responder.take() {
            let responses = responder(data);
            st.output.extend(responses);
            st.responder = Some(responder);
        }
        Ok(data.len())
    }

    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        if buffer.is_empty() {
            return Ok(ReadOutcome::new(0, ReadStatus::MaxCount));
        }
        tokio::task::yield_now().await;
        {
            let mut st = self.state.lock();
            let term_char = term_char.filter(|_| st.supports_term_char);
            if let Some(msg) = st.output.front_mut() {
                let mut n = msg.len().min(buffer.len());
                let mut status = None;
                if let Some(t) = term_char
                    && let Some(i) = msg[..n].iter().position(|&b| b == t)
                {
                    n = i + 1;
                    status = Some(ReadStatus::TermChar);
                }
                buffer[..n].copy_from_slice(&msg[..n]);
                msg.drain(..n);
                let msg_done = msg.is_empty();
                if msg_done {
                    st.output.pop_front();
                }
                let status = status.unwrap_or(if msg_done {
                    ReadStatus::End
                } else {
                    ReadStatus::MaxCount
                });
                return Ok(ReadOutcome::new(n, status));
            }
        }
        // Nothing to read: wait like a silent device would.
        std::future::pending().await
    }

    fn supports_term_char(&self) -> bool {
        self.state.lock().supports_term_char
    }

    async fn close(&mut self) -> Result<()> {
        self.state.lock().closed = true;
        Ok(())
    }

    async fn clear(&mut self) -> Result<()> {
        let mut st = self.state.lock();
        st.output.clear();
        st.clears += 1;
        Ok(())
    }
}
