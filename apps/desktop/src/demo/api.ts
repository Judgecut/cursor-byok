import type {
  CallDetail,
  CallListResult,
  CallPerformance,
  CatalogModel,
  CatalogProviderOption,
  CatalogSearchResult,
  CursorHarnessStatus,
  DesktopSettings,
  ExternalApiSettings,
  InterfaceSettings,
  InterfaceSettingsPatch,
  ExchangeRateSyncState,
  LlmCall,
  Model,
  Overview,
  OverviewActivityDay,
  OverviewFilterModel,
  OverviewFilterSupplier,
  OverviewMetrics,
  OverviewModelSummary,
  OverviewSupplierBreakdown,
  OverviewTokenUsageBucket,
  OverviewTrendSeries,
  PricingRates,
  PricingSettings,
  PricingSource,
  PricingSyncState,
  Provider,
  ProviderInput,
  ProxySettings,
  SaveSupplierPricingInput,
  SpeedAggregate,
  StatisticsStorage,
  SupplierPricingView,
  TabSettings,
} from "../shared/api";
import { DEFAULT_CALLS_REFRESH_INTERVAL_SECONDS, MAX_CALLS_REFRESH_INTERVAL_SECONDS, MIN_CALLS_REFRESH_INTERVAL_SECONDS } from "../shared/api";
import { CURRENCY_SYMBOLS, exchangeRateKey, normalizeCostQuotaAmount, normalizeExchangeRate, type DisplayCurrency } from "../shared/utils/costFormat";
import { COST_QUOTA_PERIODS } from "../shared/utils/costQuota";

const API_ROOT = "/__byok-api__/api";
const DEMO_NOW = Date.now();
const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;
const DAY_MS = 24 * HOUR_MS;
const MAX_RANGE_BUCKETS = 60;
const MIN_SPEED_GENERATION_MS = 200;
const DEFAULT_ASSUMED_CACHE_HIT_RATE_BPS = 9_000;
// Demo fiction: this supplier has a long settled history where it never reports
// cache details, so its newest calls are the only ones the estimator covers.
const DEMO_CACHE_HISTORY_CALLS = 36;
const DEMO_CACHE_HISTORY_MIN_SAMPLES = 20;
const DEMO_CACHE_OMITTING_MODEL_ID = "deepseek-chat";

const demoRequestPaths = {
  "openai-chat": "/v1/chat/completions",
  "openai-responses": "/v1/responses",
  anthropic: "/v1/messages",
  gemini: "/v1beta/models",
};

let models: Model[] = [
  createModel({ hash: "mock-claude-sonnet", order: 1, name: "Claude Sonnet 4", type: "anthropic", url: "https://api.anthropic.com", modelId: "claude-sonnet-4-20250514" }),
  createModel({ hash: "mock-claude-opus", order: 2, name: "Claude Opus 4", type: "anthropic", url: "https://api.anthropic.com", modelId: "claude-opus-4-20250514" }),
  createModel({ hash: "mock-gpt", order: 3, name: "GPT-5.2", type: "openai", url: "https://api.openai.com", modelId: "gpt-5.2" }),
  createModel({ hash: "mock-o3", order: 4, name: "o3", type: "openai", url: "https://api.openai.com", modelId: "o3" }),
  createModel({ hash: "mock-deepseek-v3", order: 5, name: "DeepSeek V3.2", type: "openai", url: "https://api.deepseek.com", modelId: "deepseek-chat", endpoint: "/v1/chat/completions" }),
  createModel({ hash: "mock-deepseek-r1", order: 6, name: "DeepSeek R1", type: "openai", url: "https://api.deepseek.com", modelId: "deepseek-reasoner", endpoint: "/v1/chat/completions" }),
  createModel({ hash: "mock-gemini-pro", order: 7, name: "Gemini 2.5 Pro", type: "openai", url: "https://generativelanguage.googleapis.com", modelId: "gemini-2.5-pro", endpoint: "/v1beta/openai/chat/completions" }),
  createModel({ hash: "mock-gemini-flash", order: 8, name: "Gemini 2.5 Flash", type: "openai", url: "https://generativelanguage.googleapis.com", modelId: "gemini-2.5-flash", endpoint: "/v1beta/openai/chat/completions" }),
  createModel({ hash: "mock-qwen-max", order: 9, name: "Qwen3 Max", type: "openai", url: "https://dashscope.aliyuncs.com/compatible-mode", modelId: "qwen3-max", endpoint: "/v1/chat/completions" }),
  createModel({ hash: "mock-qwen-plus", order: 10, name: "Qwen Plus", type: "openai", url: "https://dashscope.aliyuncs.com/compatible-mode", modelId: "qwen-plus", endpoint: "/v1/chat/completions" }),
  createModel({ hash: "mock-kimi-k2", order: 11, name: "Kimi K2", type: "openai", url: "https://api.moonshot.cn", modelId: "kimi-k2-0711-preview", endpoint: "/v1/chat/completions" }),
  createModel({ hash: "mock-kimi-128k", order: 12, name: "Moonshot V1 128K", type: "openai", url: "https://api.moonshot.cn", modelId: "moonshot-v1-128k", endpoint: "/v1/chat/completions" }),
  createModel({ hash: "mock-glm-45", order: 13, name: "GLM-4.5", type: "openai", url: "https://open.bigmodel.cn", modelId: "glm-4.5", endpoint: "/api/paas/v4/chat/completions" }),
  createModel({ hash: "mock-glm-air", order: 14, name: "GLM-4.5-Air", type: "openai", url: "https://open.bigmodel.cn", modelId: "glm-4.5-air", endpoint: "/api/paas/v4/chat/completions" }),
  createModel({ hash: "mock-mistral-large", order: 15, name: "Mistral Large", type: "openai", url: "https://api.mistral.ai", modelId: "mistral-large-latest", endpoint: "/v1/chat/completions" }),
  createModel({ hash: "mock-mistral-small", order: 16, name: "Mistral Small", type: "openai", url: "https://api.mistral.ai", modelId: "mistral-small-latest", endpoint: "/v1/chat/completions" }),
];

const cacheOmittedModelIndex = models.findIndex((model) => model.model_id === DEMO_CACHE_OMITTING_MODEL_ID);
const reportingModels = models.filter((_, index) => index !== cacheOmittedModelIndex);

let providers: Provider[] = [...new Map(models.map((model) => [
  model.provider_id,
  {
    provider_id: model.provider_id,
    sort_order: 0,
    name: model.provider_name,
    icon: null,
    base_url: model.base_url,
    api_key: model.api_key,
    custom_headers_enabled: model.custom_headers_enabled,
    custom_headers: model.custom_headers,
    created_at_ms: model.created_at_ms,
    updated_at_ms: model.updated_at_ms,
  },
])).values()].map((provider, index) => ({ ...provider, sort_order: index + 1 }));

const DEMO_CATALOG: CatalogModel[] = [
  catalogEntry("anthropic", "Anthropic", "https://api.anthropic.com", "claude-sonnet-4-20250514", "Claude Sonnet 4", { input_per_million: "3", output_per_million: "15", cache_read_per_million: "0.3", cache_write_per_million: "3.75" }),
  catalogEntry("anthropic", "Anthropic", "https://api.anthropic.com", "claude-opus-4-20250514", "Claude Opus 4", { input_per_million: "15", output_per_million: "75", cache_read_per_million: "1.5", cache_write_per_million: "18.75" }),
  catalogEntry("openai", "OpenAI", "https://api.openai.com", "gpt-5.2", "GPT-5.2", { input_per_million: "2.5", output_per_million: "10", cache_read_per_million: "0.625", cache_write_per_million: "0" }),
  catalogEntry("openai", "OpenAI", "https://api.openai.com", "o3", "o3", { input_per_million: "2", output_per_million: "8", cache_read_per_million: "0.5", cache_write_per_million: "0" }),
  catalogEntry("deepseek", "DeepSeek", "https://api.deepseek.com", "deepseek-chat", "DeepSeek Chat", { input_per_million: "0.27", output_per_million: "1.1", cache_read_per_million: "0.07", cache_write_per_million: "0" }),
  catalogEntry("deepseek", "DeepSeek", "https://api.deepseek.com", "deepseek-reasoner", "DeepSeek Reasoner", { input_per_million: "0.55", output_per_million: "2.19", cache_read_per_million: "0.14", cache_write_per_million: "0" }),
  catalogEntry("google", "Google", "https://generativelanguage.googleapis.com", "gemini-2.5-pro", "Gemini 2.5 Pro", { input_per_million: "1.25", output_per_million: "10", cache_read_per_million: "0.31", cache_write_per_million: "0" }),
  catalogEntry("google", "Google", "https://generativelanguage.googleapis.com", "gemini-2.5-flash", "Gemini 2.5 Flash", { input_per_million: "0.15", output_per_million: "0.6", cache_read_per_million: "0.0375", cache_write_per_million: "0" }),
];

const EMPTY_RATES: PricingRates = {
  input_per_million: null,
  output_per_million: null,
  cache_read_per_million: null,
  cache_write_per_million: null,
};

