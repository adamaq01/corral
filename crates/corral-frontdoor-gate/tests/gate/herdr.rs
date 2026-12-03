//! Herdr's line to a machine, spoken as its client speaks it, through the gate to a sandbox that
//! sleeps.

use std::io;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use corral_core::Result;
use corral_core::domain::{SandboxId, SandboxStatus};
use corral_core::ports::{SandboxEngine, SandboxStream, SandboxStreams};
use corral_frontdoor_gate::Limits;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};

use crate::fixture::{Fixture, docker_available, docker_streams};

/// A frame that ends a stream channel.
const CLOSE: u8 = 2;

/// What Herdr's client runs on a machine to reach its core.
const LINE: &str = "sh -c 'p=$(command -v herdr-core) || p=$HOME/.local/bin/herdr-core; [ -x \"$p\" ] || { echo \"herdr-core is not installed here\" >&2; exit 127; }; exec \"$p\" connect'";

/// Herdr's line to `main`, over OpenSSH as Herdr dials it.
struct Line {
    _ssh: Child,
    to_core: ChildStdin,
    from_core: ChildStdout,
    read: Vec<u8>,
    /// What came on channel 0 that no wait for an answer took.
    others: Vec<Value>,
}

impl Line {
    fn open(f: &Fixture) -> Self {
        let mut ssh = f
            .ssh_command("main.adam", &[LINE])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            to_core: ssh.stdin.take().unwrap(),
            from_core: ssh.stdout.take().unwrap(),
            _ssh: ssh,
            read: Vec::new(),
            others: Vec::new(),
        }
    }

    /// Says `hello` as Herdr does first, and returns the answer.
    async fn hello(&mut self) -> Value {
        self.first(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "hello",
            "params": { "generation": 1, "framed": true, "calls_you": "laptop" },
        }))
        .await
    }

    /// Says `message` as the line's first, and returns the answer.
    async fn first(&mut self, message: Value) -> Value {
        self.to_core
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        let end = self
            .until(|read| read.iter().position(|byte| *byte == b'\n'))
            .await;
        let line: Vec<u8> = self.read.drain(..=end).collect();
        serde_json::from_slice(&line).unwrap()
    }

    /// Calls `method` on channel 0, and returns its answer.
    async fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(id, method, params).await;
        self.answer(id).await
    }

    /// Calls `method` on channel 0.
    async fn send(&mut self, id: u64, method: &str, params: Value) {
        self.write(&call(id, method, &params)).await;
    }

    async fn write(&mut self, bytes: &[u8]) {
        self.to_core.write_all(bytes).await.unwrap();
    }

    /// The answer to the call `id`, which may have come while another was waited on.
    async fn answer(&mut self, id: u64) -> Value {
        if let Some(at) = self.others.iter().position(|other| other["id"] == id) {
            return self.others.remove(at);
        }
        loop {
            let (channel, _, payload) = self.frame().await;
            if channel != 0 {
                continue;
            }
            let message: Value = serde_json::from_slice(&payload).unwrap();
            if message["id"] == id {
                return message;
            }
            self.others.push(message);
        }
    }

    /// The next frame: its channel, kind and payload.
    async fn frame(&mut self) -> (u32, u8, Vec<u8>) {
        let end = self
            .until(|read| {
                let header = read.get(..9)?;
                let len = u32::from_le_bytes(header[5..].try_into().unwrap());
                let end = 9 + usize::try_from(len).unwrap();
                (read.len() >= end).then_some(end)
            })
            .await;
        let frame: Vec<u8> = self.read.drain(..end).collect();
        let channel = u32::from_le_bytes(frame[..4].try_into().unwrap());
        (channel, frame[4], frame[9..].to_vec())
    }

    /// Reads until `whole` finds where what is wanted ends in what was read.
    async fn until(&mut self, whole: impl Fn(&[u8]) -> Option<usize>) -> usize {
        let read = async {
            loop {
                if let Some(end) = whole(&self.read) {
                    return Some(end);
                }
                let mut chunk = [0; 4096];
                match self.from_core.read(&mut chunk).await.unwrap() {
                    0 => return None,
                    read => self.read.extend_from_slice(&chunk[..read]),
                }
            }
        };
        match tokio::time::timeout(Duration::from_mins(2), read).await {
            Ok(Some(end)) => end,
            _ => panic!(
                "nothing more on the line after {:?}",
                String::from_utf8_lossy(&self.read)
            ),
        }
    }
}

/// Runs `docker <action>` on `main`'s container, as `pause` or `unpause`.
fn container(f: &Fixture, action: &str) {
    let name = format!("corral-{}", f.main.id.0);
    let done = std::process::Command::new("docker")
        .args([action, &name])
        .output()
        .unwrap();
    assert!(done.status.success(), "docker {action}: {done:?}");
}

