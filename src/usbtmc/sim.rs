//! A simulated USBTMC/USB488 device for tests, implementing [`Pipe`].
//!
//! It parses the host's bulk messages, answers requests the way the USBTMC
//! specification describes, and records every control request so tests can
//! check that the right abort and clear sequences ran.

use std::collections::VecDeque;
use std::sync::Arc;

use parking_lot::Mutex;

use super::constants::{ControlRequest, MsgId, TmcStatus};
use super::pipe::{BulkEndpoint, Pipe, Recipient};
use super::transfer::HEADER_SIZE;
use crate::error::{Error, Result};
use crate::types::StatusCode;

pub(crate) const BULK_OUT: u8 = 0x01;
pub(crate) const BULK_IN: u8 = 0x82;

type Responder = Box<dyn FnMut(&[u8]) -> Option<Vec<u8>> + Send>;

/// Something the host did, for tests to assert on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    Control { request: u8, value: u16, index: u16 },
    ClearHalt(BulkEndpoint),
    Message { data: Vec<u8> },
    Trigger,
}

pub(crate) struct SimState {
    pub max_packet_size: usize,
    pub interrupt_in: bool,
    pub caps: Vec<u8>,
    /// Answers a complete inbound message.
    pub responder: Responder,
    pub events: Vec<Event>,
    pub stb: u8,
    /// Send an SRQ notification before each status byte notification.
    pub srq_before_stb: bool,
    /// Bulk-IN transfers are not delivered while set (a slow device).
    pub hold_bulk_in: bool,
    /// Bulk-OUT transfers never complete while set.
    pub hold_bulk_out: bool,
    /// Echo this bTag instead of the request's.
    pub wrong_btag: Option<u8>,
    /// Send each response header in a transfer of its own.
    pub split_header: bool,
    /// Send a zero-length packet before each response.
    pub leading_zlp: bool,
    /// Set EOM on every DEV_DEP_MSG_IN, even when TransferSize cut the
    /// message short (as the OWON VDS6000 series does).
    pub eom_always: bool,
    /// Keep unread output queued when a new command arrives, instead of
    /// discarding it as IEEE 488.2 requires.
    pub keep_unread_output: bool,
    /// CHECK_CLEAR_STATUS reports pending (with data to drain) this many times.
    pub clear_pending_polls: usize,
    /// Number of transfers the host cancelled.
    pub cancelled: usize,

    // Device state.
    inbound: Vec<u8>,
    output: VecDeque<u8>,
    staged: VecDeque<Vec<u8>>,
    notifications: VecDeque<Vec<u8>>,
    /// bTag of the REQUEST_DEV_DEP_MSG_IN being answered.
    in_transfer: Option<u8>,
}

impl SimState {
    pub fn controls(&self) -> Vec<u8> {
        self.events
            .iter()
            .filter_map(|e| match e {
                Event::Control { request, .. } => Some(*request),
                _ => None,
            })
            .collect()
    }

