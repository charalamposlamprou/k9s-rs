//! Port-forwards: a local listener per forward, and for each connection a
//! stream to the pod, copied both ways. One connection failing never stops
//! the listener or the others.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncWriteExt, copy};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::cluster::Cluster;
use crate::model::ports::{ForwardInfo, ForwardState, ForwardTarget};

/// Listens on 127.0.0.1 only; `0` lets the OS pick the port. Not async, so
/// the executor can bind from its synchronous `run`.
pub fn bind_now(local: u16) -> Result<TcpListener, String> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], local));
    let fail = |e: std::io::Error| format!("{addr}: {}", e.to_string().to_lowercase());
    let listener = std::net::TcpListener::bind(addr).map_err(fail)?;
    listener.set_nonblocking(true).map_err(fail)?;
    TcpListener::from_std(listener).map_err(fail)
}

/// How long the pod may keep answering after the client has closed its
/// write side (a client that sends a request and half-closes, then reads).
const HALF_CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// What the connections of one forward share.
struct Shared {
    connections: u64,
    state: ForwardState,
}

/// Accepts connections until the task is dropped (which closes the listener
/// and every open connection). `report` hears of every change of the
/// connection count or the state, from any task.
#[allow(clippy::too_many_arguments)]
pub async fn serve(
    listener: TcpListener,
    cluster: Arc<dyn Cluster>,
    namespace: String,
    pod: String,
    remote: u16,
    id: u64,
    (target, kind): (String, ForwardTarget),
    report: impl Fn(ForwardInfo) + Send + Sync + 'static,
) {
    let local = listener.local_addr().map(|a| a.port()).unwrap_or_default();
    let shared = Arc::new(Mutex::new(Shared { connections: 0, state: ForwardState::Listening }));
    let report = Arc::new(move |s: &Shared| {
        report(ForwardInfo {
            id,
            target: target.clone(),
            kind: kind.clone(),
            local,
            remote,
            connections: s.connections,
            state: s.state.clone(),
        })
    });
    // The connections live in a set, so dropping this future ends them.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let socket = match accepted {
                    Ok((socket, _)) => socket,
                    Err(e) => {
                        // Typically too many open files; it passes.
                        tracing::warn!("forward {id}: accept: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        continue;
                    }
                };
                {
                    let mut s = shared.lock().expect("not poisoned");
                    s.connections += 1;
                    report(&s);
                }
                let (cluster, shared, report) = (cluster.clone(), shared.clone(), report.clone());
                let (namespace, pod) = (namespace.clone(), pod.clone());
                connections.spawn(async move {
                    let set_state = |state: ForwardState| {
                        let mut s = shared.lock().expect("not poisoned");
                        s.state = state;
                        report(&s);
                    };
                    let outcome = connection(
                        socket,
                        &*cluster,
                        &namespace,
                        &pod,
                        remote,
                        |ok| set_state(ok.map_or_else(ForwardState::Error, |()| ForwardState::Listening)),
                        |e| set_state(ForwardState::Error(e)),
                    )
                    .await;
                    if let Err(e) = outcome {
                        tracing::debug!("forward {id}: connection: {e}");
                    }
                    let mut s = shared.lock().expect("not poisoned");
                    s.connections -= 1;
                    report(&s);
                });
            }
            // Reap finished connections.
            Some(_) = connections.join_next() => {}
        }
    }
}

/// One connection: opens a stream to the pod, tells `opened` whether that
/// worked, and copies until either side closes.
async fn connection(
    mut socket: TcpStream,
    cluster: &dyn Cluster,
    namespace: &str,
    pod: &str,
    remote: u16,
    opened: impl FnOnce(Result<(), String>),
    errored: impl FnOnce(String),
) -> std::io::Result<()> {
    let opening = tokio::time::timeout(super::REQUEST_TIMEOUT, cluster.port_forward(namespace, pod, remote));
    let stream = match opening.await {
        Ok(Ok(stream)) => {
            opened(Ok(()));
            stream
        }
        Ok(Err(e)) => {
            // Dropping the socket closes it on the client.
            opened(Err(e.to_string()));
            return Ok(());
        }
        Err(_) => {
            opened(Err(format!("{namespace}/{pod}:{remote}: timed out")));
            return Ok(());
        }
    };
    let copied = relay(&mut socket, stream).await;
    // An error the pod reported (the stream's, kind `Other`) is shown; a
    // client that went away (reset, broken pipe) is not the forward's.
    if let Err(e) = &copied
        && e.kind() == std::io::ErrorKind::Other
    {
        errored(e.to_string());
    }
    copied
}

