use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use std::{io, pin::Pin, task::Context, task::Poll};

use anyhow::Context as _;
use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::Request;
use betterguests::face_match;
use betterguests::identity::{
    self, DEFAULT_AUDIT_RETENTION, DEFAULT_REVIEW_LIMIT, DocumentReader, HttpHandler, Objects,
    PostgresStore, ReadyCheck, Service, Verifier, Worker,
};
use betterguests::object_store::{self, S3Store, Store as ObjectStore};
use betterguests::{db, logging};
use http_body::{Body as HttpBody, Frame, SizeHint};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use sqlx::Connection;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::{Instant, Sleep, sleep_until, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const DEFAULT_PORT: &str = "8090";
const STARTUP_WAIT: Duration = Duration::from_secs(60);
const MAX_REVIEW_LIMIT_DAY: i64 = 90;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const SELFIE_CHECK_ALLOWED: bool = false;
const HEADER_SLACK_BYTES: usize = 4096;
const LONGEST_ACCEPT_PAUSE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
struct Limits {
    read_header: Duration,
    read: Duration,
    write: Duration,
    idle: Duration,
    header_bytes: usize,
    shutdown: Duration,
}

const LIMITS: Limits = Limits {
    read_header: Duration::from_secs(5),
    read: Duration::from_secs(30),
    write: Duration::from_secs(120),
    idle: Duration::from_secs(60),
    header_bytes: 16 << 10,
    shutdown: Duration::from_secs(20),
};

fn setting(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn prefixed(name: &str) -> String {
    setting(&format!("IDENTITY_{name}"))
}

fn review_limit(raw: &str) -> anyhow::Result<Duration> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(DEFAULT_REVIEW_LIMIT);
    }
    match raw.parse::<i64>() {
        Ok(days) if (1..=MAX_REVIEW_LIMIT_DAY).contains(&days) => Ok(DAY * days as u32),
        _ => anyhow::bail!("IDENTITY_REVIEW_LIMIT_DAYS must be 1-{MAX_REVIEW_LIMIT_DAY}"),
    }
}

fn audit_retention(raw: &str) -> anyhow::Result<Duration> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(DEFAULT_AUDIT_RETENTION);
    }
    match raw.parse::<i64>() {
        Ok(days) if (365..=3650).contains(&days) => Ok(DAY * days as u32),
        _ => anyhow::bail!("IDENTITY_AUDIT_RETENTION_DAYS must be 365-3650"),
    }
}

fn face_match_enabled(raw: &str) -> anyhow::Result<bool> {
    match raw.trim().to_lowercase().as_str() {
        "" | "false" | "0" | "no" | "off" => Ok(false),
        "true" | "1" | "yes" | "on" => Ok(true),
        _ => anyhow::bail!("IDENTITY_FACE_MATCH must be true or false"),
    }
}

fn auto_approve_enabled(raw: &str) -> anyhow::Result<bool> {
    match raw.trim().to_lowercase().as_str() {
        "" | "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => anyhow::bail!("IDENTITY_AUTO_APPROVE must be on or off"),
    }
}

struct Documents(S3Store);

#[async_trait]
impl Objects for Documents {
    async fn write(&self, key: &str, content_type: &str, data: &[u8]) -> anyhow::Result<()> {
        Ok(self.0.write(key, content_type, data.to_vec()).await?)
    }

    async fn read(&self, key: &str, max_bytes: i64) -> anyhow::Result<Vec<u8>> {
        Ok(self
            .0
            .read(key, u64::try_from(max_bytes).unwrap_or(0))
            .await?)
    }

    async fn remove(&self, key: &str) -> anyhow::Result<()> {
        Ok(self.0.remove(key).await?)
    }
}

#[derive(Clone, Copy)]
enum Phase {
    ReadingHead { since: Instant },
    Serving { since: Instant, answered: bool },
    Idle { since: Instant },
}

struct Progress {
    phase: Mutex<Phase>,
    changed: Notify,
}

impl Progress {
    fn new() -> Self {
        Self {
            phase: Mutex::new(Phase::ReadingHead {
                since: Instant::now(),
            }),
            changed: Notify::new(),
        }
    }

