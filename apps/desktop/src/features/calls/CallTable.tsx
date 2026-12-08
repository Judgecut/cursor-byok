import type { ReactNode } from "react";
import type { CallStatistics, LlmCall } from "../../shared/api";
import { useCurrencyDisplay } from "../../shared/store/appStore";
import controls from "../../shared/ui/Controls.module.scss";
import { DataTable, type DataTableColumn, type ServerPagination } from "../../shared/ui/DataTable";
import { Icon } from "../../shared/ui/Icon";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { eyeIcon } from "../../shared/ui/icons";
import {
  formatConversionNote,
  formatDisplayCost,
  formatDisplayCostExact,
  formatHitRatePercent,
  formatUsdExact,
  type DisplayCurrency,
  type DisplayExchangeRate,
} from "../../shared/utils/costFormat";
import { formatCompactInteger, formatInteger } from "../../shared/utils/numberFormat";
import { formatFirstOutput, formatSpeed, generationSpeedTooltip } from "../../shared/utils/speedFormat";
import { useModelIcon } from "../../shared/utils/useModelIcon";
import styles from "./CallTable.module.scss";
import { useCallHighlights } from "./useCallHighlights";

const value = (input: string | number | null) => input ?? "-";
const tokenCount = (input: number | null) => input == null ? "-" : formatCompactInteger(input);
const tokenTitle = (input: number | null) => input == null ? undefined : formatInteger(input);
const averageNumber = new Intl.NumberFormat("en-US", { maximumFractionDigits: 1 });

function hasReportedUsage(call: LlmCall) {
  return call.call_kind !== "cursor_official" && call.input_tokens != null;
}

function renderCacheTokens(tokens: number | null, call: LlmCall) {
  if (!hasReportedUsage(call)) return "-";
  if (tokens == null) return <span className={styles.costMuted}>{t("未上报")}</span>;
  return formatCompactInteger(tokens);
}

function cacheTokensTitle(tokens: number | null, call: LlmCall, kind: "read" | "write"): string | undefined {
  if (!hasReportedUsage(call)) return undefined;
  if (tokens == null) {
    if (kind === "read" && call.cost_basis === "assumed_cache" && call.estimated_cache_read_tokens != null) {
      return t("上游未上报缓存读取；计费按 {rate}% 命中率估算（约 {tokens} Token）", {
        rate: formatHitRatePercent(call.assumed_cache_hit_rate_bps),
        tokens: formatInteger(call.estimated_cache_read_tokens),
      });
    }
    return kind === "read" ? t("上游未上报缓存读取字段") : t("上游未上报缓存写入字段");
  }
  if (tokens === 0) return t("上游明确上报为 0");
  return formatInteger(tokens);
}

function renderCost(call: LlmCall, currency: DisplayCurrency, exchangeRate: DisplayExchangeRate | null) {
  if (call.call_kind === "cursor_official") {
    return <span className={styles.costMuted}>{t("未知")}</span>;
  }
  if (call.cost_status === "incomplete_usage") {
    return <span className={styles.costMuted}>{t("用量不完整")}</span>;
  }
  if (call.cost_status !== "priced" || call.total_cost == null) {
    return <span className={styles.costMuted}>{t("未定价")}</span>;
  }
  const tag = call.status === "running"
    ? t("暂计")
    : call.cost_basis === "assumed_cache"
      ? t("{rate}%缓存估算", { rate: formatHitRatePercent(call.assumed_cache_hit_rate_bps) })
      : call.cost_backfilled
        ? t("历史估算")
        : null;
  return <span className={styles.costCell}>
    <span className={styles.costAmount}>{formatDisplayCost(call.total_cost, currency, exchangeRate)}</span>
    {tag && <span className={styles.costTag}>{tag}</span>}
  </span>;
}

