import { useCallback, useEffect, useMemo, useState } from "react";
import { useKeepAliveContext } from "keepalive-for-react";
import { useI18n } from "../../i18n/store";
import {
  api,
  type CallFilterCounts,
  type CallStatistics,
  type LlmCall,
  type OverviewFilterModel,
  type OverviewFilterSupplier,
} from "../../shared/api";
import { isWindowForeground, useWindowForeground } from "../../shared/native/useWindowForeground";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { ModelSelect } from "../../shared/ui/ModelSelect";
import { SupplierFilter } from "../../shared/ui/SupplierFilter";
import { buildModelFilterOptions, buildSupplierFilterOptions } from "../../shared/utils/supplierOptions";
import { resolveTimeRange, type CustomRange, type OverviewRangePreset, type QuickPreset } from "../../shared/utils/timeRange";
import { useModelIcon } from "../../shared/utils/useModelIcon";
import { PageActions } from "../../shell/PageActions";
import { PageContent } from "../../shell/layout/PageContent";
import { OverviewTimeRangeFilter } from "../home/overview/OverviewTimeRangeFilter";
import { CallTable } from "./CallTable";
import styles from "./CallsPage.module.scss";

const DEFAULT_CALLS_PAGE_SIZE = 100;
const OVERVIEW_MODELS = "overview-models";

function selectionsWithCalls(selected: string[], counts: Record<string, number>): string[]
{
  const available = selected.filter((key) => Object.hasOwn(counts, key));
  return available.length === selected.length ? selected : available;
}

