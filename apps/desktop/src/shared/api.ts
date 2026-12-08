import type { AdRuntime } from "../shell/ads/types";
import type { CommitPromptLocale, Locale, LocalePreference } from "../i18n/runtime";
import type { ThemeId } from "./theme/theme";
import type { DisplayCurrency, ExchangeRates, ExchangeRateSnapshot } from "./utils/costFormat";

export type RequestFormat = "openai-chat" | "openai-responses" | "anthropic" | "gemini";

export interface CursorRequestLog
{
  id: string;
  parent_id: string | null;
  started_at_ms: number;
  source: "proxy_direct" | "proxy_local" | "backend_forward" | "backend_direct";
  kind: "http" | "connect" | "websocket";
  outcome: "pending" | "headers" | "connected" | "intercepted" | "completed" | "failed" | "interrupted";
  host: string | null;
  port: number | null;
  method: string | null;
  route: string | null;
  status: number | null;
  headers_ms: number | null;
  connected_ms: number | null;
  duration_ms: number | null;
  error_category: string | null;
  uploaded_bytes: number | null;
  downloaded_bytes: number | null;
}

export interface CursorRequestLogCoverage
{
  proxy_running: boolean;
  checked_through_ms: number | null;
  gaps: {
    from_ms: number;
    through_ms: number;
    reason: "expired" | "unknown" | "events_lost";
    dropped_events_in_session: number | null;
  }[];
}

export interface CursorUploadBlock
{
  host: string;
  at_ms: number;
  retry_at_ms: number;
  attempted_bytes: number;
  limit_bytes: number;
  reason: string;
  blocked: boolean;
}

export interface CursorRequestLogList
{
  items: CursorRequestLog[];
  next_cursor: string | null;
  coverage: CursorRequestLogCoverage;
  upload_blocks: CursorUploadBlock[];
  traffic: {
    uploaded_bytes: number;
    downloaded_bytes: number;
    unmeasured_requests: number;
  };
}

export interface CursorRequestLogDetail
{
  entry: CursorRequestLog;
  parent: CursorRequestLog | null;
  forwards: CursorRequestLog[];
  call_ids: string[];
}

