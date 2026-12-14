//! WebSocket frame recording relay.
//!
//! After a `101 Switching Protocols` handshake for `Upgrade: websocket`, the
//! two connections carry RFC 6455 frames. We forward every byte unchanged but
//! parse frames as they pass so the service can record each message.

use bytes::BytesMut;
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc;

use crate::io::{BoxIo, Rewind};
use crate::Result;

/// Which way a frame is travelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    ClientToServer,
    ServerToClient,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::ClientToServer => "CLIENT_TO_SERVER",
            Direction::ServerToClient => "SERVER_TO_CLIENT",
        }
    }
}

/// One parsed frame and how many bytes it occupied on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
    /// Total frame size on the wire (header + mask + payload).
    pub size: usize,
}

/// Opcodes we record as messages (text, binary).
fn is_data(opcode: u8) -> bool {
    opcode == 0x1 || opcode == 0x2
}

/// Largest single frame the relay accepts. Frames are buffered whole before being
/// forwarded, so a larger declared length closes the relay instead.
pub const MAX_FRAME: u64 = 64 * 1024 * 1024;

/// Header of the frame at the front of `buf`: `(header_len, payload_len, mask)`,
/// or `None` if more bytes are needed.
fn frame_header(buf: &[u8]) -> Option<(usize, u64, Option<[u8; 4]>)> {
    if buf.len() < 2 {
        return None;
    }
    let b1 = buf[1];
    let masked = b1 & 0x80 != 0;
    let mut off = 2;
    let len = match b1 & 0x7f {
        126 => {
            let l = u16::from_be_bytes(buf.get(off..off + 2)?.try_into().ok()?) as u64;
            off += 2;
            l
        }
        127 => {
            let l = u64::from_be_bytes(buf.get(off..off + 8)?.try_into().ok()?);
            off += 8;
            l
        }
        n => n as u64,
    };
    let mask = if masked {
        let m: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
        off += 4;
        Some(m)
    } else {
        None
    };
    Some((off, len, mask))
}

/// Declared payload length of the frame at the front of `buf`, once its header is complete.
pub fn declared_len(buf: &[u8]) -> Option<u64> {
    frame_header(buf).map(|(_, len, _)| len)
}

/// Parse one frame from the front of `buf`, or `None` if more bytes are needed.
/// The payload is returned unmasked; `size` still counts the mask bytes.
pub fn parse_frame(buf: &[u8]) -> Option<Frame> {
    let (off, len, mask) = frame_header(buf)?;
    let len = usize::try_from(len).ok()?;
    let size = off.checked_add(len)?;
    let mut payload = buf.get(off..size)?.to_vec();
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Some(Frame {
        fin: buf[0] & 0x80 != 0,
        opcode: buf[0] & 0x0f,
        payload,
        size,
    })
}

