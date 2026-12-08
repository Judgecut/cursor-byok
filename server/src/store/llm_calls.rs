//! Persists provider call payloads, timing, frozen pricing snapshots, and usage costs.
use std::{
    collections::{BTreeMap, HashMap},
    str::FromStr,
};

use serde::Serialize;
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection};

use crate::{
    model::{
        evaluate as evaluate_performance, CallOrigin, LlmCallRequest, LlmCallResponseChunk,
        LlmCallSummary, NewLlmCall, ProviderType, SpeedSample, Usage,
    },
    pricing::{
        calculate_cost, canonical_supplier_identity, format_nano_usd, CacheReportingWindow,
        CostBasis, ASSUMED_CACHE_EVIDENCE_WINDOW_CALLS, ASSUMED_CACHE_MIN_INPUT_TOKENS,
    },
    Result,
};

use super::{
    now_ms,
    overview::normalize_string_array_filter,
    pricing::{read_pricing_settings, resolve_snapshot_conn, snapshot_from_call_row},
    Store,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct LlmCallFilter<'a> {
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub suppliers: Option<&'a str>,
    pub supplier_keys: Option<&'a str>,
    pub limit: i64,
    pub offset: i64,
}

impl<'a> LlmCallFilter<'a> {
    pub fn with_limit(limit: i64) -> Self {
        Self {
            limit,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct CallStatistics {
    #[sqlx(skip)]
    pub total_cost: Option<String>,
    pub tokens_per_second: Option<f64>,
    pub first_output_ms: Option<f64>,
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    pub total_tokens: Option<f64>,
    pub cache_read_tokens: Option<f64>,
    pub cache_write_tokens: Option<f64>,
    pub reasoning_tokens: Option<f64>,
    pub message_count: Option<f64>,
    pub tool_count: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CallFilterCounts {
    pub suppliers: BTreeMap<String, i64>,
    pub models: BTreeMap<String, i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TimelineCallRef {
    Llm(String),
    Cursor(String),
}

const LLM_CALL_COLUMNS: &str = r#"
    call_id, run_id, conversation_id, provider_call_index, model_hash,
    supplier_key, endpoint_key,
    provider_type, provider_url, request_type, request_url, model_id, display_name,
    reasoning_effort, fast, status, finish_reason,
    created_at_ms, request_started_at_ms, response_headers_at_ms,
    first_event_at_ms, first_text_at_ms, first_valid_response_at_ms, finished_at_ms,
    first_output_at_ms, streaming, call_origin, observed_thinking,
    queue_ms, ttfb_ms, ttft_ms, ttfr_ms, ttfo_ms, duration_ms, generation_ms, generation_output_events,
    input_tokens, output_tokens, total_tokens,
    cache_read_tokens, cache_write_tokens, reasoning_tokens, usage_json,
    pricing_source, pricing_provider_id, pricing_model_id, pricing_snapshot_at_ms,
    unit_input_per_million, unit_output_per_million,
    unit_cache_read_per_million, unit_cache_write_per_million,
    cost_status, cost_basis, assumed_cache_hit_rate_bps, estimated_cache_read_tokens,
    input_cost_nano, output_cost_nano,
    cache_read_cost_nano, cache_write_cost_nano, total_cost_nano,
    cost_calculated_at_ms, cost_backfilled,
    message_count, tool_count, request_bytes, response_bytes, stream_event_count,
    http_status, error_kind, error_message, detailed
"#;

/// Terminal state written when a call stops, whether it completed, failed, or was
/// cancelled. Generation time is absent when no actual output was observed.
#[derive(Clone, Copy, Debug)]
pub struct CallFinish<'a> {
    pub status: &'a str,
    pub finish_reason: Option<&'a str>,
    pub elapsed_ms: i64,
    pub generation_ms: Option<i64>,
    pub generation_output_events: Option<i64>,
    pub error_kind: Option<&'a str>,
    pub error_message: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContextUsageAnchor {
    pub(crate) context_input_tokens: u64,
    pub(crate) message_count: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct BufferedLlmChunk {
    pub(crate) seq: i64,
    pub(crate) elapsed_ms: i64,
    pub(crate) data: Option<Vec<u8>>,
    pub(crate) byte_count: usize,
}

impl BufferedLlmChunk {
    pub(crate) fn new(seq: i64, elapsed_ms: i64, data: &[u8]) -> Self {
        Self {
            seq,
            elapsed_ms,
            data: Some(data.to_vec()),
            byte_count: data.len(),
        }
    }

    pub(crate) fn metrics(seq: i64, elapsed_ms: i64, byte_count: usize) -> Self {
        Self {
            seq,
            elapsed_ms,
            data: None,
            byte_count,
        }
    }
}

/// Counts estimation-eligible calls and cache reports for one supplier identity
/// over its most recent window, so a single missing report never triggers an
/// estimate on a supplier that does report cache details.
async fn cache_reporting_window(
    conn: &mut SqliteConnection,
    supplier_key: &str,
    exclude_call_id: Option<&str>,
) -> Result<CacheReportingWindow> {
    let row = sqlx::query(
        "SELECT
            COUNT(*) AS calls,
            COALESCE(SUM(cache_read_tokens IS NOT NULL OR cache_write_tokens IS NOT NULL), 0) AS cache_reported_calls
         FROM (
            SELECT cache_read_tokens, cache_write_tokens
            FROM llm_calls
            WHERE supplier_key = ?
              AND call_id IS NOT ?
              AND call_origin = 'run'
              AND input_tokens IS NOT NULL
              AND input_tokens + CASE WHEN request_type = 'anthropic'
                    THEN COALESCE(cache_read_tokens, 0) + COALESCE(cache_write_tokens, 0)
                    ELSE 0
                  END >= ?
            ORDER BY created_at_ms DESC, rowid DESC
            LIMIT ?
         )",
    )
    .bind(supplier_key)
    .bind(exclude_call_id)
    .bind(ASSUMED_CACHE_MIN_INPUT_TOKENS as i64)
    .bind(ASSUMED_CACHE_EVIDENCE_WINDOW_CALLS)
    .fetch_one(conn)
    .await?;
    Ok(CacheReportingWindow {
        calls: row.try_get("calls")?,
        cache_reported_calls: row.try_get("cache_reported_calls")?,
    })
}

impl Store {
    pub async fn detailed_logging(&self) -> Result<bool> {
        let value: String = sqlx::query_scalar(
            "SELECT value_json FROM service_settings WHERE setting_key = 'llm_detailed_logging'",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(serde_json::from_str(&value)?)
    }

    pub async fn set_detailed_logging(&self, enabled: bool) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES ('llm_detailed_logging', ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(serde_json::to_string(&enabled)?)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn start_llm_call(&self, call: &NewLlmCall) -> Result<()> {
        let identity = canonical_supplier_identity(
            call.request_type,
            &call.request_url,
            &call.provider_url,
            &call.model_id,
        );
        let _write = self.writes.lock().await;
        let now = now_ms();
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let snapshot = resolve_snapshot_conn(&mut transaction, &identity, now).await?;
        sqlx::query(
            r#"INSERT INTO llm_calls(
                call_id, run_id, conversation_id, provider_call_index, model_hash,
                supplier_key, endpoint_key,
                provider_type, provider_url, request_type, request_url, model_id, display_name,
                reasoning_effort, fast, status,
                created_at_ms, request_started_at_ms, queue_ms,
                call_origin, streaming,
                pricing_source, pricing_provider_id, pricing_model_id, pricing_snapshot_at_ms,
                unit_input_per_million, unit_output_per_million,
                unit_cache_read_per_million, unit_cache_write_per_million,
                cost_backfilled,
                message_count, tool_count, detailed
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'running', ?, ?, 0, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?)"#,
        )
        .bind(&call.call_id)
        .bind(&call.run_id)
        .bind(&call.conversation_id)
        .bind(call.provider_call_index)
        .bind(&call.model_hash)
        .bind(&identity.supplier_key)
        .bind(&identity.endpoint_key)
        .bind(call.provider_type.as_str())
        .bind(&call.provider_url)
        .bind(call.request_type.as_str())
        .bind(&call.request_url)
        .bind(&call.model_id)
        .bind(&call.display_name)
        .bind(&call.reasoning_effort)
        .bind(call.fast)
        .bind(now)
        .bind(now)
        .bind(call.origin.as_str())
        .bind(call.streaming)
        .bind(snapshot.source.as_str())
        .bind(&snapshot.provider_id)
        .bind(&snapshot.model_id)
        .bind(snapshot.snapshot_at_ms)
        .bind(&snapshot.rates.input_per_million)
        .bind(&snapshot.rates.output_per_million)
        .bind(&snapshot.rates.cache_read_per_million)
        .bind(&snapshot.rates.cache_write_per_million)
        .bind(call.message_count as i64)
        .bind(call.tool_count as i64)
        .bind(call.detailed)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn record_llm_request(
        &self,
        call_id: &str,
        headers: &serde_json::Value,
        body: &serde_json::Value,
        detailed: bool,
    ) -> Result<()> {
        let body_json = serde_json::to_string(body)?;
        let headers_json = detailed
            .then(|| serde_json::to_string(headers))
            .transpose()?;
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if detailed {
            sqlx::query("INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count) SELECT ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM llm_calls WHERE call_id = ?)")
                .bind(call_id)
                .bind(headers_json)
                .bind(&body_json)
                .bind(body_json.len() as i64)
                .bind(call_id)
                .execute(&mut *transaction)
                .await?;
        }
        sqlx::query("UPDATE llm_calls SET request_bytes = ? WHERE call_id = ?")
            .bind(body_json.len() as i64)
            .bind(call_id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn record_llm_response_headers(
        &self,
        call_id: &str,
        elapsed_ms: i64,
        http_status: u16,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE llm_calls SET response_headers_at_ms = COALESCE(response_headers_at_ms, ?), ttfb_ms = COALESCE(ttfb_ms, ?), http_status = ? WHERE call_id = ?")
            .bind(now_ms())
            .bind(elapsed_ms)
            .bind(http_status as i64)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn record_llm_chunk(
        &self,
        call_id: &str,
        seq: i64,
        elapsed_ms: i64,
        data: &[u8],
        detailed: bool,
    ) -> Result<()> {
        let chunk = if detailed {
            BufferedLlmChunk::new(seq, elapsed_ms, data)
        } else {
            BufferedLlmChunk::metrics(seq, elapsed_ms, data.len())
        };
        self.record_llm_chunks(call_id, &[chunk], detailed).await
    }

    pub(crate) async fn record_llm_chunks(
        &self,
        call_id: &str,
        chunks: &[BufferedLlmChunk],
        detailed: bool,
    ) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        let byte_count = chunks
            .iter()
            .map(|chunk| chunk.byte_count as i64)
            .sum::<i64>();
        let event_count = chunks.len() as i64;
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if detailed {
            for chunk in chunks {
                let data = chunk.data.as_deref().ok_or_else(|| {
                    crate::Error::Store("detailed LLM chunk is missing payload data".into())
                })?;
                sqlx::query("INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count) SELECT ?, ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM llm_calls WHERE call_id = ?)")
                    .bind(call_id)
                    .bind(chunk.seq)
                    .bind(chunk.elapsed_ms)
                    .bind(data)
                    .bind(chunk.byte_count as i64)
                    .bind(call_id)
                    .execute(&mut *transaction)
                    .await?;
            }
        }
        sqlx::query("UPDATE llm_calls SET first_event_at_ms = COALESCE(first_event_at_ms, ?), response_bytes = response_bytes + ?, stream_event_count = stream_event_count + ? WHERE call_id = ?")
            .bind(now_ms())
            .bind(byte_count)
            .bind(event_count)
            .bind(call_id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn record_llm_first_valid_response(
        &self,
        call_id: &str,
        elapsed_ms: i64,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE llm_calls SET first_valid_response_at_ms = COALESCE(first_valid_response_at_ms, ?), ttfr_ms = COALESCE(ttfr_ms, ?) WHERE call_id = ?")
            .bind(now_ms())
            .bind(elapsed_ms)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn record_llm_first_text(&self, call_id: &str, elapsed_ms: i64) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE llm_calls SET first_text_at_ms = COALESCE(first_text_at_ms, ?), ttft_ms = COALESCE(ttft_ms, ?) WHERE call_id = ?")
            .bind(now_ms())
            .bind(elapsed_ms)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Records the delay to the first actual output and whether thinking content
    /// was observed. Both writes stay conditional so a repeated call is harmless.
    pub async fn record_llm_output(
        &self,
        call_id: &str,
        first_output_elapsed_ms: Option<i64>,
        observed_thinking: bool,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query(
            "UPDATE llm_calls SET
                first_output_at_ms = COALESCE(first_output_at_ms, ?),
                ttfo_ms = COALESCE(ttfo_ms, ?),
                observed_thinking = CASE WHEN ? THEN 1 ELSE observed_thinking END
             WHERE call_id = ?",
        )
        .bind(first_output_elapsed_ms.map(|_| now_ms()))
        .bind(first_output_elapsed_ms)
        .bind(observed_thinking)
        .bind(call_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_llm_usage(&self, call_id: &str, usage: Usage) -> Result<()> {
        let usage_json = serde_json::to_string(&usage)?;
        let now = now_ms();
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let frozen = sqlx::query(
            "SELECT
                supplier_key,
                request_type,
                call_origin,
                pricing_source,
                pricing_provider_id,
                pricing_model_id,
                pricing_snapshot_at_ms,
                unit_input_per_million,
                unit_output_per_million,
                unit_cache_read_per_million,
                unit_cache_write_per_million
             FROM llm_calls
             WHERE call_id = ?",
        )
        .bind(call_id)
        .fetch_optional(&mut *transaction)
        .await?;

        let Some(row) = frozen else {
            return Ok(());
        };
        let supplier_key: Option<String> = row.try_get("supplier_key")?;
        let request_type_raw: String = row.try_get("request_type")?;
        let request_type =
            ProviderType::from_str(&request_type_raw).unwrap_or(ProviderType::OpenAiChat);
        let call_origin_raw: String = row.try_get("call_origin")?;
        let call_origin = CallOrigin::parse(&call_origin_raw);
        let snapshot = snapshot_from_call_row(&row, now)?;
        let pricing = read_pricing_settings(&mut *transaction).await?;
        let window = match supplier_key.as_deref() {
            Some(supplier_key) => {
                cache_reporting_window(&mut transaction, supplier_key, Some(call_id)).await?
            }
            None => CacheReportingWindow::default(),
        };
        let estimation_hit_rate_bps = window
            .justifies_estimation()
            .then_some(pricing.assumed_cache_hit_rate_bps);
        let calculated = calculate_cost(
            request_type,
            call_origin,
            &usage,
            &snapshot,
            estimation_hit_rate_bps,
        )?;

        sqlx::query(
            "UPDATE llm_calls SET
                input_tokens = ?,
                output_tokens = ?,
                total_tokens = ?,
                cache_read_tokens = ?,
                cache_write_tokens = ?,
                reasoning_tokens = ?,
                usage_json = ?,
                cost_status = ?,
                cost_basis = ?,
                assumed_cache_hit_rate_bps = ?,
                estimated_cache_read_tokens = ?,
                input_cost_nano = ?,
                output_cost_nano = ?,
                cache_read_cost_nano = ?,
                cache_write_cost_nano = ?,
                total_cost_nano = ?,
                cost_calculated_at_ms = ?,
                cost_backfilled = 0
             WHERE call_id = ?",
        )
        .bind(as_i64(usage.input_tokens))
        .bind(as_i64(usage.output_tokens))
        .bind(as_i64(usage.total_tokens))
        .bind(as_i64(usage.cache_read_tokens))
        .bind(as_i64(usage.cache_write_tokens))
        .bind(as_i64(usage.reasoning_tokens))
        .bind(usage_json)
        .bind(calculated.status.as_str())
        .bind(calculated.cost_basis.map(CostBasis::as_str))
        .bind(calculated.assumed_cache_hit_rate_bps)
        .bind(as_i64(calculated.estimated_cache_read_tokens))
        .bind(calculated.input_cost_nano)
        .bind(calculated.output_cost_nano)
        .bind(calculated.cache_read_cost_nano)
        .bind(calculated.cache_write_cost_nano)
        .bind(calculated.total_cost_nano)
        .bind(now)
        .bind(call_id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Recent cache-reporting evidence for one supplier identity, used when
    /// historical calls are priced outside the live usage write path.
    pub(crate) async fn supplier_cache_reporting(
        &self,
        supplier_key: &str,
    ) -> Result<CacheReportingWindow> {
        let mut conn = self.pool.acquire().await?;
        cache_reporting_window(&mut conn, supplier_key, None).await
    }

    pub async fn finish_llm_call(&self, call_id: &str, finish: CallFinish<'_>) -> Result<()> {
        let now = now_ms();
        let _write = self.writes.lock().await;
        sqlx::query(
            "UPDATE llm_calls SET
                status = ?,
                finish_reason = ?,
                finished_at_ms = ?,
                duration_ms = ?,
                generation_ms = COALESCE(generation_ms, ?),
                generation_output_events = ?,
                error_kind = ?,
                error_message = ?,
                cost_status = COALESCE(cost_status, 'incomplete_usage'),
                cost_calculated_at_ms = COALESCE(cost_calculated_at_ms, ?)
             WHERE call_id = ? AND status = 'running'",
        )
        .bind(finish.status)
        .bind(finish.finish_reason)
        .bind(now)
        .bind(finish.elapsed_ms)
        .bind(finish.generation_ms)
        .bind(finish.generation_output_events)
        .bind(finish.error_kind)
        .bind(finish.error_message)
        .bind(now)
        .bind(call_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn latest_context_usage(
        &self,
        conversation_id: &str,
    ) -> Result<Option<ContextUsageAnchor>> {
        let row = sqlx::query(
            "SELECT usage_json, message_count FROM llm_calls
             WHERE conversation_id = ?
               AND json_extract(usage_json, '$.context_input_tokens') IS NOT NULL
             ORDER BY created_at_ms DESC, rowid DESC
             LIMIT 1",
        )
        .bind(conversation_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let usage: Usage = serde_json::from_str(row.try_get("usage_json")?)?;
        let Some(context_input_tokens) = usage.context_input_tokens else {
            return Ok(None);
        };
        let message_count = row.try_get::<i64, _>("message_count")?;
        let Ok(message_count) = usize::try_from(message_count) else {
            return Ok(None);
        };
        Ok(Some(ContextUsageAnchor {
            context_input_tokens,
            message_count,
        }))
    }

    async fn llm_call_query(
        &self,
        fields: &str,
        filter: &LlmCallFilter<'_>,
    ) -> Result<QueryBuilder<'static, Sqlite>> {
        let supplier_keys_json =
            normalize_string_array_filter(filter.supplier_keys, "supplier_keys")?;
        let suppliers_json = normalize_string_array_filter(filter.suppliers, "suppliers")?;
        let mut query = QueryBuilder::new(format!("SELECT {fields} FROM llm_calls WHERE 1 = 1"));
        if let Some(start_ms) = filter.start_ms {
            query.push(" AND created_at_ms >= ").push_bind(start_ms);
        }
        if let Some(end_ms) = filter.end_ms {
            query.push(" AND created_at_ms < ").push_bind(end_ms);
        }
        if let Some(keys) = supplier_keys_json {
            query
                .push(" AND supplier_key IN (SELECT value FROM json_each(")
                .push_bind(keys)
                .push("))");
        }
        if let Some(suppliers) = suppliers_json {
            let groups = self.supplier_groups().await?;
            query
                .push(" AND ")
                .push(groups.expr())
                .push(" IN (SELECT value FROM json_each(")
                .push_bind(suppliers)
                .push("))");
        }
        Ok(query)
    }

    pub async fn count_llm_calls(&self, filter: &LlmCallFilter<'_>) -> Result<i64> {
        Ok(self
            .llm_call_query("COUNT(*)", filter)
            .await?
            .build_query_scalar()
            .fetch_one(&self.pool)
            .await?)
    }

    pub(crate) async fn llm_call_filter_counts(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
    ) -> Result<CallFilterCounts> {
        let range = LlmCallFilter {
            start_ms,
            end_ms,
            ..Default::default()
        };
        let groups = self.supplier_groups().await?;
        let fields = format!(
            "{} AS supplier_id, supplier_key, COUNT(*) AS total",
            groups.expr()
        );
        let rows = self
            .llm_call_query(&fields, &range)
            .await?
            .push(" GROUP BY supplier_id, supplier_key")
            .build()
            .fetch_all(&self.pool)
            .await?;
        let mut counts = CallFilterCounts::default();
        for row in rows {
            let total: i64 = row.try_get("total")?;
            *counts
                .suppliers
                .entry(row.try_get("supplier_id")?)
                .or_default() += total;
            if let Some(key) = row.try_get::<Option<String>, _>("supplier_key")? {
                *counts.models.entry(key).or_default() += total;
            }
        }
        Ok(counts)
    }

    async fn llm_call_rows_query(
        &self,
        filter: &LlmCallFilter<'_>,
    ) -> Result<QueryBuilder<'static, Sqlite>> {
        let mut query = self.llm_call_query(LLM_CALL_COLUMNS, filter).await?;
        query
            .push(" ORDER BY created_at_ms DESC, rowid DESC LIMIT ")
            .push_bind(filter.limit.clamp(1, 500));
        query.push(" OFFSET ").push_bind(filter.offset.max(0));
        Ok(query)
    }

    pub async fn llm_calls(&self, filter: &LlmCallFilter<'_>) -> Result<Vec<LlmCallSummary>> {
        let rows = self
            .llm_call_rows_query(filter)
            .await?
            .build()
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(summary_from_row).collect()
    }

    pub(crate) async fn filtered_llm_calls(
        &self,
        filter: &LlmCallFilter<'_>,
        include_statistics: bool,
    ) -> Result<(Vec<LlmCallSummary>, i64, Option<CallStatistics>)> {
        let mut rows_query = self.llm_call_rows_query(filter).await?;
        let fields = if include_statistics {
            format!(
                "COUNT(*) AS total,
                 SUM(CASE WHEN cost_status = 'priced' THEN total_cost_nano END) AS total_cost_nano,
                 AVG(CASE
                     WHEN ttfo_ms IS NOT NULL AND {eligible} THEN 1000.0 * {effective_output} / generation_ms
                     WHEN status = 'completed' AND duration_ms > 0 THEN 1000.0 * MAX(0, output_tokens) / duration_ms
                 END) AS tokens_per_second,
                 AVG(ttfo_ms) AS first_output_ms,
                 AVG(input_tokens) AS input_tokens,
                 AVG(output_tokens) AS output_tokens,
                 AVG(total_tokens) AS total_tokens,
                 AVG(CASE WHEN input_tokens IS NOT NULL THEN cache_read_tokens END) AS cache_read_tokens,
                 AVG(CASE WHEN input_tokens IS NOT NULL THEN cache_write_tokens END) AS cache_write_tokens,
                 AVG(reasoning_tokens) AS reasoning_tokens,
                 AVG(message_count) AS message_count,
                 AVG(tool_count) AS tool_count",
                eligible = generation_speed_eligible_sql(),
                effective_output = effective_output_tokens_sql(),
            )
        } else {
            "COUNT(*) AS total".to_owned()
        };
        let mut stats_query = self.llm_call_query(&fields, filter).await?;
        let mut tx = self.pool.begin().await?;
        let stats = stats_query.build().fetch_one(&mut *tx).await?;
        let rows = rows_query.build().fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let statistics = if include_statistics {
            let mut summary: CallStatistics = sqlx::FromRow::from_row(&stats)?;
            summary.total_cost = stats
                .try_get::<Option<i64>, _>("total_cost_nano")?
                .map(format_nano_usd);
            Some(summary)
        } else {
            None
        };
        let items = rows
            .into_iter()
            .map(summary_from_row)
            .collect::<Result<_>>()?;
        Ok((items, stats.try_get("total")?, statistics))
    }

    pub async fn llm_calls_by_ids(
        &self,
        call_ids: &[String],
    ) -> Result<HashMap<String, LlmCallSummary>> {
        if call_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids_json = serde_json::to_string(call_ids)?;
        let query = format!(
            "SELECT {LLM_CALL_COLUMNS}
             FROM llm_calls
             WHERE call_id IN (SELECT value FROM json_each(?))"
        );
        let rows = sqlx::query(&query)
            .bind(ids_json)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let summary = summary_from_row(row)?;
                Ok((summary.call_id.clone(), summary))
            })
            .collect()
    }

    pub(crate) async fn unfiltered_call_timeline_page(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TimelineCallRef>> {
        let rows = sqlx::query(
            "SELECT 'llm' AS kind, call_id AS id, created_at_ms AS ts
             FROM llm_calls
             WHERE (? IS NULL OR created_at_ms >= ?)
               AND (? IS NULL OR created_at_ms < ?)
             UNION ALL
             SELECT 'cursor' AS kind, request_id AS id, received_at_ms AS ts
             FROM cursor_run_traces
             WHERE route = 'cursor_official'
               AND (? IS NULL OR received_at_ms >= ?)
               AND (? IS NULL OR received_at_ms < ?)
             ORDER BY ts DESC, kind DESC, id DESC
             LIMIT ? OFFSET ?",
        )
        .bind(start_ms)
        .bind(start_ms)
        .bind(end_ms)
        .bind(end_ms)
        .bind(start_ms)
        .bind(start_ms)
        .bind(end_ms)
        .bind(end_ms)
        .bind(limit.clamp(1, 500))
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                let kind: String = row.try_get("kind")?;
                let id: String = row.try_get("id")?;
                Ok(if kind == "cursor" {
                    TimelineCallRef::Cursor(id)
                } else {
                    TimelineCallRef::Llm(id)
                })
            })
            .collect()
    }

    pub async fn llm_call(&self, call_id: &str) -> Result<Option<LlmCallSummary>> {
        let query = format!("SELECT {LLM_CALL_COLUMNS} FROM llm_calls WHERE call_id = ?");
        sqlx::query(&query)
            .bind(call_id)
            .fetch_optional(&self.pool)
            .await?
            .map(summary_from_row)
            .transpose()
    }

    pub async fn llm_call_request(&self, call_id: &str) -> Result<Option<LlmCallRequest>> {
        let row = sqlx::query(
            "SELECT headers_json, body_json, byte_count FROM llm_call_requests WHERE call_id = ?",
        )
        .bind(call_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(LlmCallRequest {
                headers: serde_json::from_str(row.try_get("headers_json")?)?,
                body: serde_json::from_str(row.try_get("body_json")?)?,
                byte_count: row.try_get("byte_count")?,
            })
        })
        .transpose()
    }

    pub async fn llm_call_chunks(&self, call_id: &str) -> Result<Vec<LlmCallResponseChunk>> {
        let rows = sqlx::query("SELECT seq, received_offset_ms, data, byte_count FROM llm_call_response_chunks WHERE call_id = ? ORDER BY seq")
            .bind(call_id)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(LlmCallResponseChunk {
                    seq: row.try_get("seq")?,
                    received_offset_ms: row.try_get("received_offset_ms")?,
                    data: String::from_utf8_lossy(&row.try_get::<Vec<u8>, _>("data")?).into_owned(),
                    byte_count: row.try_get("byte_count")?,
                })
            })
            .collect()
    }
}

pub(super) fn effective_output_tokens_sql() -> &'static str {
    "MAX(0, output_tokens - MAX(0, COALESCE(reasoning_tokens, 0)) - 1)"
}

pub(super) fn generation_speed_eligible_sql() -> String {
    let effective_output = effective_output_tokens_sql();
    format!(
        "status = 'completed' AND COALESCE(streaming, 0) = 1 \
         AND output_tokens IS NOT NULL \
         AND COALESCE(generation_output_events, 0) >= 2 \
         AND (observed_thinking = 0 OR reasoning_tokens IS NOT NULL) \
         AND COALESCE(generation_ms, 0) >= {min_generation_ms} \
         AND {effective_output} > 0",
        min_generation_ms = crate::model::MIN_SPEED_GENERATION_MS,
    )
}

fn as_i64(value: Option<u64>) -> Option<i64> {
    value.map(|value| value.min(i64::MAX as u64) as i64)
}

fn summary_from_row(row: sqlx::sqlite::SqliteRow) -> Result<LlmCallSummary> {
    let usage = row.try_get::<Option<String>, _>("usage_json")?;
    let request_type: String = row.try_get("request_type")?;
    let status: String = row.try_get("status")?;
    let streaming: Option<bool> = row.try_get("streaming")?;
    let observed_thinking: bool = row.try_get("observed_thinking")?;
    let ttfo_ms: Option<i64> = row.try_get("ttfo_ms")?;
    let generation_ms: Option<i64> = row.try_get("generation_ms")?;
    let output_tokens: Option<i64> = row.try_get("output_tokens")?;
    let reasoning_tokens: Option<i64> = row.try_get("reasoning_tokens")?;
    let input_tokens: Option<i64> = row.try_get("input_tokens")?;
    let cache_read_tokens: Option<i64> = row.try_get("cache_read_tokens")?;
    let cache_write_tokens: Option<i64> = row.try_get("cache_write_tokens")?;
    let cost_basis: Option<String> = row.try_get("cost_basis")?;
    let assumed_cache_hit_rate_bps: Option<i64> = row.try_get("assumed_cache_hit_rate_bps")?;
    let estimated_cache_read_tokens: Option<i64> = row.try_get("estimated_cache_read_tokens")?;
    let billed_input_tokens = input_tokens.map(|raw_input| {
        if cost_basis.as_deref() == Some("assumed_cache") {
            if let Some(estimated_cache_read) = estimated_cache_read_tokens {
                return raw_input.max(0).saturating_sub(estimated_cache_read.max(0));
            }
        }
        if request_type == ProviderType::Anthropic.as_str() {
            raw_input.max(0)
        } else {
            raw_input
                .saturating_sub(cache_read_tokens.unwrap_or(0).max(0))
                .saturating_sub(cache_write_tokens.unwrap_or(0).max(0))
                .max(0)
        }
    });
    // A thinking summary does not reveal the original reasoning tokens. Visible
    // generation always excludes reasoning usage, whether or not a summary was observed.
    let performance = evaluate_performance(SpeedSample {
        status: &status,
        streaming,
        output_tokens,
        reasoning_tokens,
        first_output_ms: ttfo_ms,
        generation_ms,
        duration_ms: row.try_get("duration_ms")?,
        generation_output_events: row.try_get("generation_output_events")?,
        observed_thinking,
    });

    Ok(LlmCallSummary {
        call_id: row.try_get("call_id")?,
        run_id: row.try_get("run_id")?,
        conversation_id: row.try_get("conversation_id")?,
        provider_call_index: row.try_get("provider_call_index")?,
        model_hash: row.try_get("model_hash")?,
        supplier_key: row.try_get("supplier_key")?,
        endpoint_key: row.try_get("endpoint_key")?,
        provider_type: row.try_get("provider_type")?,
        provider_url: row.try_get("provider_url")?,
        request_type,
        request_url: row.try_get("request_url")?,
        model_id: row.try_get("model_id")?,
        display_name: row.try_get("display_name")?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        fast: Some(row.try_get("fast")?),
        status,
        finish_reason: row.try_get("finish_reason")?,
        created_at_ms: row.try_get("created_at_ms")?,
        request_started_at_ms: row.try_get("request_started_at_ms")?,
        response_headers_at_ms: row.try_get("response_headers_at_ms")?,
        first_event_at_ms: row.try_get("first_event_at_ms")?,
        first_text_at_ms: row.try_get("first_text_at_ms")?,
        first_valid_response_at_ms: row.try_get("first_valid_response_at_ms")?,
        first_output_at_ms: row.try_get("first_output_at_ms")?,
        finished_at_ms: row.try_get("finished_at_ms")?,
        queue_ms: row.try_get("queue_ms")?,
        ttfb_ms: row.try_get("ttfb_ms")?,
        ttft_ms: row.try_get("ttft_ms")?,
        ttfr_ms: row.try_get("ttfr_ms")?,
        ttfo_ms,
        duration_ms: row.try_get("duration_ms")?,
        generation_ms,
        generation_output_events: row.try_get("generation_output_events")?,
        streaming,
        call_origin: row.try_get("call_origin")?,
        observed_thinking,
        performance,
        input_tokens,
        billed_input_tokens,
        output_tokens,
        total_tokens: row.try_get("total_tokens")?,
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens,
        usage: usage
            .map(|value| serde_json::from_str(&value))
            .transpose()?,
        pricing_source: row.try_get("pricing_source")?,
        pricing_provider_id: row.try_get("pricing_provider_id")?,
        pricing_model_id: row.try_get("pricing_model_id")?,
        pricing_snapshot_at_ms: row.try_get("pricing_snapshot_at_ms")?,
        unit_input_per_million: row.try_get("unit_input_per_million")?,
        unit_output_per_million: row.try_get("unit_output_per_million")?,
        unit_cache_read_per_million: row.try_get("unit_cache_read_per_million")?,
        unit_cache_write_per_million: row.try_get("unit_cache_write_per_million")?,
        cost_status: row.try_get("cost_status")?,
        cost_basis,
        assumed_cache_hit_rate_bps,
        estimated_cache_read_tokens,
        input_cost: row
            .try_get::<Option<i64>, _>("input_cost_nano")?
            .map(format_nano_usd),
        output_cost: row
            .try_get::<Option<i64>, _>("output_cost_nano")?
            .map(format_nano_usd),
        cache_read_cost: row
            .try_get::<Option<i64>, _>("cache_read_cost_nano")?
            .map(format_nano_usd),
        cache_write_cost: row
            .try_get::<Option<i64>, _>("cache_write_cost_nano")?
            .map(format_nano_usd),
        total_cost: row
            .try_get::<Option<i64>, _>("total_cost_nano")?
            .map(format_nano_usd),
        cost_calculated_at_ms: row.try_get("cost_calculated_at_ms")?,
        cost_backfilled: row.try_get("cost_backfilled")?,
        message_count: row.try_get("message_count")?,
        tool_count: row.try_get("tool_count")?,
        request_bytes: row.try_get("request_bytes")?,
        response_bytes: row.try_get("response_bytes")?,
        stream_event_count: row.try_get("stream_event_count")?,
        http_status: row.try_get("http_status")?,
        error_kind: row.try_get("error_kind")?,
        error_message: row.try_get("error_message")?,
        detailed: row.try_get("detailed")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CallOrigin, ProviderType};
    use crate::pricing::ASSUMED_CACHE_MIN_SAMPLE_CALLS;

    const EVIDENCE_ENDPOINT: &str = "https://gateway.example.com/v1";
    const EVIDENCE_MODEL: &str = "gemini-2.5-pro";

    async fn record_evidence_call(
        store: &Store,
        call_id: &str,
        origin: CallOrigin,
        input_tokens: u64,
        cache_read_tokens: Option<u64>,
        cache_write_tokens: Option<u64>,
    ) {
        store
            .start_llm_call(&NewLlmCall {
                call_id: call_id.into(),
                run_id: format!("run-{call_id}"),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                model_hash: format!("mh-{call_id}"),
                provider_type: ProviderType::OpenAiChat,
                provider_url: EVIDENCE_ENDPOINT.into(),
                request_type: ProviderType::OpenAiChat,
                request_url: EVIDENCE_ENDPOINT.into(),
                model_id: EVIDENCE_MODEL.into(),
                display_name: "Gemini-2.5-Pro".into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
                origin,
                streaming: true,
            })
            .await
            .unwrap();
        store
            .record_llm_usage(
                call_id,
                Usage {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(1),
                    cache_read_tokens,
                    cache_write_tokens,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn filtered_call_statistics_cover_all_pages_and_skip_missing_values() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        for (id, input, cache_read) in [
            ("first", 100, Some(0)),
            ("second", 300, None),
            ("unpriced", 100, None),
            ("outside-range", 1_000, Some(100)),
            ("other-model", 1_000, Some(100)),
        ] {
            record_evidence_call(&store, id, CallOrigin::Run, input, cache_read, None).await;
        }
        sqlx::query(
            "UPDATE llm_calls SET
                supplier_key = CASE call_id WHEN 'other-model' THEN 'beta' ELSE 'alpha' END,
                created_at_ms = CASE call_id WHEN 'first' THEN 20 WHEN 'second' THEN 12 WHEN 'outside-range' THEN 30 ELSE 10 END,
                status = 'completed',
                input_tokens = CASE WHEN call_id != 'unpriced' THEN input_tokens END,
                output_tokens = CASE WHEN call_id != 'unpriced' THEN 101 END,
                reasoning_tokens = 0, duration_ms = 2000,
                ttfo_ms = CASE WHEN call_id = 'first' THEN 250 END,
                generation_ms = 1000, generation_output_events = 2,
                cost_status = CASE WHEN call_id = 'unpriced' THEN 'unpriced' ELSE 'priced' END,
                total_cost_nano = CASE call_id WHEN 'first' THEN 500000000 WHEN 'second' THEN 125000001 ELSE 9000000000 END",
        )
        .execute(store.pool())
        .await
        .unwrap();
        let filter = LlmCallFilter {
            supplier_keys: Some(r#"["alpha"]"#),
            start_ms: Some(10),
            end_ms: Some(30),
            limit: 1,
            offset: 1,
            ..Default::default()
        };
        let (items, total, statistics) = store.filtered_llm_calls(&filter, true).await.unwrap();
        let statistics = statistics.unwrap();
        assert_eq!(total, 3);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].call_id, "second");
        assert_eq!(statistics.input_tokens, Some(200.0));
        assert_eq!(statistics.cache_read_tokens, Some(0.0));
        assert_eq!(statistics.cache_write_tokens, None);
        assert_eq!(statistics.first_output_ms, Some(250.0));
        assert_eq!(statistics.tokens_per_second, Some(75.25));
        assert_eq!(statistics.total_cost.as_deref(), Some("0.625000001"));
        let counts = store
            .llm_call_filter_counts(filter.start_ms, filter.end_ms)
            .await
            .unwrap();
        assert_eq!(
            counts.models,
            BTreeMap::from([("alpha".into(), 3), ("beta".into(), 1)])
        );
        assert_eq!(counts.suppliers.values().copied().collect::<Vec<_>>(), [4]);
    }

    #[tokio::test]
    async fn cache_reporting_window_counts_only_large_run_calls_of_one_supplier() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let supplier_key = canonical_supplier_identity(
            ProviderType::OpenAiChat,
            EVIDENCE_ENDPOINT,
            EVIDENCE_ENDPOINT,
            EVIDENCE_MODEL,
        )
        .supplier_key;

        for index in 0..ASSUMED_CACHE_MIN_SAMPLE_CALLS {
            record_evidence_call(
                &store,
                &format!("large-{index}"),
                CallOrigin::Run,
                ASSUMED_CACHE_MIN_INPUT_TOKENS + 1,
                None,
                None,
            )
            .await;
        }
        // Short inputs and connectivity tests are never estimation candidates,
        // so they must not dilute the evidence sample.
        record_evidence_call(
            &store,
            "short",
            CallOrigin::Run,
            ASSUMED_CACHE_MIN_INPUT_TOKENS - 1,
            None,
            None,
        )
        .await;
        record_evidence_call(
            &store,
            "model-test",
            CallOrigin::ModelTest,
            4_096,
            None,
            None,
        )
        .await;

        let window = store.supplier_cache_reporting(&supplier_key).await.unwrap();
        assert_eq!(window.calls, ASSUMED_CACHE_MIN_SAMPLE_CALLS);
        assert_eq!(window.cache_reported_calls, 0);
        assert!(window.justifies_estimation());

        // An explicit zero is reported data and disables the estimate.
        record_evidence_call(&store, "reported", CallOrigin::Run, 4_096, Some(0), None).await;
        let window = store.supplier_cache_reporting(&supplier_key).await.unwrap();
        assert_eq!(window.calls, ASSUMED_CACHE_MIN_SAMPLE_CALLS + 1);
        assert_eq!(window.cache_reported_calls, 1);
        assert!(!window.justifies_estimation());

        // Anthropic reports input_tokens separately from its cached input.
        sqlx::query("UPDATE llm_calls SET request_type = 'anthropic', input_tokens = 100, cache_read_tokens = 4096 WHERE call_id = 'reported'")
            .execute(store.pool())
            .await
            .unwrap();
        let window = store.supplier_cache_reporting(&supplier_key).await.unwrap();
        assert_eq!(window.calls, ASSUMED_CACHE_MIN_SAMPLE_CALLS + 1);
        assert_eq!(window.cache_reported_calls, 1);
        assert!(!window.justifies_estimation());

        // The window only inspects recent calls, so a stale report rolls out.
        for index in 0..ASSUMED_CACHE_EVIDENCE_WINDOW_CALLS {
            record_evidence_call(
                &store,
                &format!("later-{index}"),
                CallOrigin::Run,
                ASSUMED_CACHE_MIN_INPUT_TOKENS + 1,
                None,
                None,
            )
            .await;
        }
        let window = store.supplier_cache_reporting(&supplier_key).await.unwrap();
        assert_eq!(window.calls, ASSUMED_CACHE_EVIDENCE_WINDOW_CALLS);
        assert_eq!(window.cache_reported_calls, 0);
        assert!(window.justifies_estimation());
    }

    /// 插件模型不在 model_configs 中,调用记录必须照常落库并可按其稳定供应商键筛选。
    #[tokio::test]
    async fn plugin_calls_record_without_a_model_config_row() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let plugin_model = "plugin:dev.example/codex/gpt-test";
        store
            .start_llm_call(&NewLlmCall {
                call_id: "plugin-call".into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                model_hash: plugin_model.into(),
                provider_type: ProviderType::Plugin,
                provider_url: "plugin://dev.example/codex".into(),
                request_type: ProviderType::Plugin,
                request_url: "plugin://dev.example/codex".into(),
                model_id: "gpt-test".into(),
                display_name: "GPT Test".into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
                origin: CallOrigin::Run,
                streaming: true,
            })
            .await
            .unwrap();
        store
            .finish_llm_call(
                "plugin-call",
                CallFinish {
                    status: "completed",
                    finish_reason: None,
                    elapsed_ms: 10,
                    generation_ms: None,
                    generation_output_events: None,
                    error_kind: None,
                    error_message: None,
                },
            )
            .await
            .unwrap();
        let overview = store
            .overview(
                None,
                None,
                Some(&format!("[\"{plugin_model}\"]")),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(overview.metrics.llm_calls, 1);
        assert_eq!(overview.metrics.successful_calls, 1);
        assert_eq!(overview.metrics.incomplete_usage_calls, 1);
    }

    #[tokio::test]
    async fn thinking_observed_after_the_first_output_keeps_both_facts() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        store
            .start_llm_call(&NewLlmCall {
                call_id: "text-then-thinking".into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                model_hash: "mh".into(),
                provider_type: ProviderType::Anthropic,
                provider_url: "https://example.com/v1".into(),
                request_type: ProviderType::Anthropic,
                request_url: "https://example.com/v1/messages".into(),
                model_id: "claude".into(),
                display_name: "Claude".into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
                origin: CallOrigin::Run,
                streaming: true,
            })
            .await
            .unwrap();

        // Text arrives first, so the first-output wait is fixed here.
        store
            .record_llm_output("text-then-thinking", Some(400), false)
            .await
            .unwrap();
        // Reasoning follows; it must not move the first-output time but must be
        // remembered, otherwise the rate would be marked as an estimate.
        store
            .record_llm_output("text-then-thinking", None, true)
            .await
            .unwrap();

        let call = store
            .llm_call("text-then-thinking")
            .await
            .unwrap()
            .expect("call record");
        assert_eq!(call.ttfo_ms, Some(400));
        assert!(call.observed_thinking);
    }

    #[tokio::test]
    async fn latest_context_usage_follows_conversation_chronology() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();

        for (call_id, model_id, context_input_tokens, message_count) in [
            ("call-a-1", "model-a", 100_u64, 3_usize),
            ("call-b", "model-b", 200_u64, 5_usize),
            ("call-a-2", "model-a", 300_u64, 7_usize),
        ] {
            store
                .start_llm_call(&NewLlmCall {
                    call_id: call_id.into(),
                    run_id: format!("run-{call_id}"),
                    conversation_id: "conversation".into(),
                    provider_call_index: 0,
                    model_hash: model_id.into(),
                    provider_type: ProviderType::Plugin,
                    provider_url: "plugin://test".into(),
                    request_type: ProviderType::Plugin,
                    request_url: "plugin://test".into(),
                    model_id: model_id.into(),
                    display_name: model_id.into(),
                    reasoning_effort: None,
                    fast: false,
                    message_count,
                    tool_count: 0,
                    detailed: false,
                    origin: CallOrigin::Run,
                    streaming: true,
                })
                .await
                .unwrap();
            store
                .record_llm_usage(
                    call_id,
                    Usage {
                        input_tokens: Some(context_input_tokens),
                        context_input_tokens: Some(context_input_tokens),
                        output_tokens: Some(10),
                        total_tokens: Some(context_input_tokens + 10),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }

        assert_eq!(
            store.latest_context_usage("conversation").await.unwrap(),
            Some(ContextUsageAnchor {
                context_input_tokens: 300,
                message_count: 7,
            })
        );
        assert_eq!(store.latest_context_usage("other").await.unwrap(), None);
    }

    #[tokio::test]
    async fn call_summary_evaluates_hidden_reasoning_and_short_tool_call_speeds() {
        use crate::model::{SpeedStatus, SpeedUnavailableReason};

        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();

        for (call_id, observed_thinking, output_tokens, reasoning_tokens, ttfo_ms, generation_ms) in [
            (
                "hidden-reasoning",
                false,
                500_u64,
                200_u64,
                1_000_i64,
                5_000_i64,
            ),
            (
                "observed-thinking",
                true,
                500_u64,
                200_u64,
                1_000_i64,
                5_000_i64,
            ),
            ("short-tool-call", false, 45_u64, 0_u64, 500_i64, 500_i64),
            (
                "only-hidden-reasoning",
                false,
                150_u64,
                150_u64,
                500_i64,
                2_000_i64,
            ),
        ] {
            store
                .start_llm_call(&NewLlmCall {
                    call_id: call_id.into(),
                    run_id: "run".into(),
                    conversation_id: "conversation".into(),
                    provider_call_index: 0,
                    model_hash: "mh".into(),
                    provider_type: ProviderType::OpenAiChat,
                    provider_url: "https://example.com/v1".into(),
                    request_type: ProviderType::OpenAiChat,
                    request_url: "https://example.com/v1/chat/completions".into(),
                    model_id: "gpt-test".into(),
                    display_name: "GPT Test".into(),
                    reasoning_effort: None,
                    fast: false,
                    message_count: 1,
                    tool_count: 0,
                    detailed: false,
                    origin: CallOrigin::Run,
                    streaming: true,
                })
                .await
                .unwrap();
            store
                .record_llm_output(call_id, Some(ttfo_ms), observed_thinking)
                .await
                .unwrap();
            store
                .record_llm_usage(
                    call_id,
                    Usage {
                        input_tokens: Some(10),
                        output_tokens: Some(output_tokens),
                        reasoning_tokens: Some(reasoning_tokens),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            store
                .finish_llm_call(
                    call_id,
                    CallFinish {
                        status: "completed",
                        finish_reason: Some("stop"),
                        elapsed_ms: ttfo_ms + generation_ms,
                        generation_ms: Some(generation_ms),
                        generation_output_events: Some(2),
                        error_kind: None,
                        error_message: None,
                    },
                )
                .await
                .unwrap();
        }

        let hidden = store.llm_call("hidden-reasoning").await.unwrap().unwrap();
        assert_eq!(hidden.performance.speed_status, SpeedStatus::Estimated);
        assert_eq!(hidden.performance.tokens_per_second, Some(59.8));
        assert_eq!(hidden.performance.reason, None);

        let observed = store.llm_call("observed-thinking").await.unwrap().unwrap();
        assert_eq!(observed.performance.speed_status, SpeedStatus::Estimated);
        assert_eq!(observed.performance.tokens_per_second, Some(59.8));

        let short_tool = store.llm_call("short-tool-call").await.unwrap().unwrap();
        assert_eq!(short_tool.performance.speed_status, SpeedStatus::Estimated);
        assert_eq!(short_tool.performance.tokens_per_second, Some(88.0));
        assert_eq!(short_tool.performance.overall_tokens_per_second, Some(45.0));

        let only_hidden = store
            .llm_call("only-hidden-reasoning")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            only_hidden.performance.speed_status,
            SpeedStatus::Unavailable
        );
        assert_eq!(
            only_hidden.performance.reason,
            Some(SpeedUnavailableReason::ShortOutput)
        );
        assert_eq!(only_hidden.performance.tokens_per_second, None);
    }
}
