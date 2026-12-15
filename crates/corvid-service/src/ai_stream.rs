//! Streaming chat: Server-Sent Events from OpenAI-compatible (`data:` chunks ending
//! with `[DONE]`) and Anthropic (typed event stream) endpoints, read incrementally over
//! Corvid's own HTTP stack (chunked, Content-Length or close-delimited bodies).

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;

use crate::ai::{self, AiConfig, AiMessage, Usage};
use crate::{Error, Result, Service};

/// One message of a streamed reply.
#[derive(Debug, Clone, PartialEq)]
pub enum AiStreamEvent {
    /// Next piece of the assistant's text.
    Delta(String),
    /// The reply is complete.
    Done { text: String, usage: Usage },
    /// The stream failed; nothing follows.
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
}

/// Incremental SSE parser: feed bytes as they arrive, get complete events back.
#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    event: String,
    data: String,
    has_data: bool,
}

impl SseParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = &line[..line.len() - 1];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            self.line(&String::from_utf8_lossy(line), &mut out);
        }
        out
    }

    /// End of input: dispatch what is pending.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            let rest = rest.strip_suffix(b"\r").unwrap_or(&rest).to_vec();
            self.line(&String::from_utf8_lossy(&rest), &mut out);
        }
        self.line("", &mut out);
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            if self.has_data {
                out.push(SseEvent {
                    event: std::mem::take(&mut self.event),
                    data: std::mem::take(&mut self.data),
                });
            }
            self.event.clear();
            self.has_data = false;
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = value.to_string(),
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            _ => {}
        }
    }
}

#[derive(Debug, Default, PartialEq)]
enum ChunkState {
    #[default]
    Size,
    Data(usize),
    DataEnd,
    Trailer,
    Done,
}

/// Incremental `Transfer-Encoding: chunked` decoder.
#[derive(Debug, Default)]
pub struct ChunkedDecoder {
    buf: Vec<u8>,
    state: ChunkState,
}

impl ChunkedDecoder {
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            match self.state {
                ChunkState::Size => {
                    let Some(nl) = self.buf.iter().position(|&b| b == b'\n') else {
                        break;
                    };
                    let line: Vec<u8> = self.buf.drain(..=nl).collect();
                    let text = String::from_utf8_lossy(&line);
                    let size_str = text.trim().split(';').next().unwrap_or("").trim();
                    if size_str.is_empty() {
                        continue; // tolerate stray blank lines
                    }
                    let size = usize::from_str_radix(size_str, 16)
                        .map_err(|_| Error::Upstream(format!("bad chunk size {size_str:?}")))?;
                    self.state = if size == 0 {
                        ChunkState::Trailer
                    } else {
                        ChunkState::Data(size)
                    };
                }
                ChunkState::Data(left) => {
                    if self.buf.is_empty() {
                        break;
                    }
                    let n = left.min(self.buf.len());
                    out.extend(self.buf.drain(..n));
                    self.state = if n == left {
                        ChunkState::DataEnd
                    } else {
                        ChunkState::Data(left - n)
                    };
                }
                ChunkState::DataEnd => {
                    if self.buf.starts_with(b"\r\n") {
                        self.buf.drain(..2);
                    } else if self.buf.starts_with(b"\n") {
                        self.buf.drain(..1);
                    } else if self.buf.is_empty() || self.buf == b"\r" {
                        break;
                    }
                    self.state = ChunkState::Size;
                }
                ChunkState::Trailer => {
                    let Some(nl) = self.buf.iter().position(|&b| b == b'\n') else {
                        break;
                    };
                    let line: Vec<u8> = self.buf.drain(..=nl).collect();
                    if line.iter().all(|b| b.is_ascii_whitespace()) {
                        self.state = ChunkState::Done;
                    }
                }
                ChunkState::Done => break,
            }
        }
        Ok(out)
    }

    pub fn is_done(&self) -> bool {
        self.state == ChunkState::Done
    }
}

