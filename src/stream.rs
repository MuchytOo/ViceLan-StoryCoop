//! Dedicated binary TCP media stream for Story Co-op cutscenes and mission
//! dialogue audio.
//!
//! Runs on a separate TCP port (`cfg.effective_stream_port()`, default `7778`)
//! so video frames never stall the 20 Hz gameplay WebSocket on port `7777`.
//!
//! Handshake:
//! * Client -> Server: `b"VLST"` + `version: u8 (1)` + `code_len: u8` + `CODE`
//! * Server -> Client: `b"OK"` or `b"NO"`
//!
//! Frame header (13 bytes little-endian):
//! * `kind: u8` (`KIND_VIDEO=1`, `KIND_AUDIO=2`, `KIND_STATE=3`, `KIND_PING=4`)
//! * `seq: u32`
//! * `ts_ms: u32`
//! * `len: u32` (<= `MAX_STREAM_PACKET`)

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const STREAM_MAGIC: &[u8; 4] = b"VLST";
pub const STREAM_VERSION: u8 = 1;
pub const MAX_STREAM_PACKET: usize = 1 << 20;

pub const KIND_VIDEO: u8 = 1;
pub const KIND_AUDIO: u8 = 2;
pub const KIND_STATE: u8 = 3;
pub const KIND_PING: u8 = 4;

const MAX_AUDIO_QUEUE: usize = 12;

pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// Replaces the port in `join_addr` (`host` or `host:port`) with `stream_port`.
pub fn stream_addr(join_addr: &str, stream_port: u16) -> Option<String> {
    let addr = join_addr.trim();
    if addr.is_empty() || stream_port < 1024 {
        return None;
    }
    let host = if addr.starts_with('[') {
        let end = addr.find(']')?;
        &addr[..=end]
    } else if let Some((h, p)) = addr.rsplit_once(':')
        && p.chars().all(|c| c.is_ascii_digit())
    {
        h
    } else {
        addr
    };
    if host.is_empty() {
        return None;
    }
    Some(format!("{host}:{stream_port}"))
}

struct SinkQueue {
    latest_video: Option<(u32, u32, Vec<u8>)>,
    audio: VecDeque<(u32, u32, Vec<u8>)>,
    state: Option<(u32, u32, u8)>,
    closed: bool,
}

struct ClientSink {
    queue: Mutex<SinkQueue>,
    cv: Condvar,
}

impl ClientSink {
    fn new() -> Arc<ClientSink> {
        Arc::new(ClientSink {
            queue: Mutex::new(SinkQueue {
                latest_video: None,
                audio: VecDeque::new(),
                state: None,
                closed: false,
            }),
            cv: Condvar::new(),
        })
    }

    fn close(&self) {
        if let Ok(mut q) = self.queue.lock() {
            q.closed = true;
            self.cv.notify_all();
        }
    }
}

/// Fan-out hub shared by the host's TCP listener and media capture thread.
pub struct StreamHub {
    clients: Mutex<Vec<Arc<ClientSink>>>,
    viewers: AtomicUsize,
    need_keyframe: AtomicBool,
    last_state: Mutex<u8>,
}

impl Default for StreamHub {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamHub {
    pub fn new() -> StreamHub {
        StreamHub {
            clients: Mutex::new(Vec::new()),
            viewers: AtomicUsize::new(0),
            need_keyframe: AtomicBool::new(true),
            last_state: Mutex::new(0),
        }
    }

    pub fn viewer_count(&self) -> usize {
        self.viewers.load(Ordering::Relaxed)
    }

    /// Consumes the pending keyframe request (set on new viewer or frame drop).
    pub fn take_keyframe_request(&self) -> bool {
        self.need_keyframe.swap(false, Ordering::Relaxed)
    }

    pub fn request_keyframe(&self) {
        self.need_keyframe.store(true, Ordering::Relaxed);
    }

    pub fn broadcast_video(&self, seq: u32, ts_ms: u32, payload: Vec<u8>) {
        if payload.len() > MAX_STREAM_PACKET {
            return;
        }
        let sinks = self.snapshot();
        if sinks.is_empty() {
            return;
        }
        for sink in sinks {
            if let Ok(mut q) = sink.queue.lock() {
                if q.closed {
                    continue;
                }
                if q.latest_video.is_some() {
                    // Single-slot overwrite keeps latency minimal on slow links.
                    self.need_keyframe.store(true, Ordering::Relaxed);
                }
                q.latest_video = Some((seq, ts_ms, payload.clone()));
                sink.cv.notify_one();
            }
        }
    }