    fn phase(&self) -> Phase {
        *self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enter(&self, phase: Phase) {
        *self.phase.lock().unwrap_or_else(PoisonError::into_inner) = phase;
        self.changed.notify_one();
    }

    fn received(&self) {
        if matches!(self.phase(), Phase::Idle { .. }) {
            self.enter(Phase::ReadingHead {
                since: Instant::now(),
            });
        }
    }

    fn serving(&self) -> Instant {
        let started = match self.phase() {
            Phase::ReadingHead { since } => since,
            _ => Instant::now(),
        };
        self.enter(Phase::Serving {
            since: Instant::now(),
            answered: false,
        });
        started
    }

    fn answered(&self) {
        if let Phase::Serving { since, .. } = self.phase() {
            self.enter(Phase::Serving {
                since,
                answered: true,
            });
        }
    }

    fn flushed(&self) {
        if matches!(self.phase(), Phase::Serving { answered: true, .. }) {
            self.enter(Phase::Idle {
                since: Instant::now(),
            });
        }
    }

    fn deadline(&self, limits: &Limits) -> Instant {
        match self.phase() {
            Phase::ReadingHead { since } => since + limits.read_header,
            Phase::Serving { since, .. } => since + limits.write,
            Phase::Idle { since } => since + limits.idle,
        }
    }

    async fn overdue(&self, limits: &Limits) {
        loop {
            tokio::select! {
                () = sleep_until(self.deadline(limits)) => {
                    if self.deadline(limits) <= Instant::now() {
                        return;
                    }
                }
                () = self.changed.notified() => {}
            }
        }
    }
}

struct Watched {
    stream: TcpStream,
    progress: Arc<Progress>,
}

impl AsyncRead for Watched {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let outcome = Pin::new(&mut self.stream).poll_read(context, buffer);
        if buffer.filled().len() > before {
            self.progress.received();
        }
        outcome
    }
}