function catalogEntry(
  provider_id: string,
  provider_name: string,
  provider_api: string | null,
  model_id: string,
  model_name: string,
  rates: PricingRates,
): CatalogModel {
  return { provider_id, provider_name, provider_api, model_id, model_name, rates, synced_at_ms: DEMO_NOW - 30 * MINUTE_MS };
}

function supplierIdForModel(model: Model): string {
  return `builtin::provider::${model.provider_id}`;
}

function supplierKeyFor(model: Model): string {
  return `builtin::${model.base_url}::${model.model_id}`;
}

function supplierIdOfCall(call: LlmCall): string {
  const endpointKey = call.endpoint_key || call.request_url || call.provider_url;
  if (call.provider_type === "plugin" || endpointKey.startsWith("plugin://")) {
    return `plugin::${endpointKey}`;
  }
  const model = models.find((item) => item.model_hash === call.model_hash);
  return model ? supplierIdForModel(model) : `builtin::host::${endpointLabel(endpointKey)}`;
}

function endpointLabel(endpointKey: string): string {
  try {
    return new URL(endpointKey).hostname.toLowerCase();
  } catch {
    return endpointKey;
  }
}

function timestampForCall(index: number): number {
  if (index < 6) return DEMO_NOW - (index + 1) * MINUTE_MS;
  if (index < 18) return DEMO_NOW - (index - 4) * 5 * MINUTE_MS;
  if (index < 36) return DEMO_NOW - (index - 15) * HOUR_MS;
  return DEMO_NOW - (index - 34) * 14 * HOUR_MS;
}

const calls: LlmCall[] = Array.from({ length: 84 }, (_, index) => {
  // Newest entries belong to the cache-omitting supplier; older entries spread
  // over suppliers that report cache details, which never justify estimation.
  const model = index < DEMO_CACHE_HISTORY_CALLS
    ? models[cacheOmittedModelIndex]
    : reportingModels[(index - DEMO_CACHE_HISTORY_CALLS) % reportingModels.length];
  const failed = index % 17 === 7;
  const catalog = DEMO_CATALOG.find((item) => item.model_id === model.model_id);
  const rawInput = 1_200 + (index % 11) * 340;
  const outputTokens = failed ? 0 : 760 + (index % 9) * 135;
  const cacheOmitted = index < DEMO_CACHE_HISTORY_CALLS || index % 12 === 1;
  const olderCacheOmittedCalls = index < DEMO_CACHE_HISTORY_CALLS
    ? DEMO_CACHE_HISTORY_CALLS - 1 - index
    : 0;
  const cacheReadTokens = cacheOmitted ? null : index % 13 === 0 ? 0 : 95_000 + (index % 7) * 12_500;
  const cacheWriteTokens = cacheOmitted ? null : index % 3 === 0 ? 480 + (index % 5) * 90 : 0;
  const pricingSource: PricingSource = catalog ? (index % 9 === 0 ? "custom" : "catalog") : "unpriced";
  const costStatus = catalog ? "priced" : "unpriced";
  const hasCacheReadDiscount = catalog != null
    && Number(catalog.rates.cache_read_per_million) < Number(catalog.rates.input_per_million);
  const assumedCache = catalog != null
    && cacheOmitted
    && rawInput >= 1_024
    && hasCacheReadDiscount
    && olderCacheOmittedCalls >= DEMO_CACHE_HISTORY_MIN_SAMPLES;
  const assumedHitRateBps = assumedCache ? DEFAULT_ASSUMED_CACHE_HIT_RATE_BPS : null;
  const estimatedCacheReadTokens = assumedHitRateBps === null ? null : Math.round(rawInput * assumedHitRateBps / 10_000);
  const billedInput = estimatedCacheReadTokens != null ? rawInput - estimatedCacheReadTokens : rawInput;
  const effectiveCacheRead = estimatedCacheReadTokens ?? cacheReadTokens ?? 0;
  const effectiveCacheWrite = cacheWriteTokens ?? 0;
  const costBasis = !catalog ? null : assumedCache ? "assumed_cache" : "reported";
  const inputCost = catalog ? formatNano(mulRate(billedInput, catalog.rates.input_per_million)) : null;
  const outputCost = catalog ? formatNano(mulRate(outputTokens, catalog.rates.output_per_million)) : null;
  const cacheReadCost = catalog ? formatNano(mulRate(effectiveCacheRead, catalog.rates.cache_read_per_million)) : null;
  const cacheWriteCost = catalog ? formatNano(mulRate(effectiveCacheWrite, catalog.rates.cache_write_per_million)) : null;
  const totalNano = catalog
    ? mulRate(billedInput, catalog.rates.input_per_million)
      + mulRate(outputTokens, catalog.rates.output_per_million)
      + mulRate(effectiveCacheRead, catalog.rates.cache_read_per_million)
      + mulRate(effectiveCacheWrite, catalog.rates.cache_write_per_million)
    : null;
  const firstOutputMs = 380 + (index % 8) * 145;
  const generationMs = failed ? null : 4_800 + (index % 7) * 980;
  const observedThinking = index % 2 === 0;
  const reasoningTokens = index % 2 === 0 ? 420 + (index % 5) * 45 : null;
  const streaming = true;
  const reportedInputTokens = model.request_format === "anthropic"
    ? rawInput
    : rawInput + (cacheReadTokens ?? 0) + (cacheWriteTokens ?? 0);

  return {
    call_kind: "provider_llm",
    route: "local_byok",
    call_id: `mock-call-${String(index + 1).padStart(3, "0")}`,
    run_id: `mock-run-${Math.floor(index / 3) + 1}`,
    conversation_id: `mock-conversation-${Math.floor(index / 4) + 1}`,
    provider_call_index: index + 1,
    model_hash: model.model_hash,
    supplier_key: supplierKeyFor(model),
    endpoint_key: model.base_url,
    provider_type: model.request_format,
    provider_url: model.base_url,
    request_type: model.request_format,
    request_url: model.request_url_override ?? (model.request_format === "gemini" ? `${model.base_url}${demoRequestPaths.gemini}/${model.model_id}:streamGenerateContent?alt=sse` : `${model.base_url}${demoRequestPaths[model.request_format]}`),
    model_id: model.model_id,
    display_name: model.display_name,
    reasoning_effort: index % 2 === 0 ? "high" : null,
    fast: index % 3 === 0,
    status: failed ? "failed" : "completed",
    finish_reason: failed ? null : "stop",
    created_at_ms: timestampForCall(index),
    ttfb_ms: 190 + (index % 6) * 24,
    ttfr_ms: 260 + (index % 6) * 28,
    ttft_ms: 340 + (index % 6) * 32,
    ttfo_ms: firstOutputMs,
    duration_ms: failed ? 812 : firstOutputMs + (generationMs ?? 0),
    generation_ms: generationMs,
    generation_output_events: failed ? 0 : 20,
    streaming,
    call_origin: "run" as const,
    observed_thinking: observedThinking,
    performance: evaluatePerformance({
      status: failed ? "failed" : "completed",
      streaming,
      outputTokens,
      reasoningTokens,
      observedThinking,
      firstOutputMs,
      generationMs,
      generationOutputEvents: failed ? 0 : 20,
      durationMs: failed ? 812 : firstOutputMs + (generationMs ?? 0),
    }),
    input_tokens: reportedInputTokens,
    billed_input_tokens: billedInput,
    output_tokens: outputTokens,
    total_tokens: failed ? billedInput : rawInput + outputTokens + (cacheReadTokens ?? 0) + (cacheWriteTokens ?? 0),
    cache_read_tokens: cacheReadTokens,
    cache_write_tokens: cacheWriteTokens,
    reasoning_tokens: reasoningTokens,
    pricing_source: pricingSource,
    pricing_provider_id: catalog?.provider_id ?? null,
    pricing_model_id: catalog?.model_id ?? null,
    pricing_snapshot_at_ms: DEMO_NOW - 30 * MINUTE_MS,
    unit_input_per_million: catalog?.rates.input_per_million ?? null,
    unit_output_per_million: catalog?.rates.output_per_million ?? null,
    unit_cache_read_per_million: catalog?.rates.cache_read_per_million ?? null,
    unit_cache_write_per_million: catalog?.rates.cache_write_per_million ?? null,
    cost_status: costStatus,
    cost_basis: costBasis,
    assumed_cache_hit_rate_bps: assumedHitRateBps,
    estimated_cache_read_tokens: estimatedCacheReadTokens,
    input_cost: inputCost,
    output_cost: outputCost,
    cache_read_cost: cacheReadCost,
    cache_write_cost: cacheWriteCost,
    total_cost: totalNano == null ? null : formatNano(totalNano),
    cost_calculated_at_ms: timestampForCall(index),
    cost_backfilled: index % 5 === 0,
    message_count: 14 + (index % 8),
    tool_count: 3 + (index % 5),
    http_status: failed ? 429 : 200,
    error_kind: failed ? "provider_rate_limit" : null,
    error_message: failed ? "Mock provider rate limit" : null,
    detailed: true,
  };
});

