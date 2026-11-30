use serde::Serialize;
use sqlx::{FromRow, QueryBuilder, Sqlite};

use crate::{cursor_request_log::Snapshot, Result};

use super::Store;

const RECORD_COLUMNS: &str = "id, parent_id, session_id, started_at_ms, source, kind, host, port, method, route, outcome, status, headers_ms, connected_ms, duration_ms, error_category, uploaded_bytes, downloaded_bytes, model_key, model_key_kind";
pub(crate) const RETENTION_MS: i64 = 14 * 24 * 60 * 60 * 1000;
const MAX_ROWS: i64 = 200_000;

#[derive(Debug, Serialize, FromRow)]
pub(crate) struct RequestLogRow {
    pub id: String,
    pub parent_id: Option<String>,
    pub session_id: String,
    pub started_at_ms: i64,
    pub source: String,
    pub kind: String,
    pub host: Option<String>,
    pub port: Option<i64>,
    pub method: Option<String>,
    pub route: Option<String>,
    pub outcome: String,
    pub status: Option<i64>,
    pub headers_ms: Option<i64>,
    pub connected_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub error_category: Option<String>,
    pub uploaded_bytes: Option<i64>,
    pub downloaded_bytes: Option<i64>,
    #[serde(skip)]
    model_key: Option<String>,
    #[serde(skip)]
    model_key_kind: Option<String>,
}

#[derive(Clone, Debug, Serialize, FromRow)]
pub(crate) struct RequestLogSession {
    pub id: String,
    pub started_at_ms: i64,
    pub heartbeat_at_ms: Option<i64>,
    pub ended_at_ms: Option<i64>,
    pub dropped_events: i64,
    pub first_loss_at_ms: Option<i64>,
    pub last_loss_at_ms: Option<i64>,
}

#[derive(Debug, Serialize, FromRow)]
pub(crate) struct RequestLogTraffic {
    pub uploaded_bytes: i64,
    pub downloaded_bytes: i64,
    pub unmeasured_requests: i64,
}

pub(crate) struct RequestLogFilter {
    pub start_ms: i64,
    pub end_ms: i64,
    pub host: Option<String>,
    pub kind: Option<String>,
    pub outcome: Option<String>,
    pub before: Option<(i64, String)>,
    pub limit: i64,
}

