//! HiSLIP client tests against a fake instrument.

use std::sync::Arc;

use parking_lot::Mutex;
use tokio::net::TcpListener;

use super::*;
use crate::interface::SessionId;
use crate::resource::types::ResourceAddress;
use crate::session::Session;

#[derive(Debug, Default)]
struct Fake {
    /// Every message received on the synchronous channel.
    sync_log: Vec<Message>,
    /// Sub-address sent in Initialize.
    sub_address: String,
    /// Payload limit announced to the client.
    max_message_size: u64,
    /// Size of the Data messages a response is split into.
    response_chunk: usize,
    stb: u8,
    /// Send a service request before each status response.
    srq: bool,
    /// Refuse the connection with this FatalError code.
    refuse: Option<u8>,
    /// Data sent just before the device clear acknowledgement.
    stale_on_clear: Option<Vec<u8>>,
    clears: usize,
}

type FakeHandle = Arc<Mutex<Fake>>;

fn respond(command: &[u8]) -> Option<Vec<u8>> {
    match command {
        b"*IDN?\n" => Some(b"FAKE,HISLIP,0,1.0\n".to_vec()),
        b"BIG?\n" => Some((0..10_000).map(|i| b'a' + (i % 26) as u8).collect()),
        b"LINES?\n" => Some(b"1,2\n3,4\n".to_vec()),
        _ => None,
    }
}

async fn start(configure: impl FnOnce(&mut Fake)) -> (u16, FakeHandle) {
    let mut fake = Fake {
        max_message_size: 1 << 20,
        response_chunk: 1 << 20,
        ..Default::default()
    };
    configure(&mut fake);
    let fake = Arc::new(Mutex::new(fake));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(serve(listener, fake.clone()));
    (port, fake)
}

async fn serve(listener: TcpListener, fake: FakeHandle) {
    let mut sync = Channel::new(listener.accept().await.unwrap().0);
    let init = sync.recv().await.unwrap();
    assert_eq!(init.kind, kind::INITIALIZE);
    assert_eq!(init.parameter >> 16, 0x0100);
    fake.lock().sub_address = String::from_utf8(init.payload).unwrap();
    let refuse = fake.lock().refuse;
    if let Some(code) = refuse {
        let msg = Message::new(kind::FATAL_ERROR, code, 0, b"too many clients".to_vec());
        sync.send(&msg).await.unwrap();
        return;
    }
    sync.send(&Message::new(
        kind::INITIALIZE_RESPONSE,
        0,
        0x0100_0007,
        Vec::new(),
    ))
    .await
    .unwrap();

    let mut async_ = Channel::new(listener.accept().await.unwrap().0);
    let init = async_.recv().await.unwrap();
    assert_eq!((init.kind, init.parameter), (kind::ASYNC_INITIALIZE, 7));
    async_
        .send(&Message::new(
            kind::ASYNC_INITIALIZE_RESPONSE,
            0,
            0x4641_4B45,
            Vec::new(),
        ))
        .await
        .unwrap();

    tokio::spawn(serve_async(async_, fake.clone()));
    serve_sync(sync, fake).await;
}

async fn serve_sync(mut sync: Channel, fake: FakeHandle) {
    let mut command = Vec::new();
    while let Ok(msg) = sync.recv().await {
        fake.lock().sync_log.push(msg.clone());
        match msg.kind {
            kind::DATA => command.extend_from_slice(&msg.payload),
            kind::DATA_END => {
                command.extend_from_slice(&msg.payload);
                let Some(response) = respond(&std::mem::take(&mut command)) else {
                    continue;
                };
                let chunk = fake.lock().response_chunk;
                let chunks: Vec<_> = response.chunks(chunk).collect();
                for (i, part) in chunks.iter().enumerate() {
                    let k = if i + 1 == chunks.len() {
                        kind::DATA_END
                    } else {
                        kind::DATA
                    };
                    sync.send(&Message::new(k, 0, msg.parameter, part.to_vec()))
                        .await
                        .unwrap();
                }
            }
            kind::DEVICE_CLEAR_COMPLETE => {
                command.clear();
                let stale = fake.lock().stale_on_clear.take();
                if let Some(stale) = stale {
                    sync.send(&Message::new(kind::DATA_END, 0, 0, stale))
                        .await
                        .unwrap();
                }
                sync.send(&Message::new(
                    kind::DEVICE_CLEAR_ACKNOWLEDGE,
                    msg.control,
                    0,
                    Vec::new(),
                ))
                .await
                .unwrap();
            }
            _ => {}
        }
    }
}