let pricingSettings: PricingSettings = { assumed_cache_hit_rate_bps: DEFAULT_ASSUMED_CACHE_HIT_RATE_BPS };

let pricingSyncState: PricingSyncState = {
  auto_sync_enabled: true,
  sync_interval_hours: 6,
  catalog_model_count: DEMO_CATALOG.length,
  last_attempted_at_ms: DEMO_NOW - 30 * MINUTE_MS,
  last_synced_at_ms: DEMO_NOW - 30 * MINUTE_MS,
  last_error: null,
  syncing: false,
  backfilling: false,
};

const pricingConfigs = new Map<string, SaveSupplierPricingInput>();

let harnessStatus: CursorHarnessStatus = {
  platform: "macos",
  ca: "ready",
  configured_models: models.length,
  enabled_models: models.length,
  integration: "enabled",
  settings_applied: true,
  proxy_url: "http://127.0.0.1:54321",
  ca_install_command: null,
};

let detailed = true;
let portSettings = { proxy_port: 0, service_port: 0 };
let desktopSettings: DesktopSettings = { silent_start: false, show_dock_icon: true, cursor_beta_proxy_enabled: true };
let externalApiSettings: ExternalApiSettings = { enabled: false, api_key: "" };
let proxySettings: ProxySettings = {
  mode: "default",
  address: "",
  auth_enabled: false,
  username: "",
  has_password: false,
};
let tabSettings: TabSettings = { mode: "public", address: "" };
let storage: StatisticsStorage = { call_count: calls.length, trace_count: calls.length };
let interfaceSettings: InterfaceSettings = {
  cost_quotas: { week: null, month: null, year: null },
  sidebar_collapsed: false,
  locale: "system",
  theme: "default-dark",
  currency: "USD",
  cny_rate: null,
  eur_rate: null,
  jpy_rate: null,
  twd_rate: null,
  try_rate: null,
  krw_rate: null,
  overview_range_preset: "month",
  overview_chart_mode: "tokens",
  overview_chart_type: "bar",
  overview_calendar_window: "year",
  overview_calendar_chart_type: "heatmap",
  home_motion_mode: "system",
  home_auto_refresh_enabled: true,
  home_refresh_interval_seconds: 30,
  calls_refresh_interval_seconds: DEFAULT_CALLS_REFRESH_INTERVAL_SECONDS,
};

let exchangeRateSync: ExchangeRateSyncState = { auto_sync_enabled: false, snapshot: null, last_attempted_at_ms: null, last_synced_at_ms: null, last_error: null, syncing: false };