    pub fn messages(&self) -> Vec<Vec<u8>> {
        self.events
            .iter()
            .filter_map(|e| match e {
                Event::Message { data } => Some(data.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether all the device's output has been read.
    pub fn output_is_empty(&self) -> bool {
        self.output.is_empty() && self.staged.is_empty()
    }

    /// Respond to a REQUEST_DEV_DEP_MSG_IN.
    fn stage_response(&mut self, btag: u8, max: usize, term_char: Option<u8>) {
        if self.output.is_empty() {
            // Nothing to say: the transfer only completes once there is.
            self.in_transfer = Some(btag);
            return;
        }
        let mut data = Vec::new();
        let mut hit_term = false;
        while data.len() < max {
            let Some(b) = self.output.pop_front() else {
                break;
            };
            data.push(b);
            if Some(b) == term_char {
                hit_term = true;
                break;
            }
        }
        let eom = self.eom_always || self.output.is_empty();
        let tag = self.wrong_btag.unwrap_or(btag);
        let mut msg = vec![0u8; HEADER_SIZE];
        msg[0] = MsgId::DevDepMsgIn as u8;
        msg[1] = tag;
        msg[2] = !tag;
        msg[4..8].copy_from_slice(&(data.len() as u32).to_le_bytes());
        msg[8] = u8::from(eom) | if hit_term { 0x02 } else { 0 };
        msg.extend_from_slice(&data);
        msg.resize(msg.len().div_ceil(4) * 4, 0);

        if self.leading_zlp {
            self.staged.push_back(Vec::new());
        }
        if self.split_header {
            let data = msg.split_off(HEADER_SIZE);
            self.staged.push_back(msg);
            self.staged.push_back(data);
        } else {
            self.staged.push_back(msg);
        }
        self.in_transfer = Some(btag);
    }

    fn bulk_out(&mut self, data: &[u8]) -> Result<()> {
        if data.len() < HEADER_SIZE || data[2] != !data[1] {
            return Err(Error::new(StatusCode::ERROR_IO).with_context("sim: bad bulk-OUT header"));
        }
        let btag = data[1];
        let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        match data[0] {
            1 => {
                self.inbound
                    .extend_from_slice(&data[HEADER_SIZE..HEADER_SIZE + size]);
                if data[8] & 0x01 != 0 {
                    let message = std::mem::take(&mut self.inbound);
                    self.events.push(Event::Message {
                        data: message.clone(),
                    });
                    if let Some(answer) = (self.responder)(&message) {
                        if self.keep_unread_output {
                            self.output.extend(answer);
                        } else {
                            // A new command discards unread output (IEEE 488.2).
                            self.output = answer.into();
                        }
                    }
                }
            }
            2 => {
                let term_char = (data[8] & 0x02 != 0).then_some(data[9]);
                self.stage_response(btag, size, term_char);
            }
            128 => self.events.push(Event::Trigger),
            other => {
                return Err(Error::new(StatusCode::ERROR_IO)
                    .with_context(format!("sim: unexpected MsgID {other}")));
            }
        }
        Ok(())
    }

    fn control_in(&mut self, request: u8, value: u16, index: u16) -> Vec<u8> {
        self.events.push(Event::Control {
            request,
            value,
            index,
        });
        let ok = TmcStatus::Success as u8;
        match request {
            r if r == ControlRequest::GetCapabilities as u8 => self.caps.clone(),
            r if r == ControlRequest::InitiateAbortBulkIn as u8 => {
                assert_eq!(index, BULK_IN as u16, "abort bulk-in wIndex");
                if self.in_transfer == Some(value as u8) {
                    // Abort: drop the response and end the transfer with a
                    // short packet for the host to read.
                    self.in_transfer = None;
                    self.output.clear();
                    self.staged.clear();
                    self.staged.push_back(Vec::new());
                    vec![ok, value as u8]
                } else {
                    vec![TmcStatus::TransferNotInProgress as u8, value as u8]
                }
            }
            r if r == ControlRequest::CheckAbortBulkInStatus as u8 => {
                let pending = !self.staged.is_empty();
                let status = if pending {
                    TmcStatus::Pending
                } else {
                    TmcStatus::Success
                };
                vec![status as u8, u8::from(pending), 0, 0, 0, 0, 0, 0]
            }
            r if r == ControlRequest::InitiateAbortBulkOut as u8 => {
                assert_eq!(index, BULK_OUT as u16, "abort bulk-out wIndex");
                self.inbound.clear();
                vec![ok, value as u8]
            }
            r if r == ControlRequest::CheckAbortBulkOutStatus as u8 => {
                vec![ok, 0, 0, 0, 0, 0, 0, 0]
            }
            r if r == ControlRequest::InitiateClear as u8 => {
                self.inbound.clear();
                self.output.clear();
                self.staged.clear();
                self.in_transfer = None;
                if self.clear_pending_polls > 0 {
                    self.staged.push_back(vec![0xAA; 5]);
                }
                vec![ok]
            }
            r if r == ControlRequest::CheckClearStatus as u8 => {
                if self.clear_pending_polls > 0 {
                    self.clear_pending_polls -= 1;
                    vec![TmcStatus::Pending as u8, u8::from(!self.staged.is_empty())]
                } else {
                    vec![ok, 0]
                }
            }
            r if r == ControlRequest::ReadStatusByte as u8 => {
                let tag = value as u8;
                if self.interrupt_in {
                    if self.srq_before_stb {
                        self.notifications.push_back(vec![0x81, self.stb | 0x40]);
                    }
                    self.notifications.push_back(vec![0x80 | tag, self.stb]);
                    vec![ok, tag, 0]
                } else {
                    vec![ok, tag, self.stb]
                }
            }
            _ => vec![TmcStatus::Failed as u8],
        }
    }
}

/// A [`Pipe`] connected to a simulated device.
pub(crate) struct SimPipe {
    state: Arc<Mutex<SimState>>,
}

pub(crate) type SimHandle = Arc<Mutex<SimState>>;

/// GET_CAPABILITIES response: USBTMC 1.00 with TermChar, USB488 with trigger.
pub(crate) fn default_caps() -> Vec<u8> {
    let mut caps = vec![0u8; 0x18];
    caps[0] = TmcStatus::Success as u8;
    caps[2..4].copy_from_slice(&0x0100u16.to_le_bytes());
    caps[5] = 0x01;
    caps[12..14].copy_from_slice(&0x0100u16.to_le_bytes());
    caps[14] = 0x07;
    caps[15] = 0x0F;
    caps
}

impl SimPipe {
    pub fn new(
        responder: impl FnMut(&[u8]) -> Option<Vec<u8>> + Send + 'static,
    ) -> (Self, SimHandle) {
        let state = Arc::new(Mutex::new(SimState {
            max_packet_size: 64,
            interrupt_in: false,
            caps: default_caps(),
            responder: Box::new(responder),
            events: Vec::new(),
            stb: 0x10,
            srq_before_stb: false,
            hold_bulk_in: false,
            hold_bulk_out: false,
            wrong_btag: None,
            split_header: false,
            leading_zlp: false,
            eom_always: false,
            keep_unread_output: false,
            clear_pending_polls: 0,
            cancelled: 0,
            inbound: Vec::new(),
            output: VecDeque::new(),
            staged: VecDeque::new(),
            notifications: VecDeque::new(),
            in_transfer: None,
        }));
        (
            Self {
                state: state.clone(),
            },
            state,
        )
    }
}

impl Pipe for SimPipe {
    fn interface_number(&self) -> u8 {
        0
    }

    fn endpoint_address(&self, ep: BulkEndpoint) -> u8 {
        match ep {
            BulkEndpoint::Out => BULK_OUT,
            BulkEndpoint::In => BULK_IN,
        }
    }

    fn bulk_in_max_packet_size(&self) -> usize {
        self.state.lock().max_packet_size
    }

    fn has_interrupt_in(&self) -> bool {
        self.state.lock().interrupt_in
    }

    async fn bulk_out(&mut self, data: Vec<u8>) -> Result<()> {
        if self.state.lock().hold_bulk_out {
            return std::future::pending().await;
        }
        self.state.lock().bulk_out(&data)
    }

    async fn bulk_in(&mut self, len: usize) -> Result<Vec<u8>> {
        {
            let mut st = self.state.lock();
            if len == 0 || !len.is_multiple_of(st.max_packet_size) {
                return Err(Error::new(StatusCode::ERROR_INV_PARAMETER)
                    .with_context("sim: bulk-IN length is not a multiple of the packet size"));
            }
            if !st.hold_bulk_in
                && let Some(transfer) = st.staged.pop_front()
            {
                if transfer.len() > len {
                    return Err(Error::new(StatusCode::ERROR_IO)
                        .with_context("sim: device sent more than requested (babble)"));
                }
                if st.staged.is_empty() {
                    st.in_transfer = None;
                }
                return Ok(transfer);
            }
        }
        std::future::pending().await
    }

    async fn interrupt_in(&mut self) -> Result<Vec<u8>> {
        if let Some(n) = self.state.lock().notifications.pop_front() {
            return Ok(n);
        }
        std::future::pending().await
    }

    async fn control_in(
        &mut self,
        recipient: Recipient,
        request: u8,
        value: u16,
        index: u16,
        _length: u16,
    ) -> Result<Vec<u8>> {
        let expected = match index {
            i if i == BULK_IN as u16 || i == BULK_OUT as u16 => Recipient::Endpoint,
            _ => Recipient::Interface,
        };
        assert_eq!(recipient, expected, "recipient for request {request}");
        Ok(self.state.lock().control_in(request, value, index))
    }

    async fn clear_halt(&mut self, ep: BulkEndpoint) -> Result<()> {
        self.state.lock().events.push(Event::ClearHalt(ep));
        Ok(())
    }

    async fn cancel_pending(&mut self) {
        self.state.lock().cancelled += 1;
    }
}
