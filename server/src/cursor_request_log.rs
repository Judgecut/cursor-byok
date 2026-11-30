use std::{
    collections::HashMap,
    pin::Pin,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, OnceLock, Weak,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header::HeaderValue, Method, Uri},
    middleware::Next,
    response::Response,
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use parking_lot::Mutex;
use tokio::{sync::mpsc, task::JoinHandle, time::MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::store::{
    cursor_requests::{RequestLogSession, RETENTION_MS},
    now_ms, Store,
};

const BATCH_SIZE: usize = 256;
const QUEUE_SIZE: usize = 4096;
const BATCH_INTERVAL: Duration = Duration::from_millis(250);
const HEARTBEAT_INTERVAL_MS: i64 = 5_000;
const PRUNE_INTERVAL_MS: i64 = 60_000;
pub(crate) const LINK_HEADER: &str = "x-byok-cursor-request-log";

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub id: String,
    pub parent_id: Option<String>,
    pub started_at_ms: i64,
    pub source: &'static str,
    pub kind: &'static str,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub method: Option<String>,
    pub route: Option<String>,
    pub outcome: &'static str,
    pub status: Option<u16>,
    pub headers_ms: Option<i64>,
    pub connected_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub error_category: Option<&'static str>,
    pub uploaded_bytes: Option<i64>,
    pub downloaded_bytes: Option<i64>,
    pub model_key: Option<String>,
    pub model_key_kind: Option<&'static str>,
    pub revision: i64,
}

#[derive(Clone, Default)]
pub(crate) struct CursorRequestLogs(Arc<Shared>);

struct Shared {
    sender: OnceLock<mpsc::Sender<Snapshot>>,
    session: Mutex<Option<RequestLogSession>>,
    links: Mutex<HashMap<String, Weak<Observation>>>,
    active: Mutex<Option<HashMap<String, Weak<Observation>>>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            sender: OnceLock::new(),
            session: Mutex::new(None),
            links: Mutex::new(HashMap::new()),
            active: Mutex::new(Some(HashMap::new())),
        }
    }
}