export function installDemoApi(initialInterface?: Partial<Pick<InterfaceSettings, "locale" | "theme">>) {
  interfaceSettings = {
    ...interfaceSettings,
    ...(initialInterface?.locale ? { locale: initialInterface.locale } : {}),
    ...(initialInterface?.theme ? { theme: initialInterface.theme } : {}),
  };
  const nativeFetch = window.fetch.bind(window);

  window.fetch = async (input, init) => {
    const requestUrl = input instanceof Request ? input.url : input instanceof URL ? input.href : input;
    const url = new URL(requestUrl, window.location.href);
    if (!url.pathname.startsWith(API_ROOT)) return nativeFetch(input, init);

    const path = url.pathname.slice(API_ROOT.length) || "/";
    const method = (init?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase();
    const body = await readBody(input, init);

    if (path === "/promotions") return json({ slots: [] });
    if (path === "/plugins/runtime" && method === "GET") {
      return json({
        state: "unsupported",
        version: "0.0.0",
        target: null,
        phase: null,
        downloaded_bytes: 0,
        total_bytes: null,
        error: null,
      });
    }
    if (path === "/plugins" && method === "GET") return json([]);
    if (path === "/providers" && method === "GET") return json(providers);
    if (path === "/providers/icon" && method === "POST") return json({ image: null });
    if (path === "/providers" && method === "POST") {
      const now = Date.now();
      const provider: Provider = { ...body as ProviderInput, provider_id: `demo-${crypto.randomUUID()}`, created_at_ms: now, updated_at_ms: now };
      providers = [...providers, provider];
      return json(provider);
    }
    if (path === "/providers/order" && method === "PUT") {
      const providerIds = readStringList(body, "provider_ids");
      const byId = new Map(providers.map((provider) => [provider.provider_id, provider]));
      if (!providerIds || providerIds.length !== providers.length || new Set(providerIds).size !== providers.length || providerIds.some((id) => !byId.has(id))) {
        return json({ message: "provider configuration changed; refresh and try sorting again" }, 400);
      }
      const now = Date.now();
      providers = providerIds.map((id, index) => ({
        ...byId.get(id)!,
        sort_order: index + 1,
        updated_at_ms: now,
      }));
      models = sortDemoModels(models, providers);
      return json(providers);
    }
    if (/^\/providers\/[^/]+\/discover$/.test(path) && method === "POST") {
      const providerId = decodeURIComponent(path.split("/")[2]);
      const input = body as Pick<Model, "request_format" | "request_url_override">;
      const discovered = models.filter((model) => model.provider_id === providerId && model.request_format === input.request_format && model.request_url_override === input.request_url_override).map((model) => model.model_id);
      return json({ models: discovered });
    }
    const providerModelsOrderMatch = path.match(/^\/providers\/([^/]+)\/models\/order$/);
    if (providerModelsOrderMatch && method === "PUT") {
      const providerId = decodeURIComponent(providerModelsOrderMatch[1]);
      if (!providers.some((provider) => provider.provider_id === providerId)) {
        return json({ message: `provider ${providerId} not found` }, 404);
      }
      const modelHashes = readStringList(body, "model_hashes");
      const scoped = models.filter((model) => model.provider_id === providerId);
      const byHash = new Map(scoped.map((model) => [model.model_hash, model]));
      if (!modelHashes || modelHashes.length !== scoped.length || new Set(modelHashes).size !== scoped.length || modelHashes.some((hash) => !byHash.has(hash))) {
        return json({ message: "model configuration changed; refresh and try sorting again" }, 400);
      }
      const now = Date.now();
      const updatedByHash = new Map(
        modelHashes.map((hash, index) => [hash, { ...byHash.get(hash)!, sort_order: index + 1, updated_at_ms: now }]),
      );
      models = sortDemoModels(
        models.map((model) => updatedByHash.get(model.model_hash) ?? model),
        providers,
      );
      return json(models);
    }
    if (/^\/providers\/[^/]+$/.test(path)) {
      if (method === "DELETE") return empty();
      const providerId = decodeURIComponent(path.split("/")[2]);
      const provider = providers.find((item) => item.provider_id === providerId);
      if (!provider) return json({ message: `provider ${providerId} not found` }, 404);
      if (method === "PUT") {
        Object.assign(provider, body as ProviderInput, { updated_at_ms: Date.now() });
        models = models.map((model) => model.provider_id === providerId ? { ...model, provider_name: provider.name, base_url: provider.base_url, api_key: provider.api_key, custom_headers_enabled: provider.custom_headers_enabled, custom_headers: provider.custom_headers } : model);
      }
      return json(provider);
    }
    if (path === "/models" && method === "GET") return json(models);
    if (path === "/models" && method === "POST") return json(models);
    if (path === "/models/import-v0049" && method === "GET") {
      return json({ source: "demo", total: 0, new_models: 0, existing_models: 0, models: [] });
    }
    if (path === "/models/import-v0049") return json({ imported: 0, skipped: 0, total: 0 });
    if (/^\/models\/[^/]+\/test\/[^/]+$/.test(path) && method === "POST") {
      return json({ duration_ms: 1_284, generation_ms: 1_020, first_output_ms: 418, output_tokens: 42, overall_tokens_per_second: 42_000 / 1_284, overall_reason: null, tokens_per_second: 40.2, speed_status: "estimated", speed_reason: null, output: "Mock connectivity test passed." });
    }
    if (/^\/models\/[^/]+\/test\/[^/]+$/.test(path) || /^\/models\/[^/]+$/.test(path)) {
      return method === "DELETE" ? empty() : json(models[0]);
    }
    if (path === "/overview") return json(createOverview(url.searchParams));
    if (path === "/overview/cost-quota-usage")
    {
      const end = Number(url.searchParams.get("end_ms"));
      const usage = { week: "0", month: "0", year: "0" };
      for (const period of COST_QUOTA_PERIODS)
      {
        const start = Number(url.searchParams.get(`${period}_start_ms`));
        const nano = calls.reduce((sum, call) => call.created_at_ms >= start && call.created_at_ms < end && call.status !== "running" && call.cost_status === "priced" ? sum + toNano(call.total_cost) : sum, 0);
        usage[period] = formatNano(nano);
      }
      return json(usage);
    }
    if (path === "/llm-calls") return json(listCalls(url.searchParams));
    if (path.startsWith("/llm-calls/")) return json(createCallDetail(path.slice("/llm-calls/".length)));
    if (path === "/pricing/catalog" && method === "GET") return json(searchCatalog(url.searchParams));
    if (path === "/pricing/models" && method === "GET") return json(buildSupplierPricingViews());
    if (path === "/pricing/models" && method === "PUT") {
      const saveInput = body as SaveSupplierPricingInput;
      const key = `${saveInput.source_kind}::${saveInput.endpoint_key}::${saveInput.model_id}`;
      if (saveInput.binding_mode === "auto" && !hasAnyRate(saveInput.custom_rates)) {
        pricingConfigs.delete(key);
      } else {
        pricingConfigs.set(key, saveInput);
      }
      const updated = buildSupplierPricingViews().find((item) => item.supplier_key === key) ?? buildSupplierPricingViews()[0];
      return json(updated);
    }
    if (path === "/pricing/settings" && method === "GET")
    {
      return json(pricingSettings);
    }
    if (path === "/pricing/settings" && method === "PUT")
    {
      const bps = (body as Partial<PricingSettings> | null)?.assumed_cache_hit_rate_bps;
      if (typeof bps !== "number" || !Number.isInteger(bps) || bps < 0 || bps > 10_000)
      {
        return json({ message: "Assumed cache hit rate must be between 0% and 100%" }, 400);
      }
      pricingSettings = { assumed_cache_hit_rate_bps: bps };
      return json(pricingSettings);
    }
    if (path === "/pricing/sync" && method === "GET") return json(pricingSyncState);
    if (path === "/pricing/sync" && method === "PUT") {
      const enabled = Boolean((body as { auto_sync_enabled?: unknown } | null)?.auto_sync_enabled);
      pricingSyncState = { ...pricingSyncState, auto_sync_enabled: enabled };
      return json(pricingSyncState);
    }
    if (path === "/pricing/sync" && method === "POST") {
      pricingSyncState = { ...pricingSyncState, last_attempted_at_ms: DEMO_NOW, last_synced_at_ms: DEMO_NOW, last_error: null };
      return json(pricingSyncState);
    }
    if (path === "/harness/cursor/status") return json(harnessStatus);
    if (path === "/harness/cursor/ca/initialize") return json(harnessStatus);
    if (path === "/harness/cursor/enabled") {
      const enabled = Boolean((body as { enabled?: unknown } | null)?.enabled);
      harnessStatus = {
        ...harnessStatus,
        integration: enabled ? "enabled" : "disabled",
        settings_applied: enabled,
        proxy_url: enabled ? "http://127.0.0.1:54321" : null,
      };
      return json(harnessStatus);
    }
    if (path === "/settings/observability" && method === "GET") return json({ detailed });
    if (path === "/settings/observability") {
      detailed = Boolean((body as { detailed?: unknown } | null)?.detailed);
      return json({ detailed });
    }
    if (path === "/settings/ports" && method === "GET") return json(portSettings);
    if (path === "/settings/ports") {
      portSettings = body as typeof portSettings;
      return json(portSettings);
    }
    if (path === "/settings/external-api" && method === "GET") return json(externalApiSettings);
    if (path === "/settings/external-api") {
      externalApiSettings = body as ExternalApiSettings;
      return json(externalApiSettings);
    }
    if (path === "/settings/storage/statistics" && method === "GET") return json(storage);
    if (path === "/settings/storage/statistics") {
      const scope = (body as { scope?: string } | null)?.scope ?? "details";
      storage = scope === "all" ? { call_count: 0, trace_count: 0 } : storage;
      return json(storage);
    }
    if (path === "/settings/proxy" && method === "GET") return json(proxySettings);
    if (path === "/settings/proxy") {
      const next = body as Partial<ProxySettings>;
      proxySettings = { ...proxySettings, ...next, has_password: Boolean(next.has_password) };
      return json(proxySettings);
    }
    if (path === "/settings/tab" && method === "GET") return json(tabSettings);
    if (path === "/settings/tab") {
      tabSettings = body as TabSettings;
      return json(tabSettings);
    }
    if (path === "/settings/commit") {
      return json({ model_id: "", prompt: "", prompt_locale: "zh", default_prompt: "" });
    }
    if (path === "/settings/interface" && method === "GET") return json(interfaceSettings);
    if (path === "/settings/exchange-rates")
    {
      if (method === "PUT")
      {
        exchangeRateSync = { ...exchangeRateSync, auto_sync_enabled: (body as { auto_sync_enabled: boolean }).auto_sync_enabled };
      }
      if (method === "POST")
      {
        exchangeRateSync = { ...exchangeRateSync, last_attempted_at_ms: Date.now(), last_error: "Exchange rate sync is unavailable in demo mode" };
      }
      return json(exchangeRateSync);
    }
    if (path === "/settings/interface" && method === "PUT") {
      const result = applyDemoInterfacePatch(body as InterfaceSettingsPatch | null);
      if ("error" in result) return json({ message: result.error }, 400);
      interfaceSettings = result.settings;
      return json(interfaceSettings);
    }
    if (path === "/settings/desktop" && method === "PUT") desktopSettings = body as DesktopSettings;
    if (path === "/settings/desktop") return json(desktopSettings);
    if (path === "/desktop/open-external-url") {
      const target = (body as { url?: string } | null)?.url;
      if (target) {
        const next = new URL(target, window.location.href);
        if (next.origin === window.location.origin && next.hash) window.location.hash = next.hash;
      }
      return empty();
    }
    if (path.endsWith("/dismissals")) return empty();

    return json({ message: `Unhandled demo endpoint: ${method} ${path}` }, 404);
  };
}

function searchCatalog(params: URLSearchParams): CatalogSearchResult {
  const query = (params.get("query") ?? "").trim().toLowerCase();
  const providerId = (params.get("provider_id") ?? "").trim();
  const limit = Math.max(1, Math.min(200, Number(params.get("limit")) || 100));
  const offset = Math.max(0, Number(params.get("offset")) || 0);
  const providersMap = new Map<string, CatalogProviderOption>();
  for (const item of DEMO_CATALOG) {
    const existing = providersMap.get(item.provider_id);
    if (existing) existing.model_count += 1;
    else providersMap.set(item.provider_id, { provider_id: item.provider_id, provider_name: item.provider_name, provider_api: item.provider_api, model_count: 1 });
  }
  const filtered = DEMO_CATALOG.filter((item) => {
    if (providerId && item.provider_id !== providerId) return false;
    if (!query) return true;
    return [item.provider_id, item.provider_name, item.model_id, item.model_name, item.provider_api ?? ""]
      .some((field) => field.toLowerCase().includes(query));
  });
  return { total: filtered.length, providers: [...providersMap.values()], items: filtered.slice(offset, offset + limit) };
}

function buildSupplierPricingViews(): SupplierPricingView[] {
  return models.map((model) => {
    const key = supplierKeyFor(model);
    const saved = pricingConfigs.get(key);
    const modelCalls = calls.filter((call) => call.supplier_key === key);
    const autoCatalog = DEMO_CATALOG.find((item) => item.model_id === model.model_id) ?? null;
    const bindingMode = saved?.binding_mode ?? "auto";
    const matched = bindingMode === "manual"
      ? DEMO_CATALOG.find((item) => item.provider_id === saved?.catalog_provider_id && item.model_id === saved?.catalog_model_id) ?? null
      : autoCatalog;
    const customRates = saved?.custom_rates ?? EMPTY_RATES;
    const effectiveRates: PricingRates = {
      input_per_million: customRates.input_per_million ?? matched?.rates.input_per_million ?? null,
      output_per_million: customRates.output_per_million ?? matched?.rates.output_per_million ?? null,
      cache_read_per_million: customRates.cache_read_per_million ?? matched?.rates.cache_read_per_million ?? null,
      cache_write_per_million: customRates.cache_write_per_million ?? matched?.rates.cache_write_per_million ?? null,
    };
    const effectiveSource = hasAnyRate(customRates) ? "custom" : hasAnyRate(effectiveRates) ? "catalog" : "unpriced";
    return {
      supplier_key: key,
      provider_id: model.provider_id,
      creator_provider_id: null,
      source_kind: "builtin",
      endpoint_key: model.base_url,
      model_id: model.model_id,
      display_name: model.display_name,
      provider_type: model.request_format,
      plugin_icon: null,
      active: true,
      call_count: modelCalls.length,
      unpriced_call_count: modelCalls.filter((call) => call.cost_status !== "priced").length,
      binding_mode: bindingMode,
      catalog_match_kind: bindingMode === "manual" ? (matched ? "manual" : "manual_missing") : (matched ? "auto_exact" : "none"),
      matched_provider_id: matched?.provider_id ?? saved?.catalog_provider_id ?? null,
      matched_provider_name: matched?.provider_name ?? null,
      matched_model_id: matched?.model_id ?? saved?.catalog_model_id ?? null,
      matched_model_name: matched?.model_name ?? null,
      matched_rates: matched?.rates ?? null,
      custom_rates: customRates,
      effective_source: effectiveSource,
      effective_rates: effectiveRates,
      updated_at_ms: saved ? DEMO_NOW : null,
    };
  });
}

function providerNameForUrl(url: string): string {
  const host = endpointLabel(url);
  if (host.includes("anthropic")) return "Anthropic";
  if (host.includes("openai")) return "OpenAI";
  if (host.includes("deepseek")) return "DeepSeek";
  if (host.includes("googleapis")) return "Google";
  if (host.includes("dashscope")) return "Qwen";
  if (host.includes("moonshot")) return "Moonshot";
  if (host.includes("bigmodel")) return "Zhipu";
  if (host.includes("mistral")) return "Mistral";
  return host;
}

function createModel({ hash, order, name, type, url, modelId, endpoint = "/v1/responses" }: {
  hash: string;
  order: number;
  name: string;
  type: "openai" | "anthropic";
  url: string;
  modelId: string;
  endpoint?: string;
}): Model {
  const request_format = type === "anthropic" ? "anthropic" : endpoint === "/v1/responses" ? "openai-responses" : "openai-chat";
  const providerName = providerNameForUrl(url);
  return {
    model_hash: hash,
    provider_id: `mock-${type}-${endpointLabel(url)}`,
    provider_name: providerName,
    sort_order: order,
    display_name: name,
    request_format,
    base_url: url,
    api_key: "demo-key",
    request_url_override: type === "openai" && endpoint !== demoRequestPaths[request_format] ? url + endpoint : null,
    custom_headers_enabled: false,
    custom_headers: {},
    extra_params_enabled: false,
    extra_params: {},
    tooltip_data: `${name} Mock 通道`,
    model_id: modelId,
    reasoning_effort: type === "openai" ? "high" : null,
    context_window_tokens: 200_000,
    max_output_tokens: 32_000,
    anthropic_thinking_effort: type === "anthropic" ? "high" : null,
    thinking_budget_tokens: null,
    created_at_ms: DEMO_NOW - order * DAY_MS,
    updated_at_ms: DEMO_NOW,
  };
}

function parseJsonStringSet(raw: string | null): Set<string> | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) return null;
    const values = parsed.filter((item): item is string => typeof item === "string" && item.length > 0);
    return values.length > 0 ? new Set(values) : null;
  } catch {
    return null;
  }
}

