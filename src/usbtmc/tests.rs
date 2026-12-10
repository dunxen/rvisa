//! USBTMC protocol tests against the simulated device.

use std::time::Duration;

use super::constants::ControlRequest as Req;
use super::pipe::BulkEndpoint;
use super::sim::{BULK_IN, Event, SimHandle, SimPipe};
use super::*;
use crate::interface::SessionId;
use crate::resource::types::{ResourceAddress, UsbAddress};
use crate::session::Session;

fn address() -> ResourceAddress {
    ResourceAddress::Usb(UsbAddress {
        board: 0,
        manufacturer_id: 0x1234,
        model_code: 0x5678,
        serial_number: "SIM".into(),
        interface_number: None,
        resource_class: ResourceClass::Instr,
    })
}

/// A device that answers `X?` with `X-ANSWER\n` and `BIG?` with 200 kB.
fn answering(cmd: &[u8]) -> Option<Vec<u8>> {
    let cmd = std::str::from_utf8(cmd).ok()?.trim_end();
    match cmd {
        "BIG?" => {
            let mut v: Vec<u8> = (0..200_000u32).map(|i| b'a' + (i % 26) as u8).collect();
            v.push(b'\n');
            Some(v)
        }
        "LINES?" => Some(b"one\ntwo\n".to_vec()),
        c if c.ends_with('?') => Some(format!("{}-ANSWER\n", &c[..c.len() - 1]).into_bytes()),
        _ => None,
    }
}

async fn device_with(
    configure: impl FnOnce(&mut sim::SimState),
    usb488: bool,
) -> (Tmc<SimPipe>, SimHandle) {
    let (pipe, state) = SimPipe::new(answering);
    configure(&mut state.lock());
    (Tmc::with_pipe(pipe, usb488).await, state)
}

async fn session_with(configure: impl FnOnce(&mut sim::SimState)) -> (Session, SimHandle) {
    let (dev, state) = device_with(configure, true).await;
    (
        Session::new(SessionId::new(1), address(), Box::new(dev)),
        state,
    )
}

#[tokio::test]
async fn capabilities_and_usb488_detection() {
    let (dev, _) = device_with(|_| {}, true).await;
    let caps = dev.capabilities().unwrap();
    assert!(caps.term_char && caps.is_usb488 && caps.usb488_trigger && caps.scpi);
    assert_eq!(caps.usbtmc_version, 0x0100);

    // The same response from a plain USBTMC interface is not USB488.
    let (mut dev, state) = device_with(|_| {}, false).await;
    let caps = dev.capabilities().unwrap();
    assert!(!caps.is_usb488 && !caps.usb488_trigger && !caps.scpi);
    assert_eq!(
        dev.read_stb().await.unwrap_err().code(),
        StatusCode::ERROR_NSUP_OPER
    );
    assert_eq!(
        dev.trigger().await.unwrap_err().code(),
        StatusCode::ERROR_NSUP_OPER
    );
    assert!(
        state
            .lock()
            .controls()
            .iter()
            .all(|&r| r == Req::GetCapabilities as u8)
    );
}

#[test]
fn capabilities_parse_rejects_bad_responses() {
    assert!(Capabilities::parse(&[1, 0, 0, 1], true).is_err());
    let mut failed = sim::default_caps();
    failed[0] = TmcStatus::Failed as u8;
    assert!(Capabilities::parse(&failed, true).is_err());
}

#[tokio::test]
async fn query_round_trip() {
    let (session, state) = session_with(|_| {}).await;
    assert_eq!(session.query("*IDN?").await.unwrap(), "*IDN-ANSWER\n");
    // The command arrived as one message, with EOM.
    assert_eq!(state.lock().messages(), vec![b"*IDN?\n".to_vec()]);
}

#[tokio::test]
async fn bulk_in_requests_are_whole_packets() {
    // The simulator rejects bulk-IN lengths that aren't packet multiples.
    for mps in [8, 64, 512] {
        let (session, _) = session_with(|s| s.max_packet_size = mps).await;
        assert_eq!(session.query("A?").await.unwrap(), "A-ANSWER\n");
        assert_eq!(session.query("BIG?").await.unwrap().len(), 200_001);
    }
}

#[tokio::test]
async fn long_responses_span_many_transfers() {
    let (session, state) = session_with(|_| {}).await;
    let big = session.query("BIG?").await.unwrap();
    assert_eq!(big.len(), 200_001);
    assert!(big.starts_with("abcdefghijklmnopqrstuvwxyzab"));
    assert_eq!(session.query("NEXT?").await.unwrap(), "NEXT-ANSWER\n");
    assert!(
        state
            .lock()
            .controls()
            .iter()
            .all(|&r| r == Req::GetCapabilities as u8)
    );
}

