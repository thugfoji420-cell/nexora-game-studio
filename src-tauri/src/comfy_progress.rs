//! Live ComfyUI queue progress for video jobs.
//!
//! ComfyUI 0.33 exposes no progress percent over REST — `GET /prompt`
//! reports only `exec_info.queue_remaining` and `/api/jobs` carries no
//! `value`/`max` — so the provider's WebSocket event stream on `/ws` is the
//! only source of a real percent. Three documented message types carry the
//! work signal (docs.comfy.org "ComfyUI Server Messages"): `executing`
//! (per-node lifecycle, `node: null` marks completion), `progress`
//! (per-node `value`/`max` from the ProgressBar hook) and `execution_cached`
//! (nodes the execution cache skipped).
//!
//! [`QueueProgress`] folds those messages into a generation percent by
//! counting graph nodes — cached nodes count as finished work, the running
//! node contributes its `value`/`max` fraction — and [`spawn_stream`]
//! publishes it through a [`ProgressSink`] the video worker drains into the
//! `jobs.progress` column that the Jobs panel polls. The sink is monotonic,
//! so late or duplicated queue events can never move the bar backwards, and
//! streaming never touches the job event trail: the durable milestone
//! writes in `jobs.rs` stay authoritative.

use serde_json::Value;
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};
use tungstenite::Message;

/// Job-space band of the streamed generation phase. The video job's durable
/// milestones start at 5 ("provider request started") and continue at 60
/// ("provider response received"), so queue progress maps into `5..=55` and
/// can never swallow a milestone's `job_events` row.
const BAND_START: u32 = 5;
const BAND_END: u32 = 55;

/// Socket read timeout. A quiet ComfyUI phase (model load, text encode)
/// simply times out and the reader loops again; [`TimeoutStream`] turns the
/// timeout into the one IO error `tungstenite` documents as retryable
/// mid-frame.
const READ_TIMEOUT: Duration = Duration::from_millis(500);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Shared handle between the WebSocket reader thread, the video worker and
/// the jobs runner loop. Monotonic: late, duplicated or out-of-order queue
/// events can never move the bar backwards.
#[derive(Clone, Debug, Default)]
pub struct ProgressSink(Arc<AtomicU32>);

