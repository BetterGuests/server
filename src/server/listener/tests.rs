use std::sync::atomic::{AtomicBool, Ordering};

use axum::routing::{get, post};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

use super::*;

const QUICK: Limits = Limits {
    read_header: Duration::from_millis(300),
    read: Duration::from_millis(600),
    write: Duration::from_millis(1500),
    idle: Duration::from_millis(900),
    header_bytes: 16 << 10,
    shutdown: Duration::from_secs(5),
};

struct Running {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    served: tokio::task::JoinHandle<anyhow::Result<()>>,
    finished: Arc<AtomicBool>,
}

async fn running(limits: Limits) -> Running {
    let finished = Arc::new(AtomicBool::new(false));
    let late = finished.clone();
    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route(
            "/peer",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        )
        .route(
            "/echo",
            post(|body: Body| async move {
                match axum::body::to_bytes(body, 1024).await {
                    Ok(_) => "read",
                    Err(_) => "cut off",
                }
            }),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                "finished"
            }),
        )
        .route(
            "/past-the-deadline",
            get(move || async move {
                tokio::time::sleep(Duration::from_millis(2000)).await;
                late.store(true, Ordering::SeqCst);
                "too late"
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listen");
    let address = listener.local_addr().expect("address");
    let (stop, stopped) = oneshot::channel::<()>();
    let served = tokio::spawn(serve(listener, router, limits, async {
        let _ = stopped.await;
    }));
    Running {
        address,
        stop,
        served,
        finished,
    }
}

async fn everything(stream: &mut TcpStream) -> String {
    let mut answer = Vec::new();
    let _ = timeout(Duration::from_secs(5), stream.read_to_end(&mut answer))
        .await
        .expect("the server closes the connection");
    String::from_utf8_lossy(&answer).into_owned()
}

async fn send(server: &Running, request: &[u8]) -> TcpStream {
    let mut stream = TcpStream::connect(server.address).await.expect("connect");
    stream.write_all(request).await.expect("send");
    stream
}

#[test]
fn the_server_has_the_timeouts_and_header_limit_it_had_before() {
    assert_eq!(
        LIMITS,
        Limits {
            read_header: Duration::from_secs(5),
            read: Duration::from_secs(15),
            write: Duration::from_secs(30),
            idle: Duration::from_secs(60),
            header_bytes: 1 << 20,
            shutdown: Duration::from_secs(10),
        }
    );
}

#[tokio::test]
async fn slow_and_idle_connections_are_closed_on_their_own_clocks() {
    let server = running(QUICK).await;
    let begun = Instant::now();
    let mut half = send(&server, b"GET /health HTTP/1.1\r\n").await;
    assert_eq!(everything(&mut half).await, "");
    assert!(begun.elapsed() >= QUICK.read_header);

    let begun = Instant::now();
    let mut idle = send(&server, b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n").await;
    assert!(everything(&mut idle).await.ends_with("ok"));
    assert!(begun.elapsed() >= QUICK.idle);

    let mut stalled = send(
        &server,
        b"POST /echo HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 10\r\n\r\nab",
    )
    .await;
    assert!(everything(&mut stalled).await.ends_with("cut off"));
}

#[tokio::test]
async fn requests_carry_the_peer_and_malformed_ones_are_refused() {
    let server = running(QUICK).await;
    let mut peer = send(
        &server,
        b"GET /peer HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(everything(&mut peer).await.ends_with("127.0.0.1"));
    let mut hostless = send(&server, b"GET /health HTTP/1.1\r\n\r\n").await;
    assert!(
        everything(&mut hostless)
            .await
            .ends_with("400 Bad Request: missing required Host header")
    );
    let mut escaped = send(&server, b"GET /%zz HTTP/1.1\r\nHost: x\r\n\r\n").await;
    assert!(everything(&mut escaped).await.starts_with("HTTP/1.1 400"));
    let big = format!(
        "GET /health HTTP/1.1\r\nHost: x\r\nX-Big: {}\r\n\r\n",
        "a".repeat(QUICK.header_bytes + HEADER_SLACK_BYTES)
    );
    let mut oversized = send(&server, big.as_bytes()).await;
    assert!(everything(&mut oversized).await.starts_with("HTTP/1.1 431"));
}

#[tokio::test]
async fn a_handler_that_outlives_the_write_timeout_still_finishes_its_work() {
    let server = running(QUICK).await;
    let mut stream = send(
        &server,
        b"GET /past-the-deadline HTTP/1.1\r\nHost: x\r\n\r\n",
    )
    .await;
    assert_eq!(everything(&mut stream).await, "");
    assert!(!server.finished.load(Ordering::SeqCst));
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(server.finished.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_client_that_hangs_up_does_not_stop_work_that_shutdown_then_waits_for() {
    let server = running(QUICK).await;
    let stream = send(
        &server,
        b"GET /past-the-deadline HTTP/1.1\r\nHost: x\r\n\r\n",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(stream);
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.stop.send(()).expect("stop");
    server.served.await.expect("join").expect("clean shutdown");
    assert!(server.finished.load(Ordering::SeqCst));
}

#[tokio::test]
async fn shutting_down_finishes_requests_in_flight() {
    let server = running(QUICK).await;
    let mut stream = send(&server, b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.stop.send(()).expect("stop");
    assert!(everything(&mut stream).await.ends_with("finished"));
    server.served.await.expect("join").expect("clean shutdown");
    assert!(TcpStream::connect(server.address).await.is_err());
}

#[tokio::test]
async fn shutting_down_gives_up_after_its_wait() {
    let server = running(Limits {
        shutdown: Duration::from_millis(100),
        ..QUICK
    })
    .await;
    let _stream = send(&server, b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.stop.send(()).expect("stop");
    assert!(server.served.await.expect("join").is_err());
}