#[tokio::test]
async fn split_headers_and_stray_zlps_are_handled() {
    let (session, _) = session_with(|s| {
        s.split_header = true;
        s.leading_zlp = true;
    })
    .await;
    assert_eq!(session.query("A?").await.unwrap(), "A-ANSWER\n");
    assert_eq!(session.query("BIG?").await.unwrap().len(), 200_001);
}

/// Blocks from a device that sets EOM on every DEV_DEP_MSG_IN and keeps
/// unread output queued, like the OWON VDS6000 series. Reading the header
/// with a short transfer used to end the block after `#9`, leaving the rest
/// queued to garble the next response.
#[tokio::test]
async fn blocks_from_a_device_that_sets_eom_on_every_transfer() {
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let small = vec![0xA5u8; 1024];
    let (pipe, state) = {
        let (big, small) = (big.clone(), small.clone());
        SimPipe::new(move |cmd| {
            let data = match cmd {
                b"BIG?\n" => &big,
                b"SMALL?\n" => &small,
                _ => return None,
            };
            let mut msg = format!("#9{:09}", data.len()).into_bytes();
            msg.extend_from_slice(data);
            Some(msg)
        })
    };
    {
        let mut st = state.lock();
        st.eom_always = true;
        st.keep_unread_output = true;
    }
    let dev = Tmc::with_pipe(pipe, true).await;
    let session = Session::new(SessionId::new(1), address(), Box::new(dev));

    for cmd in ["BIG?", "BIG?", "SMALL?", "BIG?", "SMALL?", "SMALL?"] {
        let expected = if cmd == "BIG?" { &big } else { &small };
        assert!(
            session.query_block(cmd).await.unwrap() == *expected,
            "{cmd}"
        );
    }
    // Nothing was left behind.
    assert!(state.lock().output_is_empty());
}

#[tokio::test]
async fn term_char_stops_the_transfer() {
    let (session, _) = session_with(|_| {}).await;
    session.set_term_char(b'\n', true).await.unwrap();
    assert_eq!(session.query("LINES?").await.unwrap(), "one\n");
    assert_eq!(session.read_string().await.unwrap(), "two\n");

    let mut buf = [0u8; 64];
    session.write_string("LINES?").await.unwrap();
    let outcome = session.read(&mut buf).await.unwrap();
    assert_eq!(outcome, ReadOutcome::new(4, ReadStatus::TermChar));
}

#[tokio::test]
async fn term_char_needs_device_support() {
    let (session, _) = session_with(|s| s.caps[5] = 0).await;
    let err = session.set_term_char(b'\n', true).await.unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR);
}

#[tokio::test]
async fn large_writes_are_chunked_with_eom_on_the_last() {
    let (session, state) = session_with(|_| {}).await;
    let data: Vec<u8> = (0..150_000u32).map(|i| i as u8).collect();
    session.write(&data).await.unwrap();
    assert_eq!(state.lock().messages(), vec![data]);

    session.set_send_end(false).await;
    session.write(b"part one ").await.unwrap();
    session.set_send_end(true).await;
    session.write(b"part two").await.unwrap();
    assert_eq!(
        state.lock().messages().last().unwrap(),
        b"part one part two"
    );
}

#[tokio::test(start_paused = true)]
async fn timed_out_read_is_aborted_before_the_next_query() {
    let (session, state) = session_with(|s| s.hold_bulk_in = true).await;
    session.set_timeout(100).await;

    // The device is slow: the read times out with its response still queued.
    let err = session.query("SLOW?").await.unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_TMO);

    // The device catches up. The stale SLOW answer must not be returned.
    state.lock().hold_bulk_in = false;
    assert_eq!(session.query("FAST?").await.unwrap(), "FAST-ANSWER\n");

    let st = state.lock();
    let abort = st
        .events
        .iter()
        .position(|e| matches!(e, Event::Control { request, .. } if *request == Req::InitiateAbortBulkIn as u8))
        .expect("INITIATE_ABORT_BULK_IN was sent");
    let Event::Control { value, index, .. } = &st.events[abort] else {
        unreachable!()
    };
    assert_eq!(*index, BULK_IN as u16);
    // The abort names the bTag of the interrupted request: the one after the
    // write of SLOW? (bTag 1), i.e. 2.
    assert_eq!(*value, 2);
    assert!(st.controls().contains(&(Req::CheckAbortBulkInStatus as u8)));
    assert!(st.cancelled > 0);
    // The abort ran before FAST? was written.
    let fast = st
        .events
        .iter()
        .position(|e| matches!(e, Event::Message { data } if data == b"FAST?\n"))
        .unwrap();
    assert!(abort < fast);
}