/// A call to `method` on channel 0, framed.
fn call(id: u64, method: &str, params: &Value) -> Vec<u8> {
    let call = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    let payload = call.to_string().into_bytes();
    let mut frame = 0_u32.to_le_bytes().to_vec();
    frame.push(0);
    frame.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    frame.extend_from_slice(&payload);
    frame
}

/// Docker's streams into the sandbox, each taking no more writes past its first MB, as a stream
/// into a sandbox replaced under it can stop taking them.
struct Stalling(Arc<dyn SandboxStreams>);

#[async_trait]
impl SandboxStreams for Stalling {
    async fn open(&self, id: &SandboxId, argv: &[&str]) -> Result<SandboxStream> {
        let inner = self.0.open(id, argv).await?.compat();
        Ok(Box::new(StallingStream { inner, written: 0 }.compat()))
    }
}

struct StallingStream<S> {
    inner: S,
    written: usize,
}

impl<S: AsyncRead + Unpin> AsyncRead for StallingStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for StallingStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.written > 1 << 20 {
            return Poll::Pending;
        }
        let written = std::task::ready!(Pin::new(&mut self.inner).poll_write(cx, buf))?;
        self.written += written;
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn status(f: &Fixture) -> SandboxStatus {
    f.world.engine.status(&f.main.id).await.unwrap()
}