function parseOptionalInt(raw: string | null): number | null {
  if (!raw) return null;
  const parsed = Number(raw);
  return Number.isFinite(parsed) ? parsed : null;
}

function filterDemoCalls(
  startMs: number | null,
  endMs: number | null,
  supplierIds: Set<string> | null,
  supplierKeys: Set<string> | null,
): LlmCall[] {
  return calls.filter((call) => {
    if (startMs != null && call.created_at_ms < startMs) return false;
    if (endMs != null && call.created_at_ms >= endMs) return false;
    if (supplierIds && !supplierIds.has(supplierIdOfCall(call))) return false;
    if (supplierKeys && (!call.supplier_key || !supplierKeys.has(call.supplier_key))) return false;
    return true;
  });
}

function listCalls(params: URLSearchParams): CallListResult {
  const startMs = parseOptionalInt(params.get("start_ms"));
  const endMs = parseOptionalInt(params.get("end_ms"));
  const supplierIds = parseJsonStringSet(params.get("suppliers"));
  const supplierKeys = parseJsonStringSet(params.get("supplier_keys"));
  const limit = Math.max(1, Math.min(200, parseOptionalInt(params.get("limit")) ?? 200));
  const offset = Math.max(0, parseOptionalInt(params.get("offset")) ?? 0);

  const filtered = filterDemoCalls(startMs, endMs, supplierIds, supplierKeys)
    .slice()
    .sort((left, right) => right.created_at_ms - left.created_at_ms || right.call_id.localeCompare(left.call_id));

  let filterCounts: CallListResult["filter_counts"] = null;
  if (params.get("filter_counts") === "true")
  {
    const suppliers = new Map<string, number>();
    const models = new Map<string, number>();
    for (const call of filterDemoCalls(startMs, endMs, null, null))
    {
      if (call.call_kind === "cursor_official") continue;
      const supplier = supplierIdOfCall(call);
      suppliers.set(supplier, (suppliers.get(supplier) ?? 0) + 1);
      if (call.supplier_key)
      {
        models.set(call.supplier_key, (models.get(call.supplier_key) ?? 0) + 1);
      }
    }
    filterCounts = { suppliers: Object.fromEntries(suppliers), models: Object.fromEntries(models) };
  }

  const average = (read: (call: LlmCall) => number | null) =>
  {
    let sum = 0;
    let count = 0;
    for (const call of filtered)
    {
      const value = read(call);
      if (value != null)
      {
        sum += value;
        count += 1;
      }
    }
    return count > 0 ? sum / count : null;
  };
  const includeStatistics = params.get("statistics") === "true" && supplierKeys != null;
  const pricedCalls = includeStatistics ? filtered.filter((call) => call.cost_status === "priced" && call.total_cost != null) : [];
  return {
    items: filtered.slice(offset, offset + limit),
    total: filtered.length,
    filter_counts: filterCounts,
    statistics: includeStatistics ? {
      total_cost: pricedCalls.length > 0 ? formatNano(pricedCalls.reduce((sum, call) => sum + toNano(call.total_cost), 0)) : null,
      tokens_per_second: average((call) => call.performance.tokens_per_second ?? call.performance.overall_tokens_per_second),
      first_output_ms: average((call) => call.performance.first_output_ms),
      input_tokens: average((call) => call.input_tokens),
      output_tokens: average((call) => call.output_tokens),
      total_tokens: average((call) => call.total_tokens),
      cache_read_tokens: average((call) => call.input_tokens == null ? null : call.cache_read_tokens),
      cache_write_tokens: average((call) => call.input_tokens == null ? null : call.cache_write_tokens),
      reasoning_tokens: average((call) => call.reasoning_tokens),
      message_count: average((call) => call.message_count),
      tool_count: average((call) => call.tool_count),
    } : null,
  };
}

function cacheReportingSupplierKeys(sourceCalls: LlmCall[]): ReadonlySet<string> {
  const keys = new Set<string>();
  for (const call of sourceCalls) {
    if (
      call.supplier_key != null
      && ((call.cache_read_tokens ?? 0) > 0 || (call.cache_write_tokens ?? 0) > 0)
    ) {
      keys.add(`${call.supplier_key}\0${call.request_type}`);
    }
  }
  return keys;
}

function isCacheReportedCall(call: LlmCall, reportingSuppliers: ReadonlySet<string>): boolean {
  return call.cache_read_tokens != null
    || call.cache_write_tokens != null
    || (
      call.cost_basis !== "assumed_cache"
      && call.supplier_key != null
      && reportingSuppliers.has(`${call.supplier_key}\0${call.request_type}`)
    );
}

function aggregateCallStats(
  matchingCalls: LlmCall[],
  reportingSuppliers: ReadonlySet<string>,
): Omit<OverviewMetrics, "speed"> & { speed: SpeedAggregate } {
  let llmCalls = 0;
  let successfulCalls = 0;
  let failedCalls = 0;
  let inputTokens = 0;
  let reportedCacheInputTokens = 0;
  let cacheReadTokens = 0;
  let cacheWriteTokens = 0;
  let outputTokens = 0;
  let inputNano = 0;
  let outputNano = 0;
  let cacheReadNano = 0;
  let cacheWriteNano = 0;
  let totalNano = 0;
  let pricedCalls = 0;
  let unpricedCalls = 0;
  let incompleteCalls = 0;
  let unreportedCacheCalls = 0;
  let assumedCacheCalls = 0;
  let assumedCacheNano = 0;
  let estimatedCacheReadTokens = 0;

  for (const call of matchingCalls) {
    llmCalls += 1;
    if (call.status === "completed") successfulCalls += 1;
    else failedCalls += 1;
    const billedIn = call.billed_input_tokens ?? call.input_tokens ?? 0;
    inputTokens += billedIn;
    cacheReadTokens += call.cache_read_tokens ?? 0;
    cacheWriteTokens += call.cache_write_tokens ?? 0;
    outputTokens += call.output_tokens ?? 0;

    if (call.input_tokens != null) {
      if (isCacheReportedCall(call, reportingSuppliers)) {
        reportedCacheInputTokens += billedIn;
      } else {
        unreportedCacheCalls += 1;
      }
    }

    if (call.cost_status === "priced") {
      pricedCalls += 1;
      inputNano += toNano(call.input_cost);
      outputNano += toNano(call.output_cost);
      cacheReadNano += toNano(call.cache_read_cost);
      cacheWriteNano += toNano(call.cache_write_cost);
      totalNano += toNano(call.total_cost);
      if (call.cost_basis === "assumed_cache") {
        assumedCacheCalls += 1;
        assumedCacheNano += toNano(call.total_cost);
        estimatedCacheReadTokens += call.estimated_cache_read_tokens ?? 0;
      }
    } else if (call.cost_status === "incomplete_usage") {
      incompleteCalls += 1;
    } else {
      unpricedCalls += 1;
    }
  }

  const promptTokens = inputTokens + cacheReadTokens + cacheWriteTokens;
  return {
    llm_calls: llmCalls,
    successful_calls: successfulCalls,
    failed_calls: failedCalls,
    token_usage: promptTokens + outputTokens,
    prompt_tokens: promptTokens,
    input_tokens: inputTokens,
    reported_cache_input_tokens: reportedCacheInputTokens,
    cache_read_tokens: cacheReadTokens,
    cache_write_tokens: cacheWriteTokens,
    output_tokens: outputTokens,
    total_cost: formatNano(totalNano),
    input_cost: formatNano(inputNano),
    output_cost: formatNano(outputNano),
    cache_read_cost: formatNano(cacheReadNano),
    cache_write_cost: formatNano(cacheWriteNano),
    average_priced_cost: pricedCalls > 0 ? formatNano(Math.round(totalNano / pricedCalls)) : null,
    priced_calls: pricedCalls,
    unpriced_calls: unpricedCalls,
    incomplete_usage_calls: incompleteCalls,
    unreported_cache_calls: unreportedCacheCalls,
    assumed_cache_calls: assumedCacheCalls,
    assumed_cache_cost: formatNano(assumedCacheNano),
    estimated_cache_read_tokens: estimatedCacheReadTokens,
    speed: mockAggregate(matchingCalls),
  };
}

