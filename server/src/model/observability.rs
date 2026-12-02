//! Defines provider call and usage observability records.
use super::ProviderType;

mod usage {
    use std::ops::AddAssign;

    use serde::{Deserialize, Serialize};

    #[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct Usage {
        pub input_tokens: Option<u64>,
        pub context_input_tokens: Option<u64>,
        pub output_tokens: Option<u64>,
        pub total_tokens: Option<u64>,
        pub cache_read_tokens: Option<u64>,
        pub cache_write_tokens: Option<u64>,
        pub reasoning_tokens: Option<u64>,
    }

    impl AddAssign for Usage {
        fn add_assign(&mut self, rhs: Self) {
            self.input_tokens = sum(self.input_tokens, rhs.input_tokens);
            self.context_input_tokens = sum(self.context_input_tokens, rhs.context_input_tokens);
            self.output_tokens = sum(self.output_tokens, rhs.output_tokens);
            self.total_tokens = sum(self.total_tokens, rhs.total_tokens);
            self.cache_read_tokens = sum(self.cache_read_tokens, rhs.cache_read_tokens);
            self.cache_write_tokens = sum(self.cache_write_tokens, rhs.cache_write_tokens);
            self.reasoning_tokens = sum(self.reasoning_tokens, rhs.reasoning_tokens);
        }
    }

    /// Adds two optional counts, treating an unreported count as zero.
    /// The result is only unknown when neither side reported the field.
    fn sum(left: Option<u64>, right: Option<u64>) -> Option<u64> {
        if left.is_none() && right.is_none() {
            return None;
        }
        Some(
            left.unwrap_or_default()
                .saturating_add(right.unwrap_or_default()),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_record_without_cache_details_keeps_the_counts_already_accumulated() {
            let mut total = Usage {
                input_tokens: Some(1_000),
                output_tokens: Some(20),
                total_tokens: Some(1_020),
                cache_read_tokens: Some(900),
                ..Default::default()
            };
            // A second provider call that omits `prompt_tokens_details`.
            total += Usage {
                input_tokens: Some(1_200),
                output_tokens: Some(30),
                total_tokens: Some(1_230),
                ..Default::default()
            };
            assert_eq!(total.input_tokens, Some(2_200));
            assert_eq!(total.output_tokens, Some(50));
            assert_eq!(total.total_tokens, Some(2_250));
            assert_eq!(total.cache_read_tokens, Some(900));
        }

        #[test]
        fn a_late_reported_count_is_not_discarded() {
            let mut total = Usage {
                input_tokens: Some(1_000),
                ..Default::default()
            };
            total += Usage {
                input_tokens: Some(1_200),
                cache_read_tokens: Some(900),
                reasoning_tokens: Some(64),
                ..Default::default()
            };
            assert_eq!(total.cache_read_tokens, Some(900));
            assert_eq!(total.reasoning_tokens, Some(64));
        }

        #[test]
        fn a_field_no_call_reported_stays_unknown() {
            let mut total = Usage {
                input_tokens: Some(1_000),
                ..Default::default()
            };
            total += Usage {
                input_tokens: Some(1_200),
                ..Default::default()
            };
            assert_eq!(total.cache_write_tokens, None);
        }
    }
}
pub use usage::*;

mod llm_call {
    use serde::{Deserialize, Serialize};

    use super::ProviderType;
    use crate::model::CallPerformance;