    pub fn broadcast_audio(&self, seq: u32, ts_ms: u32, payload: Vec<u8>) {
        if payload.len() > MAX_STREAM_PACKET {
            return;
        }
        let sinks = self.snapshot();
        for sink in sinks {
            if let Ok(mut q) = sink.queue.lock() {
                if q.closed {
                    continue;
                }
                if q.audio.len() >= MAX_AUDIO_QUEUE {
                    q.audio.pop_front();
                }
                q.audio.push_back((seq, ts_ms, payload.clone()));
                sink.cv.notify_one();
            }
        }
    }

    pub fn broadcast_state(&self, mode: u8) {
        if let Ok(mut last) = self.last_state.lock() {
            *last = mode;
        }
        let sinks = self.snapshot();
        for sink in sinks {
            if let Ok(mut q) = sink.queue.lock() {
                if q.closed {
                    continue;
                }
                q.state = Some((0, 0, mode));
                sink.cv.notify_one();
            }
        }
    }

    pub fn close_all(&self) {
        if let Ok(mut list) = self.clients.lock() {
            for sink in list.drain(..) {
                sink.close();
            }
        }
        self.viewers.store(0, Ordering::Relaxed);
    }

    fn add_client(&self, sink: Arc<ClientSink>) {
        let initial_state = self.last_state.lock().map(|s| *s).unwrap_or(0);
        if let Ok(mut q) = sink.queue.lock() {
            q.state = Some((0, 0, initial_state));
        }
        if let Ok(mut list) = self.clients.lock() {
            list.push(sink);
            self.viewers.store(list.len(), Ordering::Relaxed);
        }
        self.need_keyframe.store(true, Ordering::Relaxed);
    }

    fn remove_client(&self, target: &Arc<ClientSink>) {
        target.close();
        if let Ok(mut list) = self.clients.lock() {
            list.retain(|s| !Arc::ptr_eq(s, target));
            self.viewers.store(list.len(), Ordering::Relaxed);
        }
    }

    fn snapshot(&self) -> Vec<Arc<ClientSink>> {
        self.clients.lock().map(|list| list.clone()).unwrap_or_default()
    }
}

fn write_packet(stream: &mut TcpStream, kind: u8, seq: u32, ts_ms: u32, payload: &[u8]) -> std::io::Result<()> {
    let mut header = [0u8; 13];
    header[0] = kind;
    header[1..5].copy_from_slice(&seq.to_le_bytes());
    header[5..9].copy_from_slice(&ts_ms.to_le_bytes());
    header[9..13].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    stream.write_all(&header)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    Ok(())
}

fn read_packet(stream: &mut TcpStream) -> Result<(u8, u32, u32, Vec<u8>), String> {
    let mut header = [0u8; 13];
    stream.read_exact(&mut header).map_err(|e| format!("stream read: {e}"))?;
    let kind = header[0];
    let seq = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
    let ts_ms = u32::from_le_bytes([header[5], header[6], header[7], header[8]]);
    let len = u32::from_le_bytes([header[9], header[10], header[11], header[12]]) as usize;
    if len > MAX_STREAM_PACKET {
        return Err(format!("stream packet too large: {len}"));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload).map_err(|e| format!("stream payload read: {e}"))?;
    }
    Ok((kind, seq, ts_ms, payload))
}

