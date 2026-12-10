//! VXI-11 client tests against a fake instrument.

use std::collections::VecDeque;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

use super::rpc::server::{Call, read_call, reply};
use super::*;
use crate::interface::SessionId;
use crate::resource::types::ResourceAddress;
use crate::session::Session;

/// What the fake instrument has seen and will say.
#[derive(Debug, Default)]
struct Fake {
    /// Device names of created links.
    links: Vec<String>,
    destroyed: Vec<u32>,
    /// (data, END flag) of each device_write.
    writes: Vec<(Vec<u8>, bool)>,
    /// Bytes written since the last END.
    pending: Vec<u8>,
    /// Response messages; the front one may be partly read.
    output: VecDeque<Vec<u8>>,
    max_recv_size: u32,
    /// Error code returned by create_link.
    link_error: i32,
    /// io_timeout of each device_read.
    read_timeouts: Vec<u32>,
    /// Split each reply into this many record fragments.
    fragments: usize,
    stb: u8,
    clears: usize,
    triggers: usize,
    aborts: usize,
    /// Notified when a device_read is waiting for output.
    reading: Arc<tokio::sync::Notify>,
    /// Notified on abort, or when output is queued.
    wake: Arc<tokio::sync::Notify>,
}

type FakeHandle = Arc<Mutex<Fake>>;

/// Answer `*IDN?`, and `BIG?` with a 10 kB message.
fn respond(command: &[u8]) -> Option<Vec<u8>> {
    match command {
        b"*IDN?\n" => Some(b"FAKE,VXI11,0,1.0\n".to_vec()),
        b"BIG?\n" => Some((0..10_000).map(|i| b'a' + (i % 26) as u8).collect()),
        _ => None,
    }
}

/// Start the fake: a portmapper, a core channel and an abort channel.
/// Returns the portmapper's port.
async fn start(configure: impl FnOnce(&mut Fake)) -> (u16, FakeHandle) {
    let mut fake = Fake {
        max_recv_size: 4096,
        fragments: 1,
        ..Default::default()
    };
    configure(&mut fake);
    let fake = Arc::new(Mutex::new(fake));

    let core = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core_port = core.local_addr().unwrap().port();
    let abort = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let abort_port = abort.local_addr().unwrap().port();
    let portmap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let portmap_port = portmap.local_addr().unwrap().port();

    tokio::spawn(serve(
        portmap,
        move |_, call| {
            assert_eq!(call.program, rpc::portmap::PROGRAM);
            let mut d = Decoder::new(&call.args);
            let port = if d.u32().unwrap() == DEVICE_CORE {
                core_port
            } else {
                0
            };
            Some(Encoder::new().u32(port.into()).finish())
        },
        fake.clone(),
    ));
    tokio::spawn(serve(
        abort,
        |fake, call| {
            assert_eq!(call.procedure, proc::DEVICE_ABORT);
            let mut f = fake.lock();
            f.aborts += 1;
            f.wake.notify_waiters();
            Some(Encoder::new().i32(0).finish())
        },
        fake.clone(),
    ));
    tokio::spawn(serve_core(core, abort_port, fake.clone()));
    (portmap_port, fake)
}

/// Serve connections on `listener`, answering each call with `handle`.
async fn serve(
    listener: TcpListener,
    handle: impl Fn(&FakeHandle, Call) -> Option<Vec<u8>> + Send + Sync + Clone + 'static,
    fake: FakeHandle,
) {
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let handle = handle.clone();
        let fake = fake.clone();
        tokio::spawn(async move {
            let mut input = Vec::new();
            while let Some(call) = read_call(&mut stream, &mut input).await {
                let xid = call.xid;
                let fragments = fake.lock().fragments;
                if let Some(result) = handle(&fake, call) {
                    let _ = stream.write_all(&reply(xid, &result, fragments)).await;
                }
            }
        });
    }
}

async fn serve_core(listener: TcpListener, abort_port: u16, fake: FakeHandle) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(core_connection(stream, abort_port, fake.clone()));
    }
}

async fn core_connection(mut stream: TcpStream, abort_port: u16, fake: FakeHandle) {
    let mut input = Vec::new();
    while let Some(call) = read_call(&mut stream, &mut input).await {
        assert_eq!(call.program, DEVICE_CORE);
        let result = core_call(&fake, abort_port, &call).await;
        let fragments = fake.lock().fragments;
        if stream
            .write_all(&reply(call.xid, &result, fragments))
            .await
            .is_err()
        {
            return;
        }
    }
}

