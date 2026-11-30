use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};

use crate::{
    cursor_request_log::normalize_host,
    store::{
        cursor_requests::{
            RequestLogFilter, RequestLogRow, RequestLogSession, RequestLogTraffic, RETENTION_MS,
        },
        now_ms,
    },
    Error, Result,
};

use super::ControlService;

const HOUR_MS: i64 = 60 * 60 * 1_000;
const LIVE_TAIL_MS: i64 = 7_500;

#[derive(Deserialize)]
pub(super) struct ListQuery {
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    host: Option<String>,
    kind: Option<String>,
    outcome: Option<String>,
    before: Option<String>,
    limit: Option<i64>,
}

#[derive(Serialize)]
pub(super) struct RequestLogList {
    items: Vec<RequestLogRow>,
    next_cursor: Option<String>,
    coverage: Coverage,
    traffic: RequestLogTraffic,
    upload_blocks: Vec<crate::UploadBlock>,
}

#[derive(Serialize)]
struct Coverage {
    proxy_running: bool,
    checked_through_ms: Option<i64>,
    gaps: Vec<Gap>,
}

#[derive(Serialize)]
struct Gap {
    from_ms: i64,
    through_ms: i64,
    reason: &'static str,
    dropped_events_in_session: Option<i64>,
}

#[derive(Serialize)]
pub(super) struct RequestLogDetail {
    entry: RequestLogRow,
    parent: Option<RequestLogRow>,
    forwards: Vec<RequestLogRow>,
    call_ids: Vec<String>,
}

pub(super) async fn list(
    State(service): State<ControlService>,
    Query(query): Query<ListQuery>,
) -> Result<Json<RequestLogList>> {
    let now = now_ms();
    let end = query.end_ms.unwrap_or(now).min(now);
    let start = query.start_ms.unwrap_or(end - HOUR_MS);
    if start < 0 || start > end {
        return Err(Error::Protocol("invalid request log time range".into()));
    }
    let host = query
        .host
        .as_deref()
        .map(|host| {
            normalize_host(host.trim())
                .ok_or_else(|| Error::Protocol("invalid request log host".into()))
        })
        .transpose()?;
    if query
        .kind
        .as_deref()
        .is_some_and(|kind| !matches!(kind, "http" | "connect" | "websocket"))
        || query.outcome.as_deref().is_some_and(|outcome| {
            !matches!(
                outcome,
                "in_progress" | "completed" | "failed" | "http_error" | "interrupted"
            )
        })
    {
        return Err(Error::Protocol("invalid request log filter".into()));
    }
    let before = query.before.as_deref().map(decode_cursor).transpose()?;
    let limit = query.limit.unwrap_or(100).clamp(1, 200);
    let store = service.request_log_store();
    let retained_from = (now - RETENTION_MS).max(
        store
            .cursor_request_log_cutoff()
            .await?
            .unwrap_or_default()
            .saturating_add(1),
    );
    let filter = RequestLogFilter {
        start_ms: start.max(retained_from),
        end_ms: end,
        host,
        kind: query.kind,
        outcome: query.outcome,
        before,
        limit: limit + 1,
    };
    let traffic = store.cursor_request_log_traffic(&filter).await?;
    let upload_blocks = crate::egress::upload_blocks(
        store,
        filter.start_ms,
        filter.end_ms,
        filter.host.as_deref(),
    )
    .await?;
    let mut items = store.cursor_request_logs(filter).await?;
    let next_cursor = if items.len() > limit as usize {
        items.pop();
        items
            .last()
            .map(|entry| format!("{}:{}", entry.started_at_ms, entry.id))
    } else {
        None
    };
    let mut sessions = store
        .cursor_request_log_sessions(start.max(retained_from), end)
        .await?;
    let harness = service.cursor_harness();
    let current = harness.request_logs().current_session();
    if let Some(session) = current
        .as_ref()
        .filter(|session| session.started_at_ms <= end)
    {
        sessions.retain(|row| row.id != session.id);
        sessions.push(session.clone());
    }
    let mut coverage = coverage(start, end, now, retained_from, sessions, current.as_ref());
    coverage.proxy_running = harness.proxy_port().await.is_some();
    Ok(Json(RequestLogList {
        items,
        next_cursor,
        coverage,
        traffic,
        upload_blocks,
    }))
}