function createOverview(params: URLSearchParams): Overview {
  const startMs = parseOptionalInt(params.get("start_ms"));
  const endMs = parseOptionalInt(params.get("end_ms"));
  const supplierIds = parseJsonStringSet(params.get("suppliers"));
  const supplierKeys = parseJsonStringSet(params.get("supplier_keys"));

  const matchingCalls = filterDemoCalls(startMs, endMs, supplierIds, supplierKeys);
  const reportingSuppliers = cacheReportingSupplierKeys(calls);
  const metrics = aggregateCallStats(matchingCalls, reportingSuppliers);

  const rangeEnd = endMs ?? DEMO_NOW;
  const rangeStart = startMs ?? (rangeEnd - 30 * DAY_MS);
  const spanMs = Math.max(MINUTE_MS, rangeEnd - rangeStart);
  const granularity: Overview["token_usage_granularity"] =
    spanMs <= 2 * HOUR_MS ? "minute" : spanMs <= 2 * DAY_MS ? "hour" : "day";
  const baseStep = granularity === "minute" ? MINUTE_MS : granularity === "hour" ? HOUR_MS : DAY_MS;
  const stepCount = Math.max(1, Math.ceil(spanMs / baseStep));
  const bucketMs = stepCount > MAX_RANGE_BUCKETS
    ? Math.max(baseStep, Math.ceil(stepCount / MAX_RANGE_BUCKETS) * baseStep)
    : baseStep;
  const seriesStart = Math.floor(rangeStart / bucketMs) * bucketMs;
  const seriesEnd = Math.floor(Math.max(rangeStart, rangeEnd - 1) / bucketMs) * bucketMs;

  const bucketMap = new Map<number, OverviewTokenUsageBucket>();
  for (let start = seriesStart; start <= seriesEnd; start += bucketMs) {
    bucketMap.set(start, {
      bucket_start_ms: start,
      input_tokens: 0,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      output_tokens: 0,
      input_cost: "0",
      output_cost: "0",
      cache_read_cost: "0",
      cache_write_cost: "0",
      total_cost: "0",
      priced_calls: 0,
      unpriced_calls: 0,
      incomplete_usage_calls: 0,
      unreported_cache_calls: 0,
      assumed_cache_calls: 0,
      assumed_cache_cost: "0",
      estimated_cache_read_tokens: 0,
    });
  }
  const bucketNano = new Map<number, { input: number; output: number; cacheRead: number; cacheWrite: number; total: number; assumedCache: number }>();
  for (const call of matchingCalls) {
    const bucketStart = Math.floor(call.created_at_ms / bucketMs) * bucketMs;
    const bucket = bucketMap.get(bucketStart);
    if (!bucket) continue;
    bucket.input_tokens += call.billed_input_tokens ?? call.input_tokens ?? 0;
    bucket.cache_read_tokens += call.cache_read_tokens ?? 0;
    bucket.cache_write_tokens += call.cache_write_tokens ?? 0;
    bucket.output_tokens += call.output_tokens ?? 0;
    if (call.input_tokens != null && !isCacheReportedCall(call, reportingSuppliers)) {
      bucket.unreported_cache_calls += 1;
    }
    const nano = bucketNano.get(bucketStart) ?? { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0, assumedCache: 0 };
    if (call.cost_status === "priced") {
      bucket.priced_calls += 1;
      nano.input += toNano(call.input_cost);
      nano.output += toNano(call.output_cost);
      nano.cacheRead += toNano(call.cache_read_cost);
      nano.cacheWrite += toNano(call.cache_write_cost);
      nano.total += toNano(call.total_cost);
      if (call.cost_basis === "assumed_cache") {
        bucket.assumed_cache_calls += 1;
        bucket.estimated_cache_read_tokens += call.estimated_cache_read_tokens ?? 0;
        nano.assumedCache += toNano(call.total_cost);
      }
    } else if (call.cost_status === "incomplete_usage") {
      bucket.incomplete_usage_calls += 1;
    } else {
      bucket.unpriced_calls += 1;
    }
    bucketNano.set(bucketStart, nano);
  }
  const tokenUsageSeries: OverviewTokenUsageBucket[] = [...bucketMap.values()].map((bucket) => {
    const nano = bucketNano.get(bucket.bucket_start_ms);
    return nano
      ? {
          ...bucket,
          input_cost: formatNano(nano.input),
          output_cost: formatNano(nano.output),
          cache_read_cost: formatNano(nano.cacheRead),
          cache_write_cost: formatNano(nano.cacheWrite),
          total_cost: formatNano(nano.total),
          assumed_cache_cost: formatNano(nano.assumedCache),
        }
      : bucket;
  });

  // Activity calendar uses fixed 365-day window under supplier selection only.
  const activityCalls = filterDemoCalls(null, null, supplierIds, supplierKeys);
  const activityByDate = new Map<string, { tokens: number; costNano: number }>();
  for (const call of activityCalls)
  {
    const d = new Date(call.created_at_ms);
    const key = `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}-${String(d.getUTCDate()).padStart(2, "0")}`;
    const billedInput = call.billed_input_tokens ?? call.input_tokens ?? 0;
    const cacheRead = call.cache_read_tokens ?? 0;
    const cacheWrite = call.cache_write_tokens ?? 0;
    const output = call.output_tokens ?? 0;
    const activity = activityByDate.get(key) ?? { tokens: 0, costNano: 0 };
    activity.tokens += billedInput + cacheRead + cacheWrite + output;
    if (call.cost_status === "priced")
    {
      activity.costNano += toNano(call.total_cost);
    }
    activityByDate.set(key, activity);
  }
  const activitySeries: OverviewActivityDay[] = [];
  const todayUtc = new Date(DEMO_NOW);
  todayUtc.setUTCHours(0, 0, 0, 0);
  for (let offset = 364; offset >= 0; offset -= 1) {
    const day = new Date(todayUtc.getTime() - offset * DAY_MS);
    const date = `${day.getUTCFullYear()}-${String(day.getUTCMonth() + 1).padStart(2, "0")}-${String(day.getUTCDate()).padStart(2, "0")}`;
    const activity = activityByDate.get(date);
    activitySeries.push({ date, token_usage: activity?.tokens ?? 0, total_cost: formatNano(activity?.costNano ?? 0) });
  }

  // Complete supplier metadata from configured models.
  const supplierMeta = new Map<string, OverviewFilterSupplier>();
  for (const model of models) {
    const supplierId = supplierIdForModel(model);
    const existing = supplierMeta.get(supplierId);
    if (existing) {
      existing.model_count += 1;
    } else {
      supplierMeta.set(supplierId, {
        supplier_id: supplierId,
        provider_id: model.provider_id,
        source_kind: "builtin",
        endpoint_key: model.base_url,
        label: model.provider_name,
        provider_type: model.request_format,
        plugin_icon: null,
        active: true,
        model_count: 1,
      });
    }
  }
  const availableSuppliers = [...supplierMeta.values()].sort((a, b) => a.label.localeCompare(b.label));

  // Cross-model supplier breakdowns.
  const callsBySupplier = new Map<string, LlmCall[]>();
  for (const call of matchingCalls) {
    const sid = supplierIdOfCall(call);
    const group = callsBySupplier.get(sid);
    if (group) group.push(call);
    else callsBySupplier.set(sid, [call]);
  }
  const suppliers: OverviewSupplierBreakdown[] = [...callsBySupplier.entries()]
    .map(([supplierId, supplierCalls]) => {
      const stats = aggregateCallStats(supplierCalls, reportingSuppliers);
      const meta = supplierMeta.get(supplierId);
      const pricingSources = [...new Set(supplierCalls.map((c) => c.pricing_source).filter((s): s is PricingSource => s != null))];
      const sample = supplierCalls[0];
      return {
        supplier_id: supplierId,
        provider_id: meta?.provider_id ?? null,
        source_kind: meta?.source_kind ?? "builtin",
        endpoint_key: meta?.endpoint_key ?? (sample.endpoint_key || sample.provider_url),
        label: meta?.label ?? endpointLabel(sample.endpoint_key || sample.provider_url),
        provider_type: meta?.provider_type ?? sample.provider_type,
        plugin_icon: meta?.plugin_icon ?? null,
        active: meta?.active ?? false,
        model_count: new Set(supplierCalls.map((c) => c.model_id)).size,
        pricing_sources: pricingSources,
        ...stats,
      };
    })
    .sort((left, right) => right.token_usage - left.token_usage || left.label.localeCompare(right.label));

  // Cross-supplier model summaries.
  const callsByModel = new Map<string, LlmCall[]>();
  for (const call of matchingCalls) {
    const group = callsByModel.get(call.model_id);
    if (group) group.push(call);
    else callsByModel.set(call.model_id, [call]);
  }
  const modelSummaries: OverviewModelSummary[] = [...callsByModel.entries()]
    .map(([modelId, modelCalls]) => {
      const stats = aggregateCallStats(modelCalls, reportingSuppliers);
      const pricingSources = [...new Set(modelCalls.map((c) => c.pricing_source).filter((s): s is PricingSource => s != null))];
      return {
        model_id: modelId,
        supplier_count: new Set(modelCalls.map((c) => supplierIdOfCall(c))).size,
        pricing_sources: pricingSources,
        ...stats,
      };
    })
    .sort((left, right) => right.token_usage - left.token_usage || left.model_id.localeCompare(right.model_id));

  const availableModels: OverviewFilterModel[] = models.map((model) => ({
    supplier_key: supplierKeyFor(model),
    source_kind: "builtin",
    endpoint_key: model.base_url,
    model_id: model.model_id,
    label: model.display_name,
    group: model.provider_name,
    provider_type: model.request_format,
    plugin_icon: null,
    active: true,
  }));

  return {
    metrics,
    token_usage_granularity: granularity,
    token_usage_series: tokenUsageSeries,
    trend_breakdown: startMs !== null && endMs !== null ? {
      models: buildDemoTrend(matchingCalls, bucketMs, bucketMap, (call) => call.model_id),
      suppliers: buildDemoTrend(matchingCalls, bucketMs, bucketMap, supplierIdOfCall, (id) => supplierMeta.get(id)?.label ?? suppliers.find((supplier) => supplier.supplier_id === id)?.label ?? id),
    } : null,
    activity_series: activitySeries,
    suppliers,
    models: modelSummaries,
    available_suppliers: availableSuppliers,
    available_models: availableModels,
  };
}

