import { useCallback, useLayoutEffect, useRef, type RefCallback } from "react";
import type { LlmCall } from "../../shared/api";

const HIGHLIGHT_DURATION_MS = 10_000;

export type CallHighlightSnapshot =
{
  signatures: Map<string, string>;
  newestCreatedAtMs: number | null;
};

// Only data consumed by table cells and their tooltips belongs in this snapshot.
function visibleSignature(call: LlmCall): string
{
  return JSON.stringify([call.status, call.display_name, call.created_at_ms, call.model_id, call.call_kind, call.cost_status, call.cost_basis, call.assumed_cache_hit_rate_bps, call.estimated_cache_read_tokens, call.total_cost, call.input_cost, call.output_cost, call.cache_read_cost, call.cache_write_cost, call.cost_backfilled, call.reasoning_effort, call.performance.overall_tokens_per_second, call.performance.overall_reason, call.performance.tokens_per_second, call.performance.speed_status, call.performance.reason, call.performance.first_output_ms, call.performance.generation_ms, call.fast, call.route, call.finish_reason, call.http_status, call.input_tokens, call.output_tokens, call.total_tokens, call.cache_read_tokens, call.cache_write_tokens, call.reasoning_tokens, call.message_count, call.tool_count, call.detailed, call.error_kind, call.error_message, call.call_id, call.run_id, call.conversation_id, call.provider_call_index]);
}

export function createCallHighlightSnapshot(calls: readonly LlmCall[]): CallHighlightSnapshot
{
  const signatures = new Map<string, string>();
  let newestCreatedAtMs: number | null = null;
  for (const call of calls)
  {
    signatures.set(call.call_id, visibleSignature(call));
    if (newestCreatedAtMs === null || call.created_at_ms > newestCreatedAtMs)
    {
      newestCreatedAtMs = call.created_at_ms;
    }
  }
  return { signatures, newestCreatedAtMs };
}

export function detectHighlightedCallIds(
  previous: CallHighlightSnapshot | null,
  calls: readonly LlmCall[],
  next: CallHighlightSnapshot,
  isFirstPage: boolean,
): Set<string>
{
  const highlighted = new Set<string>();
  if (!previous)
  {
    return highlighted;
  }

  let lastKnownIndex = -1;
  if (isFirstPage && previous.signatures.size > 0)
  {
    for (let index = calls.length - 1; index >= 0; index -= 1)
    {
      if (previous.signatures.has(calls[index].call_id))
      {
        lastKnownIndex = index;
        break;
      }
    }
  }

  for (let index = 0; index < calls.length; index += 1)
  {
    const call = calls[index];
    const id = call.call_id;
    const previousSignature = previous.signatures.get(id);
    if (previousSignature !== undefined)
    {
      if (previousSignature !== next.signatures.get(id))
      {
        highlighted.add(id);
      }
      continue;
    }

    if (!isFirstPage)
    {
      continue;
    }

    if (previous.signatures.size === 0)
    {
      highlighted.add(id);
    }
    else if (lastKnownIndex !== -1)
    {
      if (index < lastKnownIndex)
      {
        highlighted.add(id);
      }
    }
    else if (previous.newestCreatedAtMs !== null && call.created_at_ms >= previous.newestCreatedAtMs)
    {
      highlighted.add(id);
    }
  }

  return highlighted;
}

type HighlightRow =
{
  node: HTMLTableRowElement | null;
  ref: RefCallback<HTMLTableRowElement>;
  highlightedAt: number | null;
  animatedAt: number | null;
  animation: Animation | null;
  staticTimer: number | null;
};

function cancelAnimation(row: HighlightRow)
{
  if (row.staticTimer !== null)
  {
    window.clearTimeout(row.staticTimer);
    row.staticTimer = null;
  }
  row.node?.style.removeProperty("--call-update-strength");
  row.animation?.cancel();
  row.animation = null;
  row.animatedAt = null;
}