impl Store {
    pub(crate) async fn write_cursor_request_logs(
        &self,
        session: &RequestLogSession,
        records: &[Snapshot],
        expired_through: i64,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO cursor_request_log_sessions
             (id, started_at_ms, heartbeat_at_ms, ended_at_ms, dropped_events, first_loss_at_ms, last_loss_at_ms)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET heartbeat_at_ms = excluded.heartbeat_at_ms, ended_at_ms = excluded.ended_at_ms,
             dropped_events = excluded.dropped_events, first_loss_at_ms = excluded.first_loss_at_ms, last_loss_at_ms = excluded.last_loss_at_ms",
        )
        .bind(&session.id)
        .bind(session.started_at_ms)
        .bind(session.heartbeat_at_ms)
        .bind(session.ended_at_ms)
        .bind(session.dropped_events)
        .bind(session.first_loss_at_ms)
        .bind(session.last_loss_at_ms)
        .execute(&mut *tx)
        .await?;
        if let Some(mut query) = request_log_batch(records, &session.id, expired_through) {
            query.build().persistent(false).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn cursor_request_log_cutoff(&self) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT pruned_through_ms FROM cursor_request_log_retention WHERE id = 1",
        )
        .fetch_one(&self.pool)
        .await?)
    }

    pub(crate) async fn prune_cursor_request_logs(
        &self,
        expires_at: i64,
        session_id: &str,
    ) -> Result<Option<i64>> {
        let excess = sqlx::query_as::<_, (i64, String)>("SELECT started_at_ms, id FROM cursor_request_logs ORDER BY started_at_ms DESC, id DESC LIMIT 1 OFFSET ?")
            .bind(MAX_ROWS).fetch_optional(&self.pool).await?;
        let mut floor = self.cursor_request_log_cutoff().await?;
        loop {
            let mut tx = self.pool.begin().await?;
            let mut query = QueryBuilder::<Sqlite>::new("DELETE FROM cursor_request_logs WHERE id IN (SELECT id FROM cursor_request_logs WHERE started_at_ms <= ");
            query.push_bind(expires_at);
            if let Some((timestamp, id)) = &excess {
                query
                    .push(" OR (started_at_ms, id) <= (")
                    .push_bind(timestamp)
                    .push(", ")
                    .push_bind(id)
                    .push(")");
            }
            query.push(" ORDER BY started_at_ms, id LIMIT 2048) RETURNING started_at_ms");
            let deleted = query
                .build_query_scalar::<i64>()
                .fetch_all(&mut *tx)
                .await?;
            if let Some(maximum) = deleted.iter().max().copied() {
                floor = Some(floor.map_or(maximum, |previous| previous.max(maximum)));
                sqlx::query("UPDATE cursor_request_log_retention SET pruned_through_ms = MAX(COALESCE(pruned_through_ms, ?), ?) WHERE id = 1")
                    .bind(maximum).bind(maximum).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            if deleted.len() < 2048 {
                break;
            }
        }
        sqlx::query("DELETE FROM cursor_request_log_sessions WHERE heartbeat_at_ms < ? AND id <> ? AND NOT EXISTS (SELECT 1 FROM cursor_request_logs WHERE session_id = cursor_request_log_sessions.id)")
            .bind(expires_at).bind(session_id).execute(&self.pool).await?;
        Ok(floor)
    }

    pub(crate) async fn cursor_request_logs(
        &self,
        filter: RequestLogFilter,
    ) -> Result<Vec<RequestLogRow>> {
        let mut query = filtered_request_logs(RECORD_COLUMNS, &filter);
        if let Some((timestamp, id)) = filter.before {
            query
                .push(" AND (started_at_ms, id) < (")
                .push_bind(timestamp)
                .push(", ")
                .push_bind(id)
                .push(")");
        }
        query
            .push(" ORDER BY started_at_ms DESC, id DESC LIMIT ")
            .push_bind(filter.limit);
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }

    pub(crate) async fn cursor_request_log_traffic(
        &self,
        filter: &RequestLogFilter,
    ) -> Result<RequestLogTraffic> {
        let mut query = filtered_request_logs(
            "COALESCE(SUM(uploaded_bytes), 0) AS uploaded_bytes,
             COALESCE(SUM(downloaded_bytes), 0) AS downloaded_bytes,
             COUNT(*) FILTER (WHERE (kind <> 'connect' OR connected_ms IS NOT NULL)
                 AND (uploaded_bytes IS NULL OR downloaded_bytes IS NULL)) AS unmeasured_requests",
            filter,
        );
        query.push(" AND source <> 'proxy_local'");
        Ok(query.build_query_as().fetch_one(&self.pool).await?)
    }

    pub(crate) async fn cursor_request_log(&self, id: &str) -> Result<Option<RequestLogRow>> {
        Ok(sqlx::query_as(&format!(
            "SELECT {RECORD_COLUMNS} FROM cursor_request_logs WHERE id = ?"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub(crate) async fn cursor_request_log_children(&self, id: &str) -> Result<Vec<RequestLogRow>> {
        Ok(sqlx::query_as(&format!("SELECT {RECORD_COLUMNS} FROM cursor_request_logs WHERE parent_id = ? ORDER BY started_at_ms, id")).bind(id).fetch_all(&self.pool).await?)
    }

    pub(crate) async fn cursor_request_log_sessions(
        &self,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<RequestLogSession>> {
        Ok(sqlx::query_as("SELECT id, started_at_ms, heartbeat_at_ms, ended_at_ms, dropped_events, first_loss_at_ms, last_loss_at_ms FROM cursor_request_log_sessions WHERE started_at_ms <= ? AND heartbeat_at_ms >= ? ORDER BY started_at_ms")
            .bind(end_ms).bind(start_ms).fetch_all(&self.pool).await?)
    }

    pub(crate) async fn cursor_request_log_calls(
        &self,
        row: &RequestLogRow,
    ) -> Result<Vec<String>> {
        let Some(key) = &row.model_key else {
            return Ok(Vec::new());
        };
        if row.model_key_kind == Some("call".into()) {
            return Ok(
                sqlx::query_scalar("SELECT call_id FROM llm_calls WHERE call_id = ?")
                    .bind(key)
                    .fetch_all(&self.pool)
                    .await?,
            );
        }
        Ok(sqlx::query_scalar(
            "SELECT call_id FROM llm_calls WHERE run_id = ? OR run_id IN (SELECT run_id FROM runs WHERE cursor_request_id = ?)
             UNION ALL SELECT 'cursor:' || request_id FROM cursor_run_traces WHERE request_id = ? AND route = 'cursor_official'",
        ).bind(key).bind(key).bind(key).fetch_all(&self.pool).await?)
    }
}

fn filtered_request_logs<'args>(
    columns: &str,
    filter: &RequestLogFilter,
) -> QueryBuilder<'args, Sqlite> {
    let mut query = QueryBuilder::new(format!(
        "SELECT {columns} FROM cursor_request_logs WHERE started_at_ms >= "
    ));
    query
        .push_bind(filter.start_ms)
        .push(" AND started_at_ms <= ")
        .push_bind(filter.end_ms);
    if let Some(host) = &filter.host {
        query.push(" AND host = ").push_bind(host.clone());
    }
    if let Some(kind) = &filter.kind {
        query.push(" AND kind = ").push_bind(kind.clone());
    }
    if let Some(outcome) = &filter.outcome {
        match outcome.as_str() {
            "http_error" => {
                query.push(" AND status >= 400");
            }
            "in_progress" => {
                query.push(" AND outcome IN ('pending', 'headers', 'connected', 'intercepted')");
            }
            _ => {
                query.push(" AND outcome = ").push_bind(outcome.clone());
            }
        }
    }
    query
}

fn request_log_batch<'args>(
    records: &[Snapshot],
    session_id: &str,
    expired_through: i64,
) -> Option<QueryBuilder<'args, Sqlite>> {
    let mut records = records
        .iter()
        .filter(|entry| entry.started_at_ms > expired_through)
        .peekable();
    records.peek()?;
    let mut query = QueryBuilder::new(
            "INSERT INTO cursor_request_logs
             (id, parent_id, session_id, started_at_ms, source, kind, host, port, method, route, outcome, status, headers_ms,
              connected_ms, duration_ms, error_category, uploaded_bytes, downloaded_bytes, model_key, model_key_kind, revision) ",
        );
    query.push_values(records, |mut values, entry| {
        values
            .push_bind(entry.id.clone())
            .push_bind(entry.parent_id.clone())
            .push_bind(session_id.to_owned())
            .push_bind(entry.started_at_ms)
            .push_bind(entry.source)
            .push_bind(entry.kind)
            .push_bind(entry.host.clone())
            .push_bind(entry.port)
            .push_bind(entry.method.clone())
            .push_bind(entry.route.clone())
            .push_bind(entry.outcome)
            .push_bind(entry.status)
            .push_bind(entry.headers_ms)
            .push_bind(entry.connected_ms)
            .push_bind(entry.duration_ms)
            .push_bind(entry.error_category)
            .push_bind(entry.uploaded_bytes)
            .push_bind(entry.downloaded_bytes)
            .push_bind(entry.model_key.clone())
            .push_bind(entry.model_key_kind)
            .push_bind(entry.revision);
    });
    query.push(
            " ON CONFLICT(id) DO UPDATE SET outcome = excluded.outcome, status = excluded.status, headers_ms = excluded.headers_ms,
              connected_ms = excluded.connected_ms, duration_ms = excluded.duration_ms, error_category = excluded.error_category,
              uploaded_bytes = excluded.uploaded_bytes, downloaded_bytes = excluded.downloaded_bytes, model_key = excluded.model_key,
              model_key_kind = excluded.model_key_kind, revision = excluded.revision
              WHERE excluded.revision > cursor_request_logs.revision",
        );
    Some(query)
}