async fn serve_async(mut async_: Channel, fake: FakeHandle) {
    while let Ok(msg) = async_.recv().await {
        let replies = match msg.kind {
            kind::ASYNC_MAXIMUM_MESSAGE_SIZE => {
                assert_eq!(msg.payload.len(), 8);
                let size = fake.lock().max_message_size;
                vec![Message::new(
                    kind::ASYNC_MAXIMUM_MESSAGE_SIZE_RESPONSE,
                    0,
                    0,
                    size.to_be_bytes(),
                )]
            }
            kind::ASYNC_STATUS_QUERY => {
                let f = fake.lock();
                let mut out = Vec::new();
                if f.srq {
                    out.push(Message::new(
                        kind::ASYNC_SERVICE_REQUEST,
                        0x40,
                        0,
                        Vec::new(),
                    ));
                }
                out.push(Message::new(
                    kind::ASYNC_STATUS_RESPONSE,
                    f.stb,
                    0,
                    Vec::new(),
                ));
                out
            }
            kind::ASYNC_DEVICE_CLEAR => {
                fake.lock().clears += 1;
                vec![Message::new(
                    kind::ASYNC_DEVICE_CLEAR_ACKNOWLEDGE,
                    0,
                    0,
                    Vec::new(),
                )]
            }
            other => panic!("unexpected async message {other}"),
        };
        for reply in replies {
            async_.send(&reply).await.unwrap();
        }
    }
}

async fn session(configure: impl FnOnce(&mut Fake)) -> (Session, FakeHandle) {
    let (port, fake) = start(configure).await;
    let conn = HislipConnection::connect("127.0.0.1", port, "hislip0")
        .await
        .unwrap();
    assert_eq!(conn.session_id(), 7);
    let address: ResourceAddress = "TCPIP0::127.0.0.1::hislip0::INSTR".parse().unwrap();
    (
        Session::new(SessionId::new(1), address, Box::new(conn)),
        fake,
    )
}

/// (type, control, MessageID) of the synchronous messages received.
fn sync_headers(fake: &FakeHandle) -> Vec<(u8, u8, u32)> {
    fake.lock()
        .sync_log
        .iter()
        .map(|m| (m.kind, m.control, m.parameter))
        .collect()
}

#[tokio::test]
async fn query_round_trip_and_message_ids() {
    let (session, fake) = session(|_| {}).await;
    assert_eq!(fake.lock().sub_address, "hislip0");
    assert_eq!(session.query("*IDN?").await.unwrap(), "FAKE,HISLIP,0,1.0\n");
    assert_eq!(session.query("*IDN?").await.unwrap(), "FAKE,HISLIP,0,1.0\n");
    // MessageIDs go up by 2; the second message reports the delivered
    // response with the RMT-delivered bit.
    assert_eq!(
        sync_headers(&fake),
        [
            (kind::DATA_END, 0, 0xFFFF_FF00),
            (kind::DATA_END, 1, 0xFFFF_FF02)
        ]
    );
}

#[tokio::test]
async fn large_messages_are_split() {
    let (session, fake) = session(|f| {
        f.max_message_size = 4;
        f.response_chunk = 999;
    })
    .await;
    let big = session.query("BIG?").await.unwrap();
    assert_eq!(big.len(), 10_000);
    assert!(big.starts_with("abcdefghijklmnopqrstuvwxyzab"));
    let f = fake.lock();
    let kinds: Vec<_> = f
        .sync_log
        .iter()
        .map(|m| (m.kind, m.payload.clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (kind::DATA, b"BIG?".to_vec()),
            (kind::DATA_END, b"\n".to_vec())
        ]
    );
}