function costTitle(call: LlmCall, currency: DisplayCurrency, exchangeRate: DisplayExchangeRate | null): string | undefined {
  if (call.call_kind === "cursor_official") return t("Cursor 官方通道无法估算费用");
  if (call.cost_status === "incomplete_usage") return t("调用用量字段不完整");
  if (call.cost_status !== "priced" || call.total_cost == null) return t("该供应商模型尚未配置定价");
  const readText = call.cost_basis === "assumed_cache" && call.cache_read_cost != null
    ? `${formatDisplayCostExact(call.cache_read_cost, currency, exchangeRate)} (${t("估算")})`
    : hasReportedUsage(call) && call.cache_read_tokens == null
      ? t("未上报")
      : formatDisplayCostExact(call.cache_read_cost, currency, exchangeRate);
  const writeText = hasReportedUsage(call) && call.cache_write_tokens == null
    ? t("未上报")
    : formatDisplayCostExact(call.cache_write_cost, currency, exchangeRate);
  const base = t("总费用：{total}（输入 {input} · 输出 {output} · 缓存读 {read} · 缓存写 {write}）", {
    total: formatDisplayCostExact(call.total_cost, currency, exchangeRate),
    input: formatDisplayCostExact(call.input_cost, currency, exchangeRate),
    output: formatDisplayCostExact(call.output_cost, currency, exchangeRate),
    read: readText,
    write: writeText,
  });
  const lines = [base];
  if (call.cost_basis === "assumed_cache" && call.estimated_cache_read_tokens != null) {
    lines.push(t("估算口径：上游未上报缓存明细，按 {rate}% 缓存命中率估算（非缓存 {uncached} · 缓存读约 {cached}）", {
      rate: formatHitRatePercent(call.assumed_cache_hit_rate_bps),
      uncached: formatInteger(call.billed_input_tokens ?? 0),
      cached: formatInteger(call.estimated_cache_read_tokens),
    }));
  }
  const note = formatConversionNote(currency, exchangeRate);
  if (note) {
    lines.push(t("原美元金额：{cost}", { cost: formatUsdExact(call.total_cost) }), note);
  }
  return lines.join("\n");
}

function statusDotTitle(call: LlmCall): string
{
  const parts = [t("状态 {status} · HTTP {http}", { status: call.status, http: call.http_status ?? "-" })];
  if (call.finish_reason) {
    parts.push(t("结束原因：{reason}", { reason: call.finish_reason }));
  }
  if (call.error_message) {
    parts.push(t("错误：{error}", { error: call.error_message }));
  } else if (call.error_kind) {
    parts.push(t("错误：{error}", { error: call.error_kind }));
  }
  return parts.join(" · ");
}