async fn core_call(fake: &FakeHandle, abort_port: u16, call: &Call) -> Vec<u8> {
    let mut d = Decoder::new(&call.args);
    let mut e = Encoder::new();
    match call.procedure {
        proc::CREATE_LINK => {
            d.i32().unwrap();
            d.bool().unwrap();
            d.u32().unwrap();
            let name = d.string().unwrap();
            let mut f = fake.lock();
            f.links.push(name);
            e.i32(f.link_error)
                .u32(f.links.len() as u32)
                .u32(abort_port.into())
                .u32(f.max_recv_size);
        }
        proc::DEVICE_WRITE => {
            let _link = d.u32().unwrap();
            let _io_timeout = d.u32().unwrap();
            d.u32().unwrap();
            let flags = d.u32().unwrap();
            let data = d.opaque().unwrap().to_vec();
            let mut f = fake.lock();
            assert!(data.len() <= f.max_recv_size as usize);
            let end = flags & flags::END != 0;
            f.pending.extend_from_slice(&data);
            f.writes.push((data.clone(), end));
            if end {
                let command = std::mem::take(&mut f.pending);
                if let Some(response) = respond(&command) {
                    f.output.push_back(response);
                }
            }
            e.i32(0).u32(data.len() as u32);
        }
        proc::DEVICE_READ => {
            let _link = d.u32().unwrap();
            let request = d.u32().unwrap() as usize;
            let io_timeout = d.u32().unwrap();
            d.u32().unwrap();
            let flags = d.u32().unwrap();
            let term = (flags & flags::TERMCHRSET != 0).then(|| d.u32().unwrap() as u8);
            fake.lock().read_timeouts.push(io_timeout);

            // Wait for output, an abort, or the I/O timeout.
            let (reading, wake) = {
                let f = fake.lock();
                (f.reading.clone(), f.wake.clone())
            };
            let deadline = tokio::time::Instant::now() + Duration::from_millis(io_timeout.into());
            loop {
                let woken = wake.notified();
                let aborts_before = {
                    let f = fake.lock();
                    if !f.output.is_empty() {
                        break;
                    }
                    f.aborts
                };
                reading.notify_waiters();
                let timed_out = tokio::time::timeout_at(deadline, woken).await.is_err();
                let f = fake.lock();
                if timed_out {
                    return e.i32(15).u32(0).opaque(&[]).finish();
                }
                if f.aborts != aborts_before {
                    return e.i32(23).u32(0).opaque(&[]).finish();
                }
            }

            let mut f = fake.lock();
            let msg = f.output.front_mut().unwrap();
            let mut n = msg.len().min(request);
            let mut why = 0;
            if let Some(t) = term
                && let Some(i) = msg[..n].iter().position(|&b| b == t)
            {
                n = i + 1;
                why |= reason::CHR;
            }
            let data: Vec<u8> = msg.drain(..n).collect();
            if msg.is_empty() {
                f.output.pop_front();
                why |= reason::END;
            } else if n == request {
                why |= 1;
            }
            e.i32(0).u32(why).opaque(&data);
        }
        proc::DEVICE_READSTB => {
            e.i32(0).u32(fake.lock().stb.into());
        }
        proc::DEVICE_TRIGGER => {
            fake.lock().triggers += 1;
            e.i32(0);
        }
        proc::DEVICE_CLEAR => {
            let mut f = fake.lock();
            f.clears += 1;
            f.output.clear();
            e.i32(0);
        }
        proc::DESTROY_LINK => {
            let link = d.u32().unwrap();
            fake.lock().destroyed.push(link);
            e.i32(0);
        }
        other => panic!("unexpected procedure {other}"),
    }
    e.finish()
}

async fn session(configure: impl FnOnce(&mut Fake)) -> (Session, FakeHandle) {
    let (port, fake) = start(configure).await;
    let conn = Vxi11Connection::connect_via("127.0.0.1", port, "inst0")
        .await
        .unwrap();
    let address: ResourceAddress = "TCPIP0::127.0.0.1::inst0::INSTR".parse().unwrap();
    (
        Session::new(SessionId::new(1), address, Box::new(conn)),
        fake,
    )
}

#[tokio::test]
async fn query_round_trip() {
    let (session, fake) = session(|_| {}).await;
    assert_eq!(session.query("*IDN?").await.unwrap(), "FAKE,VXI11,0,1.0\n");
    let f = fake.lock();
    assert_eq!(f.links, ["inst0"]);
    assert_eq!(f.writes, [(b"*IDN?\n".to_vec(), true)]);
    // The session timeout is passed to the device.
    assert_eq!(f.read_timeouts, [2000]);
}