pub(crate) struct Writer {
    logs: CursorRequestLogs,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Writer {
    pub(crate) async fn stop(mut self) {
        let active = self.logs.0.active.lock().take();
        for observation in active.into_iter().flat_map(HashMap::into_values) {
            if let Some(observation) = observation.upgrade() {
                Tracker(observation).update(Snapshot::interrupt);
            }
        }
        self.stop.cancel();
        if tokio::time::timeout(Duration::from_secs(3), &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl CursorRequestLogs {
    pub(crate) fn start(&self, store: Store) -> Writer {
        let (sender, receiver) = mpsc::channel(QUEUE_SIZE);
        *self.0.session.lock() = Some(RequestLogSession {
            id: uuid::Uuid::new_v4().to_string(),
            started_at_ms: now_ms(),
            heartbeat_at_ms: None,
            ended_at_ms: None,
            dropped_events: 0,
            first_loss_at_ms: None,
            last_loss_at_ms: None,
        });
        assert!(
            self.0.sender.set(sender).is_ok(),
            "request log writer already started"
        );
        let stop = CancellationToken::new();
        let task = tokio::spawn(self.clone().write(store, receiver, stop.clone()));
        Writer {
            logs: self.clone(),
            stop,
            task,
        }
    }

    pub(crate) fn current_session(&self) -> Option<RequestLogSession> {
        self.0.session.lock().clone()
    }

    pub(crate) fn begin(
        &self,
        source: &'static str,
        kind: &'static str,
        parent: Option<String>,
        method: &Method,
        uri: &Uri,
        port: Option<u16>,
    ) -> Option<Tracker> {
        self.0.sender.get()?;
        let entry = Snapshot {
            id: uuid::Uuid::new_v4().to_string(),
            parent_id: parent,
            started_at_ms: now_ms(),
            source,
            kind,
            host: uri.host().and_then(normalize_host),
            port: uri.port_u16().or(port),
            method: method
                .as_str()
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'-')
                .then(|| method.as_str())
                .filter(|method| method.len() <= 16)
                .map(str::to_owned),
            route: (kind != "connect" && crate::local_app::known_cursor_request_path(uri.path()))
                .then(|| uri.path().to_owned()),
            outcome: "pending",
            status: None,
            headers_ms: None,
            connected_ms: None,
            duration_ms: None,
            error_category: None,
            uploaded_bytes: (kind == "http").then_some(0),
            downloaded_bytes: (kind == "http").then_some(0),
            model_key: None,
            model_key_kind: None,
            revision: 0,
        };
        let mut active = self.0.active.lock();
        let active = active.as_mut()?;
        let observation = Arc::new(Observation {
            logs: self.clone(),
            started: Instant::now(),
            entry: Mutex::new(entry.clone()),
            link_token: OnceLock::new(),
            traffic_snapshot_ms: AtomicI64::new(-1_000),
        });
        active.insert(entry.id.clone(), Arc::downgrade(&observation));
        self.enqueue(entry);
        Some(Tracker(observation))
    }

    fn enqueue(&self, entry: Snapshot) {
        if let Some(sender) = self.0.sender.get() {
            if let Err(error) = sender.try_send(entry) {
                self.note_loss(1, error.into_inner().started_at_ms);
            }
        }
    }

    fn note_loss(&self, events: i64, earliest_request_ms: i64) {
        if events > 0 {
            let at = now_ms();
            if let Some(session) = self.0.session.lock().as_mut() {
                session.dropped_events = session.dropped_events.saturating_add(events);
                let affected_from = earliest_request_ms.min(at);
                session.first_loss_at_ms = Some(
                    session
                        .first_loss_at_ms
                        .map_or(affected_from, |first| first.min(affected_from)),
                );
                session.last_loss_at_ms =
                    Some(session.last_loss_at_ms.map_or(at, |last| last.max(at)));
            }
        }
    }

    async fn write(
        self,
        store: Store,
        mut receiver: mpsc::Receiver<Snapshot>,
        stop: CancellationToken,
    ) {
        let mut interval = tokio::time::interval(BATCH_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut batch = Vec::with_capacity(BATCH_SIZE);
        let mut heartbeat = None;
        let mut next_prune = 0;
        let mut floor = i64::MIN;
        let mut failed = false;

        loop {
            let stopping = tokio::select! {
                biased;
                () = stop.cancelled() => true,
                () = async { interval.tick().await; } => false,
                Some(entry) = receiver.recv() => {
                    batch.push(entry);
                    if batch.len() < BATCH_SIZE
                    {
                        continue;
                    }
                    false
                }
            };
            if stopping {
                receiver.close();
            }
            loop {
                while batch.len() < BATCH_SIZE {
                    let Ok(entry) = receiver.try_recv() else {
                        break;
                    };
                    batch.push(entry);
                }
                let at = now_ms();
                let mut session = self
                    .current_session()
                    .expect("request log session initialized");
                let done = stopping && receiver.is_empty();
                if !batch.is_empty()
                    || done
                    || heartbeat.is_none_or(|last| at - last >= HEARTBEAT_INTERVAL_MS)
                    || failed
                {
                    session.heartbeat_at_ms = Some(at);
                    session.ended_at_ms = done.then_some(at);
                    let expired_through = floor.max(at - RETENTION_MS);
                    match store
                        .write_cursor_request_logs(&session, &batch, expired_through)
                        .await
                    {
                        Ok(()) => {
                            heartbeat = Some(at);
                            if let Some(live) = self.0.session.lock().as_mut() {
                                live.heartbeat_at_ms = Some(at);
                                live.ended_at_ms = session.ended_at_ms;
                            }
                            failed = false;
                        }
                        Err(_) => {
                            if let Some(first) = batch.iter().map(|entry| entry.started_at_ms).min()
                            {
                                self.note_loss(batch.len() as i64, first);
                            }
                            if !failed {
                                tracing::warn!("Cursor request log database write failed");
                            }
                            failed = true;
                        }
                    }
                    batch.clear();
                }
                if done {
                    return;
                }
                if !stopping {
                    if !failed && at >= next_prune {
                        next_prune = at + PRUNE_INTERVAL_MS;
                        match store
                            .prune_cursor_request_logs(at - RETENTION_MS, &session.id)
                            .await
                        {
                            Ok(pruned) => floor = pruned.unwrap_or(i64::MIN),
                            Err(_) => tracing::warn!("Cursor request log cleanup failed"),
                        }
                    }
                    break;
                }
            }
        }
    }
}

struct Observation {
    logs: CursorRequestLogs,
    started: Instant,
    entry: Mutex<Snapshot>,
    link_token: OnceLock<String>,
    traffic_snapshot_ms: AtomicI64,
}

impl Drop for Observation {
    fn drop(&mut self) {
        let entry = self.entry.get_mut();
        if let Some(token) = self.link_token.get() {
            self.logs.0.links.lock().remove(token);
        }
        if entry.interrupt(elapsed_ms(self.started)) {
            entry.revision += 1;
            self.logs.enqueue(entry.clone());
        }
        if let Some(active) = self.logs.0.active.lock().as_mut() {
            active.remove(&entry.id);
        }
    }
}

impl Snapshot {
    fn interrupt(&mut self, elapsed: i64) -> bool {
        if self.duration_ms.is_some() {
            return false;
        }
        self.outcome = "interrupted";
        self.error_category = Some("interrupted");
        self.duration_ms = Some(elapsed);
        true
    }
}

#[derive(Clone)]
pub(crate) struct Tracker(Arc<Observation>);

impl Tracker {
    pub(crate) fn link_header(&self) -> HeaderValue {
        let token = self.0.link_token.get_or_init(|| {
            let token = uuid::Uuid::new_v4().to_string();
            self.0
                .logs
                .0
                .links
                .lock()
                .insert(token.clone(), Arc::downgrade(&self.0));
            token
        });
        HeaderValue::from_str(token).expect("UUID is a valid header")
    }

    fn update(&self, update: impl FnOnce(&mut Snapshot, i64) -> bool) {
        let mut entry = self.0.entry.lock();
        if update(&mut entry, elapsed_ms(self.0.started)) {
            entry.revision += 1;
            self.0.logs.enqueue(entry.clone());
        }
    }

    pub(crate) fn headers(&self, status: u16) {
        self.update(|entry, elapsed| {
            if entry.duration_ms.is_some() {
                return false;
            }
            entry.outcome = "headers";
            entry.status = Some(status);
            entry.headers_ms = Some(elapsed);
            true
        });
    }

    pub(crate) fn connected(&self) {
        self.update(|entry, elapsed| {
            if entry.duration_ms.is_some() {
                return false;
            }
            entry.outcome = "connected";
            entry.connected_ms = Some(elapsed);
            entry.uploaded_bytes = Some(0);
            entry.downloaded_bytes = Some(0);
            true
        });
    }

    pub(crate) fn count_bytes(&self, direction: TrafficDirection, count: usize) {
        if count == 0 {
            return;
        }
        self.update(|entry, elapsed| {
            let total = match direction {
                TrafficDirection::Upload => &mut entry.uploaded_bytes,
                TrafficDirection::Download => &mut entry.downloaded_bytes,
            }
            .get_or_insert(0);
            *total = total.saturating_add(i64::try_from(count).unwrap_or(i64::MAX));
            if entry.duration_ms.is_some()
                || elapsed - self.0.traffic_snapshot_ms.load(Ordering::Relaxed) >= 1_000
            {
                self.0.traffic_snapshot_ms.store(elapsed, Ordering::Relaxed);
                true
            } else {
                false
            }
        });
    }

    pub(crate) fn tunnel_traffic(&self, uploaded: u64, downloaded: u64) {
        self.update(|entry, _| {
            let uploaded = Some(i64::try_from(uploaded).unwrap_or(i64::MAX));
            let downloaded = Some(i64::try_from(downloaded).unwrap_or(i64::MAX));
            if entry.uploaded_bytes == uploaded && entry.downloaded_bytes == downloaded {
                return false;
            }
            entry.uploaded_bytes = uploaded;
            entry.downloaded_bytes = downloaded;
            true
        });
    }

    pub(crate) fn intercepted(&self) {
        self.update(|entry, _| {
            if entry.duration_ms.is_some() {
                return false;
            }
            entry.outcome = "intercepted";
            true
        });
    }

    pub(crate) fn finish(
        &self,
        error: Option<&'static str>,
        status: Option<u16>,
        bytes: Option<(u64, u64)>,
    ) {
        self.update(|entry, elapsed| {
            if entry.duration_ms.is_some() {
                return false;
            }
            entry.outcome = if error.is_some() {
                "failed"
            } else {
                "completed"
            };
            entry.error_category = error;
            entry.status = status.or(entry.status);
            if status.is_some() && entry.headers_ms.is_none() {
                entry.headers_ms = Some(elapsed);
            }
            entry.duration_ms = Some(elapsed);
            if let Some((uploaded, downloaded)) = bytes {
                entry.uploaded_bytes = Some(uploaded.min(i64::MAX as u64) as i64);
                entry.downloaded_bytes = Some(downloaded.min(i64::MAX as u64) as i64);
            }
            true
        });
    }

    fn model(&self, key: &str, kind: &'static str) {
        if !key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        {
            self.update(|entry, _| {
                entry.model_key = Some(key.to_owned());
                entry.model_key_kind = Some(kind);
                true
            });
        }
    }
}

#[derive(Clone)]
pub(crate) struct RequestLogContext {
    logs: CursorRequestLogs,
    parent: Option<Tracker>,
}

impl RequestLogContext {
    pub(crate) fn begin_forward(
        &self,
        method: &Method,
        uri: &Uri,
        port: Option<u16>,
    ) -> Option<Tracker> {
        let parent = self
            .parent
            .as_ref()
            .map(|tracker| tracker.0.entry.lock().id.clone());
        let source = if parent.is_some() {
            "backend_forward"
        } else {
            "backend_direct"
        };
        self.logs.begin(source, "http", parent, method, uri, port)
    }
}

pub(crate) fn associate_model(extensions: &axum::http::Extensions, key: &str, kind: &'static str) {
    if let Some(parent) = extensions
        .get::<RequestLogContext>()
        .and_then(|context| context.parent.as_ref())
    {
        parent.model(key, kind);
    }
}

pub(crate) async fn receive_link(
    State(logs): State<CursorRequestLogs>,
    mut request: Request,
    next: Next,
) -> Response {
    let parent = request.headers_mut().remove(LINK_HEADER).and_then(|value| {
        let mut links = logs.0.links.lock();
        links
            .remove(value.to_str().ok()?)
            .and_then(|entry| entry.upgrade())
            .map(Tracker)
    });
    request
        .extensions_mut()
        .insert(RequestLogContext { logs, parent });
    next.run(request).await
}

pub(crate) fn normalize_host(host: &str) -> Option<String> {
    let host = host.trim_end_matches('.');
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if host.parse::<std::net::Ipv6Addr>().is_ok()
        || (!host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte)))
    {
        Some(host.to_ascii_lowercase())
    } else {
        None
    }
}

pub(crate) fn scheme_port(uri: &Uri) -> Option<u16> {
    match uri.scheme_str() {
        Some("http" | "ws") => Some(80),
        Some("https" | "wss") => Some(443),
        _ => None,
    }
}

fn elapsed_ms(start: Instant) -> i64 {
    start.elapsed().as_millis().min(i64::MAX as u128) as i64
}

struct ObservedBody<B> {
    body: B,
    tracker: Option<Tracker>,
    remaining: Option<u64>,
    direction: TrafficDirection,
}

#[derive(Clone, Copy)]
pub(crate) enum TrafficDirection {
    Upload,
    Download,
}

impl<B: HttpBody<Data = bytes::Bytes> + Unpin> HttpBody for ObservedBody<B> {
    type Data = bytes::Bytes;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        if let Poll::Ready(Some(Ok(data))) = &frame {
            if let Some(data) = data.data_ref() {
                if let Some(tracker) = &self.tracker {
                    tracker.count_bytes(self.direction, data.len());
                }
                if let Some(remaining) = self.remaining {
                    self.remaining = remaining.checked_sub(data.len() as u64);
                }
            }
        }
        if matches!(self.direction, TrafficDirection::Upload) {
            return frame;
        }
        let end = match &frame {
            Poll::Ready(Some(Err(_))) => Some(Some("response_body")),
            Poll::Ready(None) => Some(None),
            Poll::Ready(Some(Ok(_))) if self.body.is_end_stream() || self.remaining == Some(0) => {
                Some(None)
            }
            _ => None,
        };
        if let Some(error) = end {
            if let Some(tracker) = self.tracker.take() {
                tracker.finish(error, None, None);
            }
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

pub(crate) fn observe_proxy_body(
    body: hudsucker::Body,
    tracker: Tracker,
    fixed_length: bool,
) -> hudsucker::Body {
    let remaining = if fixed_length {
        body.size_hint().exact()
    } else {
        None
    };
    if body.is_end_stream() || remaining == Some(0) {
        tracker.finish(None, None, None);
        return body;
    }
    hudsucker::Body::from(http_body_util::BodyExt::boxed(ObservedBody {
        body,
        tracker: Some(tracker),
        remaining,
        direction: TrafficDirection::Download,
    }))
}

pub(crate) fn observe_backend_body(body: Body, tracker: Tracker, remaining: Option<u64>) -> Body {
    if body.is_end_stream() || remaining == Some(0) {
        tracker.finish(None, None, None);
        return body;
    }
    Body::new(ObservedBody {
        body,
        tracker: Some(tracker),
        remaining,
        direction: TrafficDirection::Download,
    })
}

pub(crate) fn observe_proxy_upload(body: hudsucker::Body, tracker: Tracker) -> hudsucker::Body {
    if body.is_end_stream() {
        return body;
    }
    hudsucker::Body::from(http_body_util::BodyExt::boxed(ObservedBody {
        body,
        tracker: Some(tracker),
        remaining: None,
        direction: TrafficDirection::Upload,
    }))
}

pub(crate) fn observe_backend_upload(body: Body, tracker: &Option<Tracker>) -> Body {
    match tracker {
        Some(tracker) if !body.is_end_stream() => Body::new(ObservedBody {
            body,
            tracker: Some(tracker.clone()),
            remaining: None,
            direction: TrafficDirection::Upload,
        }),
        _ => body,
    }
}

pub(crate) fn observe_buffered_upload(
    body: bytes::Bytes,
    tracker: Option<&Tracker>,
) -> reqwest::Body {
    match tracker {
        Some(tracker) if !body.is_empty() => reqwest::Body::wrap(ObservedBody {
            body: http_body_util::Full::new(body),
            tracker: Some(tracker.clone()),
            remaining: None,
            direction: TrafficDirection::Upload,
        }),
        _ => body.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::cursor_requests::RequestLogFilter;
    use futures_util::StreamExt;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn request_log_writer_persists_queue_and_storage_loss_and_stream_interruption() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        sqlx::query("ALTER TABLE cursor_request_logs RENAME TO unavailable_logs")
            .execute(store.pool())
            .await
            .unwrap();
        let logs = CursorRequestLogs::default();
        let writer = logs.start(store.clone());
        let uri = "https://example.test/private?secret=test-value"
            .parse()
            .unwrap();
        let mut requests = Vec::new();
        for _ in 0..=QUEUE_SIZE {
            requests.push(
                logs.begin("proxy_direct", "http", None, &Method::GET, &uri, Some(443))
                    .unwrap(),
            );
        }
        assert_eq!(logs.current_session().unwrap().dropped_events, 1);
        tokio::time::timeout(Duration::from_secs(5), async {
            while logs.current_session().unwrap().dropped_events <= 1 {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
        sqlx::query("ALTER TABLE unavailable_logs RENAME TO cursor_request_logs")
            .execute(store.pool())
            .await
            .unwrap();

        let stream_uri = "https://stream.example.test/private?secret=test-value"
            .parse()
            .unwrap();
        let tracker = logs
            .begin(
                "proxy_direct",
                "http",
                None,
                &Method::GET,
                &stream_uri,
                Some(443),
            )
            .unwrap();
        tracker.headers(200);
        let mut response = observe_backend_body(
            Body::from_stream(
                futures_util::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                    b"first",
                ))])
                .chain(futures_util::stream::pending()),
            ),
            tracker,
            None,
        );
        response.frame().await.unwrap().unwrap();
        drop(response);
        writer.stop().await;
        let sessions = store
            .cursor_request_log_sessions(0, i64::MAX)
            .await
            .unwrap();
        assert_eq!(sessions.len(), 1);
        let session = &sessions[0];
        assert!(session.ended_at_ms.is_some());
        assert!(
            session.dropped_events > 1
                && session.first_loss_at_ms.is_some()
                && session.last_loss_at_ms.is_some()
        );
        let interrupted = store
            .cursor_request_logs(RequestLogFilter {
                start_ms: 0,
                end_ms: i64::MAX,
                host: Some("stream.example.test".into()),
                kind: Some("http".into()),
                outcome: Some("interrupted".into()),
                before: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(interrupted.len(), 1);
        assert_eq!(interrupted[0].status, Some(200));
        assert_eq!(interrupted[0].downloaded_bytes, Some(5));
        assert!(interrupted[0].route.is_none());
        drop(requests);
    }
}