/// Turns provider events into text deltas and usage.
#[derive(Debug, Default)]
pub struct StreamState {
    pub anthropic: bool,
    pub text: String,
    pub usage: Usage,
    pub done: bool,
    pub error: Option<String>,
}

impl StreamState {
    pub fn new(anthropic: bool) -> Self {
        StreamState {
            anthropic,
            ..Default::default()
        }
    }

    /// Handle one SSE event; returns the text delta it carries, if any.
    pub fn on_event(&mut self, ev: &SseEvent) -> Option<String> {
        let data = ev.data.trim();
        if data == "[DONE]" {
            self.done = true;
            return None;
        }
        let v: Value = serde_json::from_str(data).ok()?;
        if let Some(msg) = v.pointer("/error/message").and_then(Value::as_str) {
            self.error = Some(msg.to_string());
            return None;
        }
        let delta = if self.anthropic {
            let kind = v
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or(ev.event.as_str());
            match kind {
                "message_start" => {
                    let u = Usage::parse(v.get("message").unwrap_or(&Value::Null));
                    self.usage.prompt_tokens = u.prompt_tokens;
                    self.usage.completion_tokens =
                        self.usage.completion_tokens.max(u.completion_tokens);
                    None
                }
                "content_block_delta" => v
                    .pointer("/delta/text")
                    .and_then(Value::as_str)
                    .filter(|_| {
                        v.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
                    })
                    .map(str::to_string),
                "message_delta" => {
                    if let Some(n) = v.pointer("/usage/output_tokens").and_then(Value::as_i64) {
                        self.usage.completion_tokens = n;
                    }
                    if let Some(n) = v.pointer("/usage/input_tokens").and_then(Value::as_i64) {
                        self.usage.prompt_tokens = self.usage.prompt_tokens.max(n);
                    }
                    None
                }
                "message_stop" => {
                    self.done = true;
                    None
                }
                _ => None,
            }
        } else {
            let u = Usage::parse(&v);
            if !u.is_empty() {
                self.usage = u;
            }
            v.pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let delta = delta.filter(|d| !d.is_empty())?;
        self.text.push_str(&delta);
        Some(delta)
    }
}

/// Response head read off a raw connection.
struct Head {
    status: u16,
    headers: Vec<(String, String)>,
}

impl Head {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

async fn read_head<R: AsyncRead + Unpin>(io: &mut R, buf: &mut Vec<u8>) -> Result<Head> {
    let mut tmp = [0u8; 8192];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let text = String::from_utf8_lossy(&buf[..end]).into_owned();
            buf.drain(..end + 4);
            let mut lines = text.split("\r\n");
            let status = lines
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| Error::Upstream("bad status line from AI endpoint".into()))?;
            let headers = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                .collect();
            return Ok(Head { status, headers });
        }
        if buf.len() > 256 * 1024 {
            return Err(Error::Upstream("response head too large".into()));
        }
        let n = io
            .read(&mut tmp)
            .await
            .map_err(|e| Error::Upstream(format!("reading AI response: {e}")))?;
        if n == 0 {
            return Err(Error::Upstream("AI endpoint closed the connection".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

/// Body framing of a response.
enum Body {
    Chunked(ChunkedDecoder),
    Length(usize),
    Close,
}

/// Read the body incrementally, calling `on_bytes` with decoded bytes. Stops early when it returns false.
async fn read_body<R: AsyncRead + Unpin>(
    io: &mut R,
    head: &Head,
    mut pending: Vec<u8>,
    mut on_bytes: impl FnMut(&[u8]) -> bool,
) -> Result<()> {
    let mut body = if head
        .header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        Body::Chunked(ChunkedDecoder::default())
    } else if let Some(n) = head.header("content-length").and_then(|v| v.parse().ok()) {
        Body::Length(n)
    } else {
        Body::Close
    };
    let mut tmp = vec![0u8; 16 * 1024];
    loop {
        if !pending.is_empty() {
            let chunk = std::mem::take(&mut pending);
            let (bytes, finished) = match &mut body {
                Body::Chunked(d) => {
                    let out = d.push(&chunk)?;
                    (out, d.is_done())
                }
                Body::Length(left) => {
                    let n = (*left).min(chunk.len());
                    *left -= n;
                    (chunk[..n].to_vec(), *left == 0)
                }
                Body::Close => (chunk, false),
            };
            if !bytes.is_empty() && !on_bytes(&bytes) {
                return Ok(());
            }
            if finished {
                return Ok(());
            }
        }
        if let Body::Length(0) = body {
            return Ok(());
        }
        let n = io
            .read(&mut tmp)
            .await
            .map_err(|e| Error::Upstream(format!("reading AI stream: {e}")))?;
        if n == 0 {
            return match body {
                Body::Chunked(d) if !d.is_done() => {
                    Err(Error::Upstream("AI stream ended mid-chunk".into()))
                }
                Body::Length(left) if left > 0 => {
                    Err(Error::Upstream("AI stream ended early".into()))
                }
                _ => Ok(()),
            };
        }
        pending.extend_from_slice(&tmp[..n]);
    }
}

/// The streaming request body for the configured provider.
pub(crate) fn stream_request(
    cfg: &AiConfig,
    msgs: &[AiMessage],
) -> (String, Value, Vec<(String, String)>) {
    if cfg.is_anthropic() {
        let (path, mut body, headers) = ai::anthropic_request(cfg, msgs);
        body["stream"] = json!(true);
        (path, body, headers)
    } else {
        let (path, mut body, headers) = ai::openai_request(cfg, msgs);
        body["stream"] = json!(true);
        body["stream_options"] = json!({ "include_usage": true });
        (path, body, headers)
    }
}

/// Run one streamed call, sending deltas to `tx`. Retries (429 / 5xx / connection errors)
/// happen only before the first byte of the body.
pub(crate) async fn run_stream(
    cfg: &AiConfig,
    route: Option<&corvid_proxy::ProxyRoute>,
    msgs: &[AiMessage],
    tx: &mpsc::UnboundedSender<AiStreamEvent>,
    partial: &mut Usage,
) -> Result<(String, Usage)> {
    let (path, body, headers) = stream_request(cfg, msgs);
    let bytes = serde_json::to_vec(&body).unwrap_or_default();
    let mut attempt = 0u32;
    let (mut io, head, rest) = loop {
        let r = async {
            let (mut io, _) = ai::open_request(
                "POST",
                &cfg.base_url,
                &path,
                &headers,
                Some(&bytes),
                "text/event-stream",
                route,
            )
            .await?;
            let mut buf = Vec::new();
            let head = read_head(&mut io, &mut buf).await?;
            Ok::<_, Error>((io, head, buf))
        }
        .await;
        let retry_after = match r {
            Ok((io, head, buf)) if (200..300).contains(&head.status) => break (io, head, buf),
            Ok((mut io, head, buf)) => {
                let mut err_body = Vec::new();
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    read_body(&mut io, &head, buf, |b| {
                        err_body.extend_from_slice(b);
                        err_body.len() < 64 * 1024
                    }),
                )
                .await;
                let retryable = head.status == 429 || head.status >= 500;
                if !retryable || attempt >= cfg.max_retries {
                    let msg = serde_json::from_slice::<Value>(&err_body)
                        .ok()
                        .and_then(|v| {
                            v.pointer("/error/message")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| {
                            String::from_utf8_lossy(&err_body)
                                .chars()
                                .take(500)
                                .collect()
                        });
                    return Err(Error::Upstream(format!(
                        "AI endpoint returned HTTP {}: {msg}",
                        head.status
                    )));
                }
                head.header("retry-after").map(str::to_string)
            }
            Err(e @ Error::Upstream(_)) if attempt < cfg.max_retries => {
                tracing::debug!("AI stream failed, retrying: {e}");
                None
            }
            Err(e) => return Err(e),
        };
        tokio::time::sleep(ai::retry_delay(attempt, retry_after.as_deref())).await;
        attempt += 1;
    };

    // A server that ignored `stream: true` answers with plain JSON.
    let is_json = head
        .header("content-type")
        .is_some_and(|c| c.contains("json"));
    if is_json {
        let mut all = Vec::new();
        read_body(&mut io, &head, rest, |b| {
            all.extend_from_slice(b);
            true
        })
        .await?;
        let v: Value = serde_json::from_slice(&all)
            .map_err(|e| Error::Upstream(format!("AI returned invalid JSON: {e}")))?;
        *partial = Usage::parse(&v);
        let text = ai::extract_reply(cfg, &v)?;
        let _ = tx.send(AiStreamEvent::Delta(text.clone()));
        return Ok((text, *partial));
    }

    let mut parser = SseParser::default();
    let mut state = StreamState::new(cfg.is_anthropic());
    let mut closed = false;
    read_body(&mut io, &head, rest, |b| {
        for ev in parser.push(b) {
            if let Some(d) = state.on_event(&ev) {
                if tx.send(AiStreamEvent::Delta(d)).is_err() {
                    closed = true;
                }
            }
        }
        *partial = state.usage;
        !(state.done || state.error.is_some() || closed)
    })
    .await?;
    for ev in parser.finish() {
        if let Some(d) = state.on_event(&ev) {
            let _ = tx.send(AiStreamEvent::Delta(d));
        }
    }
    *partial = state.usage;
    if let Some(e) = state.error {
        return Err(Error::Upstream(format!("AI error: {e}")));
    }
    if closed {
        return Err(Error::Invalid("stream cancelled".into()));
    }
    Ok((state.text, state.usage))
}

impl Service {
    /// Stream a chat reply. The receiver yields [`AiStreamEvent::Delta`]s and ends with
    /// `Done` or `Error`. Dropping the receiver cancels the request.
    pub async fn ai_chat_stream(
        &self,
        messages: Vec<AiMessage>,
    ) -> Result<mpsc::UnboundedReceiver<AiStreamEvent>> {
        let cfg = self.ai_config().await?;
        Self::ai_ready(&cfg)?;
        let msgs = ai::prepare_messages(&cfg, messages);
        let route = self.ai_route(&cfg);
        // Usage goes to the project open when the stream started.
        let project = self.workspace.current().await;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            // Filled as usage arrives, so a stop, error or timeout still records it.
            let mut partial = Usage::default();
            let fut = run_stream(&cfg, route.as_deref(), &msgs, &tx, &mut partial);
            let r = tokio::time::timeout(std::time::Duration::from_secs(600), fut)
                .await
                .unwrap_or_else(|_| Err(Error::Upstream("AI stream timed out".into())));
            let usage = match &r {
                Ok((_, usage)) => *usage,
                Err(_) => partial,
            };
            ai::record_usage_in(project.as_deref(), &cfg, usage).await;
            match r {
                Ok((text, usage)) => {
                    let _ = tx.send(AiStreamEvent::Done { text, usage });
                }
                Err(e) => {
                    let _ = tx.send(AiStreamEvent::Error(e.to_string()));
                }
            }
        });
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn feed_split(input: &[u8], step: usize) -> Vec<SseEvent> {
        let mut p = SseParser::default();
        let mut out = Vec::new();
        for c in input.chunks(step) {
            out.extend(p.push(c));
        }
        out.extend(p.finish());
        out
    }

    const OPENAI: &str = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n\
: keep-alive\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"lo é\"}}]}\r\n\r\n\
data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":2}}\n\n\
data: [DONE]\n\n";