fn handle_client(mut stream: TcpStream, expected_code: &Arc<Mutex<String>>, hub: &Arc<StreamHub>, stop: &Arc<AtomicBool>, log: &Log) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let mut head = [0u8; 6];
    if stream.read_exact(&mut head).is_err() {
        return;
    }
    if &head[0..4] != STREAM_MAGIC || head[4] != STREAM_VERSION {
        let _ = stream.write_all(b"NO");
        return;
    }
    let code_len = usize::from(head[5]);
    if code_len == 0 || code_len > 16 {
        let _ = stream.write_all(b"NO");
        return;
    }
    let mut code_buf = vec![0u8; code_len];
    if stream.read_exact(&mut code_buf).is_err() {
        return;
    }
    let got_code = String::from_utf8_lossy(&code_buf).trim().to_ascii_uppercase();
    let want_code = expected_code.lock().map(|c| c.trim().to_ascii_uppercase()).unwrap_or_default();
    if want_code.is_empty() || got_code != want_code {
        let _ = stream.write_all(b"NO");
        (log)("stream: rejected viewer with wrong lobby code");
        return;
    }
    if stream.write_all(b"OK").is_err() || stream.flush().is_err() {
        return;
    }

    let sink = ClientSink::new();
    hub.add_client(Arc::clone(&sink));
    let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    (log)(&format!("stream: viewer connected ({peer}), {} total", hub.viewer_count()));

    let mut last_tx = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let (state, audio, video) = {
            let Ok(mut q) = sink.queue.lock() else { break };
            if q.state.is_none() && q.audio.is_empty() && q.latest_video.is_none() && !q.closed {
                let res = sink.cv.wait_timeout(q, Duration::from_millis(250));
                q = match res {
                    Ok((guard, _)) => guard,
                    Err(_) => break,
                };
            }
            if q.closed {
                break;
            }
            let state = q.state.take();
            let audio: Vec<(u32, u32, Vec<u8>)> = q.audio.drain(..).collect();
            let video = q.latest_video.take();
            (state, audio, video)
        };

        let mut sent = false;
        if let Some((seq, ts, mode)) = state {
            if write_packet(&mut stream, KIND_STATE, seq, ts, &[mode]).is_err() {
                break;
            }
            sent = true;
        }
        let mut failed = false;
        for (seq, ts, pkt) in audio {
            if write_packet(&mut stream, KIND_AUDIO, seq, ts, &pkt).is_err() {
                failed = true;
                break;
            }
            sent = true;
        }
        if failed {
            break;
        }
        if let Some((seq, ts, pkt)) = video {
            if write_packet(&mut stream, KIND_VIDEO, seq, ts, &pkt).is_err() {
                break;
            }
            sent = true;
        }
        if sent {
            last_tx = std::time::Instant::now();
        } else if last_tx.elapsed() >= Duration::from_millis(500) {
            if write_packet(&mut stream, KIND_PING, 0, 0, &[]).is_err() {
                break;
            }
            last_tx = std::time::Instant::now();
        }
    }

    hub.remove_client(&sink);
    (log)(&format!("stream: viewer disconnected ({peer}), {} left", hub.viewer_count()));
}

/// Runs the host's binary stream TCP listener on `0.0.0.0:port` until `stop` is set.
pub fn serve_stream(
    port: u16,
    code: Arc<Mutex<String>>,
    hub: Arc<StreamHub>,
    stop: Arc<AtomicBool>,
    log: Log,
) -> Result<(), String> {
    let listener = TcpListener::bind(("0.0.0.0", port))
        .map_err(|e| format!("cannot listen for stream on port {port}: {e}"))?;
    serve_listener(listener, code, hub, stop, log)
}

fn serve_listener(
    listener: TcpListener,
    code: Arc<Mutex<String>>,
    hub: Arc<StreamHub>,
    stop: Arc<AtomicBool>,
    log: Log,
) -> Result<(), String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let bound = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    (log)(&format!("stream: listening on 0.0.0.0:{bound}"));

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let code = Arc::clone(&code);
                let hub = Arc::clone(&hub);
                let stop = Arc::clone(&stop);
                let log = Arc::clone(&log);
                let _ = std::thread::Builder::new()
                    .name("vicelan-stream-client".into())
                    .spawn(move || handle_client(stream, &code, &hub, &stop, &log));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    hub.close_all();
    (log)("stream: stopped");
    Ok(())
}