#[tokio::test]
async fn long_writes_and_reads_are_split() {
    let (session, fake) = session(|f| {
        f.max_recv_size = 4;
        f.fragments = 3;
    })
    .await;
    let big = session.query("BIG?").await.unwrap();
    assert_eq!(big.len(), 10_000);
    {
        let f = fake.lock();
        assert_eq!(
            f.writes,
            [(b"BIG?".to_vec(), false), (b"\n".to_vec(), true)]
        );
    }

    // A small buffer gets the message in pieces, the last marked END.
    session.write_string("*IDN?").await.unwrap();
    let mut buf = [0u8; 10];
    let first = session.read(&mut buf).await.unwrap();
    assert_eq!((first.count, first.status), (10, ReadStatus::MaxCount));
    let rest = session.read(&mut buf).await.unwrap();
    assert_eq!((rest.count, rest.status), (7, ReadStatus::End));
}

#[tokio::test]
async fn term_char_reads() {
    let (session, fake) = session(|_| {}).await;
    fake.lock().output.push_back(b"1,2\n3,4\n".to_vec());
    session.set_term_char(b'\n', true).await.unwrap();
    let mut buf = [0u8; 64];
    let a = session.read(&mut buf).await.unwrap();
    assert_eq!(
        (&buf[..a.count], a.status),
        (&b"1,2\n"[..], ReadStatus::TermChar)
    );
    let b = session.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..b.count], b"3,4\n");
    assert_eq!(b.status, ReadStatus::End);
}

#[tokio::test]
async fn device_timeout_keeps_the_link_usable() {
    let (session, fake) = session(|_| {}).await;
    session.set_timeout(100).await;
    let err = session.read_bytes().await.unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_TMO);
    assert!(err.to_string().contains("VXI-11"), "{err}");
    // The device's timeout fired, so nothing needed aborting.
    assert_eq!(fake.lock().aborts, 0);
    assert_eq!(session.query("*IDN?").await.unwrap(), "FAKE,VXI11,0,1.0\n");
}

#[tokio::test]
async fn interrupted_read_is_aborted() {
    let (port, fake) = start(|_| {}).await;
    let mut conn = Vxi11Connection::connect_via("127.0.0.1", port, "inst0")
        .await
        .unwrap();
    conn.set_io_timeout(Some(Duration::from_secs(60)));

    // Drop a read while the device is waiting for output.
    let reading = fake.lock().reading.clone();
    let waiting = reading.notified();
    let mut buf = [0u8; 64];
    tokio::select! {
        _ = conn.read(&mut buf, None) => panic!("read finished"),
        _ = waiting => {}
    }

    // The next call aborts the read, skips its reply and works normally.
    tokio::time::timeout(Duration::from_secs(5), conn.write(b"*IDN?\n", true))
        .await
        .expect("the interrupted read was not aborted")
        .unwrap();
    assert_eq!(fake.lock().aborts, 1);
    let outcome = conn.read(&mut buf, None).await.unwrap();
    assert_eq!(&buf[..outcome.count], b"FAKE,VXI11,0,1.0\n");
}

#[tokio::test]
async fn clear_trigger_stb_and_close() {
    let (session, fake) = session(|f| f.stb = 0x50).await;
    fake.lock().output.push_back(b"stale\n".to_vec());
    session.clear().await.unwrap();
    session.trigger().await.unwrap();
    assert_eq!(session.read_stb().await.unwrap(), 0x50);
    session.close().await.unwrap();
    let f = fake.lock();
    assert_eq!((f.clears, f.triggers), (1, 1));
    assert!(f.output.is_empty());
    assert_eq!(f.destroyed, [1]);
}

#[tokio::test]
async fn create_link_errors() {
    let (port, _) = start(|f| f.link_error = 3).await;
    let err = Vxi11Connection::connect_via("127.0.0.1", port, "gpib0,9")
        .await
        .unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_RSRC_NFOUND);
}

#[tokio::test]
async fn missing_core_program() {
    // A portmapper that knows no VXI-11 core channel.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(serve(
        listener,
        |_, _| Some(Encoder::new().u32(0).finish()),
        Arc::default(),
    ));
    let err = Vxi11Connection::connect_via("127.0.0.1", port, "inst0")
        .await
        .unwrap_err();
    assert_eq!(err.code(), StatusCode::ERROR_RSRC_NFOUND);
}