export function CallsPage() {
  const { overview, plugins, providers, pendingCallsFilter, refreshTick, callsRefreshIntervalSeconds } = useAppStore();
  const { active } = useKeepAliveContext();
  const foreground = useWindowForeground();
  const { locale } = useI18n();
  const modelIcon = useModelIcon();
  const [preset, setPreset] = useState<OverviewRangePreset | "all">("twelve-hours");
  const [quick, setQuick] = useState<QuickPreset | null>(null);
  const [customRange, setCustomRange] = useState<CustomRange | null>(null);
  const [customOpen, setCustomOpen] = useState(false);
  const [selectedSuppliers, setSelectedSuppliers] = useState<string[]>([]);
  const [modelKeys, setModelKeys] = useState<string[]>([]);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(DEFAULT_CALLS_PAGE_SIZE);
  const [callsResult, setCallsResult] = useState<{
    filterKey: string;
    rangeKey: string;
    page: number;
    pageSize: number;
    items: LlmCall[];
    total: number;
    statistics: CallStatistics | null;
    filterCounts: CallFilterCounts | null;
  } | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [supplierCatalog, setSupplierCatalog] = useState<OverviewFilterSupplier[]>([]);
  const [modelCatalog, setModelCatalog] = useState<OverviewFilterModel[]>([]);
  const [manualRefreshTick, setManualRefreshTick] = useState(0);

  const rangeKey = JSON.stringify([preset, quick, customRange]);
  const filterKey = JSON.stringify([rangeKey, selectedSuppliers, modelKeys]);

  // Sync supplier & model catalogs when opened directly before/without visiting Overview.
  useEffect(() => {
    if (overview.available_suppliers.length > 0) {
      setSupplierCatalog(overview.available_suppliers);
    }
    if (overview.available_models.length > 0) {
      setModelCatalog(overview.available_models);
    }
  }, [overview.available_models, overview.available_suppliers]);

  // Accept one-shot handoff from Overview on jump without coupling subsequent edits.
  useEffect(() => {
    if (!pendingCallsFilter) return;
    setPreset(pendingCallsFilter.preset);
    setQuick(pendingCallsFilter.quick);
    setCustomRange(pendingCallsFilter.customRange);
    setSelectedSuppliers(pendingCallsFilter.suppliers);
    setModelKeys(pendingCallsFilter.models);
    setCustomOpen(false);
    setPage(1);
    appStore.consumeCallsFilter(pendingCallsFilter.nonce);
  }, [pendingCallsFilter]);

  const activeRange = useMemo(() => {
    if (preset === "all") return undefined;
    return resolveTimeRange(preset, quick, customRange) ?? undefined;
  }, [customRange, preset, quick]);

  const loadCalls = useCallback((signal: AbortSignal, showLoadingState: boolean) => {
    const requestFilterKey = filterKey;
    const requestPage = page;
    const requestPageSize = pageSize;
    const range = preset === "all"
      ? undefined
      : (resolveTimeRange(preset, quick, customRange) ?? undefined);
    if (showLoadingState) setLoading(true);
    setError(null);
    return api.calls({
      startMs: range?.startMs,
      endMs: range?.endMs,
      suppliers: selectedSuppliers,
      supplierKeys: modelKeys,
      statistics: modelKeys.length === 1,
      filterCounts: true,
      limit: requestPageSize,
      offset: (requestPage - 1) * requestPageSize,
    }, { signal }).then((result) => {
      if (signal.aborted || !isWindowForeground())
      {
        return;
      }
      setCallsResult({
        filterKey: requestFilterKey,
        rangeKey,
        page: requestPage,
        pageSize: requestPageSize,
        items: result.items,
        total: result.total,
        statistics: result.statistics,
        filterCounts: result.filter_counts,
      });
      const counts = result.filter_counts;
      if (counts)
      {
        const suppliersWithCalls = selectionsWithCalls(selectedSuppliers, counts.suppliers);
        const modelsWithCalls = selectionsWithCalls(modelKeys, counts.models);
        if (suppliersWithCalls !== selectedSuppliers || modelsWithCalls !== modelKeys)
        {
          setSelectedSuppliers(suppliersWithCalls);
          setModelKeys(modelsWithCalls);
          setPage(1);
        }
      }
      setError(null);
    }).catch((cause) => {
      if (signal.aborted || !isWindowForeground())
      {
        return;
      }
      setError(cause instanceof Error ? cause.message : String(cause));
    }).finally(() => {
      if (!signal.aborted && isWindowForeground())
      {
        setLoading(false);
      }
    });
  }, [customRange, filterKey, modelKeys, page, pageSize, preset, quick, rangeKey, selectedSuppliers]);

  useEffect(() =>
  {
    if (!active || !foreground) return;
    const controller = new AbortController();
    let pending = false;

    const refresh = async (showLoading: boolean) =>
    {
      if (pending || controller.signal.aborted || !isWindowForeground()) return;
      pending = true;
      try
      {
        await loadCalls(controller.signal, showLoading);
      }
      finally
      {
        pending = false;
      }
    };
    void refresh(true);
    const interval = window.setInterval(() => void refresh(false), callsRefreshIntervalSeconds * 1_000);
    return () =>
    {
      controller.abort();
      window.clearInterval(interval);
    };
  }, [active, callsRefreshIntervalSeconds, foreground, loadCalls, manualRefreshTick, refreshTick]);

  const filterCounts = callsResult?.rangeKey === rangeKey ? callsResult.filterCounts : null;
  const supplierOptions = useMemo(
    () => buildSupplierFilterOptions(
      supplierCatalog.length > 0 ? supplierCatalog : overview.available_suppliers,
      plugins,
      locale,
      new Map(providers.map((provider) => [provider.provider_id, provider.icon])),
    ).flatMap((option) => {
      const count = filterCounts?.suppliers[option.value];
      return count ? [{ ...option, count }] : [];
    }),
    [filterCounts, locale, overview.available_suppliers, plugins, providers, supplierCatalog],
  );

  const filterGroup = { key: "call-model-filter", label: t("模型筛选") };
  const modelOptions = [
    { value: "", label: t("全部模型"), group: filterGroup },
    ...(modelKeys.length > 1 ? [{ value: OVERVIEW_MODELS, label: t("总览所选模型"), group: filterGroup }] : []),
    ...buildModelFilterOptions(modelCatalog.length > 0 ? modelCatalog : overview.available_models, plugins, locale, (model) => ({ label: model.model_id, ...(modelIcon(model.model_id) ?? { src: model.plugin_icon ?? undefined }) })).filter((option) => filterCounts && Object.hasOwn(filterCounts.models, option.value)),
  ];

  const applyCustom = (range: CustomRange) => {
    setCustomRange(range);
    setQuick(null);
    setPreset("custom");
    setCustomOpen(false);
    setPage(1);
  };

  const selectQuick = (nextQuick: QuickPreset) => {
    const filterUnchanged = preset === "custom"
      && quick === nextQuick
      && customRange === null
      && page === 1;
    setCustomRange(null);
    setQuick(nextQuick);
    setPreset("custom");
    setCustomOpen(false);
    setPage(1);
    if (filterUnchanged)
    {
      setManualRefreshTick((tick) => tick + 1);
    }
  };

  const selectPreset = (nextPreset: Exclude<OverviewRangePreset, "custom">) => {
    setPreset(nextPreset);
    setQuick(null);
    setCustomOpen(false);
    setPage(1);
  };

  const selectAllTime = () => {
    setPreset("all");
    setQuick(null);
    setCustomOpen(false);
    setPage(1);
  };

  const changeSuppliers = (nextSuppliers: string[]) => {
    setSelectedSuppliers(nextSuppliers);
    setPage(1);
  };

  const changeModel = (key: string) =>
  {
    if (key === OVERVIEW_MODELS || (key === "" && modelKeys.length === 0) || (modelKeys.length === 1 && modelKeys[0] === key))
    {
      return;
    }
    setModelKeys(key ? [key] : []);
    setPage(1);
  };

  const hasMatchingCallsFilter = callsResult?.filterKey === filterKey;
  const hasMatchingCallsPage = hasMatchingCallsFilter
    && callsResult.page === page
    && callsResult.pageSize === pageSize;
  const matchingResult = hasMatchingCallsFilter && !error ? callsResult : null;
  const calls = matchingResult?.items ?? [];
  const total = matchingResult?.total ?? 0;
  const callsTableLoading = !error && (loading || !hasMatchingCallsPage);

  const emptyText = error
    ? t("调用记录加载失败：{error}", { error })
    : (selectedSuppliers.length > 0 || modelKeys.length > 0 || activeRange !== undefined)
      ? t("当前筛选范围内暂无调用记录")
      : t("暂无数据");

  const content = <div className={styles.page} data-model-selected={modelKeys.length === 1 || undefined}>
    <CallTable
      calls={calls}
      statistics={matchingResult?.statistics}
      queryKey={`${filterKey}|${page}|${pageSize}`}
      ready={hasMatchingCallsPage && !error}
      onDetails={(call) => void appStore.openCallDetails(call.call_id)}
      loading={callsTableLoading}
      emptyText={emptyText}
      serverPagination={{
        page,
        pageSize,
        total,
        onPageChange: setPage,
        onPageSizeChange: (nextSize) => {
          setPageSize(nextSize);
          setPage(1);
        },
      }}
    />
  </div>;

  return <>
    <PageActions position="left">
      <OverviewTimeRangeFilter
        value={preset}
        allowAll
        allSelected={preset === "all"}
        quick={quick}
        customRange={customRange}
        customOpen={customOpen}
        onSelectAll={selectAllTime}
        onSelect={selectPreset}
        onQuickSelect={selectQuick}
        onCustomOpenChange={setCustomOpen}
        onCustomApply={applyCustom}
      />
      <SupplierFilter
        value={selectedSuppliers}
        options={supplierOptions}
        onChange={changeSuppliers}
      />
    </PageActions>
    <PageActions>
      <ModelSelect compact mode="single" label={t("模型")} value={modelKeys.length > 1 ? OVERVIEW_MODELS : modelKeys[0] ?? ""} options={modelOptions} onChange={changeModel} />
    </PageActions>
    <PageContent fixed title={t("调用")} sections={[{ key: "calls", estimatedHeight: 720, content }]} />
  </>;
}