function buildDemoTrend(
  calls: LlmCall[],
  bucketMs: number,
  buckets: ReadonlyMap<number, OverviewTokenUsageBucket>,
  groupIdFor: (call: LlmCall) => string,
  labelFor: (id: string) => string = (id) => id,
): OverviewTrendSeries[]
{
  const groups = new Map<string, { id: string; tokens: number; cost: number; points: Map<number, { tokens: number; cost: number }> }>();
  for (const call of calls)
  {
    const bucketStart = Math.floor(call.created_at_ms / bucketMs) * bucketMs;
    if (!buckets.has(bucketStart)) continue;
    const id = groupIdFor(call);
    const group = groups.get(id) ?? { id, tokens: 0, cost: 0, points: new Map() };
    const point = group.points.get(bucketStart) ?? { tokens: 0, cost: 0 };
    const tokens = (call.billed_input_tokens ?? call.input_tokens ?? 0) + (call.cache_read_tokens ?? 0) + (call.cache_write_tokens ?? 0) + (call.output_tokens ?? 0);
    const cost = call.cost_status === "priced" ? toNano(call.total_cost) : 0;
    point.tokens += tokens;
    point.cost += cost;
    group.tokens += tokens;
    group.cost += cost;
    group.points.set(bucketStart, point);
    groups.set(id, group);
  }
  const all = [...groups.values()];
  const rank = (primary: "tokens" | "cost", secondary: "tokens" | "cost") => new Map(all.filter((group) => group[primary] > 0)
    .sort((left, right) => right[primary] - left[primary] || right[secondary] - left[secondary] || left.id.localeCompare(right.id))
    .slice(0, 7).map((group, index) => [group.id, index + 1]));
  const tokens = rank("tokens", "cost");
  const costs = rank("cost", "tokens");
  return all.filter(({ id }) => tokens.has(id) || costs.has(id)).map(({ id, points }) => ({
    id,
    label: labelFor(id),
    token_rank: tokens.get(id) ?? null,
    cost_rank: costs.get(id) ?? null,
    buckets: [...points].map(([bucket_start_ms, point]) => ({ bucket_start_ms, token_usage: point.tokens, total_cost: formatNano(point.cost) })),
  }));
}

function createCallDetail(id: string): CallDetail {
  const call = calls.find((item) => item.call_id === decodeURIComponent(id)) ?? calls[0];
  return {
    call,
    request: {
      headers: { authorization: "Bearer sk-demo-••••", "content-type": "application/json" },
      body: { model: call.model_id, stream: true, messages: [{ role: "user", content: "Mock Agent request" }] },
      byte_count: 8_426,
    },
    response_chunks: [
      { seq: 1, received_offset_ms: 418, data: "event: response.created", byte_count: 128 },
      { seq: 2, received_offset_ms: 512, data: "event: response.output_text.delta", byte_count: 256 },
    ],
    cursor_trace: null,
  };
}

function mulRate(tokens: number, rate: string | null | undefined): number {
  if (!rate) return 0;
  return Math.round((tokens / 1_000_000) * Number(rate) * 1_000_000_000);
}

function effectiveVisibleOutputTokens(outputTokens: number, reasoningTokens: number | null, observedThinking: boolean): number | null
{
  const tokens = observedThinking && reasoningTokens == null ? null : Math.max(0, outputTokens - Math.max(0, reasoningTokens ?? 0) - 1);
  return tokens;
}

/** Pools visible output and generation time across eligible streamed runs, matching the server aggregate. */
function mockAggregate(callList: LlmCall[]): SpeedAggregate {
  let outputTokens = 0;
  let generationMs = 0;
  let samples = 0;
  const waits: number[] = [];
  for (const call of callList) {
    if (call.status !== "completed" || call.call_origin !== "run" || call.streaming !== true) continue;
    const first = call.performance.first_output_ms;
    if (first != null) waits.push(first);
    if ((call.generation_output_events ?? 0) < 2 || call.output_tokens == null || call.generation_ms == null || call.generation_ms < MIN_SPEED_GENERATION_MS) continue;
    const tokens = effectiveVisibleOutputTokens(
      call.output_tokens,
      call.reasoning_tokens,
      call.observed_thinking,
    );
    if (tokens == null || tokens <= 0) continue;
    outputTokens += tokens;
    generationMs += call.generation_ms;
    samples += 1;
  }
  waits.sort((left, right) => left - right);
  const middle = Math.floor(waits.length / 2);
  const firstOutputMedian = waits.length === 0
    ? null
    : waits.length % 2 === 1
      ? waits[middle]
      : Math.trunc((waits[middle - 1] + waits[middle]) / 2);
  return {
    average_tokens_per_second: generationMs > 0 ? outputTokens / (generationMs / 1000) : null,
    output_tokens: outputTokens,
    generation_ms: generationMs,
    samples,
    first_output_median_ms: firstOutputMedian,
  };
}

/** Mirrors the server's speed rules closely enough for the demo dashboard. */
function evaluatePerformance(sample: {
  status: string;
  streaming: boolean | null;
  outputTokens: number | null;
  reasoningTokens: number | null;
  observedThinking: boolean;
  firstOutputMs: number | null;
  generationMs: number | null;
  generationOutputEvents: number | null;
  durationMs: number | null;
}): CallPerformance {
  const completed = sample.status === "completed";
  const overall = completed && sample.outputTokens != null && (sample.durationMs ?? 0) > 0
    ? Math.max(0, sample.outputTokens) / (sample.durationMs! / 1000)
    : null;
  const overallReason = !completed
    ? "not_completed"
    : sample.outputTokens == null
      ? "missing_output_tokens"
      : (sample.durationMs ?? 0) <= 0
        ? "missing_duration"
        : null;

  const unavailableReason = !completed
    ? "not_completed"
    : sample.streaming !== true
      ? "not_streaming"
      : sample.outputTokens == null
        ? "missing_output_tokens"
        : sample.firstOutputMs == null
          ? "missing_first_output"
          : (sample.generationOutputEvents ?? 0) < 2
            ? "insufficient_output_events"
            : sample.generationMs == null
            ? "missing_generation"
            : sample.generationMs < MIN_SPEED_GENERATION_MS
              ? "short_generation"
              : null;

  if (unavailableReason) {
    return {
      overall_tokens_per_second: overall,
      overall_reason: overallReason,
      speed_status: "unavailable",
      tokens_per_second: null,
      reason: unavailableReason,
      first_output_ms: sample.firstOutputMs,
      generation_ms: sample.generationMs,
    };
  }

  const tokens = effectiveVisibleOutputTokens(
    sample.outputTokens!,
    sample.reasoningTokens,
    sample.observedThinking,
  );
  if (tokens == null || tokens <= 0) {
    return {
      overall_tokens_per_second: overall,
      overall_reason: overallReason,
      speed_status: "unavailable",
      tokens_per_second: null,
      reason: tokens == null ? "missing_visible_output_tokens" : "short_output",
      first_output_ms: sample.firstOutputMs,
      generation_ms: sample.generationMs,
    };
  }

  return {
    overall_tokens_per_second: overall,
    overall_reason: overallReason,
    speed_status: "estimated",
    tokens_per_second: tokens / (sample.generationMs! / 1000),
    reason: null,
    first_output_ms: sample.firstOutputMs,
    generation_ms: sample.generationMs,
  };
}