#[tokio::test]
async fn partial_and_term_char_reads() {
    let (session, _) = session(|_| {}).await;
    session.write_string("*IDN?").await.unwrap();
    let mut buf = [0u8; 10];
    let a = session.read(&mut buf).await.unwrap();
    assert_eq!((a.count, a.status), (10, ReadStatus::MaxCount));
    let b = session.read(&mut buf).await.unwrap();
    assert_eq!((b.count, b.status), (8, ReadStatus::End));

    session.set_term_char(b'\n', true).await.unwrap();
    session.write_string("LINES?").await.unwrap();
    let mut buf = [0u8; 64];
    let a = session.read(&mut buf).await.unwrap();
    assert_eq!(
        (&buf[..a.count], a.status),
        (&b"1,2\n"[..], ReadStatus::TermChar)
    );
    let b = session.read(&mut buf).await.unwrap();
    assert_eq!(
        (&buf[..b.count], b.status),
        (&b"3,4\n"[..], ReadStatus::End)
    );
}

#[tokio::test]
async fn timeout_leaves_the_session_usable() {
    let (session, _) = session(|_| {}).await;
    session.set_timeout(50).await;
    let err = session.query("NOANSWER").await.unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_TMO);
    assert_eq!(session.query("*IDN?").await.unwrap(), "FAKE,HISLIP,0,1.0\n");
}

#[tokio::test]
async fn clear_discards_data_and_resets_message_ids() {
    let (session, fake) = session(|f| f.stale_on_clear = Some(b"stale\n".to_vec())).await;
    session.write_string("*IDN?").await.unwrap();
    session.clear().await.unwrap();
    assert_eq!(fake.lock().clears, 1);
    assert_eq!(session.query("*IDN?").await.unwrap(), "FAKE,HISLIP,0,1.0\n");
    let headers = sync_headers(&fake);
    assert_eq!(headers[1].0, kind::DEVICE_CLEAR_COMPLETE);
    assert_eq!(headers[2], (kind::DATA_END, 0, 0xFFFF_FF00));
}

#[tokio::test]
async fn trigger_and_status_byte() {
    let (port, fake) = start(|f| {
        f.stb = 0x50;
        f.srq = true;
    })
    .await;
    let mut conn = HislipConnection::connect("127.0.0.1", port, "hislip0")
        .await
        .unwrap();
    conn.trigger().await.unwrap();
    assert_eq!(conn.read_stb().await.unwrap(), 0x50);
    assert!(conn.take_service_request());
    assert!(!conn.take_service_request());
    assert_eq!(sync_headers(&fake), [(kind::TRIGGER, 0, 0xFFFF_FF00)]);
    // The trigger used a MessageID.
    conn.write(b"*IDN?\n", true).await.unwrap();
    let mut buf = [0u8; 64];
    conn.read(&mut buf, None).await.unwrap();
    assert_eq!(sync_headers(&fake)[1].2, 0xFFFF_FF02);
}

#[tokio::test]
async fn refused_connection() {
    let (port, _) = start(|f| f.refuse = Some(4)).await;
    let err = HislipConnection::connect("127.0.0.1", port, "hislip0")
        .await
        .unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_RSRC_BUSY);
    assert!(err.to_string().contains("too many clients"), "{err}");
}

#[test]
fn device_names() {
    assert_eq!(parse_device_name("hislip0"), Some(("hislip0", 4880)));
    assert_eq!(parse_device_name("HiSLIP1,4881"), Some(("HiSLIP1", 4881)));
    assert_eq!(parse_device_name("hislip0,x"), None);
    assert_eq!(parse_device_name("inst0"), None);
    assert_eq!(parse_device_name("gpib0,5"), None);
}