    /// Separates business calls from connectivity tests so test traffic never
    /// contributes to the per-model speed samples.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CallOrigin {
        Run,
        ModelTest,
    }

    impl CallOrigin {
        pub fn as_str(self) -> &'static str {
            match self {
                Self::Run => "run",
                Self::ModelTest => "model_test",
            }
        }

        pub fn parse(raw: &str) -> Self {
            if raw == Self::ModelTest.as_str() {
                Self::ModelTest
            } else {
                Self::Run
            }
        }
    }

    #[derive(Clone, Debug)]
    pub struct NewLlmCall {
        pub call_id: String,
        pub run_id: String,
        pub conversation_id: String,
        pub provider_call_index: i64,
        pub model_hash: String,
        pub provider_type: ProviderType,
        pub provider_url: String,
        pub request_type: ProviderType,
        pub request_url: String,
        pub model_id: String,
        pub display_name: String,
        pub reasoning_effort: Option<String>,
        pub fast: bool,
        pub message_count: usize,
        pub tool_count: usize,
        pub detailed: bool,
        pub origin: CallOrigin,
        /// Whether the response arrived as a stream, which generation time requires.
        pub streaming: bool,
    }

    #[derive(Clone, Debug, Serialize)]
    pub struct LlmCallSummary {
        pub call_id: String,
        pub run_id: String,
        pub conversation_id: String,
        pub provider_call_index: i64,
        pub model_hash: Option<String>,
        pub supplier_key: Option<String>,
        pub endpoint_key: Option<String>,
        pub provider_type: String,
        pub provider_url: String,
        pub request_type: String,
        pub request_url: String,
        pub model_id: String,
        pub display_name: String,
        pub reasoning_effort: Option<String>,
        pub fast: Option<bool>,
        pub status: String,
        pub finish_reason: Option<String>,
        pub created_at_ms: i64,
        pub request_started_at_ms: Option<i64>,
        pub response_headers_at_ms: Option<i64>,
        pub first_event_at_ms: Option<i64>,
        pub first_text_at_ms: Option<i64>,
        pub first_valid_response_at_ms: Option<i64>,
        pub first_output_at_ms: Option<i64>,
        pub finished_at_ms: Option<i64>,
        pub queue_ms: Option<i64>,
        pub ttfb_ms: Option<i64>,
        pub ttft_ms: Option<i64>,
        pub ttfr_ms: Option<i64>,
        pub ttfo_ms: Option<i64>,
        pub duration_ms: Option<i64>,
        pub generation_ms: Option<i64>,
        pub generation_output_events: Option<i64>,
        pub streaming: Option<bool>,
        pub call_origin: String,
        pub observed_thinking: bool,
        pub performance: CallPerformance,
        pub input_tokens: Option<i64>,
        pub billed_input_tokens: Option<i64>,
        pub output_tokens: Option<i64>,
        pub total_tokens: Option<i64>,
        pub cache_read_tokens: Option<i64>,
        pub cache_write_tokens: Option<i64>,
        pub reasoning_tokens: Option<i64>,
        pub usage: Option<serde_json::Value>,
        pub pricing_source: Option<String>,
        pub pricing_provider_id: Option<String>,
        pub pricing_model_id: Option<String>,
        pub pricing_snapshot_at_ms: Option<i64>,
        pub unit_input_per_million: Option<String>,
        pub unit_output_per_million: Option<String>,
        pub unit_cache_read_per_million: Option<String>,
        pub unit_cache_write_per_million: Option<String>,
        pub cost_status: Option<String>,
        pub cost_basis: Option<String>,
        pub assumed_cache_hit_rate_bps: Option<i64>,
        pub estimated_cache_read_tokens: Option<i64>,
        pub input_cost: Option<String>,
        pub output_cost: Option<String>,
        pub cache_read_cost: Option<String>,
        pub cache_write_cost: Option<String>,
        pub total_cost: Option<String>,
        pub cost_calculated_at_ms: Option<i64>,
        pub cost_backfilled: bool,
        pub message_count: i64,
        pub tool_count: i64,
        pub request_bytes: Option<i64>,
        pub response_bytes: i64,
        pub stream_event_count: i64,
        pub http_status: Option<i64>,
        pub error_kind: Option<String>,
        pub error_message: Option<String>,
        pub detailed: bool,
    }

    #[derive(Clone, Debug, Serialize)]
    pub struct LlmCallRequest {
        pub headers: serde_json::Value,
        pub body: serde_json::Value,
        pub byte_count: i64,
    }

    #[derive(Clone, Debug, Serialize)]
    pub struct LlmCallResponseChunk {
        pub seq: i64,
        pub received_offset_ms: i64,
        pub data: String,
        pub byte_count: i64,
    }
}
pub use llm_call::*;

mod cursor_trace {
    use serde::Serialize;

    #[derive(Clone, Debug, Serialize)]
    pub struct CursorRunTraceSummary {
        pub request_id: String,
        pub conversation_id: Option<String>,
        pub route: String,
        pub model_id: Option<String>,
        pub status: String,
        pub request_bytes: i64,
        pub response_bytes: i64,
        pub response_event_count: i64,
        pub http_status: Option<i64>,
        pub received_at_ms: i64,
        pub first_response_at_ms: Option<i64>,
        pub finished_at_ms: Option<i64>,
        pub error_message: Option<String>,
    }

    #[derive(Clone, Debug)]
    pub struct CursorRunTraceArtifact {
        pub seq: i64,
        pub artifact_type: String,
        pub source: String,
        pub metadata: serde_json::Value,
        pub created_at_ms: i64,
        pub data: Vec<u8>,
    }
}
pub use cursor_trace::*;