function toNano(usd: string | null | undefined): number {
  if (!usd) return 0;
  return Math.round(Number(usd) * 1_000_000_000);
}

function formatNano(nano: number): string {
  const scaled = (nano / 1_000_000_000).toFixed(9).replace(/\.?0+$/, "");
  return scaled || "0";
}

function hasAnyRate(rates: PricingRates): boolean {
  return Boolean(
    rates.input_per_million != null
    || rates.output_per_million != null
    || rates.cache_read_per_million != null
    || rates.cache_write_per_million != null,
  );
}

async function readBody(input: RequestInfo | URL, init?: RequestInit): Promise<unknown> {
  const raw = init?.body ?? (input instanceof Request ? await input.clone().text() : null);
  if (typeof raw !== "string" || raw.length === 0) return null;
  try { return JSON.parse(raw) as unknown; }
  catch { return raw; }
}

function json(value: unknown, status = 200) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function applyDemoInterfacePatch(
  patch: InterfaceSettingsPatch | null,
): { settings: InterfaceSettings } | { error: string } {
  if (!patch || typeof patch !== "object") {
    return { settings: interfaceSettings };
  }
  const next: InterfaceSettings = { ...interfaceSettings };
  if (patch.cost_quotas !== undefined)
  {
    next.cost_quotas = { ...next.cost_quotas };
    for (const period of COST_QUOTA_PERIODS)
    {
      const quota = patch.cost_quotas[period];
      if (quota === undefined) continue;
      if (quota === null)
      {
        next.cost_quotas[period] = null;
        continue;
      }
      const amount = typeof quota.amount === "string" ? normalizeCostQuotaAmount(quota.amount) : null;
      if (amount === null || !Object.hasOwn(CURRENCY_SYMBOLS, quota.currency)) return { error: "invalid cost quota" };
      next.cost_quotas[period] = { amount, currency: quota.currency };
    }
  }
  if (patch.sidebar_collapsed !== undefined)
  {
    if (typeof patch.sidebar_collapsed !== "boolean")
    {
      return { error: "invalid sidebar collapsed state" };
    }
    next.sidebar_collapsed = patch.sidebar_collapsed;
  }
  if (patch.locale !== undefined) {
    if (!["system", "zh-CN", "en-US", "pt-BR"].includes(patch.locale)) {
      return { error: "invalid interface locale" };
    }
    next.locale = patch.locale;
  }
  if (patch.theme !== undefined) {
    if (!["system", "default-dark", "default-light"].includes(patch.theme)) {
      return { error: "invalid interface theme" };
    }
    next.theme = patch.theme;
  }
  if (patch.overview_range_preset !== undefined) {
    if (!["hour", "twelve-hours", "today", "week", "month"].includes(patch.overview_range_preset)) {
      return { error: "invalid overview range preset" };
    }
    next.overview_range_preset = patch.overview_range_preset;
  }
  if (patch.overview_chart_mode !== undefined) {
    if (!["tokens", "cost"].includes(patch.overview_chart_mode)) {
      return { error: "invalid overview chart mode" };
    }
    next.overview_chart_mode = patch.overview_chart_mode;
  }
  if (patch.overview_chart_type !== undefined) {
    if (!["bar", "line"].includes(patch.overview_chart_type)) {
      return { error: "invalid overview chart type" };
    }
    next.overview_chart_type = patch.overview_chart_type;
  }
  if (patch.overview_calendar_window !== undefined) {
    if (!["year", "month", "week"].includes(patch.overview_calendar_window)) {
      return { error: "invalid overview calendar window" };
    }
    next.overview_calendar_window = patch.overview_calendar_window;
  }
  if (patch.overview_calendar_chart_type !== undefined) {
    if (!["heatmap", "bar", "line"].includes(patch.overview_calendar_chart_type)) {
      return { error: "invalid overview calendar chart type" };
    }
    next.overview_calendar_chart_type = patch.overview_calendar_chart_type;
  }
  if (patch.home_motion_mode !== undefined)
  {
    if (patch.home_motion_mode !== "system" && patch.home_motion_mode !== "on" && patch.home_motion_mode !== "off")
    {
      return { error: "invalid home motion mode" };
    }
    next.home_motion_mode = patch.home_motion_mode;
  }
  if (patch.home_auto_refresh_enabled !== undefined)
  {
    if (typeof patch.home_auto_refresh_enabled !== "boolean")
    {
      return { error: "invalid home auto refresh setting" };
    }
    next.home_auto_refresh_enabled = patch.home_auto_refresh_enabled;
  }
  if (patch.home_refresh_interval_seconds !== undefined) {
    if (
      typeof patch.home_refresh_interval_seconds !== "number"
      || !Number.isSafeInteger(patch.home_refresh_interval_seconds)
      || patch.home_refresh_interval_seconds < 1
    ) {
      return { error: "home refresh interval must be at least 1 second" };
    }
    next.home_refresh_interval_seconds = patch.home_refresh_interval_seconds;
  }
  const callsRefreshInterval = patch.calls_refresh_interval_seconds;
  if (callsRefreshInterval !== undefined)
  {
    if (!Number.isInteger(callsRefreshInterval) || callsRefreshInterval < MIN_CALLS_REFRESH_INTERVAL_SECONDS || callsRefreshInterval > MAX_CALLS_REFRESH_INTERVAL_SECONDS)
    {
      return { error: "calls refresh interval must be between 5 and 60 seconds" };
    }
    next.calls_refresh_interval_seconds = callsRefreshInterval;
  }
  for (const currency of Object.keys(CURRENCY_SYMBOLS) as DisplayCurrency[])
  {
    if (currency === "USD") continue;
    const key = exchangeRateKey(currency);
    if (!(key in patch)) continue;

    const value = patch[key];
    if (value != null && typeof value !== "string")
    {
      return { error: "invalid exchange rate" };
    }
    const trimmed = value?.trim() ?? "";
    const normalized = normalizeExchangeRate(trimmed);
    if (trimmed.length > 64 || (trimmed && normalized === null))
    {
      return { error: "invalid exchange rate" };
    }
    next[key] = normalized;
  }
  if (patch.currency !== undefined) {
    if (!Object.hasOwn(CURRENCY_SYMBOLS, patch.currency)) {
      return { error: "invalid display currency" };
    }
    next.currency = patch.currency;
  }
  return { settings: next };
}

function readStringList(body: unknown, field: string): string[] | null {
  if (!body || typeof body !== "object") return null;
  const value = (body as Record<string, unknown>)[field];
  if (!Array.isArray(value) || value.some((item) => typeof item !== "string")) return null;
  return value;
}

function sortDemoModels(list: Model[], providerList: Provider[]): Model[] {
  const providerMap = new Map(providerList.map((provider) => [provider.provider_id, provider]));
  return list.slice().sort((left, right) => {
    const leftProvider = providerMap.get(left.provider_id);
    const rightProvider = providerMap.get(right.provider_id);
    const providerOrderDiff = (leftProvider?.sort_order ?? Number.MAX_SAFE_INTEGER)
      - (rightProvider?.sort_order ?? Number.MAX_SAFE_INTEGER);
    if (providerOrderDiff !== 0) return providerOrderDiff;
    const providerNameDiff = (leftProvider?.name ?? left.provider_name).localeCompare(rightProvider?.name ?? right.provider_name);
    if (providerNameDiff !== 0) return providerNameDiff;
    const providerIdDiff = left.provider_id.localeCompare(right.provider_id);
    if (providerIdDiff !== 0) return providerIdDiff;
    if (left.sort_order !== right.sort_order) return left.sort_order - right.sort_order;
    const displayNameDiff = left.display_name.localeCompare(right.display_name);
    if (displayNameDiff !== 0) return displayNameDiff;
    return left.model_hash.localeCompare(right.model_hash);
  });
}

function empty() {
  return new Response(null, { status: 204 });
}