impl AsyncWrite for Watched {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let outcome = Pin::new(&mut self.stream).poll_flush(context);
        if matches!(outcome, Poll::Ready(Ok(()))) {
            self.progress.flushed();
        }
        outcome
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

struct TimedBody {
    inner: Incoming,
    expired: Pin<Box<Sleep>>,
}

impl HttpBody for TimedBody {
    type Data = Bytes;
    type Error = axum::BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::BoxError>>> {
        if let Poll::Ready(frame) = Pin::new(&mut self.inner).poll_frame(context) {
            return Poll::Ready(frame.map(|frame| frame.map_err(Into::into)));
        }
        self.expired
            .as_mut()
            .poll(context)
            .map(|()| Some(Err(io::Error::from(io::ErrorKind::TimedOut).into())))
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

async fn serve_connection(
    stream: TcpStream,
    router: Router,
    limits: Limits,
    stopping: CancellationToken,
) {
    let progress = Arc::new(Progress::new());
    let watched = Watched {
        stream,
        progress: progress.clone(),
    };
    let tracked = progress.clone();
    let service = service_fn(move |request: Request<Incoming>| {
        let router = router.clone();
        let progress = tracked.clone();
        async move {
            let started = progress.serving();
            let request = request.map(|inner| {
                Body::new(TimedBody {
                    inner,
                    expired: Box::pin(sleep_until(started + limits.read)),
                })
            });
            let response = router.oneshot(request).await;
            progress.answered();
            response
        }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(None)
        .max_buf_size(limits.header_bytes + HEADER_SLACK_BYTES)
        .serve_connection(TokioIo::new(watched), service);
    tokio::pin!(connection);
    let overdue = progress.overdue(&limits);
    tokio::pin!(overdue);
    let mut draining = false;
    loop {
        tokio::select! {
            outcome = &mut connection => {
                if let Err(error) = outcome {
                    tracing::debug!(%error, "Connection ended");
                }
                return;
            }
            () = &mut overdue => return,
            () = stopping.cancelled(), if !draining => {
                draining = true;
                connection.as_mut().graceful_shutdown();
            }
        }
    }
}

async fn serve(
    listener: TcpListener,
    router: Router,
    limits: Limits,
    stop: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let stopping = CancellationToken::new();
    let mut connections = JoinSet::new();
    let mut pause = Duration::from_millis(5);
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    pause = Duration::from_millis(5);
                    connections.spawn(serve_connection(
                        stream,
                        router.clone(),
                        limits,
                        stopping.clone(),
                    ));
                }
                Err(error) => {
                    tracing::error!(%error, "Accept failed, retrying");
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(LONGEST_ACCEPT_PAUSE);
                }
            },
            Some(_) = connections.join_next() => {}
        }
    }
    drop(listener);
    stopping.cancel();
    let drained = async { while connections.join_next().await.is_some() {} };
    timeout(limits.shutdown, drained)
        .await
        .context("context deadline exceeded")
}

async fn listen(port: &str) -> anyhow::Result<TcpListener> {
    let bound = match TcpListener::bind(format!("[::]:{port}")).await {
        Err(error) if error.kind() != io::ErrorKind::AddrInUse => {
            TcpListener::bind(format!("0.0.0.0:{port}")).await
        }
        bound => bound,
    };
    bound.with_context(|| format!("listen tcp :{port}"))
}

async fn run() -> anyhow::Result<()> {
    let secret = std::env::var_os("IDENTITY_SERVICE_SECRET")
        .unwrap_or_default()
        .into_encoded_bytes();
    let verifier = Verifier::new(&secret)?;
    let limit = review_limit(&setting("IDENTITY_REVIEW_LIMIT_DAYS"))?;
    let audit_keep = audit_retention(&setting("IDENTITY_AUDIT_RETENTION_DAYS"))?;
    let auto_approve = auto_approve_enabled(&setting("IDENTITY_AUTO_APPROVE"))?;
    let mut compare_faces = face_match_enabled(&setting("IDENTITY_FACE_MATCH"))?;
    if compare_faces && !SELFIE_CHECK_ALLOWED {
        tracing::warn!(
            "IDENTITY_FACE_MATCH is ignored: the selfie comparison is off in every state; see docs/identity/FACE_MATCH_REGIONS.md"
        );
        compare_faces = false;
    }
    let face_states = if compare_faces {
        identity::offered_face_states(&setting("IDENTITY_FACE_MATCH_BLOCKED_STATES"))?
    } else {
        Vec::new()
    };
    let storage = object_store::config_from_lookup(prefixed).context("document bucket")?;
    let Some(storage) = storage else {
        anyhow::bail!(
            "IDENTITY_S3_ENDPOINT, IDENTITY_S3_BUCKET, IDENTITY_S3_ACCESS_KEY_ID and IDENTITY_S3_SECRET_ACCESS_KEY are required"
        );
    };
    anyhow::ensure!(
        storage.bucket != setting("S3_BUCKET"),
        "IDENTITY_S3_BUCKET must be a separate private bucket, not the listing-photo bucket"
    );
    let objects: Arc<dyn Objects> = Arc::new(Documents(S3Store::new(storage)?));

    let config = db::Config::from_env().context("database config")?;
    let started_by = Instant::now() + STARTUP_WAIT;
    let pool = timeout_at(started_by, db::open_with_retry(&config, STARTUP_WAIT))
        .await
        .context("database connection: context deadline exceeded")?
        .context("database connection")?;

    let store = Arc::new(PostgresStore::new(pool.clone()));
    let verifier = verifier.with_nonce_store(store.clone());
    let worker =
        Worker::new(store.clone(), Some(objects.clone()), limit).with_audit_retention(audit_keep);
    let mut service = Service::new(store, Some(objects), Some(Arc::new(DocumentReader::new())))
        .with_auto_approve(auto_approve)
        .with_cleanup(worker.waker());
    tracing::info!(on = auto_approve, "ID check automatic approval");
    if compare_faces {
        let matcher = timeout_at(
            started_by,
            face_match::load(&setting("IDENTITY_FACE_MODEL_DIR")),
        )
        .await
        .context("face comparison: context deadline exceeded")?
        .context("face comparison")?;
        let offered = face_states.len();
        service = service.with_face_comparer(Arc::new(matcher), face_states);
        tracing::info!(states_offered = offered, "Face comparison is on");
    }
    let database = pool.clone();
    let ready: ReadyCheck = Arc::new(move || {
        let database = database.clone();
        Box::pin(async move {
            database.acquire().await?.ping().await?;
            Ok(())
        })
    });
    let handler = HttpHandler::new(Arc::new(service), Arc::new(verifier), Some(ready));

    let mut port = setting("PORT").trim().to_owned();
    if port.is_empty() {
        port = DEFAULT_PORT.to_owned();
    }

    let mut interrupted = signal(SignalKind::interrupt())?;
    let mut terminated = signal(SignalKind::terminate())?;
    let cleanup = tokio::spawn(async move { worker.run().await });
    let stop_cleanup = cleanup.abort_handle();
    let stop = async move {
        tokio::select! {
            _ = interrupted.recv() => {}
            _ = terminated.recv() => {}
        }
        stop_cleanup.abort();
    };

    tracing::info!(port = port.as_str(), "Identity service listening");
    let served = match listen(&port).await {
        Ok(listener) => serve(listener, handler.router(), LIMITS, stop).await,
        Err(error) => Err(error),
    };
    cleanup.abort();
    pool.close().await;
    served
}

#[tokio::main]
async fn main() -> ExitCode {
    logging::configure(None);
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = format!("{error:#}"), "Identity service failed");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::routing::{get, post};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;