/// Encode one complete (FIN) frame. `mask` must be `Some` for frames sent
/// client→server (RFC 6455 §5.3) and `None` for server→client frames.
pub fn encode_frame(opcode: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0f));
    let mbit = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        n if n < 126 => out.push(mbit | n as u8),
        n if n <= u16::MAX as usize => {
            out.push(mbit | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(mbit | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    match mask {
        Some(m) => {
            out.extend_from_slice(&m);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ m[i % 4]));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

/// A fresh random masking key.
fn random_mask() -> [u8; 4] {
    let u = uuid::Uuid::new_v4();
    let b = u.as_bytes();
    [b[0], b[1], b[2], b[3]]
}

/// A message to inject into a live stream (replay). Sent as a single FIN frame.
#[derive(Debug, Clone)]
pub struct Injection {
    pub direction: Direction,
    /// 0x1 text or 0x2 binary.
    pub opcode: u8,
    pub payload: Vec<u8>,
}

/// What to do with a complete message that was offered to an [`Interceptor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Forward it; `Some` replaces the payload (re-encoded as one frame).
    Forward(Option<Vec<u8>>),
    /// Do not forward it.
    Drop,
}

/// Decides, per complete text/binary message, whether to forward, edit or drop
/// it. The relay waits for the answer before forwarding anything else in that
/// direction (control frames excepted), so messages keep their order.
pub trait Interceptor: Send + Sync {
    fn intercept(
        &self,
        dir: Direction,
        opcode: u8,
        payload: Vec<u8>,
    ) -> BoxFuture<'static, Verdict>;
}

/// What the service hands the relay for one WebSocket stream: where to record
/// messages, optionally a channel of messages to inject, and optionally an
/// interceptor that may hold messages.
pub struct Session {
    pub sink: std::sync::Arc<dyn Sink>,
    pub inject: Option<mpsc::UnboundedReceiver<Injection>>,
    pub interceptor: Option<std::sync::Arc<dyn Interceptor>>,
}

/// A recorded message: a text/binary payload reassembled from its frames.
pub struct Message {
    pub opcode: u8,
    pub payload: Vec<u8>,
    /// The payload was changed by an interceptor before being forwarded.
    pub edited: bool,
}

/// Something that receives reassembled messages as they are relayed.
pub trait Sink: Send + Sync {
    fn record(&self, dir: Direction, msg: Message);
}

/// Forward frames both ways, reassembling and recording text/binary messages,
/// and writing any injected messages into the matching direction.
pub async fn relay(
    client: BoxIo,
    client_buf: BytesMut,
    upstream: BoxIo,
    upstream_buf: BytesMut,
    session: Session,
) -> Result<()> {
    let Session {
        sink,
        inject,
        interceptor,
    } = session;
    let (cr, cw) = tokio::io::split(client);
    let (ur, uw) = tokio::io::split(upstream);
    let cr = Rewind::new(client_buf.freeze(), cr);
    let ur = Rewind::new(upstream_buf.freeze(), ur);
    // Fan the single injection channel out to the two pumps.
    let (c2s_tx, c2s_rx) = mpsc::unbounded_channel::<Injection>();
    let (s2c_tx, s2c_rx) = mpsc::unbounded_channel::<Injection>();
    let fanout = async move {
        if let Some(mut rx) = inject {
            while let Some(inj) = rx.recv().await {
                let tx = match inj.direction {
                    Direction::ClientToServer => &c2s_tx,
                    Direction::ServerToClient => &s2c_tx,
                };
                if tx.send(inj).is_err() {
                    break;
                }
            }
        }
        // Dropping the senders lets the pumps stop polling injections.
    };
    let c2s = pump(
        cr,
        uw,
        Direction::ClientToServer,
        sink.clone(),
        c2s_rx,
        interceptor.clone(),
    );
    let s2c = pump(
        ur,
        cw,
        Direction::ServerToClient,
        sink.clone(),
        s2c_rx,
        interceptor,
    );
    let pumps = async { tokio::try_join!(c2s, s2c) };
    tokio::select! {
        r = pumps => { r?; }
        // The fanout only finishes early if the injector went away; keep relaying.
        _ = async { fanout.await; std::future::pending::<()>().await } => {}
    }
    Ok(())
}

/// Cap a single reassembled message so a hostile peer cannot exhaust memory;
/// bytes are still forwarded, only the recorded copy is truncated.
const MAX_RECORD: usize = 8 * 1024 * 1024;

async fn pump<R, W>(
    mut r: R,
    mut w: W,
    dir: Direction,
    sink: std::sync::Arc<dyn Sink>,
    mut inject: mpsc::UnboundedReceiver<Injection>,
    interceptor: Option<std::sync::Arc<dyn Interceptor>>,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = BytesMut::with_capacity(16 * 1024);
    let mut cur_op: u8 = 0;
    let mut acc: Vec<u8> = Vec::new();
    // True while a fragmented data message is in flight: data frames from an
    // injection must not be interleaved with its continuation frames.
    let mut mid_message = false;
    let mut pending: std::collections::VecDeque<Injection> = Default::default();
    let mut inject_open = true;
    // Wire bytes of the message being held for the interceptor.
    let mut held: Vec<u8> = Vec::new();
    let mut holding = false;
    loop {
        while let Some(frame) = parse_frame(&buf) {
            let wire = buf.split_to(frame.size);
            match frame.opcode {
                op if is_data(op) || op == 0x0 => {
                    if op != 0x0 {
                        // A new data message: offer it to the interceptor once complete.
                        cur_op = op;
                        acc.clear();
                        held.clear();
                        holding = interceptor.is_some();
                    }
                    push_capped(&mut acc, &frame.payload);
                    mid_message = !frame.fin;
                    if holding {
                        held.extend_from_slice(&wire);
                        if held.len() > MAX_RECORD {
                            // Too big to hold: give up intercepting this message, stream it.
                            w.write_all(&held).await?;
                            w.flush().await?;
                            held.clear();
                            holding = false;
                        }
                    } else {
                        w.write_all(&wire).await?;
                        w.flush().await?;
                    }
                    if frame.fin {
                        let payload = std::mem::take(&mut acc);
                        match (holding, &interceptor) {
                            (true, Some(icp)) => {
                                holding = false;
                                match icp.intercept(dir, cur_op, payload.clone()).await {
                                    Verdict::Forward(Some(edited)) if edited != payload => {
                                        let mask =
                                            (dir == Direction::ClientToServer).then(random_mask);
                                        w.write_all(&encode_frame(cur_op, &edited, mask)).await?;
                                        w.flush().await?;
                                        emit(&sink, dir, cur_op, edited, true);
                                    }
                                    Verdict::Forward(_) => {
                                        w.write_all(&held).await?;
                                        w.flush().await?;
                                        emit(&sink, dir, cur_op, payload, false);
                                    }
                                    Verdict::Drop => {}
                                }
                                held.clear();
                            }
                            _ => emit(&sink, dir, cur_op, payload, false),
                        }
                    }
                }
                // Control frames (close/ping/pong) may interleave with a fragmented
                // message: forward them at once, never recorded or held.
                _ => {
                    w.write_all(&wire).await?;
                    w.flush().await?;
                }
            }
        }
        if declared_len(&buf).is_some_and(|n| n > MAX_FRAME) {
            tracing::warn!(
                ?dir,
                "websocket frame larger than {MAX_FRAME} bytes, closing relay"
            );
            break;
        }
        if !mid_message {
            while let Some(inj) = pending.pop_front() {
                write_injection(&mut w, dir, &sink, inj).await?;
            }
        }
        tokio::select! {
            n = r.read_buf(&mut buf) => {
                if n? == 0 {
                    break;
                }
            }
            inj = inject.recv(), if inject_open => match inj {
                Some(inj) => pending.push_back(inj),
                None => inject_open = false,
            },
        }
    }
    let _ = w.shutdown().await;
    Ok(())
}

async fn write_injection<W: AsyncWrite + Unpin>(
    w: &mut W,
    dir: Direction,
    sink: &std::sync::Arc<dyn Sink>,
    inj: Injection,
) -> Result<()> {
    let opcode = if is_data(inj.opcode) { inj.opcode } else { 0x1 };
    let mask = (dir == Direction::ClientToServer).then(random_mask);
    w.write_all(&encode_frame(opcode, &inj.payload, mask))
        .await?;
    w.flush().await?;
    sink.record(
        dir,
        Message {
            opcode,
            payload: inj.payload,
            edited: false,
        },
    );
    Ok(())
}

fn push_capped(acc: &mut Vec<u8>, data: &[u8]) {
    let room = MAX_RECORD.saturating_sub(acc.len());
    if room > 0 {
        acc.extend_from_slice(&data[..data.len().min(room)]);
    }
}

fn emit(
    sink: &std::sync::Arc<dyn Sink>,
    dir: Direction,
    opcode: u8,
    payload: Vec<u8>,
    edited: bool,
) {
    if is_data(opcode) || opcode == 0x0 {
        sink.record(
            dir,
            Message {
                opcode: if opcode == 0 { 0x2 } else { opcode },
                payload,
                edited,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmasked_text_frame() {
        // FIN+text(0x81), len 5, "hello"
        let raw = [0x81u8, 0x05, b'h', b'e', b'l', b'l', b'o'];
        let f = parse_frame(&raw).unwrap();
        assert!(f.fin);
        assert_eq!(f.opcode, 0x1);
        assert_eq!(f.payload, b"hello");
        assert_eq!(f.size, 7);
    }

    #[test]
    fn masked_client_frame_is_unmasked() {
        let mask = [0x01, 0x02, 0x03, 0x04];
        let data = b"hi!";
        let mut raw = vec![0x82u8, 0x80 | data.len() as u8];
        raw.extend_from_slice(&mask);
        for (i, b) in data.iter().enumerate() {
            raw.push(b ^ mask[i % 4]);
        }
        let f = parse_frame(&raw).unwrap();
        assert_eq!(f.opcode, 0x2);
        assert_eq!(f.payload, b"hi!");
    }

    #[test]
    fn partial_frame_needs_more() {
        assert!(parse_frame(&[0x81]).is_none());
        // 64-bit length that overflows `off + len`: must not panic.
        let hostile = [
            0x82, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 2, 3, 4, 5,
        ];
        assert!(parse_frame(&hostile).is_none());
        assert_eq!(declared_len(&hostile), Some(u64::MAX));
        assert!(
            parse_frame(&[0x82, 0x7f, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xf8]).is_none()
        );
        assert!(parse_frame(&[0x81, 0x05, b'h']).is_none());
    }

    #[test]
    fn encode_roundtrips_through_parse() {
        for n in [0usize, 5, 125, 126, 300, 70_000] {
            let data: Vec<u8> = (0..n).map(|i| i as u8).collect();
            for mask in [None, Some([9, 8, 7, 6])] {
                let raw = encode_frame(0x2, &data, mask);
                let f = parse_frame(&raw).unwrap();
                assert!(f.fin);
                assert_eq!(f.opcode, 0x2);
                assert_eq!(f.payload, data);
                assert_eq!(f.size, raw.len());
                assert_eq!(raw[1] & 0x80 != 0, mask.is_some());
            }
        }
    }

    struct VecSink(std::sync::Mutex<Vec<(Direction, Vec<u8>)>>);
    impl Sink for VecSink {
        fn record(&self, dir: Direction, msg: Message) {
            self.0.lock().unwrap().push((dir, msg.payload));
        }
    }

    #[tokio::test]
    async fn injected_frames_reach_both_peers_masked_correctly() {
        let (client_side, mut client_peer) = tokio::io::duplex(64 * 1024);
        let (upstream_side, mut server_peer) = tokio::io::duplex(64 * 1024);
        let sink = std::sync::Arc::new(VecSink(Default::default()));
        let (tx, rx) = mpsc::unbounded_channel();
        let relay_task = tokio::spawn(relay(
            Box::new(client_side),
            BytesMut::new(),
            Box::new(upstream_side),
            BytesMut::new(),
            Session {
                sink: sink.clone(),
                inject: Some(rx),
                interceptor: None,
            },
        ));
        tx.send(Injection {
            direction: Direction::ClientToServer,
            opcode: 0x1,
            payload: b"to-server".to_vec(),
        })
        .unwrap();
        tx.send(Injection {
            direction: Direction::ServerToClient,
            opcode: 0x1,
            payload: b"to-client".to_vec(),
        })
        .unwrap();

        let mut got = vec![0u8; 64];
        let n = server_peer.read(&mut got).await.unwrap();
        assert_ne!(got[1] & 0x80, 0, "client->server frame must be masked");
        assert_eq!(parse_frame(&got[..n]).unwrap().payload, b"to-server");
        let n = client_peer.read(&mut got).await.unwrap();
        assert_eq!(got[1] & 0x80, 0, "server->client frame must not be masked");
        assert_eq!(parse_frame(&got[..n]).unwrap().payload, b"to-client");

        drop(client_peer);
        drop(server_peer);
        let _ = relay_task.await;
        let rec = sink.0.lock().unwrap();
        assert!(rec.contains(&(Direction::ClientToServer, b"to-server".to_vec())));
        assert!(rec.contains(&(Direction::ServerToClient, b"to-client".to_vec())));
    }

    #[tokio::test]
    async fn oversized_frame_closes_relay() {
        let (client_side, mut client_peer) = tokio::io::duplex(64 * 1024);
        let (upstream_side, mut server_peer) = tokio::io::duplex(64 * 1024);
        let sink = std::sync::Arc::new(VecSink(Default::default()));
        let relay_task = tokio::spawn(relay(
            Box::new(client_side),
            BytesMut::new(),
            Box::new(upstream_side),
            BytesMut::new(),
            Session {
                sink,
                inject: None,
                interceptor: None,
            },
        ));
        // A header declaring a 2^63-byte payload: the relay must give up, not buffer.
        client_peer
            .write_all(&[
                0x82, 0xff, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 2, 3, 4,
            ])
            .await
            .unwrap();
        let mut got = [0u8; 16];
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            server_peer.read(&mut got),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            n, 0,
            "upstream side is shut down without receiving the frame"
        );
        drop(client_peer);
        drop(server_peer);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), relay_task)
            .await
            .unwrap();
    }

    /// Uppercases "edit-me", drops "drop-me", forwards the rest.
    struct TestInterceptor;
    impl Interceptor for TestInterceptor {
        fn intercept(
            &self,
            _dir: Direction,
            _op: u8,
            payload: Vec<u8>,
        ) -> BoxFuture<'static, Verdict> {
            Box::pin(async move {
                match payload.as_slice() {
                    b"edit-me" => Verdict::Forward(Some(b"EDITED".to_vec())),
                    b"drop-me" => Verdict::Drop,
                    _ => Verdict::Forward(None),
                }
            })
        }
    }

    #[tokio::test]
    async fn interceptor_edits_drops_and_forwards_fragmented() {
        let (client_side, mut client_peer) = tokio::io::duplex(64 * 1024);
        let (upstream_side, mut server_peer) = tokio::io::duplex(64 * 1024);
        let sink = std::sync::Arc::new(VecSink(Default::default()));
        let relay_task = tokio::spawn(relay(
            Box::new(client_side),
            BytesMut::new(),
            Box::new(upstream_side),
            BytesMut::new(),
            Session {
                sink: sink.clone(),
                inject: None,
                interceptor: Some(std::sync::Arc::new(TestInterceptor)),
            },
        ));
        let m = Some([1, 2, 3, 4]);
        // Client sends: drop-me, edit-me, then "frag" + ping + "mented" in two fragments.
        let mut out = encode_frame(0x1, b"drop-me", m);
        out.extend(encode_frame(0x1, b"edit-me", m));
        let mut first = encode_frame(0x1, b"frag", m);
        first[0] &= 0x7f; // clear FIN
        out.extend(first);
        out.extend(encode_frame(0x9, b"p", m)); // ping in the middle
        let mut cont = encode_frame(0x1, b"mented", m);
        cont[0] = 0x80; // FIN + continuation opcode
        out.extend(cont);
        client_peer.write_all(&out).await.unwrap();

        let mut got = Vec::new();
        let mut tmp = [0u8; 256];
        while got.len() < 41 {
            let n = server_peer.read(&mut tmp).await.unwrap();
            got.extend_from_slice(&tmp[..n]);
        }
        let mut frames = Vec::new();
        let mut rest = &got[..];
        while let Some(f) = parse_frame(rest) {
            rest = &rest[f.size..];
            frames.push((f.opcode, f.fin, f.payload));
        }
        assert_eq!(
            frames[0],
            (0x1, true, b"EDITED".to_vec()),
            "edited message re-encoded"
        );
        assert_eq!(
            frames[1],
            (0x9, true, b"p".to_vec()),
            "ping not held behind the fragmented message"
        );
        assert_eq!(frames[2], (0x1, false, b"frag".to_vec()));
        assert_eq!(frames[3], (0x0, true, b"mented".to_vec()));
        assert_ne!(got[1] & 0x80, 0, "re-encoded client frame is masked");

        drop(client_peer);
        drop(server_peer);
        let _ = relay_task.await;
        let rec = sink.0.lock().unwrap();
        assert_eq!(
            *rec,
            vec![
                (Direction::ClientToServer, b"EDITED".to_vec()),
                (Direction::ClientToServer, b"fragmented".to_vec())
            ]
        );
    }

    #[test]
    fn extended_length_126() {
        let n = 300usize;
        let mut raw = vec![0x82u8, 126];
        raw.extend_from_slice(&(n as u16).to_be_bytes());
        raw.extend(std::iter::repeat_n(0xAB, n));
        let f = parse_frame(&raw).unwrap();
        assert_eq!(f.payload.len(), n);
        assert_eq!(f.size, 4 + n);
    }
}