    const ANTHROPIC: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: ping\ndata: {\"type\": \"ping\"}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" there\"}}\n\n\
event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":15}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

    #[test]
    fn sse_parser_any_chunk_boundary() {
        for step in [1, 2, 3, 7, 64, 4096] {
            let evs = feed_split(OPENAI.as_bytes(), step);
            assert_eq!(evs.len(), 5, "step {step}");
            assert_eq!(evs[4].data, "[DONE]");
            let mut st = StreamState::new(false);
            let deltas: Vec<String> = evs.iter().filter_map(|e| st.on_event(e)).collect();
            assert_eq!(deltas, vec!["Hel", "lo é"]);
            assert!(st.done);
            assert_eq!(
                st.usage,
                Usage {
                    prompt_tokens: 11,
                    completion_tokens: 2
                }
            );

            let evs = feed_split(ANTHROPIC.as_bytes(), step);
            assert_eq!(evs[0].event, "message_start");
            let mut st = StreamState::new(true);
            let deltas: Vec<String> = evs.iter().filter_map(|e| st.on_event(e)).collect();
            assert_eq!(deltas, vec!["Hi", " there"]);
            assert_eq!(st.text, "Hi there");
            assert!(st.done);
            assert_eq!(
                st.usage,
                Usage {
                    prompt_tokens: 25,
                    completion_tokens: 15
                }
            );
        }
    }