/// Copies both ways. The client's EOF ends only the client-to-pod copy, and
/// does not shut the pod stream down (that closes it whole, and the reply
/// with it). From then on `HALF_CLOSE_TIMEOUT` is an idle timeout: every
/// chunk from the pod restarts it, so a reply that keeps coming is never cut.
/// When the pod side ends (or goes idle), the client's write side is shut
/// down so it sees EOF.
async fn relay(socket: &mut TcpStream, stream: Box<dyn crate::cluster::AsyncReadWrite>) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;
    let (mut from_client, mut to_client) = socket.split();
    let (mut from_pod, mut to_pod) = tokio::io::split(stream);
    let (client_eof, mut client_eof_seen) = tokio::sync::watch::channel(false);
    let down = async {
        let mut buf = vec![0u8; 8192];
        loop {
            let read = if *client_eof_seen.borrow() {
                match tokio::time::timeout(HALF_CLOSE_TIMEOUT, from_pod.read(&mut buf)).await {
                    Ok(r) => r?,
                    Err(_) => break,
                }
            } else {
                tokio::select! {
                    r = from_pod.read(&mut buf) => r?,
                    _ = client_eof_seen.changed() => continue,
                }
            };
            if read == 0 {
                break;
            }
            to_client.write_all(&buf[..read]).await?;
        }
        // The client may already be gone; that is not an error to report.
        let _ = to_client.shutdown().await;
        Ok(())
    };
    let up = async {
        copy(&mut from_client, &mut to_pod).await?;
        let _ = client_eof.send(true);
        // The pod side decides when the connection ends.
        std::future::pending::<std::io::Result<()>>().await
    };
    tokio::select! {
        r = down => r,
        r = up => r,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::cluster::fake::FakeCluster;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    type Reports = Arc<Mutex<Vec<ForwardInfo>>>;

    async fn start(cluster: Arc<FakeCluster>) -> (u16, Reports, tokio::task::JoinHandle<()>) {
        let listener = bind_now(0).unwrap();
        let port = listener.local_addr().unwrap().port();
        let reports = Reports::default();
        let sink = reports.clone();
        let handle = tokio::spawn(serve(
            listener,
            cluster,
            "shop".into(),
            "web-1".into(),
            80,
            7,
            ("pod shop/web-1".into(), ForwardTarget::Pod { namespace: "shop".into(), name: "web-1".into() }),
            move |info| sink.lock().unwrap().push(info),
        ));
        (port, reports, handle)
    }

    async fn until(reports: &Reports, what: impl Fn(&ForwardInfo) -> bool) {
        for _ in 0..200 {
            if reports.lock().unwrap().last().is_some_and(&what) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never reached the state; reports: {:?}", reports.lock().unwrap());
    }

    /// Nothing listens on the port any more. (Not a rebind: a parallel
    /// test's client socket may be handed the port the moment it is free.)
    /// Retried briefly, in case a parallel test's listener got the number.
    pub async fn assert_closed(port: u16) {
        for _ in 0..10 {
            if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("port {port} still accepts connections");
    }

    async fn echo(port: u16, msg: &[u8]) -> Vec<u8> {
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c.write_all(msg).await.unwrap();
        let mut buf = vec![0; msg.len()];
        tokio::time::timeout(Duration::from_secs(5), c.read_exact(&mut buf)).await.unwrap().unwrap();
        buf
    }

    #[tokio::test]
    async fn echoes_through_the_forward() {
        let (port, _, _h) = start(Arc::new(FakeCluster::new())).await;
        assert_eq!(echo(port, b"ping").await, b"ping");
    }

    #[tokio::test]
    async fn concurrent_connections_are_independent() {
        let (port, _, _h) = start(Arc::new(FakeCluster::new())).await;
        let (a, b) = tokio::join!(echo(port, b"alpha"), echo(port, b"bravo!"));
        assert_eq!(a, b"alpha");
        assert_eq!(b, b"bravo!");
    }

    #[tokio::test]
    async fn a_failing_connection_marks_error_and_the_next_one_works() {
        let cluster = Arc::new(FakeCluster::new());
        *cluster.port_forward_failures.lock().unwrap() = 1;
        let (port, reports, _h) = start(cluster).await;
        // The first is closed without an answer.
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut buf = [0; 1];
        let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf)).await.unwrap().unwrap_or(0);
        assert_eq!(n, 0);
        until(&reports, |i| matches!(&i.state, ForwardState::Error(e) if e.contains("pod not found"))).await;
        assert_eq!(echo(port, b"ping").await, b"ping");
        until(&reports, |i| i.state == ForwardState::Listening).await;
    }

    #[tokio::test]
    async fn an_error_from_the_pod_marks_error_and_the_listener_keeps_accepting() {
        let cluster = Arc::new(FakeCluster::new());
        *cluster.port_forward_stream_error.lock().unwrap() = Some("connection refused".into());
        let (port, reports, _h) = start(cluster.clone()).await;
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut buf = [0; 1];
        let _ = tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf)).await.unwrap();
        until(&reports, |i| matches!(&i.state, ForwardState::Error(e) if e.contains("connection refused"))).await;
        *cluster.port_forward_stream_error.lock().unwrap() = None;
        assert_eq!(echo(port, b"ping").await, b"ping");
        until(&reports, |i| i.state == ForwardState::Listening).await;
    }

    #[tokio::test]
    async fn one_connection_failing_leaves_another_echoing() {
        let cluster = Arc::new(FakeCluster::new());
        let (port, reports, _h) = start(cluster.clone()).await;
        let mut open = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        open.write_all(b"one").await.unwrap();
        let mut buf = [0; 3];
        tokio::time::timeout(Duration::from_secs(5), open.read_exact(&mut buf)).await.unwrap().unwrap();
        // A second connection fails while the first stays open.
        *cluster.port_forward_stream_error.lock().unwrap() = Some("connection refused".into());
        let mut failing = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), failing.read(&mut [0; 1])).await.unwrap();
        until(&reports, |i| matches!(&i.state, ForwardState::Error(e) if e.contains("connection refused"))).await;
        open.write_all(b"two").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), open.read_exact(&mut buf)).await.unwrap().unwrap();
        assert_eq!(&buf, b"two");
    }

    #[tokio::test(start_paused = true)]
    async fn opening_a_stream_that_hangs_times_out_with_an_error() {
        let mut cluster = FakeCluster::new();
        cluster.port_forward_hanging = true;
        let (port, reports, _h) = start(Arc::new(cluster)).await;
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut buf = [0; 1];
        assert_eq!(c.read(&mut buf).await.unwrap_or(0), 0, "closed on the client");
        until(&reports, |i| matches!(&i.state, ForwardState::Error(e) if e.contains("timed out"))).await;
        assert_eq!(reports.lock().unwrap().last().unwrap().connections, 0);
    }

    #[tokio::test]
    async fn stopping_frees_the_port() {
        let (port, _, handle) = start(Arc::new(FakeCluster::new())).await;
        handle.abort();
        let _ = handle.await;
        assert_closed(port).await;
    }

    #[tokio::test]
    async fn a_used_port_fails_to_bind_with_a_message() {
        let held = bind_now(0).unwrap();
        let port = held.local_addr().unwrap().port();
        let err = bind_now(port).unwrap_err();
        assert!(err.contains(&format!("127.0.0.1:{port}")), "{err}");
    }

    // A client that closes without a word counts as half-closed until the
    // timeout, so time is paused.
    #[tokio::test(start_paused = true)]
    async fn counts_open_connections() {
        let (port, reports, _h) = start(Arc::new(FakeCluster::new())).await;
        let c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        until(&reports, |i| i.connections == 1).await;
        drop(c);
        // The EOF arrives on a real socket while time is paused, so the
        // connection may arm its idle timeout at any virtual moment: step
        // time forward until it closes, up to twice the timeout.
        let deadline = tokio::time::Instant::now() + 2 * HALF_CLOSE_TIMEOUT;
        while reports.lock().unwrap().last().is_none_or(|i| i.connections != 0) {
            assert!(tokio::time::Instant::now() < deadline, "never closed: {:?}", reports.lock().unwrap());
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let last = reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!((last.id, last.local, last.remote), (7, port, 80));
    }

    async fn half_close(port: u16) -> Vec<u8> {
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        c.shutdown().await.unwrap();
        let mut reply = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut reply)).await.unwrap().unwrap();
        reply
    }

    #[tokio::test]
    async fn a_client_that_half_closes_still_gets_the_reply() {
        let mut cluster = FakeCluster::new();
        cluster.port_forward_reply_after = Some(Duration::from_millis(50));
        let (port, reports, _h) = start(Arc::new(cluster)).await;
        assert_eq!(half_close(port).await, b"pong");
        until(&reports, |i| i.connections == 0).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_pod_that_never_answers_ends_the_connection_after_the_timeout() {
        let mut cluster = FakeCluster::new();
        cluster.port_forward_silent = true;
        let (port, reports, _h) = start(Arc::new(cluster)).await;
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        c.shutdown().await.unwrap();
        until(&reports, |i| i.connections == 1).await;
        // Let the connection task arm its timeout before time moves on, or
        // the "still open" check below could pass without meaning anything.
        tokio::time::sleep(Duration::from_millis(10)).await;
        tokio::time::sleep(HALF_CLOSE_TIMEOUT - Duration::from_secs(1)).await;
        assert_eq!(reports.lock().unwrap().last().unwrap().connections, 1, "still open before the timeout");
        let mut rest = Vec::new();
        c.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
        until(&reports, |i| i.connections == 0).await;
        // The forward keeps listening.
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_that_keeps_coming_is_not_cut_after_the_client_half_closes() {
        let listener = bind_now(0).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (pod, mut pod_end) = tokio::io::duplex(64);
        let relayed = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            relay(&mut socket, Box::new(pod)).await
        });
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c.write_all(b"GET").await.unwrap();
        c.shutdown().await.unwrap();
        let mut sent = Vec::new();
        for i in 0..5u8 {
            tokio::time::sleep(Duration::from_secs(20)).await; // 100 s in all
            pod_end.write_all(&[i; 4]).await.unwrap();
            sent.extend_from_slice(&[i; 4]);
        }
        drop(pod_end);
        let mut got = Vec::new();
        c.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, sent);
        relayed.await.unwrap().unwrap();
    }
}