impl ProgressSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publish a generation-phase percent (0..=100) from the ComfyUI queue.
    /// Mapped into the job band and held monotonic.
    pub fn set_generation(&self, generation_percent: u32) {
        let job = BAND_START
            + (generation_percent.min(100) as u64 * (BAND_END - BAND_START) as u64 / 100) as u32;
        self.0.fetch_max(job, Ordering::Relaxed);
    }

    /// Highest job-space percent published so far (0 before the first
    /// event).
    pub fn get(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Outcome of feeding one WebSocket frame to [`QueueProgress`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    /// Progress for this prompt: its current generation percent (0..=100).
    Percent(u32),
    /// Terminal event for this prompt — generation is over, successfully or
    /// not; the reader may stop.
    Finished,
    /// Not a progress message for this prompt.
    Ignored,
}

/// Folds ComfyUI WebSocket events for one prompt into a generation percent.
/// Node counting is generic — `executing` marks each node as it starts,
/// `execution_cached` accounts for cache-skipped nodes, `progress` refines
/// the running node's fraction — so no stock-graph knowledge leaks in here.
#[derive(Debug)]
pub struct QueueProgress {
    prompt_id: String,
    total_nodes: u32,
    completed: HashSet<String>,
    active: Option<(String, f32)>,
}

impl QueueProgress {
    pub fn new(prompt_id: impl Into<String>, total_nodes: u32) -> Self {
        Self {
            prompt_id: prompt_id.into(),
            total_nodes,
            completed: HashSet::new(),
            active: None,
        }
    }

    /// Feed one WebSocket text frame.
    pub fn observe_json(&mut self, text: &str) -> Observation {
        match serde_json::from_str::<Value>(text) {
            Ok(message) => self.observe(&message),
            Err(_) => Observation::Ignored,
        }
    }

    pub fn observe(&mut self, message: &Value) -> Observation {
        let Some(kind) = message.get("type").and_then(Value::as_str) else {
            return Observation::Ignored;
        };
        let Some(data) = message.get("data") else {
            return Observation::Ignored;
        };
        if data.get("prompt_id").and_then(Value::as_str) != Some(self.prompt_id.as_str()) {
            return Observation::Ignored;
        }
        match kind {
            "progress" => {
                let Some(node) = data.get("node").and_then(Value::as_str) else {
                    return Observation::Ignored;
                };
                let (Some(value), Some(max)) = (
                    data.get("value").and_then(Value::as_f64),
                    data.get("max").and_then(Value::as_f64),
                ) else {
                    return Observation::Ignored;
                };
                let fraction = if max > 0.0 {
                    (value / max) as f32
                } else {
                    0.0_f32
                };
                self.touch_node(node, fraction.clamp(0.0, 1.0));
                Observation::Percent(self.percent())
            }
            "executing" => match data.get("node") {
                Some(Value::String(node)) => {
                    self.touch_node(node, 0.0);
                    Observation::Percent(self.percent())
                }
                // `node: null` marks execution completion for the prompt.
                Some(Value::Null) => Observation::Percent(100),
                _ => Observation::Ignored,
            },
            "execution_cached" => {
                if let Some(nodes) = data.get("nodes").and_then(Value::as_array) {
                    for node in nodes.iter().filter_map(Value::as_str) {
                        self.completed.insert(node.to_owned());
                    }
                }
                Observation::Percent(self.percent())
            }
            "execution_success" | "execution_error" | "execution_interrupted" => {
                Observation::Finished
            }
            _ => Observation::Ignored,
        }
    }

    fn touch_node(&mut self, node: &str, fraction: f32) {
        if self.completed.contains(node) {
            // Late duplicate for work already counted as done.
            return;
        }
        if let Some((active, previous)) = self.active.take() {
            if active == node {
                self.active = Some((active, previous.max(fraction)));
                return;
            }
            self.completed.insert(active);
        }
        self.active = Some((node.to_owned(), fraction));
    }

    fn percent(&self) -> u32 {
        if self.total_nodes == 0 {
            return 0;
        }
        let mut done = self.completed.len() as f32;
        if let Some((node, fraction)) = &self.active
            && !self.completed.contains(node)
        {
            done += *fraction;
        }
        // 99 is the ceiling until the completion event arrives: every node
        // finishing is still only "about to finish".
        ((done * 100.0) / self.total_nodes as f32)
            .round()
            .clamp(0.0, 99.0) as u32
    }
}

/// Read wrapper that normalizes Windows socket read timeouts (`TimedOut`)
/// to `WouldBlock` — the one IO error `tungstenite` documents as safe to
/// retry mid-frame. Without it a quiet ComfyUI phase longer than the read
/// timeout would tear progress streaming down on Windows.
struct TimeoutStream {
    inner: TcpStream,
}

impl TimeoutStream {
    fn new(inner: TcpStream) -> Self {
        Self { inner }
    }
}

impl Read for TimeoutStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.inner.read(buf) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "socket read timed out",
                    ));
                }
                result => return result,
            }
        }
    }
}

impl Write for TimeoutStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[derive(Clone, Debug)]
struct StreamControl {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

#[derive(Clone, Debug)]
struct WsTarget {
    host: String,
    port: u16,
}

impl WsTarget {
    fn ws_request(&self, client_id: &str) -> String {
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("ws://{host}:{}/ws?clientId={client_id}", self.port)
    }
}

/// Guard over the background queue-reader thread. Dropping it stops the
/// reader within one [`READ_TIMEOUT`]; the video worker drops it as soon as
/// history confirms the prompt finished.
pub struct ProgressStream {
    control: StreamControl,
}

impl Drop for ProgressStream {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
    }
}