    #[test]
    fn sse_multiline_data_and_errors() {
        let evs = feed_split(b"data: a\ndata: b\n\nevent: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"overloaded\"}}", 5);
        assert_eq!(evs[0].data, "a\nb");
        let mut st = StreamState::new(true);
        st.on_event(&evs[1]);
        assert_eq!(st.error.as_deref(), Some("overloaded"));
    }

    #[test]
    fn chunked_decoder_any_boundary() {
        let wire = b"4\r\nWiki\r\n6;ext=1\r\npedia \r\nE\r\nin \r\n\r\nchunks.\r\n0\r\nX-Trailer: y\r\n\r\n";
        for step in 1..wire.len() {
            let mut d = ChunkedDecoder::default();
            let mut out = Vec::new();
            for c in wire.chunks(step) {
                out.extend(d.push(c).unwrap());
            }
            assert_eq!(
                String::from_utf8(out).unwrap(),
                "Wikipedia in \r\n\r\nchunks.",
                "step {step}"
            );
            assert!(d.is_done());
        }
        assert!(ChunkedDecoder::default().push(b"zz\r\n").is_err());
    }

    /// Serve one SSE response, chunked, in small pieces.
    async fn sse_server(body: &'static str, chunked: bool) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 65536];
            let mut got = Vec::new();
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&got[..i]).to_ascii_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if got.len() >= i + 4 + len {
                        assert!(String::from_utf8_lossy(&got[i + 4..]).contains("\"stream\":true"));
                        break;
                    }
                }
            }
            let te = if chunked {
                "Transfer-Encoding: chunked\r\n"
            } else {
                ""
            };
            sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{te}Connection: close\r\n\r\n").as_bytes()).await.unwrap();
            for piece in body.as_bytes().chunks(9) {
                if chunked {
                    sock.write_all(format!("{:x}\r\n", piece.len()).as_bytes())
                        .await
                        .unwrap();
                    sock.write_all(piece).await.unwrap();
                    sock.write_all(b"\r\n").await.unwrap();
                } else {
                    sock.write_all(piece).await.unwrap();
                }
                sock.flush().await.unwrap();
            }
            if chunked {
                sock.write_all(b"0\r\n\r\n").await.unwrap();
            }
            let _ = sock.shutdown().await;
        });
        port
    }

    #[tokio::test]
    async fn streams_over_the_wire() {
        for (provider, body, chunked, want) in [
            ("openai", OPENAI, true, "Hello é"),
            ("anthropic", ANTHROPIC, true, "Hi there"),
            ("ollama", OPENAI, false, "Hello é"),
        ] {
            let port = sse_server(body, chunked).await;
            let cfg = AiConfig {
                enabled: true,
                provider: provider.into(),
                base_url: format!("http://127.0.0.1:{port}"),
                ..Default::default()
            };
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut partial = Usage::default();
            let (text, usage) = run_stream(&cfg, None, &[AiMessage::user("hi")], &tx, &mut partial)
                .await
                .unwrap();
            drop(tx);
            assert_eq!(text, want, "{provider}");
            assert!(!usage.is_empty());
            assert_eq!(partial, usage, "{provider}");
            let mut streamed = String::new();
            while let Some(AiStreamEvent::Delta(d)) = rx.recv().await {
                streamed.push_str(&d);
            }
            assert_eq!(streamed, want);
        }
    }
}
