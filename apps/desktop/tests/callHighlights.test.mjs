import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { stripTypeScriptTypes } from "node:module";
import { test } from "node:test";
import { createContext, SourceTextModule, SyntheticModule } from "node:vm";

const source = stripTypeScriptTypes(
  await readFile(new URL("../src/features/calls/useCallHighlights.ts", import.meta.url), "utf8"),
);
const context = createContext({
  Date,
  Error,
  JSON,
  Map,
  Math,
  Set,
  window: {},
});
const module = new SourceTextModule(source, { context });
await module.link(async (specifier) =>
{
  assert.equal(specifier, "react");
  return new SyntheticModule(["useCallback", "useLayoutEffect", "useRef"], function ()
  {
    this.setExport("useCallback", (fn) => fn);
    this.setExport("useLayoutEffect", () => {});
    this.setExport("useRef", (value) => ({ current: value }));
  }, { context });
});
await module.evaluate();

const { createCallHighlightSnapshot, detectHighlightedCallIds } = module.namespace;

function makeCall(id, createdAtMs, overrides = {})
{
  return {
    call_kind: "provider_llm",
    route: "local_byok",
    call_id: id,
    run_id: `run-${id}`,
    conversation_id: `conv-${id}`,
    provider_call_index: 1,
    model_hash: "gpt-5",
    supplier_key: null,
    endpoint_key: null,
    provider_type: "openai",
    provider_url: "https://provider.example",
    request_type: "responses",
    request_url: "https://provider.example/v1/responses",
    model_id: "gpt-5",
    display_name: "GPT 5",
    reasoning_effort: null,
    fast: false,
    status: "completed",
    finish_reason: "stop",
    created_at_ms: createdAtMs,
    ttfb_ms: 100,
    ttft_ms: 100,
    ttfr_ms: null,
    ttfo_ms: 100,
    duration_ms: 1100,
    generation_ms: 1000,
    generation_output_events: 10,
    streaming: true,
    call_origin: "run",
    observed_thinking: false,
    performance: {
      overall_tokens_per_second: 90.9,
      overall_reason: null,
      speed_status: "measured",
      tokens_per_second: 100,
      reason: null,
      first_output_ms: 100,
      generation_ms: 1000,
    },
    input_tokens: 200,
    billed_input_tokens: 200,
    output_tokens: 100,
    total_tokens: 300,
    cache_read_tokens: 0,
    cache_write_tokens: 0,
    reasoning_tokens: 0,
    pricing_source: "unpriced",
    pricing_provider_id: null,
    pricing_model_id: null,
    pricing_snapshot_at_ms: null,
    unit_input_per_million: null,
    unit_output_per_million: null,
    unit_cache_read_per_million: null,
    unit_cache_write_per_million: null,
    cost_status: "unpriced",
    cost_basis: null,
    assumed_cache_hit_rate_bps: null,
    estimated_cache_read_tokens: null,
    input_cost: null,
    output_cost: null,
    cache_read_cost: null,
    cache_write_cost: null,
    total_cost: null,
    cost_calculated_at_ms: null,
    cost_backfilled: false,
    message_count: 1,
    tool_count: 0,
    http_status: 200,
    error_kind: null,
    error_message: null,
    detailed: false,
    ...overrides,
  };
}

function detect(previousCalls, nextCalls, isFirstPage)
{
  const previous = previousCalls === null ? null : createCallHighlightSnapshot(previousCalls);
  const next = createCallHighlightSnapshot(nextCalls);
  return [...detectHighlightedCallIds(previous, nextCalls, next, isFirstPage)];
}

test("does not highlight rows on initial load or unchanged refresh", () =>
{
  const page = [makeCall("c3", 3000), makeCall("c2", 2000), makeCall("c1", 1000)];
  assert.deepEqual(detect(null, page, true), []);
  assert.deepEqual(detect(page, page, true), []);
  assert.deepEqual(detect(page, page, false), []);
});

test("highlights updated existing rows on any page", () =>
{
  const before = [makeCall("c3", 3000, { status: "running", output_tokens: null }), makeCall("c2", 2000)];
  const after = [makeCall("c3", 3000, { status: "completed", output_tokens: 120 }), makeCall("c2", 2000)];
  assert.deepEqual(detect(before, after, true), ["c3"]);
  assert.deepEqual(detect(before, after, false), ["c3"]);
});

test("highlights prepended and mid-page inserted calls on page 1, but not bottom slide-ups", () =>
{
  const before = [makeCall("c4", 4000), makeCall("c3", 3000), makeCall("c2", 2000)];
  const prepended = [makeCall("c5", 5000), makeCall("c4", 4000), makeCall("c3", 3000)];
  assert.deepEqual(detect(before, prepended, true), ["c5"]);

  const concurrentInsert = [makeCall("c5", 5000), makeCall("c4", 4000), makeCall("c3b", 3500), makeCall("c3", 3000)];
  assert.deepEqual(detect(before, concurrentInsert, true), ["c5", "c3b"]);

  const deletedAndSlidUp = [makeCall("c5", 5000), makeCall("c4", 4000), makeCall("c1", 1000)];
  assert.deepEqual(detect(before, deletedAndSlidUp, true), ["c5"]);
});

test("handles page 1 empty transitions and zero-overlap replacements", () =>
{
  assert.deepEqual(detect([], [makeCall("c1", 1000)], true), ["c1"]);
  const before = [makeCall("c2", 2000), makeCall("c1", 1000)];
  assert.deepEqual(detect(before, [makeCall("c4", 4000), makeCall("c3", 3000)], true), ["c4", "c3"]);
  assert.deepEqual(detect(before, [makeCall("c0", 500)], true), []);
});

test("never highlights pagination-shifted or empty-transition rows on page 2+", () =>
{
  const page2Before = [makeCall("c3", 3000), makeCall("c2", 2000, { status: "running" }), makeCall("c1", 1000)];
  const page2AfterShift = [
    makeCall("c5", 5000),
    makeCall("c4", 4000),
    makeCall("c3", 3000),
    makeCall("c2", 2000, { status: "completed" }),
  ];
  assert.deepEqual(detect(page2Before, page2AfterShift, false), ["c2"]);
  assert.deepEqual(detect([], [makeCall("c1", 1000)], false), []);
});