export interface Provider {
  provider_id: string;
  sort_order: number;
  name: string;
  icon: string | null;
  base_url: string;
  api_key: string;
  custom_headers_enabled: boolean;
  custom_headers: Record<string, string>;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface ProviderInput {
  sort_order: number;
  name: string;
  icon: string | null;
  base_url: string;
  api_key: string;
  custom_headers_enabled: boolean;
  custom_headers: Record<string, string>;
}

export interface Model {
  model_hash: string;
  provider_id: string;
  provider_name: string;
  sort_order: number;
  display_name: string;
  request_format: RequestFormat;
  base_url: string;
  api_key: string;
  request_url_override: string | null;
  custom_headers_enabled: boolean;
  custom_headers: Record<string, string>;
  extra_params_enabled: boolean;
  extra_params: Record<string, unknown>;
  tooltip_data: string;
  model_id: string;
  reasoning_effort: string | null;
  context_window_tokens: number | null;
  max_output_tokens: number | null;
  anthropic_thinking_effort: string | null;
  thinking_budget_tokens: number | null;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface ModelInput {
  provider_id: string;
  request_format: RequestFormat;
  request_url_override: string | null;
  extra_params_enabled: boolean;
  extra_params: Record<string, unknown>;
  sort_order: number;
  display_name: string;
  tooltip_data: string;
  model_id: string;
  reasoning_effort: string | null;
  context_window_tokens: number | null;
  max_output_tokens: number | null;
  anthropic_thinking_effort: string | null;
  thinking_budget_tokens: number | null;
}

export interface LegacyModelImportPreviewItem {
  model_hash: string;
  display_name: string;
  model_id: string;
  request_format: RequestFormat;
  existing: boolean;
}

export interface LegacyModelImportPreview {
  source: string;
  total: number;
  new_models: number;
  existing_models: number;
  models: LegacyModelImportPreviewItem[];
}

export interface LegacyModelImportResult {
  imported: number;
  skipped: number;
  total: number;
}

export interface ModelConnectivityResult {
  duration_ms: number;
  generation_ms: number | null;
  first_output_ms: number | null;
  output_tokens: number | null;
  overall_tokens_per_second: number | null;
  overall_reason: SpeedUnavailableReason | null;
  tokens_per_second: number | null;
  speed_status: SpeedStatus;
  speed_reason: SpeedUnavailableReason | null;
  output: string;
}

/** How much trust a displayed rate deserves; `estimated` renders with a `≈` prefix. */
export type SpeedStatus = "measured" | "estimated" | "unavailable";

export type SpeedUnavailableReason =
  | "not_completed"
  | "not_streaming"
  | "missing_output_tokens"
  | "missing_first_output"
  | "missing_visible_output_tokens"
  | "insufficient_output_events"
  | "missing_generation"
  | "missing_duration"
  | "short_output"
  | "short_generation";

export interface CallPerformance {
  /** Output tokens divided by the whole call duration, including the first-token wait. */
  overall_tokens_per_second: number | null;
  overall_reason: SpeedUnavailableReason | null;
  speed_status: SpeedStatus;
  /** Visible output tokens divided by the generation window after the first output. */
  tokens_per_second: number | null;
  reason: SpeedUnavailableReason | null;
  first_output_ms: number | null;
  generation_ms: number | null;
}

/** Pooled generation rate with the totals behind it. */
export interface SpeedAggregate {
  average_tokens_per_second: number | null;
  output_tokens: number;
  generation_ms: number;
  samples: number;
  first_output_median_ms: number | null;
}

export type CaState = "missing" | "untrusted" | "ready" | "invalid";
export type IntegrationState = "disabled" | "enabled" | "degraded";
export interface CursorHarnessStatus {
  platform: string;
  ca: CaState;
  configured_models: number;
  enabled_models: number;
  integration: IntegrationState;
  settings_applied: boolean;
  proxy_url: string | null;
  ca_install_command: string | null;
}

export interface PortSettings {
  proxy_port: number;
  service_port: number;
}

export interface UploadLimits
{
  enabled: boolean;
  threshold_mib: number;
}

export interface ExternalApiSettings {
  enabled: boolean;
  api_key: string;
}

export interface StatisticsStorage {
  call_count: number;
  trace_count: number;
}

export type StatisticsStorageScope = "details" | "all";

export type ProxyMode = "default" | "custom";

export interface ProxySettings {
  mode: ProxyMode;
  address: string;
  auth_enabled: boolean;
  username: string;
  has_password: boolean;
}

export interface ProxySettingsInput {
  mode: ProxyMode;
  address: string;
  auth_enabled: boolean;
  username: string;
  password?: string;
}

export type TabMode = "public" | "direct" | "custom";

export interface TabSettings {
  mode: TabMode;
  address: string;
}

export interface DesktopSettings {
  silent_start: boolean;
  show_dock_icon: boolean;
  cursor_beta_proxy_enabled: boolean;
}

export interface CommitSettings {
  model_id: string;
  prompt: string;
  prompt_locale: CommitPromptLocale;
}

export interface CommitSettingsView extends CommitSettings {
  default_prompt: string;
}

export type OverviewRangePresetOption = "hour" | "twelve-hours" | "today" | "week" | "month";
export type OverviewChartMode = "tokens" | "cost";
export type OverviewChartType = "bar" | "line";
export type OverviewCalendarWindow = "year" | "month" | "week";
export type OverviewCalendarChartType = "heatmap" | "bar" | "line";

export type HomeMotionMode = "system" | "on" | "off";

export const MIN_CALLS_REFRESH_INTERVAL_SECONDS = 5;
export const MAX_CALLS_REFRESH_INTERVAL_SECONDS = 60;
export const DEFAULT_CALLS_REFRESH_INTERVAL_SECONDS = MIN_CALLS_REFRESH_INTERVAL_SECONDS;

export type CostQuotaPeriod = "week" | "month" | "year";
export type CostQuota = { amount: string; currency: DisplayCurrency };
export type CostQuotas = Record<CostQuotaPeriod, CostQuota | null>;
export type CostQuotaUsage = Record<CostQuotaPeriod, string>;

export interface InterfaceSettings extends ExchangeRates {
  cost_quotas: CostQuotas;
  sidebar_collapsed: boolean;
  locale: LocalePreference;
  theme: ThemeId;
  currency: DisplayCurrency;
  overview_range_preset: OverviewRangePresetOption;
  overview_chart_mode: OverviewChartMode;
  overview_chart_type: OverviewChartType;
  overview_calendar_window: OverviewCalendarWindow;
  overview_calendar_chart_type: OverviewCalendarChartType;
  home_motion_mode: HomeMotionMode;
  home_auto_refresh_enabled: boolean;
  home_refresh_interval_seconds: number;
  calls_refresh_interval_seconds: number;
}

export interface InterfaceSettingsPatch extends Partial<ExchangeRates> {
  cost_quotas?: Partial<CostQuotas>;
  sidebar_collapsed?: boolean;
  locale?: LocalePreference;
  theme?: ThemeId;
  currency?: DisplayCurrency;
  overview_range_preset?: OverviewRangePresetOption;
  overview_chart_mode?: OverviewChartMode;
  overview_chart_type?: OverviewChartType;
  overview_calendar_window?: OverviewCalendarWindow;
  overview_calendar_chart_type?: OverviewCalendarChartType;
  home_motion_mode?: HomeMotionMode;
  home_auto_refresh_enabled?: boolean;
  home_refresh_interval_seconds?: number;
  calls_refresh_interval_seconds?: number;
}

export interface ExchangeRateSyncState
{
  auto_sync_enabled: boolean;
  snapshot: ExchangeRateSnapshot | null;
  last_attempted_at_ms: number | null;
  last_synced_at_ms: number | null;
  last_error: string | null;
  syncing: boolean;
}

export type PricingSource = "custom" | "catalog" | "unpriced";
export type BindingMode = "auto" | "manual";
export type CatalogMatchKind = "manual" | "manual_missing" | "auto_exact" | "auto_unique" | "auto_default" | "none";
export type CostStatus = "priced" | "unpriced" | "incomplete_usage";
export type CostBasis = "reported" | "assumed_cache";
export type SourceKind = "builtin" | "plugin";

export interface PricingRates {
  input_per_million: string | null;
  output_per_million: string | null;
  cache_read_per_million: string | null;
  cache_write_per_million: string | null;
}

export interface CatalogModel {
  provider_id: string;
  provider_name: string;
  provider_api: string | null;
  model_id: string;
  model_name: string;
  rates: PricingRates;
  synced_at_ms: number;
}

export interface CatalogProviderOption {
  provider_id: string;
  provider_name: string;
  provider_api: string | null;
  model_count: number;
}

export interface CatalogSearchResult {
  total: number;
  providers: CatalogProviderOption[];
  items: CatalogModel[];
}

export interface SupplierPricingView {
  supplier_key: string;
  provider_id: string | null;
  creator_provider_id: string | null;
  source_kind: SourceKind;
  endpoint_key: string;
  model_id: string;
  display_name: string;
  provider_type: string;
  plugin_icon: string | null;
  active: boolean;
  call_count: number;
  unpriced_call_count: number;
  binding_mode: BindingMode;
  catalog_match_kind: CatalogMatchKind;
  matched_provider_id: string | null;
  matched_provider_name: string | null;
  matched_model_id: string | null;
  matched_model_name: string | null;
  matched_rates: PricingRates | null;
  custom_rates: PricingRates;
  effective_source: PricingSource;
  effective_rates: PricingRates;
  updated_at_ms: number | null;
}

export interface SaveSupplierPricingInput {
  source_kind: SourceKind;
  endpoint_key: string;
  model_id: string;
  binding_mode: BindingMode;
  catalog_provider_id: string | null;
  catalog_model_id: string | null;
  custom_rates: PricingRates;
}

export interface PricingSettings
{
  assumed_cache_hit_rate_bps: number;
}

export interface PricingSyncState {
  auto_sync_enabled: boolean;
  sync_interval_hours: number;
  catalog_model_count: number;
  last_attempted_at_ms: number | null;
  last_synced_at_ms: number | null;
  last_error: string | null;
  syncing: boolean;
  backfilling: boolean;
}

export type PluginRuntimeState = "uninitialized" | "initializing" | "ready" | "failed" | "unsupported";
export type PluginRuntimePhase = "checking" | "downloading" | "verifying" | "installing" | "validating";

export interface PluginRuntimeStatus {
  state: PluginRuntimeState;
  version: string;
  target: string | null;
  phase: PluginRuntimePhase | null;
  downloaded_bytes: number;
  total_bytes: number | null;
  error: string | null;
}

/** 插件提供的显示文本:纯字符串或 locale → 文本映射。 */
export type PluginLocalizedText = string | Record<string, string>;

export function pluginText(value: PluginLocalizedText | null | undefined, locale: string): string {
  if (!value) return "";
  if (typeof value === "string") return value;
  if (value[locale]) return value[locale];
  const language = locale.split("-")[0].toLowerCase();
  for (const [key, text] of Object.entries(value)) {
    const normalized = key.toLowerCase();
    if (normalized === language || normalized.startsWith(`${language}-`)) return text;
  }
  return value["en-US"] ?? value["en"] ?? Object.values(value)[0] ?? "";
}

export interface PluginResourceState {
  status: "ready" | "cooling" | "invalid";
  retryAtMs?: number | null;
  message?: string | null;
}

export interface PluginResourceMetric {
  id: string;
  label: PluginLocalizedText;
  unit: "percent" | "count";
  value: number;
  resetAtMs?: number | null;
}

export interface PluginResourceView {
  id: string;
  state: PluginResourceState;
  displayName: string;
  description: PluginLocalizedText | null;
  metrics: PluginResourceMetric[];
  createdAtMs: number;
}

export interface PluginAddMethod {
  type: "oauth2.0" | "oauth2.authorization-code";
  id: string;
  displayName: PluginLocalizedText;
  description: PluginLocalizedText | null;
  callback?: { port: number | null; path: string | null };
}

export interface PluginImportDescriptor {
  displayName: PluginLocalizedText;
  description: PluginLocalizedText | null;
  accept: string[];
  multiple: boolean;
}

export interface PluginResourceAction {
  id: string;
  displayName: PluginLocalizedText;
  description: PluginLocalizedText | null;
  target: "resource" | "card";
  destructive: boolean;
}

export interface PluginResourceActionField {
  id: string;
  label: PluginLocalizedText;
  value: string;
}

export interface PluginResourceActionCard {
  id: string;
  title: PluginLocalizedText;
  status: PluginLocalizedText | null;
  grantedAtMs: number | null;
  expiresAtMs: number | null;
  fields: PluginResourceActionField[];
}

export interface PluginResourceActionResult {
  title: PluginLocalizedText;
  description: PluginLocalizedText | null;
  cards: PluginResourceActionCard[];
}

export interface PluginResourceDescriptor {
  type: string;
  displayName: PluginLocalizedText;
  add: PluginAddMethod[];
  import: PluginImportDescriptor | null;
  canRefresh: boolean;
  canRemove: boolean;
  actions: PluginResourceAction[];
  resources: PluginResourceView[];
}

export interface PluginModelDescriptor {
  id: string;
  pluginId: string;
  pluginName: string;
  providerId: string;
  modelId: string;
  displayName: string;
  description: string | null;
  icon: string;
  providerType: string;
  maxOutputTokens: number | null;
  images: boolean;
  enabled: boolean;
}

export interface PluginProviderDescriptor {
  id: string;
  pluginId: string;
  displayName: PluginLocalizedText;
  description: PluginLocalizedText | null;
  providerType: string;
  resourceType: string | null;
  hasModels: boolean;
  configured: boolean;
  models: PluginModelDescriptor[];
}

export interface PluginDescriptor {
  id: string;
  name: string;
  version: string;
  author: string | null;
  icon: string;
  providers: PluginProviderDescriptor[];
  resources: PluginResourceDescriptor[];
}

export interface PluginOAuthBegin {
  sessionId: string;
  userCode: string | null;
  verificationUrl: string;
  verificationUrlComplete: string | null;
  expiresAtMs: number;
  pollIntervalMs: number;
}

export type PluginOAuthPoll =
  | { status: "pending"; pollIntervalMs: number }
  | { status: "completed"; added: number; updated: number; modelSyncError: string | null }
  | { status: "denied"; message: string | null }
  | { status: "failed"; message: string };

export interface PluginImportFile {
  name: string;
  content: string;
}

export interface PluginImportResult {
  added: number;
  updated: number;
  warnings: string[];
  modelSyncError: string | null;
}

export function configuredPluginModels(plugins: PluginDescriptor[]): PluginModelDescriptor[] {
  return plugins.flatMap((plugin) =>
    plugin.providers.flatMap((provider) => provider.configured ? provider.models.filter((model) => model.enabled) : []));
}

export interface OverviewMetrics {
  llm_calls: number;
  successful_calls: number;
  failed_calls: number;
  token_usage: number;
  prompt_tokens: number;
  input_tokens: number;
  reported_cache_input_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  output_tokens: number;
  total_cost: string;
  input_cost: string;
  output_cost: string;
  cache_read_cost: string;
  cache_write_cost: string;
  average_priced_cost: string | null;
  priced_calls: number;
  unpriced_calls: number;
  incomplete_usage_calls: number;
  unreported_cache_calls: number;
  assumed_cache_calls: number;
  assumed_cache_cost: string;
  estimated_cache_read_tokens: number;
  speed: SpeedAggregate;
}

export type TokenUsageGranularity = "minute" | "hour" | "day";

export interface OverviewTokenUsageBucket {
  bucket_start_ms: number;
  input_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  output_tokens: number;
  input_cost: string;
  output_cost: string;
  cache_read_cost: string;
  cache_write_cost: string;
  total_cost: string;
  priced_calls: number;
  unpriced_calls: number;
  incomplete_usage_calls: number;
  unreported_cache_calls: number;
  assumed_cache_calls: number;
  assumed_cache_cost: string;
  estimated_cache_read_tokens: number;
}

export interface OverviewActivityDay {
  date: string;
  token_usage: number;
  total_cost: string;
}

export interface OverviewTrendSeries {
  id: string;
  label: string;
  token_rank: number | null;
  cost_rank: number | null;
  buckets: { bucket_start_ms: number; token_usage: number; total_cost: string }[];
}

export interface OverviewTrendBreakdown {
  models: OverviewTrendSeries[];
  suppliers: OverviewTrendSeries[];
}

export interface OverviewFilterSupplier {
  supplier_id: string;
  provider_id: string | null;
  source_kind: SourceKind;
  endpoint_key: string;
  label: string;
  provider_type: string;
  plugin_icon: string | null;
  active: boolean;
  model_count: number;
}

export interface OverviewSupplierBreakdown {
  supplier_id: string;
  provider_id: string | null;
  source_kind: SourceKind;
  endpoint_key: string;
  label: string;
  provider_type: string;
  plugin_icon: string | null;
  active: boolean;
  model_count: number;
  pricing_sources: PricingSource[];
  llm_calls: number;
  successful_calls: number;
  failed_calls: number;
  token_usage: number;
  prompt_tokens: number;
  input_tokens: number;
  reported_cache_input_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  output_tokens: number;
  total_cost: string;
  input_cost: string;
  output_cost: string;
  cache_read_cost: string;
  cache_write_cost: string;
  average_priced_cost: string | null;
  priced_calls: number;
  unpriced_calls: number;
  incomplete_usage_calls: number;
  unreported_cache_calls: number;
  assumed_cache_calls: number;
  assumed_cache_cost: string;
  estimated_cache_read_tokens: number;
  speed: SpeedAggregate;
}

export interface OverviewModelSummary {
  model_id: string;
  supplier_count: number;
  pricing_sources: PricingSource[];
  llm_calls: number;
  successful_calls: number;
  failed_calls: number;
  token_usage: number;
  prompt_tokens: number;
  input_tokens: number;
  reported_cache_input_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  output_tokens: number;
  total_cost: string;
  input_cost: string;
  output_cost: string;
  cache_read_cost: string;
  cache_write_cost: string;
  average_priced_cost: string | null;
  priced_calls: number;
  unpriced_calls: number;
  incomplete_usage_calls: number;
  unreported_cache_calls: number;
  assumed_cache_calls: number;
  assumed_cache_cost: string;
  estimated_cache_read_tokens: number;
  speed: SpeedAggregate;
}

export interface OverviewFilterModel {
  supplier_key: string;
  source_kind: SourceKind;
  endpoint_key: string;
  model_id: string;
  label: string;
  group: string;
  provider_type: string;
  plugin_icon: string | null;
  active: boolean;
}

export interface Overview {
  metrics: OverviewMetrics;
  token_usage_granularity: TokenUsageGranularity;
  token_usage_series: OverviewTokenUsageBucket[];
  trend_breakdown: OverviewTrendBreakdown | null;
  activity_series: OverviewActivityDay[];
  suppliers: OverviewSupplierBreakdown[];
  models: OverviewModelSummary[];
  available_suppliers: OverviewFilterSupplier[];
  available_models: OverviewFilterModel[];
}

export interface CallListResult {
  items: LlmCall[];
  total: number;
  statistics: CallStatistics | null;
  filter_counts: CallFilterCounts | null;
}

export interface CallFilterCounts {
  suppliers: Record<string, number>;
  models: Record<string, number>;
}

export interface CallStatistics {
  total_cost: string | null;
  tokens_per_second: number | null;
  first_output_ms: number | null;
  input_tokens: number | null;
  output_tokens: number | null;
  total_tokens: number | null;
  cache_read_tokens: number | null;
  cache_write_tokens: number | null;
  reasoning_tokens: number | null;
  message_count: number | null;
  tool_count: number | null;
}

export interface LlmCall {
  call_kind: "provider_llm" | "cursor_official";
  route: "local_byok" | "external_api" | "cursor_official";
  call_id: string;
  run_id: string;
  conversation_id: string;
  provider_call_index: number;
  model_hash: string | null;
  supplier_key: string | null;
  endpoint_key: string | null;
  provider_type: string;
  provider_url: string;
  request_type: string;
  request_url: string;
  model_id: string;
  display_name: string;
  reasoning_effort: string | null;
  fast: boolean | null;
  status: string;
  finish_reason: string | null;
  created_at_ms: number;
  ttfb_ms: number | null;
  ttft_ms: number | null;
  ttfr_ms: number | null;
  ttfo_ms: number | null;
  duration_ms: number | null;
  generation_ms: number | null;
  generation_output_events: number | null;
  streaming: boolean | null;
  call_origin: "run" | "model_test";
  observed_thinking: boolean;
  performance: CallPerformance;
  input_tokens: number | null;
  billed_input_tokens: number | null;
  output_tokens: number | null;
  total_tokens: number | null;
  cache_read_tokens: number | null;
  cache_write_tokens: number | null;
  reasoning_tokens: number | null;
  pricing_source: PricingSource | null;
  pricing_provider_id: string | null;
  pricing_model_id: string | null;
  pricing_snapshot_at_ms: number | null;
  unit_input_per_million: string | null;
  unit_output_per_million: string | null;
  unit_cache_read_per_million: string | null;
  unit_cache_write_per_million: string | null;
  cost_status: CostStatus | null;
  cost_basis: CostBasis | null;
  assumed_cache_hit_rate_bps: number | null;
  estimated_cache_read_tokens: number | null;
  input_cost: string | null;
  output_cost: string | null;
  cache_read_cost: string | null;
  cache_write_cost: string | null;
  total_cost: string | null;
  cost_calculated_at_ms: number | null;
  cost_backfilled: boolean;
  message_count: number;
  tool_count: number;
  http_status: number | null;
  error_kind: string | null;
  error_message: string | null;
  detailed: boolean;
}

export interface CallDetail {
  call: LlmCall;
  request: { headers: unknown; body: unknown; byte_count: number } | null;
  response_chunks: Array<{ seq: number; received_offset_ms: number; data: string; byte_count: number }>;
  cursor_trace: {
    trace: {
      request_id: string;
      conversation_id: string | null;
      route: "local_byok" | "cursor_official";
      model_id: string | null;
      status: string;
      request_bytes: number;
      response_bytes: number;
      response_event_count: number;
      http_status: number | null;
      received_at_ms: number;
      first_response_at_ms: number | null;
      finished_at_ms: number | null;
      error_message: string | null;
    };
    artifacts: Array<{
      seq: number;
      artifact_type: string;
      source: string;
      metadata: unknown;
      created_at_ms: number;
      byte_count: number;
      encoding: "utf8" | "base64";
      data: string;
    }>;
  } | null;
}

const packagedDesktop = "__TAURI_INTERNALS__" in window
  || window.location.protocol === "tauri:"
  || window.location.hostname === "tauri.localhost";
const API_ROOT = "/__byok-api__/api";

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  let response: Response;
  try {
    response = await fetch(`${API_ROOT}${path}`, {
      ...init,
      headers: init?.body ? { "content-type": "application/json", ...init.headers } : init?.headers,
    });
  } catch (cause) {
    throw new Error(t("无法连接本地管理服务"), { cause });
  }
  if (!response.ok) {
    const body = await response.text();
    let message = body;
    try {
      const parsed = JSON.parse(body) as { message?: unknown };
      if (typeof parsed.message === "string") message = parsed.message;
    } catch {
      // Plain-text errors are already suitable for display.
    }
    throw new Error(message || `${response.status} ${response.statusText}`);
  }
  if (response.status === 204) return undefined as T;
  return response.json() as Promise<T>;
}

export const api = {
  ads: (disabledAdIds: Iterable<string>, locale: Locale) => {
    const value = [...disabledAdIds].join(",");
    return request<AdRuntime>("/promotions", {
      headers: {
        "accept-language": locale,
        ...(value ? { "disable-ad-ids": value } : {}),
      },
    });
  },
  dismissAd: (id: string, reason: string) => request<void>(`/promotions/${encodeURIComponent(id)}/dismissals`, { method: "POST", body: JSON.stringify({ reason }) }),
  providers: () => request<Provider[]>("/providers"),
  discoverProviderIcon: (baseUrl: string, signal?: AbortSignal) => request<{ image: string | null }>("/providers/icon", { method: "POST", body: JSON.stringify({ base_url: baseUrl }), signal }),
  createProvider: (provider: ProviderInput) => request<Provider>("/providers", { method: "POST", body: JSON.stringify(provider) }),
  updateProvider: (providerId: string, provider: ProviderInput) => request<Provider>(`/providers/${encodeURIComponent(providerId)}`, { method: "PUT", body: JSON.stringify(provider) }),
  deleteProvider: (providerId: string) => request<void>(`/providers/${encodeURIComponent(providerId)}`, { method: "DELETE" }),
  reorderProviders: (providerIds: string[]) => request<Provider[]>("/providers/order", { method: "PUT", body: JSON.stringify({ provider_ids: providerIds }) }),
  discoverProviderModels: (providerId: string, input: Pick<ModelInput, "request_format" | "request_url_override">) => request<{ models: string[] }>(`/providers/${encodeURIComponent(providerId)}/discover`, { method: "POST", body: JSON.stringify(input) }),
  models: () => request<Model[]>("/models"),
  createModels: (models: ModelInput[]) => request<Model[]>("/models", { method: "POST", body: JSON.stringify({ models }) }),
  reorderModels: (providerId: string, modelHashes: string[]) => request<Model[]>(`/providers/${encodeURIComponent(providerId)}/models/order`, { method: "PUT", body: JSON.stringify({ model_hashes: modelHashes }) }),
  previewV0049Models: () => request<LegacyModelImportPreview>("/models/import-v0049"),
  importV0049Models: () => request<LegacyModelImportResult>("/models/import-v0049", { method: "POST" }),
  updateModel: (hash: string, model: ModelInput) => request<Model>(`/models/${hash}`, { method: "PUT", body: JSON.stringify(model) }),
  deleteModel: (hash: string) => request<void>(`/models/${hash}`, { method: "DELETE" }),
  testModel: (hash: string, testId: string, signal?: AbortSignal) => request<ModelConnectivityResult>(`/models/${encodeURIComponent(hash)}/test/${encodeURIComponent(testId)}`, { method: "POST", signal }),
  cancelModelTest: (hash: string, testId: string) => request<void>(`/models/${encodeURIComponent(hash)}/test/${encodeURIComponent(testId)}`, { method: "DELETE" }),
  overview: (
    filter?: {
      startMs?: number;
      endMs?: number;
      suppliers?: string[];
      supplierKeys?: string[];
      bucketMs?: number;
    },
    init?: { signal?: AbortSignal },
  ) => {
    const params = new URLSearchParams();
    if (filter?.startMs != null && filter?.endMs != null) {
      params.set("start_ms", String(filter.startMs));
      params.set("end_ms", String(filter.endMs));
    }
    if (filter?.suppliers?.length) params.set("suppliers", JSON.stringify(filter.suppliers));
    if (filter?.supplierKeys?.length) params.set("supplier_keys", JSON.stringify(filter.supplierKeys));
    if (filter?.bucketMs) params.set("bucket_ms", String(filter.bucketMs));
    const query = params.toString();
    return request<Overview>(`/overview${query ? `?${query}` : ""}`, init);
  },
  costQuotaUsage: (starts: Record<CostQuotaPeriod, number>, endMs: number, signal: AbortSignal) => {
    const params = new URLSearchParams({ week_start_ms: String(starts.week), month_start_ms: String(starts.month), year_start_ms: String(starts.year), end_ms: String(endMs) });
    return request<CostQuotaUsage>(`/overview/cost-quota-usage?${params}`, { signal });
  },
  cursorHarness: () => request<CursorHarnessStatus>("/harness/cursor/status"),
  initializeCursorCa: () => request<CursorHarnessStatus>("/harness/cursor/ca/initialize", { method: "POST" }),
  plugins: () => request<PluginDescriptor[]>("/plugins"),
  pluginOAuthBegin: (pluginId: string, resourceType: string, methodId: string) => request<PluginOAuthBegin>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/add/${encodeURIComponent(methodId)}/begin`, { method: "POST" }),
  pluginOAuthPoll: (sessionId: string, signal?: AbortSignal) => request<PluginOAuthPoll>(`/plugins/oauth/${encodeURIComponent(sessionId)}/poll`, { method: "POST", signal }),
  importPluginResources: (pluginId: string, resourceType: string, files: PluginImportFile[]) => request<PluginImportResult>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/import`, { method: "POST", body: JSON.stringify(files) }),
  refreshPluginResource: (pluginId: string, resourceType: string, resourceId: string) => request<void>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/${encodeURIComponent(resourceId)}/refresh`, { method: "POST" }),
  pluginResourceAction: (pluginId: string, resourceType: string, resourceId: string, actionId: string, input: unknown = {}) => request<PluginResourceActionResult>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/${encodeURIComponent(resourceId)}/actions/${encodeURIComponent(actionId)}`, { method: "POST", body: JSON.stringify(input) }),
  deletePluginResource: (pluginId: string, resourceType: string, resourceId: string) => request<void>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/${encodeURIComponent(resourceId)}`, { method: "DELETE" }),
  syncPluginModels: (pluginId: string, providerId: string) => request<{ models: number }>(`/plugins/${encodeURIComponent(pluginId)}/providers/${encodeURIComponent(providerId)}/models/sync`, { method: "POST" }),
  setPluginModelEnabled: (pluginId: string, providerId: string, modelId: string, enabled: boolean) => request<void>(`/plugins/${encodeURIComponent(pluginId)}/providers/${encodeURIComponent(providerId)}/models/enabled`, { method: "PUT", body: JSON.stringify({ modelId, enabled }) }),
  pluginResourceExportUrl: (servicePort: number, pluginId: string, resourceType: string) => `http://127.0.0.1:${servicePort}${API_ROOT}/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/export`,
  removePluginConfiguration: (pluginId: string) => request<void>(`/plugins/${encodeURIComponent(pluginId)}`, { method: "DELETE" }),
  pluginRuntime: () => request<PluginRuntimeStatus>("/plugins/runtime"),
  initializePluginRuntime: () => request<PluginRuntimeStatus>("/plugins/runtime", { method: "POST" }),
  cancelPluginRuntimeInitialization: () => request<PluginRuntimeStatus>("/plugins/runtime", { method: "DELETE" }),
  openCursorCaInstallTerminal: async (command: string) => {
    if (!packagedDesktop) throw new Error(t("请在桌面应用中打开终端安装 CA"));
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("open_terminal_with_command", { command });
  },
  copyCursorText: async (text: string) => {
    if (!packagedDesktop) throw new Error(t("请在桌面应用中复制到系统剪贴板"));
    const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
    await writeText(text);
  },
  setCursorEnabled: (enabled: boolean) => request<CursorHarnessStatus>("/harness/cursor/enabled", { method: "PUT", body: JSON.stringify({ enabled }) }),
  calls: (
    filter?: {
      startMs?: number;
      endMs?: number;
      suppliers?: string[];
      supplierKeys?: string[];
      statistics?: boolean;
      filterCounts?: boolean;
      limit?: number;
      offset?: number;
    },
    init?: { signal?: AbortSignal },
  ) => {
    const params = new URLSearchParams();
    if (filter?.startMs != null && filter?.endMs != null) {
      params.set("start_ms", String(filter.startMs));
      params.set("end_ms", String(filter.endMs));
    }
    if (filter?.suppliers?.length) params.set("suppliers", JSON.stringify(filter.suppliers));
    if (filter?.supplierKeys?.length) params.set("supplier_keys", JSON.stringify(filter.supplierKeys));
    if (filter?.statistics) params.set("statistics", "true");
    if (filter?.filterCounts) params.set("filter_counts", "true");
    if (filter?.limit != null) params.set("limit", String(filter.limit));
    if (filter?.offset != null) params.set("offset", String(filter.offset));
    const query = params.toString();
    return request<CallListResult>(`/llm-calls${query ? `?${query}` : ""}`, init);
  },
  call: (id: string) => request<CallDetail>(`/llm-calls/${encodeURIComponent(id)}`),
  cursorRequestLogs: (query: URLSearchParams, signal?: AbortSignal) => request<CursorRequestLogList>(`/cursor-request-logs?${query}`, { signal }),
  cursorRequestLog: (id: string, signal?: AbortSignal) => request<CursorRequestLogDetail>(`/cursor-request-logs/${encodeURIComponent(id)}`, { signal }),
  openCallDetails: async (id: string) => {
    const url = new URL(window.location.href);
    url.hash = `/calls/${encodeURIComponent(id)}`;
    await request<void>("/desktop/open-external-url", { method: "POST", body: JSON.stringify({ url: url.toString() }) });
  },
  openExternalUrl: (url: string) => request<void>("/desktop/open-external-url", { method: "POST", body: JSON.stringify({ url }) }),
  observability: () => request<{ detailed: boolean }>("/settings/observability"),
  setObservability: (detailed: boolean) => request<{ detailed: boolean }>("/settings/observability", { method: "PUT", body: JSON.stringify({ detailed }) }),
  ports: () => request<PortSettings>("/settings/ports"),
  setPorts: (settings: PortSettings) => request<PortSettings>("/settings/ports", { method: "PUT", body: JSON.stringify(settings) }),
  uploadLimits: () => request<UploadLimits>("/settings/upload-limits"),
  setUploadLimits: (limits: UploadLimits) => request<UploadLimits>("/settings/upload-limits", { method: "PUT", body: JSON.stringify(limits) }),
  externalApiSettings: () => request<ExternalApiSettings>("/settings/external-api"),
  setExternalApiSettings: (settings: ExternalApiSettings) => request<ExternalApiSettings>("/settings/external-api", { method: "PUT", body: JSON.stringify(settings) }),
  statisticsStorage: () => request<StatisticsStorage>("/settings/storage/statistics"),
  clearStatisticsStorage: (scope: StatisticsStorageScope) => request<StatisticsStorage>("/settings/storage/statistics", { method: "DELETE", body: JSON.stringify({ scope }) }),
  proxySettings: () => request<ProxySettings>("/settings/proxy"),
  setProxySettings: (settings: ProxySettingsInput) => request<ProxySettings>("/settings/proxy", { method: "PUT", body: JSON.stringify(settings) }),
  tabSettings: () => request<TabSettings>("/settings/tab"),
  setTabSettings: (settings: TabSettings) => request<TabSettings>("/settings/tab", { method: "PUT", body: JSON.stringify(settings) }),
  desktopSettings: () => request<DesktopSettings>("/settings/desktop"),
  setDesktopSettings: (settings: DesktopSettings) => request<DesktopSettings>("/settings/desktop", { method: "PUT", body: JSON.stringify(settings) }),
  commitSettings: (locale: Locale) => request<CommitSettingsView>("/settings/commit", { headers: { "accept-language": locale } }),
  setCommitSettings: (settings: CommitSettings) => request<CommitSettingsView>("/settings/commit", { method: "PUT", body: JSON.stringify(settings) }),
  interfaceSettings: () => request<InterfaceSettings>("/settings/interface"),
  updateInterfaceSettings: (patch: InterfaceSettingsPatch) => request<InterfaceSettings>("/settings/interface", { method: "PUT", body: JSON.stringify(patch) }),
  exchangeRateSyncStatus: () => request<ExchangeRateSyncState>("/settings/exchange-rates"),
  setExchangeRateAutoSync: (enabled: boolean) => request<ExchangeRateSyncState>("/settings/exchange-rates", { method: "PUT", body: JSON.stringify({ auto_sync_enabled: enabled }) }),
  syncExchangeRates: () => request<ExchangeRateSyncState>("/settings/exchange-rates", { method: "POST" }),
  pricingCatalog: (filter?: { query?: string; providerId?: string; limit?: number; offset?: number }) => {
    const params = new URLSearchParams();
    if (filter?.query) params.set("query", filter.query);
    if (filter?.providerId) params.set("provider_id", filter.providerId);
    if (filter?.limit != null) params.set("limit", String(filter.limit));
    if (filter?.offset != null) params.set("offset", String(filter.offset));
    const query = params.toString();
    return request<CatalogSearchResult>(`/pricing/catalog${query ? `?${query}` : ""}`);
  },
  pricingModels: () => request<SupplierPricingView[]>("/pricing/models"),
  savePricingModel: (input: SaveSupplierPricingInput) => request<SupplierPricingView>("/pricing/models", { method: "PUT", body: JSON.stringify(input) }),
  pricingSettings: () => request<PricingSettings>("/pricing/settings"),
  savePricingSettings: (settings: PricingSettings) => request<PricingSettings>("/pricing/settings", { method: "PUT", body: JSON.stringify(settings) }),
  pricingSync: () => request<PricingSyncState>("/pricing/sync"),
  setPricingAutoSync: (autoSyncEnabled: boolean) => request<PricingSyncState>("/pricing/sync", { method: "PUT", body: JSON.stringify({ auto_sync_enabled: autoSyncEnabled }) }),
  syncPricingNow: () => request<PricingSyncState>("/pricing/sync", { method: "POST" }),
};
