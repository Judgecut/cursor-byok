//! Measures Cursor and BYOK uploads and applies the per-host burst policy.
use std::{
    collections::{HashMap, VecDeque},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use axum::http::StatusCode;
use http_body::{Body, Frame, SizeHint};
use hudsucker::UploadMeter;
use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::broadcast;

use crate::{
    cursor_request_log::{normalize_host, Tracker, TrafficDirection},
    store::{now_ms, Store, UploadLimits},
    Error, Result,
};

const MIB: i64 = 1024 * 1024;
const MINUTE_MS: i64 = 60_000;
const COOLDOWN_MS: i64 = 5 * MINUTE_MS;
const HISTORY_MS: i64 = 14 * 24 * 60 * MINUTE_MS;

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct UploadBlock {
    pub host: String,
    pub at_ms: i64,
    pub retry_at_ms: i64,
    pub attempted_bytes: i64,
    pub limit_bytes: i64,
    pub reason: String,
    pub blocked: bool,
}

#[derive(Default)]
struct HostWindow {
    samples: VecDeque<(i64, i64)>,
    total: i64,
    blocked_until: i64,
    warning_until: i64,
}

impl HostWindow {
    fn prune(&mut self, now: i64) {
        while self
            .samples
            .front()
            .is_some_and(|(at, _)| *at <= now - MINUTE_MS)
        {
            if let Some((_, bytes)) = self.samples.pop_front() {
                self.total -= bytes;
            }
        }
    }

    fn add(&mut self, now: i64, bytes: i64) {
        if let Some((_, total)) = self.samples.back_mut().filter(|(at, _)| *at == now) {
            *total += bytes;
        } else {
            self.samples.push_back((now, bytes));
        }
        self.total += bytes;
    }
}

struct WindowState {
    limits: UploadLimits,
    hosts: HashMap<String, HostWindow>,
    next_prune_at: i64,
}

#[derive(Clone)]
pub(crate) struct UploadGuard {
    store: Store,
    state: Arc<Mutex<WindowState>>,
    save_lock: Arc<tokio::sync::Mutex<()>>,
    alerts: broadcast::Sender<UploadBlock>,
}

impl UploadGuard {
    pub(crate) async fn load(store: Store) -> Result<Self> {
        let limits = store.upload_limits().await?;
        let (alerts, _) = broadcast::channel(64);
        let mut hosts = HashMap::new();
        if limits.enabled {
            let active: Vec<(String, i64)> = sqlx::query_as(
                "SELECT host, MAX(retry_at_ms) FROM cursor_upload_blocks
                 WHERE reason = 'burst' AND retry_at_ms > ?
                 AND at_ms >= COALESCE((SELECT updated_at_ms FROM service_settings WHERE setting_key = 'cursor_upload_policy'), 0)
                 GROUP BY host",
            ).bind(now_ms()).fetch_all(store.pool()).await?;
            for (host, blocked_until) in active {
                hosts.insert(
                    host,
                    HostWindow {
                        blocked_until,
                        ..HostWindow::default()
                    },
                );
            }
        }
        Ok(Self {
            store,
            state: Arc::new(Mutex::new(WindowState {
                limits,
                hosts,
                next_prune_at: 0,
            })),
            save_lock: Arc::new(tokio::sync::Mutex::new(())),
            alerts,
        })
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<UploadBlock> {
        self.alerts.subscribe()
    }

    pub(crate) async fn save_limits(&self, limits: UploadLimits) -> Result<UploadLimits> {
        let _save = self.save_lock.lock().await;
        if self.state.lock().limits == limits {
            return Ok(limits);
        }
        let limits = self.store.set_upload_limits(limits).await?;
        let mut state = self.state.lock();
        state.limits = limits;
        for host in state.hosts.values_mut() {
            host.blocked_until = 0;
            host.warning_until = 0;
        }
        Ok(limits)
    }

    pub(crate) fn meter(&self, host: &str) -> Option<UploadMeter> {
        let host = normalize_host(host)?;
        let guard = self.clone();
        Some(Arc::new(move |bytes| guard.observe(&host, bytes)))
    }

    pub(crate) fn prepare_request(&self, request: &mut reqwest::Request) -> Result<()> {
        self.prepare_forward(request, None)
    }

    pub(crate) fn prepare_forward(
        &self,
        request: &mut reqwest::Request,
        tracker: Option<&Tracker>,
    ) -> Result<()> {
        let Some(meter) = request.url().host_str().and_then(|host| self.meter(host)) else {
            return Ok(());
        };
        if let Some(body) = request
            .body_mut()
            .as_mut()
            .filter(|body| !body.is_end_stream())
        {
            if !meter(0) {
                return Err(upload_denied());
            }
            let source = std::mem::replace(body, reqwest::Body::from(bytes::Bytes::new()));
            let mut metered = MeteredBody::new(source, meter);
            metered.tracker = tracker.cloned();
            *body = reqwest::Body::wrap(metered);
        }
        Ok(())
    }

    fn observe(&self, host: &str, bytes: usize) -> bool {
        let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
        let (allowed, event) = self.observe_at(host, bytes, now_ms());
        if let Some(event) = event {
            let _ = self.alerts.send(event.clone());
            tracing::warn!(host = %event.host, window_bytes = event.attempted_bytes, limit_bytes = event.limit_bytes, blocked = event.blocked, "Cursor BYOK upload threshold exceeded");
            let store = self.store.clone();
            tokio::spawn(async move {
                if let Err(error) = store_event(&store, &event).await {
                    tracing::warn!(%error, "Could not persist Cursor upload threshold event");
                }
            });
        }
        allowed
    }

    fn observe_at(&self, host: &str, bytes: i64, now: i64) -> (bool, Option<UploadBlock>) {
        let mut state = self.state.lock();
        let limits = state.limits;
        if now >= state.next_prune_at {
            state.next_prune_at = now + MINUTE_MS;
            state.hosts.retain(|_, window| {
                window.prune(now);
                window.total > 0 || window.blocked_until > now || window.warning_until > now
            });
        }
        if bytes == 0 {
            let blocked = limits.enabled
                && state
                    .hosts
                    .get(host)
                    .is_some_and(|window| window.blocked_until > now);
            return (!blocked, None);
        }
        let window = state.hosts.entry(host.to_owned()).or_default();
        if limits.enabled && window.blocked_until > now {
            return (false, None);
        }
        window.prune(now);
        let prospective = window.total.saturating_add(bytes);
        let limit = i64::from(limits.threshold_mib) * MIB;
        if prospective <= limit {
            window.add(now, bytes);
            return (true, None);
        }

        let (blocked, until, reason) = if limits.enabled {
            window.blocked_until = now + COOLDOWN_MS;
            (true, window.blocked_until, "burst")
        } else {
            window.add(now, bytes.min(i64::MAX - window.total));
            if window.warning_until > now {
                return (true, None);
            }
            window.warning_until = now + MINUTE_MS;
            (false, now, "monitor")
        };
        (
            !blocked,
            Some(UploadBlock {
                host: host.to_owned(),
                at_ms: now,
                retry_at_ms: until,
                attempted_bytes: prospective,
                limit_bytes: limit,
                reason: reason.to_owned(),
                blocked,
            }),
        )
    }
}

async fn store_event(store: &Store, event: &UploadBlock) -> Result<()> {
    let mut tx = store.pool().begin().await?;
    sqlx::query("DELETE FROM cursor_upload_blocks WHERE at_ms <= ?")
        .bind(event.at_ms - HISTORY_MS)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO cursor_upload_blocks (host, at_ms, retry_at_ms, attempted_bytes, limit_bytes, reason)
         VALUES (?, ?, ?, ?, ?, ?)",
    ).bind(&event.host).bind(event.at_ms).bind(event.retry_at_ms).bind(event.attempted_bytes)
        .bind(event.limit_bytes).bind(&event.reason).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) struct MeteredBody<B> {
    inner: B,
    meter: UploadMeter,
    tracker: Option<Tracker>,
}

impl<B> MeteredBody<B> {
    pub(crate) fn new(inner: B, meter: UploadMeter) -> Self {
        Self {
            inner,
            meter,
            tracker: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("upload threshold exceeded")]
pub(crate) struct UploadThreshold;

impl<B> Body for MeteredBody<B>
where
    B: Body<Data = bytes::Bytes> + Unpin,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Data = bytes::Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Self::Data>, Self::Error>>> {
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    if !(self.meter)(data.len()) {
                        return Poll::Ready(Some(Err(Box::new(UploadThreshold))));
                    }
                    if let Some(tracker) = &self.tracker {
                        tracker.count_bytes(TrafficDirection::Upload, data.len());
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(error.into()))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

pub(crate) async fn upload_blocks(
    store: &Store,
    from: i64,
    through: i64,
    host: Option<&str>,
) -> Result<Vec<UploadBlock>> {
    Ok(sqlx::query_as(
        "SELECT host, at_ms, retry_at_ms, attempted_bytes, limit_bytes, reason, reason <> 'monitor' AS blocked
         FROM cursor_upload_blocks WHERE at_ms BETWEEN ? AND ? AND (? IS NULL OR host = ?)
         ORDER BY at_ms DESC, id DESC LIMIT 50",
    ).bind(from).bind(through).bind(host).bind(host).fetch_all(store.pool()).await?)
}

pub(crate) fn upload_denied() -> Error {
    Error::Egress {
        status: StatusCode::TOO_MANY_REQUESTS,
        reason: "upload threshold exceeded",
    }
}

pub(crate) fn was_limited(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if error.is::<UploadThreshold>()
            || error
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::get_ref)
                .is_some_and(|inner| inner.is::<UploadThreshold>())
        {
            return true;
        }
        cause = error.source();
    }
    false
}

pub(crate) fn request_error(error: reqwest::Error) -> Error {
    if was_limited(&error) {
        upload_denied()
    } else {
        Error::Http(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn monitor_is_the_default_and_the_breaker_stays_opt_in() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let guard = UploadGuard::load(store.clone()).await.unwrap();
        assert_eq!(
            store.upload_limits().await.unwrap(),
            UploadLimits {
                enabled: false,
                threshold_mib: 128
            }
        );
        let now = now_ms();
        let host = "supplier.example";
        assert!(guard.observe_at(host, 128 * MIB, now).0);
        let (allowed, event) = guard.observe_at(host, 1, now + 1);
        assert!(allowed);
        let event = event.unwrap();
        assert!(!event.blocked);
        assert_eq!(event.reason, "monitor");
        assert_eq!(event.attempted_bytes, 128 * MIB + 1);
        assert!(guard.observe_at(host, 1, now + 2).1.is_none());
        assert!(guard.observe_at(host, 0, now + 2).0);

        guard
            .save_limits(UploadLimits {
                enabled: true,
                threshold_mib: 128,
            })
            .await
            .unwrap();
        let after_save = now_ms();
        let (allowed, event) = guard.observe_at(host, 1, after_save);
        assert!(!allowed);
        let event = event.unwrap();
        assert!(event.blocked);
        assert_eq!(event.reason, "burst");
        assert_eq!(event.attempted_bytes, 128 * MIB + 3);
        assert!(guard.observe_at("other.example", 128 * MIB, after_save).0);
        assert!(guard.observe_at(host, 0, after_save).1.is_none());

        store_event(&store, &event).await.unwrap();
        let restored = UploadGuard::load(store.clone()).await.unwrap();
        assert!(!restored.observe_at(host, 0, now_ms()).0);

        guard
            .save_limits(UploadLimits {
                enabled: false,
                threshold_mib: 128,
            })
            .await
            .unwrap();
        assert!(guard.observe_at(host, 0, after_save + 1).0);
        assert!(guard.observe_at(host, 1, after_save + 2).0);

        let events = upload_blocks(&store, after_save, after_save + 6, Some(host))
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].blocked);
    }

    #[tokio::test]
    async fn metered_body_stops_on_the_frame_that_would_cross_the_threshold() {
        use http_body_util::{BodyExt, Full};
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let guard = UploadGuard::load(store).await.unwrap();
        guard
            .save_limits(UploadLimits {
                enabled: true,
                threshold_mib: 1,
            })
            .await
            .unwrap();
        let meter = guard.meter("upload.example").unwrap();
        let mut body = MeteredBody::new(
            Full::new(bytes::Bytes::from(vec![0_u8; MIB as usize])),
            meter.clone(),
        );
        assert_eq!(
            body.frame()
                .await
                .unwrap()
                .unwrap()
                .data_ref()
                .unwrap()
                .len(),
            MIB as usize
        );
        let mut excess = MeteredBody::new(Full::new(bytes::Bytes::from_static(b"+")), meter);
        assert!(excess
            .frame()
            .await
            .unwrap()
            .unwrap_err()
            .is::<UploadThreshold>());
    }
}