mod overview {
    //! Read-only usage and cost aggregates rendered by the desktop overview page.

    use serde::Serialize;

    use crate::model::SpeedTotals;

    #[derive(Clone, Debug, PartialEq, Serialize)]
    pub struct OverviewMetrics {
        pub llm_calls: i64,
        pub successful_calls: i64,
        pub failed_calls: i64,
        pub token_usage: i64,
        pub prompt_tokens: i64,
        pub input_tokens: i64,
        pub reported_cache_input_tokens: i64,
        pub cache_read_tokens: i64,
        pub cache_write_tokens: i64,
        pub output_tokens: i64,
        pub total_cost: String,
        pub input_cost: String,
        pub output_cost: String,
        pub cache_read_cost: String,
        pub cache_write_cost: String,
        pub average_priced_cost: Option<String>,
        pub priced_calls: i64,
        pub unpriced_calls: i64,
        pub incomplete_usage_calls: i64,
        pub unreported_cache_calls: i64,
        pub assumed_cache_calls: i64,
        pub assumed_cache_cost: String,
        pub estimated_cache_read_tokens: i64,
        pub speed: SpeedAggregate,
    }

    impl Default for OverviewMetrics {
        fn default() -> Self {
            Self {
                llm_calls: 0,
                successful_calls: 0,
                failed_calls: 0,
                token_usage: 0,
                prompt_tokens: 0,
                input_tokens: 0,
                reported_cache_input_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 0,
                total_cost: "0".into(),
                input_cost: "0".into(),
                output_cost: "0".into(),
                cache_read_cost: "0".into(),
                cache_write_cost: "0".into(),
                average_priced_cost: None,
                priced_calls: 0,
                unpriced_calls: 0,
                incomplete_usage_calls: 0,
                unreported_cache_calls: 0,
                assumed_cache_calls: 0,
                assumed_cache_cost: "0".into(),
                estimated_cache_read_tokens: 0,
                speed: SpeedAggregate::default(),
            }
        }
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum TokenUsageGranularity {
        Minute,
        Hour,
        #[default]
        Day,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct TokenUsageBucket {
        pub bucket_start_ms: i64,
        pub input_tokens: i64,
        pub cache_read_tokens: i64,
        pub cache_write_tokens: i64,
        pub output_tokens: i64,
        pub input_cost: String,
        pub output_cost: String,
        pub cache_read_cost: String,
        pub cache_write_cost: String,
        pub total_cost: String,
        pub priced_calls: i64,
        pub unpriced_calls: i64,
        pub incomplete_usage_calls: i64,
        pub unreported_cache_calls: i64,
        pub assumed_cache_calls: i64,
        pub assumed_cache_cost: String,
        pub estimated_cache_read_tokens: i64,
    }

    impl Default for TokenUsageBucket {
        fn default() -> Self {
            Self {
                bucket_start_ms: 0,
                input_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 0,
                input_cost: "0".into(),
                output_cost: "0".into(),
                cache_read_cost: "0".into(),
                cache_write_cost: "0".into(),
                total_cost: "0".into(),
                priced_calls: 0,
                unpriced_calls: 0,
                incomplete_usage_calls: 0,
                unreported_cache_calls: 0,
                assumed_cache_calls: 0,
                assumed_cache_cost: "0".into(),
                estimated_cache_read_tokens: 0,
            }
        }
    }

    impl TokenUsageBucket {
        pub fn total_tokens(&self) -> i64 {
            self.input_tokens
                .saturating_add(self.cache_read_tokens)
                .saturating_add(self.cache_write_tokens)
                .saturating_add(self.output_tokens)
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct OverviewTrendBucket {
        pub bucket_start_ms: i64,
        pub token_usage: i64,
        pub total_cost: String,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct OverviewTrendSeries {
        pub id: String,
        pub label: String,
        pub token_rank: Option<i64>,
        pub cost_rank: Option<i64>,
        pub buckets: Vec<OverviewTrendBucket>,
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
    pub struct OverviewTrendBreakdown {
        pub models: Vec<OverviewTrendSeries>,
        pub suppliers: Vec<OverviewTrendSeries>,
    }

    /// Pooled generation rate: total effective output divided by total
    /// generation time, so one long call contributes in proportion to its real
    /// output and generation window.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
    pub struct SpeedAggregate {
        pub average_tokens_per_second: Option<f64>,
        pub output_tokens: i64,
        pub generation_ms: i64,
        pub samples: i64,
        /// Median first-output wait across successful streamed calls.
        pub first_output_median_ms: Option<i64>,
    }

    impl SpeedAggregate {
        pub fn from_totals(totals: SpeedTotals, first_output_median_ms: Option<i64>) -> Self {
            Self {
                average_tokens_per_second: totals.average(),
                output_tokens: totals.output_tokens,
                generation_ms: totals.generation_ms,
                samples: totals.samples,
                first_output_median_ms,
            }
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct OverviewActivityDay {
        pub date: String,
        pub token_usage: i64,
        pub total_cost: String,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct OverviewFilterSupplier {
        pub supplier_id: String,
        pub provider_id: Option<String>,
        pub source_kind: String,
        pub endpoint_key: String,
        pub label: String,
        pub provider_type: String,
        pub plugin_icon: Option<String>,
        pub active: bool,
        pub model_count: i64,
    }

    #[derive(Clone, Debug, PartialEq, Serialize)]
    pub struct OverviewSupplierBreakdown {
        pub supplier_id: String,
        pub provider_id: Option<String>,
        pub source_kind: String,
        pub endpoint_key: String,
        pub label: String,
        pub provider_type: String,
        pub plugin_icon: Option<String>,
        pub active: bool,
        pub model_count: i64,
        pub pricing_sources: Vec<String>,
        pub llm_calls: i64,
        pub successful_calls: i64,
        pub failed_calls: i64,
        pub token_usage: i64,
        pub prompt_tokens: i64,
        pub input_tokens: i64,
        pub reported_cache_input_tokens: i64,
        pub cache_read_tokens: i64,
        pub cache_write_tokens: i64,
        pub output_tokens: i64,
        pub total_cost: String,
        pub input_cost: String,
        pub output_cost: String,
        pub cache_read_cost: String,
        pub cache_write_cost: String,
        pub average_priced_cost: Option<String>,
        pub priced_calls: i64,
        pub unpriced_calls: i64,
        pub incomplete_usage_calls: i64,
        pub unreported_cache_calls: i64,
        pub assumed_cache_calls: i64,
        pub assumed_cache_cost: String,
        pub estimated_cache_read_tokens: i64,
        pub speed: SpeedAggregate,
    }

    #[derive(Clone, Debug, PartialEq, Serialize)]
    pub struct OverviewModelSummary {
        pub model_id: String,
        pub supplier_count: i64,
        pub pricing_sources: Vec<String>,
        pub llm_calls: i64,
        pub successful_calls: i64,
        pub failed_calls: i64,
        pub token_usage: i64,
        pub prompt_tokens: i64,
        pub input_tokens: i64,
        pub reported_cache_input_tokens: i64,
        pub cache_read_tokens: i64,
        pub cache_write_tokens: i64,
        pub output_tokens: i64,
        pub total_cost: String,
        pub input_cost: String,
        pub output_cost: String,
        pub cache_read_cost: String,
        pub cache_write_cost: String,
        pub average_priced_cost: Option<String>,
        pub priced_calls: i64,
        pub unpriced_calls: i64,
        pub incomplete_usage_calls: i64,
        pub unreported_cache_calls: i64,
        pub assumed_cache_calls: i64,
        pub assumed_cache_cost: String,
        pub estimated_cache_read_tokens: i64,
        pub speed: SpeedAggregate,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct OverviewFilterModel {
        pub supplier_key: String,
        pub source_kind: String,
        pub endpoint_key: String,
        pub model_id: String,
        pub label: String,
        pub group: String,
        pub provider_type: String,
        pub plugin_icon: Option<String>,
        pub active: bool,
    }

    #[derive(Clone, Debug, Default, PartialEq, Serialize)]
    pub struct Overview {
        pub metrics: OverviewMetrics,
        pub token_usage_granularity: TokenUsageGranularity,
        pub token_usage_series: Vec<TokenUsageBucket>,
        pub trend_breakdown: Option<OverviewTrendBreakdown>,
        pub activity_series: Vec<OverviewActivityDay>,
        pub suppliers: Vec<OverviewSupplierBreakdown>,
        pub models: Vec<OverviewModelSummary>,
        pub available_suppliers: Vec<OverviewFilterSupplier>,
        pub available_models: Vec<OverviewFilterModel>,
    }
}
pub use overview::*;