#[tokio::test(start_paused = true)]
async fn timed_out_write_is_aborted_and_the_halt_cleared() {
    let (session, state) = session_with(|s| s.hold_bulk_out = true).await;
    session.set_timeout(100).await;
    let err = session.write(b"STUCK\n").await.unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_TMO);

    state.lock().hold_bulk_out = false;
    assert_eq!(session.query("OK?").await.unwrap(), "OK-ANSWER\n");

    let st = state.lock();
    let controls = st.controls();
    assert!(controls.contains(&(Req::InitiateAbortBulkOut as u8)));
    assert!(controls.contains(&(Req::CheckAbortBulkOutStatus as u8)));
    assert!(st.events.contains(&Event::ClearHalt(BulkEndpoint::Out)));
}

#[tokio::test]
async fn responses_with_the_wrong_btag_are_rejected() {
    let (session, state) = session_with(|s| s.wrong_btag = Some(99)).await;
    let err = session.query("A?").await.unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_IO);
    assert!(err.context().unwrap().contains("bTag mismatch"), "{err}");
    assert!(
        state
            .lock()
            .controls()
            .contains(&(Req::InitiateAbortBulkIn as u8))
    );
}

#[tokio::test]
async fn clear_runs_the_full_sequence() {
    let (session, state) = session_with(|s| s.clear_pending_polls = 2).await;
    session.write_string("A?").await.unwrap();
    session.clear().await.unwrap();

    {
        let st = state.lock();
        let controls: Vec<u8> = st
            .controls()
            .into_iter()
            .filter(|&r| r != Req::GetCapabilities as u8)
            .collect();
        assert_eq!(
            controls,
            vec![
                Req::InitiateClear as u8,
                Req::CheckClearStatus as u8,
                Req::CheckClearStatus as u8,
                Req::CheckClearStatus as u8,
            ]
        );
        assert_eq!(st.events.last(), Some(&Event::ClearHalt(BulkEndpoint::Out)));
    }

    // The unread answer to A? is gone; the device works normally.
    assert_eq!(session.query("B?").await.unwrap(), "B-ANSWER\n");
}

#[tokio::test]
async fn read_stb_from_the_control_response() {
    let (session, state) = session_with(|s| s.stb = 0x42).await;
    assert_eq!(session.read_stb().await.unwrap(), 0x42);
    assert_eq!(session.read_stb().await.unwrap(), 0x42);

    // bTags are 2..=127 and change every time.
    let tags: Vec<u16> = state
        .lock()
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Control { request, value, .. } if *request == Req::ReadStatusByte as u8 => {
                Some(*value)
            }
            _ => None,
        })
        .collect();
    assert_eq!(tags, vec![2, 3]);
}

#[tokio::test]
async fn read_stb_tags_wrap_within_range() {
    let (mut dev, state) = device_with(|_| {}, true).await;
    for _ in 0..300 {
        dev.read_stb().await.unwrap();
    }
    let st = state.lock();
    assert!(st.events.iter().all(|e| match e {
        Event::Control { request, value, .. } if *request == Req::ReadStatusByte as u8 =>
            (2..=127).contains(value),
        _ => true,
    }));
}

#[tokio::test]
async fn read_stb_from_the_interrupt_endpoint() {
    let (session, _) = session_with(|s| {
        s.interrupt_in = true;
        s.srq_before_stb = true;
        s.stb = 0x51;
    })
    .await;
    // The control response's third byte is reserved; the value comes from
    // the notification, after skipping the SRQ notification.
    assert_eq!(session.read_stb().await.unwrap(), 0x51);
}

#[tokio::test]
async fn trigger_sends_the_usb488_message() {
    let (session, state) = session_with(|_| {}).await;
    session.trigger().await.unwrap();
    assert!(state.lock().events.contains(&Event::Trigger));

    let (session, _) = session_with(|s| s.caps[14] = 0).await;
    assert_eq!(
        session.trigger().await.unwrap_err().code(),
        StatusCode::ERROR_NSUP_OPER
    );
}