function animateRow(row: HighlightRow, now: number, reducedMotion: boolean)
{
  if (row.highlightedAt === null)
  {
    return;
  }
  const elapsed = Math.max(0, now - row.highlightedAt);
  if (elapsed >= HIGHLIGHT_DURATION_MS)
  {
    cancelAnimation(row);
    row.highlightedAt = null;
    return;
  }
  if (!row.node || row.animatedAt === row.highlightedAt)
  {
    return;
  }

  cancelAnimation(row);
  row.animatedAt = row.highlightedAt;
  if (reducedMotion)
  {
    const node = row.node;
    node.style.setProperty("--call-update-strength", "1");
    row.staticTimer = window.setTimeout(() =>
    {
      node.style.removeProperty("--call-update-strength");
      row.staticTimer = null;
    }, HIGHLIGHT_DURATION_MS - elapsed);
    return;
  }
  // One inherited strength animates every cell, including sticky cells, together.
  row.animation = row.node.animate([{ "--call-update-strength": 1 }, { "--call-update-strength": 0 }], { duration: HIGHLIGHT_DURATION_MS, easing: "linear" });
  row.animation.currentTime = elapsed;
}

export function useCallHighlights(calls: LlmCall[], queryKey: string, ready: boolean, isFirstPage: boolean, animate?: boolean): (call: LlmCall) => RefCallback<HTMLTableRowElement>
{
  const motionPreference = useRef(animate);
  motionPreference.current = animate;
  const rows = useRef(new Map<string, HighlightRow>());
  const snapshot = useRef<{ queryKey: string; data: CallHighlightSnapshot | null }>({ queryKey, data: null });

  const rowRef = useCallback((call: LlmCall): RefCallback<HTMLTableRowElement> =>
  {
    let row = rows.current.get(call.call_id);
    if (!row)
    {
      const entry: HighlightRow =
      {
        node: null,
        highlightedAt: null,
        animatedAt: null,
        animation: null,
        staticTimer: null,
        ref: (node) =>
        {
          cancelAnimation(entry);
          entry.node = node;
          if (node)
          {
            animateRow(entry, Date.now(), motionPreference.current === undefined ? window.matchMedia("(prefers-reduced-motion: reduce)").matches : !motionPreference.current);
          }
          return () =>
          {
            cancelAnimation(entry);
            entry.node = null;
          };
        },
      };
      rows.current.set(call.call_id, entry);
      row = entry;
    }
    return row.ref;
  }, []);

  // Run after every commit so reattached rows resume at their remaining time.
  useLayoutEffect(() =>
  {
    const now = Date.now();
    if (snapshot.current.queryKey !== queryKey)
    {
      snapshot.current = { queryKey, data: null };
      for (const row of rows.current.values())
      {
        cancelAnimation(row);
        row.highlightedAt = null;
      }
    }

    if (ready)
    {
      const next = createCallHighlightSnapshot(calls);
      const highlightedIds = detectHighlightedCallIds(snapshot.current.data, calls, next, isFirstPage);
      for (const [id, row] of rows.current)
      {
        if (!next.signatures.has(id))
        {
          cancelAnimation(row);
          rows.current.delete(id);
          continue;
        }
        if (highlightedIds.has(id))
        {
          row.highlightedAt = now;
        }
      }
      snapshot.current.data = next;
    }

    const reducedMotion = animate === undefined ? window.matchMedia("(prefers-reduced-motion: reduce)").matches : !animate;
    for (const row of rows.current.values())
    {
      animateRow(row, now, reducedMotion);
    }
  });

  useLayoutEffect(() =>
  {
    const media = window.matchMedia("(prefers-reduced-motion: reduce)");
    const updateMotion = () =>
    {
      const now = Date.now();
      for (const row of rows.current.values())
      {
        cancelAnimation(row);
        animateRow(row, now, animate === undefined ? media.matches : !animate);
      }
    };
    updateMotion();
    if (animate === undefined) media.addEventListener("change", updateMotion);
    const trackedRows = rows.current;
    return () =>
    {
      media.removeEventListener("change", updateMotion);
      for (const row of trackedRows.values())
      {
        cancelAnimation(row);
      }
    };
  }, [animate]);

  return rowRef;
}