export function CallTable({
  calls,
  statistics,
  animate,
  queryKey,
  ready,
  onDetails,
  serverPagination,
  loading = false,
  emptyText,
}: {
  calls: LlmCall[];
  statistics?: CallStatistics | null;
  animate?: boolean;
  queryKey: string;
  ready: boolean;
  onDetails: (call: LlmCall) => void;
  serverPagination?: ServerPagination;
  loading?: boolean;
  emptyText?: ReactNode;
}) {
  const { currency, exchangeRate } = useCurrencyDisplay();
  const modelIcon = useModelIcon();
  const isFirstPage = (serverPagination?.page ?? 1) === 1;
  const rowRef = useCallHighlights(calls, queryKey, ready, isFirstPage, animate);
  const renderModel = (modelId: string) =>
  {
    const visual = modelIcon(modelId);
    return <span className={styles.modelCell}>
      {visual && <Icon {...visual} />}
      <span className={styles.modelName}>{modelId}</span>
    </span>;
  };
  const headerWithStatistic = (label: string, statistic: string) => <>
    {label}
    <span className={styles.columnStatistic} title={t("按当前筛选范围内有该项数据的记录计算")}>{statistic}</span>
  </>;
  const averageHeader = (label: string, key: Exclude<keyof CallStatistics, "total_cost">, format: (value: number) => string = averageNumber.format) =>
  {
    if (!statistics)
    {
      return label;
    }
    const mean = statistics[key];
    return headerWithStatistic(label, t("均值 {value}", { value: mean == null ? "—" : format(mean) }));
  };
  const costLabel = t("估算费用");
  const costTotal = statistics?.total_cost;
  const columns: DataTableColumn<LlmCall>[] = [
    {
      key: "status",
      header: t("状态"),
      render: (call) => (
        <TooltipTrigger label={statusDotTitle(call)}>
          <span className={styles.statusDot} data-status={call.status} data-animate={animate} role="img" aria-label={call.status} />
        </TooltipTrigger>
      ),
    },
    {
      key: "call_index",
      header: "Call Index",
      render: (call) => call.provider_call_index,
    },
    {
      key: "created_at",
      header: t("时间"),
      render: (call) => new Date(call.created_at_ms).toLocaleTimeString(),
      title: (call) => new Date(call.created_at_ms).toLocaleString(),
    },
    {
      key: "model_id",
      header: t("模型名称"),
      render: (call) => renderModel(call.model_id),
      title: (call) => call.model_id,
    },
    {
      key: "estimated_cost",
      header: statistics ? headerWithStatistic(costLabel, t("合计：{cost}", { cost: costTotal == null ? "—" : formatDisplayCost(costTotal, currency, exchangeRate) })) : costLabel,
      render: (call) => renderCost(call, currency, exchangeRate),
      title: (call) => costTitle(call, currency, exchangeRate),
    },
    {
      key: "reasoning_effort",
      header: t("思考强度"),
      render: (call) => value(call.reasoning_effort),
    },
    {
      key: "speed",
      header: averageHeader(t("速度（tok/s）"), "tokens_per_second", (speed) => formatSpeed(speed, "estimated")),
      title: (call) => generationSpeedTooltip(call.performance),
      render: ({ performance }) =>
      {
        if (performance.tokens_per_second == null && performance.overall_tokens_per_second != null)
        {
          return <span className={styles.speedFallback}>{formatSpeed(performance.overall_tokens_per_second, "estimated")}</span>;
        }
        return formatSpeed(performance.tokens_per_second, performance.speed_status);
      },
    },
    {
      key: "first_output",
      header: averageHeader(t("首次输出（s）"), "first_output_ms", formatFirstOutput),
      title: (call) => generationSpeedTooltip(call.performance),
      render: (call) => formatFirstOutput(call.performance.first_output_ms),
    },
    {
      key: "input_tokens",
      header: averageHeader("Input Token", "input_tokens"),
      render: (call) => tokenCount(call.input_tokens),
      title: (call) => tokenTitle(call.input_tokens),
    },
    {
      key: "output_tokens",
      header: averageHeader("Output Token", "output_tokens"),
      render: (call) => tokenCount(call.output_tokens),
      title: (call) => tokenTitle(call.output_tokens),
    },
    {
      key: "total_tokens",
      header: averageHeader("Total Token", "total_tokens"),
      render: (call) => tokenCount(call.total_tokens),
      title: (call) => tokenTitle(call.total_tokens),
    },
    {
      key: "cache_read",
      header: averageHeader("Cache Read", "cache_read_tokens"),
      render: (call) => renderCacheTokens(call.cache_read_tokens, call),
      title: (call) => cacheTokensTitle(call.cache_read_tokens, call, "read"),
    },
    {
      key: "cache_write",
      header: averageHeader("Cache Write", "cache_write_tokens"),
      render: (call) => renderCacheTokens(call.cache_write_tokens, call),
      title: (call) => cacheTokensTitle(call.cache_write_tokens, call, "write"),
    },
    {
      key: "fast",
      header: "Fast",
      render: (call) => call.fast == null ? "-" : call.fast ? t("是") : t("否"),
    },
    {
      key: "call_kind",
      header: t("调用类型"),
      render: (call) =>
        call.call_kind === "cursor_official" ? t("Cursor 官方") : "LLM",
    },
    {
      key: "route",
      header: t("路由"),
      render: (call) =>
        call.route === "cursor_official" ? t("Cursor 官方") : call.route === "external_api" ? "External API" : "BYOK",
    },
    {
      key: "finish_reason",
      header: "Finish Reason",
      render: (call) => value(call.finish_reason),
    },
    { key: "http", header: "HTTP", render: (call) => value(call.http_status) },
    {
      key: "message_count",
      header: averageHeader(t("消息数"), "message_count"),
      render: (call) => call.message_count,
    },
    {
      key: "tool_count",
      header: averageHeader(t("工具数"), "tool_count"),
      render: (call) => call.tool_count,
    },
    {
      key: "detailed",
      header: t("详细记录"),
      render: (call) => (call.detailed ? t("是") : t("否")),
    },
    {
      key: "call_id",
      header: "Call ID",
      render: (call) => call.call_id,
      title: (call) => call.call_id,
    },
    {
      key: "run_id",
      header: "Run ID",
      render: (call) => call.run_id,
      title: (call) => call.run_id,
    },
    {
      key: "conversation_id",
      header: "Conversation ID",
      render: (call) => call.conversation_id,
      title: (call) => call.conversation_id,
    },
    {
      key: "reasoning_tokens",
      header: averageHeader("Reasoning Token", "reasoning_tokens"),
      render: (call) => tokenCount(call.reasoning_tokens),
      title: (call) => tokenTitle(call.reasoning_tokens),
    },
    {
      key: "error_kind",
      header: "Error Kind",
      render: (call) => value(call.error_kind),
      title: (call) => call.error_kind ?? undefined,
    },
    {
      key: "error_message",
      header: "Error Message",
      render: (call) => value(call.error_message),
      title: (call) => call.error_message ?? undefined,
    },
    {
      key: "actions",
      header: t("操作"),
      sticky: "right",
      render: (call) => (
        <TooltipTrigger label={t("查看详情")}>
          <button
            className={controls.iconButton}
            aria-label={t("查看详情")}
            onClick={() => onDetails(call)}
          >
            <Icon icon={eyeIcon} size="1.1em" />
          </button>
        </TooltipTrigger>
      ),
    },
  ];
  return <DataTable
    rows={calls}
    columns={columns}
    rowKey={(call) => call.call_id}
    rowClassName={() => styles.updateRow}
    rowRef={rowRef}
    serverPagination={serverPagination}
    loading={loading}
    emptyText={emptyText}
  />;
}