/// A configuration descriptor with a USBTMC interface (USB488 protocol,
/// bulk-OUT 0x01, bulk-IN 0x82, interrupt-IN 0x83) as interface 1, after an
/// unrelated interface 0.
fn config_descriptor() -> Vec<u8> {
    let mut d = vec![
        9, 2, 0, 0, 2, 1, 0, 0x80, 50, // configuration
        9, 4, 0, 0, 1, 0xFF, 0, 0, 0, // interface 0: vendor-specific
        7, 5, 0x84, 2, 64, 0, 0, // bulk-IN 0x84
        9, 4, 1, 0, 3, 0xFE, 3, 1, 0, // interface 1: USBTMC, USB488
        7, 5, 0x01, 2, 64, 0, 0, // bulk-OUT
        7, 5, 0x82, 2, 64, 0, 0, // bulk-IN
        7, 5, 0x83, 3, 8, 0, 10, // interrupt-IN
    ];
    let len = d.len() as u16;
    d[2..4].copy_from_slice(&len.to_le_bytes());
    d
}

#[test]
fn finds_the_tmc_interface_and_endpoints() {
    let bytes = config_descriptor();
    let config = nusb::descriptors::ConfigurationDescriptor::new(&bytes).unwrap();
    let tmc = find_tmc_interface(&config, None).unwrap();
    assert_eq!(
        tmc,
        TmcInterface {
            number: 1,
            alt_setting: 0,
            protocol: USB488_PROTOCOL,
            bulk_out: 0x01,
            bulk_in: 0x82,
            interrupt_in: Some(0x83),
        }
    );
    assert_eq!(find_tmc_interface(&config, Some(1)).unwrap(), tmc);
    let err = find_tmc_interface(&config, Some(0)).unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_RSRC_NFOUND);
}

#[test]
fn reports_missing_endpoints() {
    let mut bytes = config_descriptor();
    // Turn the bulk-OUT endpoint into an interrupt-OUT one.
    let pos = bytes.windows(4).position(|w| w == [7, 5, 0x01, 2]).unwrap();
    bytes[pos + 3] = 3;
    let config = nusb::descriptors::ConfigurationDescriptor::new(&bytes).unwrap();
    let err = find_tmc_interface(&config, None).unwrap_err();
    assert!(err.context().unwrap().contains("bulk-out"), "{err}");
}

#[test]
fn bulk_in_lengths_cover_padding() {
    let (pipe, _) = SimPipe::new(|_| None);
    let dev = Tmc {
        pipe,
        btag: btag::BTagGenerator::new(),
        stb_tag: 1,
        usb488: true,
        capabilities: None,
        max_transfer_size: MAX_TRANSFER_SIZE,
        interrupted: None,
    };
    // 12-byte header + 52 data bytes is exactly one 64-byte packet, but up to
    // 3 alignment bytes may follow, so a second packet is requested.
    assert_eq!(dev.bulk_in_len(52), 128);
    assert_eq!(dev.bulk_in_len(1), 64);
    assert_eq!(dev.bulk_in_len(MAX_TRANSFER_SIZE) % 64, 0);
    let _ = Duration::ZERO;
}

#[tokio::test]
async fn usb_attributes() {
    use crate::attribute::{AttrValue, attrs};

    let (session, _) = session_with(|_| {}).await;
    let get = async |attr| session.get_attribute(attr).await.unwrap();
    assert_eq!(get(attrs::USB_PROTOCOL).await, AttrValue::U16(1));
    assert_eq!(get(attrs::IS_4882_COMPLIANT).await, AttrValue::Bool(true));
    assert_eq!(get(attrs::USB_INTFC_NUM).await, AttrValue::U16(0));
    let err = session
        .set_attribute(attrs::USB_PROTOCOL, 0u16)
        .await
        .unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR);

    let (dev, _) = device_with(|_| {}, false).await;
    let session = Session::new(SessionId::new(2), address(), Box::new(dev));
    assert_eq!(
        session.get_attribute(attrs::USB_PROTOCOL).await.unwrap(),
        AttrValue::U16(0)
    );
}

/// nusb runs some operations on a blocking thread and panics when they are
/// awaited without one of its runtime features. Listing devices does that on
/// Windows; opening one does it everywhere. With no USB devices attached
/// only the listing is checked, but an open error (no permission, say) still
/// passes: the panic happens before nusb tries.
#[tokio::test]
async fn nusb_operations_can_be_awaited() {
    let mut devices = nusb::list_devices().await.unwrap();
    if let Some(info) = devices.next() {
        let _ = info.open().await;
    }
}