/// Connects to a host's binary stream server and delivers packets until `stop`
/// is set or the connection closes.
pub fn connect_and_receive(
    addr: &str,
    code: &str,
    stop: impl Fn() -> bool,
    mut on_video: impl FnMut(u32, u32, &[u8]),
    mut on_audio: impl FnMut(u32, u32, &[u8]),
    mut on_state: impl FnMut(u8),
) -> Result<(), String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| format!("stream connect {addr}: {e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let clean_code = code.trim().to_ascii_uppercase();
    if clean_code.is_empty() || clean_code.len() > 16 {
        return Err("invalid lobby code for stream".into());
    }
    let mut req = Vec::with_capacity(6 + clean_code.len());
    req.extend_from_slice(STREAM_MAGIC);
    req.push(STREAM_VERSION);
    req.push(clean_code.len() as u8);
    req.extend_from_slice(clean_code.as_bytes());
    stream.write_all(&req).and_then(|()| stream.flush()).map_err(|e| format!("stream handshake write: {e}"))?;

    let mut reply = [0u8; 2];
    stream.read_exact(&mut reply).map_err(|e| format!("stream handshake reply: {e}"))?;
    if &reply != b"OK" {
        return Err("stream handshake rejected by host".into());
    }

    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    while !stop() {
        match read_packet(&mut stream) {
            Ok((kind, seq, ts_ms, payload)) => match kind {
                KIND_VIDEO => on_video(seq, ts_ms, &payload),
                KIND_AUDIO => on_audio(seq, ts_ms, &payload),
                KIND_STATE if !payload.is_empty() => on_state(payload[0]),
                KIND_PING => {}
                _ => {}
            },
            Err(why) => {
                if why.contains("TimedOut")
                    || why.contains("WouldBlock")
                    || why.contains("timed out")
                    || why.contains("os error 10060")
                    || why.contains("os error 11")
                    || why.contains("os error 997")
                {
                    continue;
                }
                return Err(why);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_addr_replaces_port_cleanly() {
        assert_eq!(stream_addr("192.168.1.20:7777", 7778).as_deref(), Some("192.168.1.20:7778"));
        assert_eq!(stream_addr("192.168.1.20", 7778).as_deref(), Some("192.168.1.20:7778"));
        assert_eq!(stream_addr("host.local:9000", 9001).as_deref(), Some("host.local:9001"));
        assert_eq!(stream_addr("", 7778), None);
        assert_eq!(stream_addr("127.0.0.1:7777", 80), None);
    }

    #[test]
    fn server_and_client_exchange_video_audio_and_reject_wrong_code() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let addr = format!("127.0.0.1:{port}");
        let code = Arc::new(Mutex::new("ABC234".to_string()));
        let hub = Arc::new(StreamHub::new());
        let stop = Arc::new(AtomicBool::new(false));
        let log: Log = Arc::new(|_| {});

        let (c2, h2, s2, l2) = (Arc::clone(&code), Arc::clone(&hub), Arc::clone(&stop), Arc::clone(&log));
        let server = std::thread::spawn(move || serve_listener(listener, c2, h2, s2, l2));

        // Wrong code is rejected.
        let err = connect_and_receive(&addr, "ZZZZZZ", || false, |_, _, _| {}, |_, _, _| {}, |_| {});
        assert!(err.is_err());

        // Right code receives state, video, and audio.
        let got_video = Arc::new(Mutex::new(Vec::new()));
        let got_audio = Arc::new(Mutex::new(Vec::new()));
        let got_state = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));

        let (gv, ga, gs, d2) = (Arc::clone(&got_video), Arc::clone(&got_audio), Arc::clone(&got_state), Arc::clone(&done));
        let addr2 = addr.clone();
        let client = std::thread::spawn(move || {
            connect_and_receive(
                &addr2,
                "abc234",
                || d2.load(Ordering::Relaxed),
                |seq, _ts, bytes| gv.lock().unwrap().push((seq, bytes.to_vec())),
                |seq, _ts, bytes| ga.lock().unwrap().push((seq, bytes.to_vec())),
                |mode| gs.lock().unwrap().push(mode),
            )
        });

        let wait_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while hub.viewer_count() == 0 && std::time::Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(hub.viewer_count(), 1);
        assert!(hub.take_keyframe_request());

        hub.broadcast_state(1);
        hub.broadcast_video(7, 100, b"VIDEO_FRAME".to_vec());
        hub.broadcast_audio(9, 120, b"AUDIO_CHUNK".to_vec());

        let rx_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < rx_deadline {
            let ok = !got_video.lock().unwrap().is_empty()
                && !got_audio.lock().unwrap().is_empty()
                && got_state.lock().unwrap().contains(&1);
            if ok {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(got_video.lock().unwrap()[0], (7, b"VIDEO_FRAME".to_vec()));
        assert_eq!(got_audio.lock().unwrap()[0], (9, b"AUDIO_CHUNK".to_vec()));
        assert!(got_state.lock().unwrap().contains(&1));

        done.store(true, Ordering::Relaxed);
        client.join().unwrap().unwrap();

        let drop_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while hub.viewer_count() > 0 && std::time::Instant::now() < drop_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(hub.viewer_count(), 0);

        stop.store(true, Ordering::Relaxed);
        server.join().unwrap().unwrap();
    }
}