impl ProgressStream {
    /// Drop the guard and wait up to `timeout` for the reader thread to
    /// exit, reporting whether it did.
    #[cfg(test)]
    pub fn wait_stopped(self, timeout: Duration) -> bool {
        let finished = Arc::clone(&self.control.finished);
        drop(self);
        let steps = (timeout.as_millis().max(1) / 10) as u64;
        for _ in 0..steps {
            if finished.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        finished.load(Ordering::Relaxed)
    }
}

/// Start a background reader that folds ComfyUI's `/ws` queue events for
/// `prompt_id` into `sink`. Connection and protocol failures are silent:
/// the video job keeps its milestone progress and merely loses live
/// streaming, so a provider without WebSocket support behaves as before.
pub fn spawn_stream(
    host: &str,
    port: u16,
    client_id: &str,
    prompt_id: &str,
    total_nodes: u32,
    sink: ProgressSink,
) -> ProgressStream {
    let control = StreamControl {
        stop: Arc::new(AtomicBool::new(false)),
        finished: Arc::new(AtomicBool::new(false)),
    };
    let thread_control = control.clone();
    let target = WsTarget {
        host: host.to_owned(),
        port,
    };
    let client_id = client_id.to_owned();
    let prompt_id = prompt_id.to_owned();
    thread::Builder::new()
        .name("comfyui-queue-progress".into())
        .spawn(move || {
            run_reader(
                &target,
                &client_id,
                &prompt_id,
                total_nodes,
                &sink,
                &thread_control,
            );
            thread_control.finished.store(true, Ordering::Relaxed);
        })
        .expect("spawn comfyui queue progress reader");
    ProgressStream { control }
}

fn run_reader(
    target: &WsTarget,
    client_id: &str,
    prompt_id: &str,
    total_nodes: u32,
    sink: &ProgressSink,
    control: &StreamControl,
) {
    let Ok(mut addresses) = (target.host.as_str(), target.port).to_socket_addrs() else {
        return;
    };
    let Some(stream) =
        addresses.find_map(|address| TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).ok())
    else {
        return;
    };
    // Without a read timeout a quiet provider would park the reader past the
    // guard's lifetime; with one, every timeout is a stop-flag check.
    if stream.set_read_timeout(Some(READ_TIMEOUT)).is_err() {
        return;
    }
    let _ = stream.set_nodelay(true);
    let request = target.ws_request(client_id);
    let Ok((mut socket, _response)) = tungstenite::client(request, TimeoutStream::new(stream))
    else {
        return;
    };
    let mut machine = QueueProgress::new(prompt_id, total_nodes);
    loop {
        if control.stop.load(Ordering::Relaxed) {
            break;
        }
        match socket.read() {
            Ok(Message::Close(_)) => break,
            Ok(message) => {
                let text = match message {
                    Message::Text(text) => text.to_string(),
                    Message::Binary(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    _ => continue,
                };
                match machine.observe_json(&text) {
                    Observation::Percent(percent) => {
                        sink.set_generation(percent);
                        if percent >= 100 {
                            break;
                        }
                    }
                    Observation::Finished => break,
                    Observation::Ignored => {}
                }
            }
            // The socket read timeout surfaces here as the one error
            // `tungstenite` guarantees is retryable mid-frame: the provider
            // is simply quiet between nodes.
            Err(tungstenite::Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {
                continue;
            }
            Err(_) => break,
        }
    }
    let _ = socket.send(Message::Close(None));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn message(kind: &str, data: Value) -> String {
        serde_json::json!({ "type": kind, "data": data }).to_string()
    }

    /// Serve one WebSocket connection: send `frames`, then hold the
    /// connection until the client tears it down (so a reader that ignores
    /// its stop flag would keep the test waiting).
    fn serve_ws(frames: Vec<String>) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            for frame in frames {
                socket.send(Message::text(frame)).unwrap();
            }
            while socket.read().is_ok() {}
        });
        (port, handle)
    }

    /// A server-to-client text frame (never masked, length < 126).
    fn text_frame(payload: &str) -> Vec<u8> {
        let bytes = payload.as_bytes();
        assert!(bytes.len() < 126, "test frame must fit the short length");
        let mut frame = vec![0x81, bytes.len() as u8];
        frame.extend_from_slice(bytes);
        frame
    }

    #[test]
    fn queue_progress_counts_cached_nodes_and_the_running_node_fraction() {
        let mut machine = QueueProgress::new("p", 11);
        // Events for other prompts never move the bar.
        assert_eq!(
            machine.observe_json(&message(
                "executing",
                serde_json::json!({"prompt_id": "other", "node": "8"})
            )),
            Observation::Ignored
        );
        // Cache-skipped nodes count as finished work.
        assert_eq!(
            machine.observe_json(&message(
                "execution_cached",
                serde_json::json!({"prompt_id": "p", "nodes": ["1", "2", "3", "4"]})
            )),
            Observation::Percent(36)
        );
        // The running node contributes its value/max fraction.
        assert_eq!(
            machine.observe_json(&message(
                "executing",
                serde_json::json!({"prompt_id": "p", "node": "5"})
            )),
            Observation::Percent(36)
        );
        assert_eq!(
            machine.observe_json(&message(
                "progress",
                serde_json::json!({"prompt_id": "p", "node": "5", "value": 1, "max": 2})
            )),
            Observation::Percent(41)
        );
        assert_eq!(
            machine.observe_json(&message(
                "executing",
                serde_json::json!({"prompt_id": "p", "node": "6"})
            )),
            Observation::Percent(45)
        );
        // `node: null` marks execution completion.
        assert_eq!(
            machine.observe_json(&message(
                "executing",
                serde_json::json!({"prompt_id": "p", "node": null})
            )),
            Observation::Percent(100)
        );
    }

    #[test]
    fn queue_progress_ignores_noise_clamps_fractions_and_never_double_counts() {
        let mut machine = QueueProgress::new("p", 4);
        assert_eq!(machine.observe_json("not json"), Observation::Ignored);
        assert_eq!(
            machine.observe_json(&message("status", serde_json::json!({"prompt_id": "p"}))),
            Observation::Ignored
        );
        assert_eq!(
            machine.observe_json(&message(
                "progress",
                serde_json::json!({"prompt_id": "p", "node": "1", "value": 2, "max": 4})
            )),
            Observation::Percent(13)
        );
        // value > max clamps to a finished node fraction.
        assert_eq!(
            machine.observe_json(&message(
                "progress",
                serde_json::json!({"prompt_id": "p", "node": "1", "value": 10, "max": 4})
            )),
            Observation::Percent(25)
        );
        // Terminal events finish the stream without a percent.
        assert_eq!(
            machine.observe_json(&message(
                "execution_success",
                serde_json::json!({"prompt_id": "p", "timestamp": 1})
            )),
            Observation::Finished
        );
        let mut machine = QueueProgress::new("p", 4);
        machine.observe_json(&message(
            "executing",
            serde_json::json!({"prompt_id": "p", "node": "1"}),
        ));
        machine.observe_json(&message(
            "executing",
            serde_json::json!({"prompt_id": "p", "node": "2"}),
        ));
        // A late progress event for a finished node never double-counts.
        assert_eq!(
            machine.observe_json(&message(
                "progress",
                serde_json::json!({"prompt_id": "p", "node": "1", "value": 4, "max": 4})
            )),
            Observation::Percent(25)
        );
    }

    #[test]
    fn progress_sink_maps_the_band_and_never_regresses() {
        let sink = ProgressSink::new();
        assert_eq!(sink.get(), 0);
        sink.set_generation(0);
        assert_eq!(sink.get(), BAND_START);
        sink.set_generation(50);
        assert_eq!(sink.get(), 30);
        sink.set_generation(100);
        assert_eq!(sink.get(), BAND_END);
        sink.set_generation(20);
        assert_eq!(sink.get(), BAND_END);
    }

    #[test]
    fn progress_stream_publishes_queue_events_until_its_guard_drops() {
        let (port, server) = serve_ws(vec![
            message(
                "executing",
                serde_json::json!({"prompt_id": "p", "node": "8"}),
            ),
            message(
                "progress",
                serde_json::json!({"prompt_id": "p", "node": "8", "value": 1, "max": 4}),
            ),
            message(
                "progress",
                serde_json::json!({"prompt_id": "p", "node": "8", "value": 2, "max": 4}),
            ),
        ]);
        let sink = ProgressSink::new();
        let stream = spawn_stream("127.0.0.1", port, "client-1", "p", 11, sink.clone());
        // (0 + 0.5) / 11 of the graph -> 5% generation -> band percent 7.
        let expected = ProgressSink::new();
        expected.set_generation(5);
        let started = std::time::Instant::now();
        while sink.get() < expected.get() && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(sink.get(), expected.get());
        // The server holds the connection open, so only the guard's stop
        // flag can end the reader — and it must, promptly.
        assert!(stream.wait_stopped(Duration::from_secs(3)));
        server.join().unwrap();
    }

    #[test]
    fn progress_stream_reassembles_frames_across_socket_read_timeouts() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let payload = message(
            "progress",
            serde_json::json!({"prompt_id": "p", "node": "8", "value": 2, "max": 4}),
        );
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            let frame = text_frame(&payload);
            let (first, second) = frame.split_at(frame.len() / 2);
            socket.get_mut().write_all(first).unwrap();
            // Park mid-frame past READ_TIMEOUT: the reader must retry the
            // partial frame instead of tearing the stream down.
            thread::sleep(READ_TIMEOUT + Duration::from_millis(300));
            socket.get_mut().write_all(second).unwrap();
            while socket.read().is_ok() {}
        });
        let sink = ProgressSink::new();
        let stream = spawn_stream("127.0.0.1", port, "client-1", "p", 11, sink.clone());
        let expected = ProgressSink::new();
        expected.set_generation(5);
        let started = std::time::Instant::now();
        while sink.get() < expected.get() && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(sink.get(), expected.get());
        assert!(stream.wait_stopped(Duration::from_secs(3)));
        server.join().unwrap();
    }
}
