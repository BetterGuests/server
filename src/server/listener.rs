use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::Context as _;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, Version, header};
use axum::response::{IntoResponse, Response};
use http_body::{Body as HttpBody, Frame, SizeHint};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;
use tokio::time::{Instant, Sleep, sleep_until, timeout};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use super::mux::unescape;

const HEADER_SLACK_BYTES: usize = 4096;
const MAX_HEADER_COUNT: usize = 1000;
const FIRST_ACCEPT_PAUSE: Duration = Duration::from_millis(5);
const LONGEST_ACCEPT_PAUSE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub read_header: Duration,
    pub read: Duration,
    pub write: Duration,
    pub idle: Duration,
    pub header_bytes: usize,
    pub shutdown: Duration,
}

pub const LIMITS: Limits = Limits {
    read_header: Duration::from_secs(5),
    read: Duration::from_secs(15),
    write: Duration::from_secs(30),
    idle: Duration::from_secs(60),
    header_bytes: 1 << 20,
    shutdown: Duration::from_secs(10),
};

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

fn refused(status: StatusCode, body: &'static str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CONNECTION, "close"),
        ],
        body,
    )
        .into_response()
}

fn head_bytes(request: &Request<Incoming>) -> usize {
    let headers: usize = request
        .headers()
        .iter()
        .map(|(name, value)| name.as_str().len() + value.len() + 4)
        .sum();
    headers + request.method().as_str().len() + request.uri().to_string().len()
}

fn answered_early(request: &Request<Incoming>, limits: &Limits) -> Option<Response> {
    if head_bytes(request) > limits.header_bytes + HEADER_SLACK_BYTES {
        return Some(refused(
            StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
            "431 Request Header Fields Too Large",
        ));
    }
    let bad = |body| Some(refused(StatusCode::BAD_REQUEST, body));
    if unescape(request.uri().path()).is_none() {
        return bad("400 Bad Request");
    }
    let hosts = request.headers().get_all(header::HOST).iter().count();
    if request.version() == Version::HTTP_11 && hosts == 0 {
        return bad("400 Bad Request: missing required Host header");
    }
    if hosts > 1 {
        return bad("400 Bad Request: too many Host headers");
    }
    if request.method() == Method::OPTIONS && request.uri().path() == "*" {
        return Some(StatusCode::OK.into_response());
    }
    None
}

async fn serve_connection(
    stream: TcpStream,
    peer: SocketAddr,
    router: Router,
    limits: Limits,
    stopping: CancellationToken,
    working: mpsc::Sender<()>,
) {
    let progress = Arc::new(Progress::new());
    let watched = Watched {
        stream,
        progress: progress.clone(),
    };
    let tracked = progress.clone();
    let peer = SocketAddr::new(peer.ip().to_canonical(), peer.port());
    let service = service_fn(move |request: Request<Incoming>| {
        let router = router.clone();
        let progress = tracked.clone();
        let working = working.clone();
        async move {
            let started = progress.serving();
            if let Some(response) = answered_early(&request, &limits) {
                progress.answered();
                return Ok::<_, std::convert::Infallible>(response);
            }
            let mut request = request.map(|inner| {
                Body::new(TimedBody {
                    inner,
                    expired: Box::pin(sleep_until(started + limits.read)),
                })
            });
            request.extensions_mut().insert(ConnectInfo(peer));
            let handler = tokio::spawn(async move {
                let response = router.oneshot(request).await;
                drop(working);
                response
            });
            let response = match handler.await {
                Ok(Ok(response)) => response,
                Ok(Err(never)) => match never {},
                Err(error) => {
                    tracing::error!(%error, "Request handler stopped");
                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                }
            };
            progress.answered();
            Ok(response)
        }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(None)
        .max_headers(MAX_HEADER_COUNT)
        .max_buf_size(limits.header_bytes + HEADER_SLACK_BYTES)
        .serve_connection(TokioIo::new(watched), service)
        .with_upgrades();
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

pub async fn serve(
    listener: TcpListener,
    router: Router,
    limits: Limits,
    stop: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let stopping = CancellationToken::new();
    let mut connections = JoinSet::new();
    let (working, mut unfinished) = mpsc::channel::<()>(1);
    let mut pause = FIRST_ACCEPT_PAUSE;
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    pause = FIRST_ACCEPT_PAUSE;
                    connections.spawn(serve_connection(
                        stream,
                        peer,
                        router.clone(),
                        limits,
                        stopping.clone(),
                        working.clone(),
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
    drop(working);
    let drained = async {
        while connections.join_next().await.is_some() {}
        let _ = unfinished.recv().await;
    };
    timeout(limits.shutdown, drained)
        .await
        .context("context deadline exceeded")
}

pub async fn listen(port: &str) -> anyhow::Result<TcpListener> {
    let bound = match TcpListener::bind(format!("[::]:{port}")).await {
        Err(error) if error.kind() != io::ErrorKind::AddrInUse => {
            TcpListener::bind(format!("0.0.0.0:{port}")).await
        }
        bound => bound,
    };
    bound.map_err(|error| match error.kind() {
        io::ErrorKind::AddrInUse => {
            anyhow::anyhow!("listen tcp :{port}: bind: address already in use")
        }
        _ => anyhow::anyhow!("listen tcp :{port}: {error}"),
    })
}

#[cfg(test)]
mod tests;