/// The id of the core the gate keeps for Herdr on `main`, once it keeps one.
async fn kept_core(f: &Fixture) -> Value {
    let began = Instant::now();
    loop {
        let kept = f.world.access.client_state(&f.main.id, "herdr").await;
        if let Some(state) = kept.unwrap() {
            return serde_json::from_str::<Value>(&state).unwrap()["core"]["id"].clone();
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "the gate kept no Herdr identity"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn herdr_wakes_a_sleeping_sandbox_the_gate_has_no_identity_for() {
    if !docker_available() {
        return;
    }
    let f = Fixture::new(Limits::default()).await;
    f.world.sandboxes.stop(&f.adam, &f.main.name).await.unwrap();

    let mut line = Line::open(&f);
    let hello = line.hello().await;
    let core = hello["result"]["core"]["id"].clone();
    assert!(core.is_string(), "the sandbox's own core answers: {hello}");
    assert_eq!(status(&f).await, SandboxStatus::Running);
    let space = json!({ "argv": ["sleep", "60"], "name": "space" });
    let run = line.call(2, "terminal.run", space).await;
    assert_eq!(
        (&run["result"]["name"], &run["result"]["state"]),
        (&json!("space"), &json!("live")),
        "{run}"
    );
    assert_eq!(kept_core(&f).await, core);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn herdr_saying_hello_to_a_sleeping_sandbox_whose_core_the_gate_met_does_not_wake_it() {
    if !docker_available() {
        return;
    }
    let f = Fixture::new(Limits::default()).await;
    let met = Line::open(&f).hello().await;
    let core = met["result"]["core"]["id"].clone();
    assert!(core.is_string(), "{met}");
    assert_eq!(kept_core(&f).await, core);
    f.world.sandboxes.stop(&f.adam, &f.main.name).await.unwrap();

    let mut line = Line::open(&f);
    let hello = line.hello().await;
    assert_eq!(hello["result"]["core"]["id"], core, "{hello}");
    assert_eq!(status(&f).await, SandboxStatus::Sleeping);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_herdr_line_that_does_not_start_with_a_hello_does_not_wake_the_sandbox() {
    if !docker_available() {
        return;
    }
    let f = Fixture::new(Limits::default()).await;
    f.world.sandboxes.stop(&f.adam, &f.main.name).await.unwrap();

    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "terminal.list", "params": {} });
    let refused = Line::open(&f).first(list).await;
    assert_eq!(
        (
            &refused["error"]["data"]["kind"],
            &refused["error"]["message"]
        ),
        (
            &json!("unavailable"),
            &json!("main is asleep, and this line did not start with a Herdr hello")
        ),
        "{refused}"
    );
    assert_eq!(status(&f).await, SandboxStatus::Sleeping);
}

// A paused container is a sandbox replaced under the engine's stream that still holds it open: its
// core takes what the gate sends and says nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_herdr_core_that_stops_answering_is_let_go_and_its_sandbox_reached_afresh() {
    if !docker_available() {
        return;
    }
    let f = Fixture::new(Limits::default()).await;
    let mut line = Line::open(&f);
    line.hello().await;
    let events = line.call(2, "events.subscribe", json!({})).await["result"]["channel"].clone();
    let held = json!({ "argv": ["sleep", "600"], "name": "held" });
    line.call(3, "terminal.run", held).await;
    let attach = json!({ "terminal": "held", "cols": 80, "rows": 24, "history": 0 });
    let attached = line.call(4, "terminal.attach", attach).await["result"]["channel"].clone();

    container(&f, "pause");
    let paused = Instant::now();
    line.send(5, "server.status", json!({})).await;
    let (mut closed, mut missed) = (false, false);
    let lost = loop {
        let (channel, kind, payload) = line.frame().await;
        let message = serde_json::from_slice::<Value>(&payload).unwrap_or(Value::Null);
        if json!(channel) == attached && kind == CLOSE {
            closed = true;
        } else if json!(channel) == events && message["method"] == "missed" {
            missed = true;
        } else if channel == 0 && message["id"] == 5 {
            break message;
        }
    };
    let silent = paused.elapsed();
    assert!(silent >= Duration::from_mins(1), "let go after {silent:?}");
    assert!(closed && missed, "closed {closed}, missed {missed}");
    assert_eq!(lost["error"]["data"]["kind"], "unavailable", "{lost}");
    container(&f, "unpause");

    let exec = line
        .call(6, "machine.exec", json!({ "argv": ["echo", "ok"] }))
        .await;
    assert_eq!(
        (&exec["result"]["code"], &exec["result"]["stdout"]),
        (&json!(0), &json!("b2sK")),
        "{exec}"
    );
    let listing = line.call(7, "terminal.list", json!({})).await;
    let names: Vec<&Value> = listing["result"]["terminals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|terminal| &terminal["name"])
        .collect();
    assert_eq!(names, [&json!("held")], "{listing}");
}

// Past the 2 MB window of the paused sshd's channel, the gate's write to the core cannot complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_herdr_core_that_takes_no_more_of_a_write_is_let_go_within_seconds() {
    if !docker_available() {
        return;
    }
    let f = Fixture::new(Limits::default()).await;
    let mut line = Line::open(&f);
    line.hello().await;

    container(&f, "pause");
    let paused = Instant::now();
    let large = json!({ "padding": "x".repeat(8 << 20) });
    line.send(2, "server.status", large).await;
    let lost = line.answer(2).await;
    let took = paused.elapsed();
    assert!(took < Duration::from_secs(30), "let go after {took:?}");
    assert_eq!(lost["error"]["data"]["kind"], "unavailable", "{lost}");
    container(&f, "unpause");

    let exec = line
        .call(3, "machine.exec", json!({ "argv": ["echo", "ok"] }))
        .await;
    assert_eq!(
        (&exec["result"]["code"], &exec["result"]["stdout"]),
        (&json!(0), &json!("b2sK")),
        "{exec}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_call_held_through_a_wake_is_answered_when_its_forward_stalls() {
    if !docker_available() {
        return;
    }
    let f = Fixture::with_streams(Arc::new(Stalling(docker_streams()))).await;
    let met = Line::open(&f).hello().await;
    assert_eq!(kept_core(&f).await, met["result"]["core"]["id"]);
    f.world.sandboxes.stop(&f.adam, &f.main.name).await.unwrap();

    let mut line = Line::open(&f);
    line.hello().await;
    let large = json!({ "argv": ["true"], "padding": "x".repeat(8 << 20) });
    line.send(2, "terminal.run", large).await;
    line.send(3, "terminal.run", json!({ "argv": ["true"] }))
        .await;
    for id in [2, 3] {
        let lost = line.answer(id).await;
        assert_eq!(lost["error"]["data"]["kind"], "unavailable", "{lost}");
    }
    let status = line.call(4, "server.status", json!({})).await;
    assert_eq!(
        status["result"]["pid"], 0,
        "the gate answers as the empty core: {status}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_that_came_with_a_stalled_forward_are_still_answered() {
    if !docker_available() {
        return;
    }
    let f = Fixture::with_streams(Arc::new(Stalling(docker_streams()))).await;
    let mut line = Line::open(&f);
    line.hello().await;

    let padding = json!({ "padding": "x".repeat(8 << 20) });
    let large = call(2, "server.status", &padding);
    let (head, tail) = large.split_at(large.len() - 16);
    line.write(head).await;
    // Once ssh sent the head, the tail and both calls after it reach the gate in one message.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut rest = tail.to_vec();
    rest.extend(call(3, "server.status", &json!({})));
    rest.extend(call(4, "terminal.list", &json!({})));
    line.write(&rest).await;

    let lost = line.answer(2).await;
    assert_eq!(lost["error"]["data"]["kind"], "unavailable", "{lost}");
    let status = line.answer(3).await;
    assert_eq!(status["result"]["pid"], 0, "{status}");
    let listing = line.answer(4).await;
    assert_eq!(listing["result"]["terminals"], json!([]), "{listing}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_herdr_core_that_answers_the_gates_beat_stays_bridged_through_a_long_call() {
    if !docker_available() {
        return;
    }
    let f = Fixture::new(Limits::default()).await;
    let mut line = Line::open(&f);
    line.hello().await;
    let began = Instant::now();
    let long = json!({ "argv": ["sleep", "75"], "timeout": 120 });
    let exec = line.call(2, "machine.exec", long).await;
    assert!(began.elapsed() >= Duration::from_secs(75));
    assert_eq!(exec["result"]["code"], 0, "{exec}");
    assert!(
        line.others.iter().all(|other| other["id"] != "corral-beat"),
        "the gate's own call reached the client: {:?}",
        line.others
    );
}