pub(super) async fn detail(
    State(service): State<ControlService>,
    Path(id): Path<String>,
) -> Result<std::result::Result<Json<RequestLogDetail>, StatusCode>> {
    let store = service.request_log_store();
    let Some(entry) = store.cursor_request_log(&id).await? else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };
    let parent = if let Some(parent_id) = &entry.parent_id {
        store.cursor_request_log(parent_id).await?
    } else {
        None
    };
    let forwards = store
        .cursor_request_log_children(
            parent
                .as_ref()
                .map_or(entry.id.as_str(), |parent| &parent.id),
        )
        .await?;
    let call_ids = store
        .cursor_request_log_calls(parent.as_ref().unwrap_or(&entry))
        .await?;
    Ok(Ok(Json(RequestLogDetail {
        entry,
        parent,
        forwards,
        call_ids,
    })))
}

fn decode_cursor(value: &str) -> Result<(i64, String)> {
    let invalid = || Error::Protocol("invalid request log cursor".into());
    let (timestamp, id) = value.split_once(':').ok_or_else(invalid)?;
    let timestamp = timestamp.parse::<i64>().map_err(|_| invalid())?;
    let id = uuid::Uuid::parse_str(id).map_err(|_| invalid())?;
    Ok((timestamp, id.to_string()))
}

fn coverage(
    start: i64,
    end: i64,
    now: i64,
    retained_from: i64,
    mut sessions: Vec<RequestLogSession>,
    current: Option<&RequestLogSession>,
) -> Coverage {
    let mut gaps = Vec::new();
    if start < retained_from {
        gaps.push(Gap {
            from_ms: start,
            through_ms: end.min(retained_from - 1),
            reason: "expired",
            dropped_events_in_session: None,
        });
    }
    let start = start.max(retained_from);
    let mut next = start;
    sessions.sort_by_key(|session| session.started_at_ms);
    for session in sessions {
        if let Some(heartbeat) = session.heartbeat_at_ms {
            let last_known = heartbeat.min(end);
            if last_known >= start {
                let first_known = session.started_at_ms.max(start);
                if first_known > next {
                    gaps.push(Gap {
                        from_ms: next,
                        through_ms: first_known - 1,
                        reason: "unknown",
                        dropped_events_in_session: None,
                    });
                }
                next = next.max(last_known.saturating_add(1));
            }
        }
        if let (Some(first_loss), Some(last_loss)) =
            (session.first_loss_at_ms, session.last_loss_at_ms)
        {
            let lower = first_loss.max(start);
            let upper = last_loss.min(end);
            if lower <= upper {
                gaps.push(Gap {
                    from_ms: lower,
                    through_ms: upper,
                    reason: "events_lost",
                    dropped_events_in_session: Some(session.dropped_events),
                });
            }
        }
    }
    let live_tail = current
        .filter(|session| session.ended_at_ms.is_none())
        .and_then(|session| session.heartbeat_at_ms)
        .filter(|heartbeat| now - heartbeat <= LIVE_TAIL_MS);
    if next <= end && !live_tail.is_some_and(|heartbeat| next > heartbeat) {
        gaps.push(Gap {
            from_ms: next,
            through_ms: end,
            reason: "unknown",
            dropped_events_in_session: None,
        });
    }
    gaps.sort_by_key(|gap| gap.from_ms);
    Coverage {
        proxy_running: false,
        checked_through_ms: current.and_then(|session| session.heartbeat_at_ms),
        gaps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_tail_is_unknown_and_retention_and_dropped_events_are_visible() {
        let prior = RequestLogSession {
            id: "previous".into(),
            started_at_ms: 10,
            heartbeat_at_ms: Some(30),
            ended_at_ms: None,
            dropped_events: 3,
            first_loss_at_ms: Some(20),
            last_loss_at_ms: Some(22),
        };
        let current = RequestLogSession {
            id: "current".into(),
            started_at_ms: 60,
            heartbeat_at_ms: Some(80),
            ended_at_ms: None,
            dropped_events: 0,
            first_loss_at_ms: None,
            last_loss_at_ms: None,
        };
        let result = coverage(0, 90, 90, 10, vec![prior, current.clone()], Some(&current));
        let gaps: Vec<_> = result
            .gaps
            .iter()
            .map(|gap| (gap.from_ms, gap.through_ms, gap.reason))
            .collect();
        assert_eq!(
            gaps,
            [
                (0, 9, "expired"),
                (20, 22, "events_lost"),
                (31, 59, "unknown")
            ]
        );
        assert_eq!(result.checked_through_ms, Some(80));
    }
}