    use super::*;

    #[test]
    fn face_comparison_is_off_unless_explicitly_turned_on() {
        for (raw, wanted) in [
            ("", false),
            (" ", false),
            ("false", false),
            ("off", false),
            ("0", false),
            ("true", true),
            ("TRUE", true),
            ("on", true),
            ("1", true),
        ] {
            assert_eq!(face_match_enabled(raw).ok(), Some(wanted), "{raw:?}");
        }
        assert!(
            face_match_enabled("ture").is_err(),
            "a misspelled value must stop the service"
        );
    }

    #[test]
    fn the_selfie_is_off_in_every_state_whatever_the_environment_says() {
        const {
            assert!(
                !SELFIE_CHECK_ALLOWED,
                "the selfie comparison is off by decision (30 Nov 2026); turning it on needs a lawyer's sign-off and an update to docs/identity/FACE_MATCH_REGIONS.md"
            );
        }
    }

    #[test]
    fn day_settings_are_bounded() {
        assert_eq!(review_limit("").ok(), Some(DEFAULT_REVIEW_LIMIT));
        assert_eq!(review_limit(" 90 ").ok(), Some(DAY * 90));
        assert!(review_limit("0").is_err());
        assert!(review_limit("91").is_err());
        assert!(audit_retention("364").is_err());
        assert_eq!(audit_retention("365").ok(), Some(DAY * 365));
        assert_eq!(auto_approve_enabled("").ok(), Some(true));
        assert!(auto_approve_enabled("maybe").is_err());
    }

    const QUICK: Limits = Limits {
        read_header: Duration::from_millis(300),
        read: Duration::from_millis(600),
        write: Duration::from_secs(5),
        idle: Duration::from_millis(900),
        header_bytes: 16 << 10,
        shutdown: Duration::from_secs(5),
    };

    struct Running {
        address: std::net::SocketAddr,
        stop: oneshot::Sender<()>,
        served: tokio::task::JoinHandle<anyhow::Result<()>>,
    }

    async fn running(limits: Limits) -> Running {
        let router = Router::new()
            .route("/health", get(|| async { "ok" }))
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

    #[tokio::test]
    async fn slow_and_idle_connections_are_closed_on_their_own_clocks() {
        let server = running(QUICK).await;
        let begun = Instant::now();
        let mut half = send(&server, b"GET /health HTTP/1.1\r\n").await;
        assert_eq!(everything(&mut half).await, "");
        assert!(begun.elapsed() >= QUICK.read_header);
        assert!(begun.elapsed() < QUICK.idle);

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
    async fn oversized_headers_are_refused() {
        let server = running(QUICK).await;
        let request = format!(
            "GET /health HTTP/1.1\r\nHost: x\r\nX-Big: {}\r\n\r\n",
            "a".repeat(QUICK.header_bytes + HEADER_SLACK_BYTES)
        );
        let mut stream = send(&server, request.as_bytes()).await;
        assert!(everything(&mut stream).await.starts_with("HTTP/1.1 431"));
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
        let outcome = server.served.await.expect("join");
        assert!(outcome.is_err());
    }
}
