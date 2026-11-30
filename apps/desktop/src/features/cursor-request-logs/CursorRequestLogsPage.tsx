import { useCallback, useEffect, useRef, useState } from "react";
import { useKeepAliveContext } from "keepalive-for-react";
import { useI18n } from "../../i18n/store";
import { api, type CursorRequestLogCoverage, type CursorRequestLogList, type CursorUploadBlock } from "../../shared/api";
import { Card } from "../../shared/ui/Card";
import controls from "../../shared/ui/Controls.module.scss";
import { formatBytes, formatInteger } from "../../shared/utils/numberFormat";
import { VirtualList } from "../../shared/virtual/VirtualList";
import type { VirtualListApi } from "../../shared/virtual/virtualTypes";
import { resolveTimeRange, type CustomRange, type OverviewRangePreset, type QuickPreset, type TimeRange } from "../../shared/utils/timeRange";
import { PageActions } from "../../shell/PageActions";
import { PageContent } from "../../shell/layout/PageContent";
import { OverviewTimeRangeFilter } from "../home/overview/OverviewTimeRangeFilter";
import { CursorRequestLogDetail } from "./CursorRequestLogDetail";
import { requestDate, requestDuration, requestOutcome, requestSource, requestTarget } from "./presentation";
import styles from "./CursorRequestLogs.module.scss";

const LIVE_REFRESH_MS = 3_000;

export function CursorRequestLogsPage()
{
  const { active } = useKeepAliveContext();
  const { locale } = useI18n();
  const [preset, setPreset] = useState<OverviewRangePreset>("hour");
  const [quick, setQuick] = useState<QuickPreset | null>(null);
  const [custom, setCustom] = useState<CustomRange | null>(null);
  const [customOpen, setCustomOpen] = useState(false);
  const [hostDraft, setHostDraft] = useState("");
  const [host, setHost] = useState("");
  const [kind, setKind] = useState("");
  const [outcome, setOutcome] = useState("");
  const [history, setHistory] = useState<{ cursors: string[]; range: TimeRange } | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [version, setVersion] = useState(0);
  const [result, setResult] = useState<(CursorRequestLogList & { range: TimeRange }) | null>(null);
  const [failed, setFailed] = useState(false);
  const restore = useRef<string | null>(null);
  const listApi = useRef<VirtualListApi | null>(null);

  useEffect(() =>
  {
    if (!active || selected) return;
    const controller = new AbortController();
    const live = history === null && (preset !== "custom" || quick !== null || custom?.endFollowsNow);
    let busy = false;
    const load = async () =>
    {
      if (busy || document.visibilityState !== "visible") return;
      const range = history?.range ?? resolveTimeRange(preset, quick, custom);
      if (!range) return;
      busy = true;
      const query = new URLSearchParams({ start_ms: String(range.startMs), end_ms: String(range.endMs), limit: "100" });
      const before = history?.cursors.at(-1);
      if (before) query.set("before", before);
      if (host) query.set("host", host);
      if (kind) query.set("kind", kind);
      if (outcome) query.set("outcome", outcome);
      try
      {
        const response = await api.cursorRequestLogs(query, controller.signal);
        if (!controller.signal.aborted)
        {
          setResult({ ...response, range });
          setFailed(false);
        }
      }
      catch
      {
        if (!controller.signal.aborted) setFailed(true);
      }
      finally
      {
        busy = false;
      }
    };
    void load();
    const timer = live ? window.setInterval(() => void load(), LIVE_REFRESH_MS) : undefined;
    document.addEventListener("visibilitychange", load);
    return () =>
    {
      controller.abort();
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", load);
    };
  }, [active, custom, history, host, kind, outcome, preset, quick, selected, version]);

  function resetPage()
  {
    setHistory(null);
    setResult(null);
    setFailed(false);
    setVersion((value) => value + 1);
    listApi.current?.scrollToTop();
  }

  function changePage(next: boolean)
  {
    const range = history?.range ?? result?.range;
    const cursor = result?.next_cursor;
    if (!range || (next && !cursor)) return;
    const cursors = next && cursor ? [...(history?.cursors ?? []), cursor] : history?.cursors.slice(0, -1) ?? [];
    setHistory(cursors.length ? { cursors, range } : null);
    setResult(null);
    setFailed(false);
    listApi.current?.scrollToTop();
  }

  const onListReady = useCallback((list: VirtualListApi) =>
  {
    listApi.current = list;
    if (!restore.current) return;
    const index = result?.items.findIndex((row) => row.id === restore.current) ?? -1;
    if (index >= 0) list.scrollToIndex(index, "center");
    restore.current = null;
  }, [result]);

  if (selected)
  {
    return <CursorRequestLogDetail id={selected} active={active} onBack={() => setSelected(null)} />;
  }

  const empty = failed ? t("请求日志加载失败") : result ? t("当前筛选范围内暂无请求记录") : t("加载中…");
  const list = <div className={styles.page} lang={locale}>
    {result && <CoverageNotice coverage={result.coverage} />}
    {result && <TrafficSummary traffic={result.traffic} />}
    {result?.upload_blocks.length ? <UploadBlocks blocks={result.upload_blocks} /> : null}
    {failed && result && <div className={styles.warning} role="status">{t("请求日志刷新失败")}</div>}
    <Card className={styles.table} aria-label={t("Cursor 请求日志")}>
      <div className={`${styles.row} ${styles.header}`}>
        <span>{t("时间")}</span>
        <span>{t("目标")}</span>
        <span>{t("转发路径")}</span>
        <span>{t("状态")}</span>
        <span>{t("流量")}</span>
        <span>{t("耗时")}</span>
      </div>
      <VirtualList items={result?.items ?? []} itemKey="id" onReady={onListReady} className={styles.list} estimatedItemHeight={56} empty={<div className={styles.empty}>{empty}</div>}>
        {(row) => <button type="button" className={`${styles.row} ${styles.entry}`} onClick={() =>
        {
          restore.current = row.id;
          setSelected(row.id);
        }}>
          <time dateTime={new Date(row.started_at_ms).toISOString()}>{requestDate(row.started_at_ms)}</time>
          <span className={styles.target} title={requestTarget(row)}>
            <strong>{requestTarget(row)}</strong>
            <span className={styles.secondary}>{[row.kind === "websocket" ? "WebSocket" : row.method, row.route].filter(Boolean).join(" ")}</span>
          </span>
          <span>{requestSource(row.source)}</span>
          <span className={row.outcome === "failed" || (row.status ?? 0) >= 400 ? styles.error : undefined}>
            {row.status !== null ? `${row.status} · ` : ""}{requestOutcome(row)}
          </span>
          <span className={styles.rowTraffic} aria-label={t("上传 {upload}，下载 {download}", {
            upload: row.uploaded_bytes === null ? t("未知") : formatBytes(row.uploaded_bytes),
            download: row.downloaded_bytes === null ? t("未知") : formatBytes(row.downloaded_bytes),
          })}>
            <span>↑ {row.uploaded_bytes === null ? "—" : formatBytes(row.uploaded_bytes)}</span>
            <span>↓ {row.downloaded_bytes === null ? "—" : formatBytes(row.downloaded_bytes)}</span>
          </span>
          <span>{row.duration_ms === null ? "—" : requestDuration(row.duration_ms)}</span>
        </button>}
      </VirtualList>
    </Card>
  </div>;

  return <>
    <PageActions position="left">
      <OverviewTimeRangeFilter value={preset} quick={quick} customRange={custom} customOpen={customOpen} onCustomOpenChange={setCustomOpen}
        onSelect={(value) =>
        {
          setPreset(value);
          setQuick(null);
          setCustomOpen(false);
          resetPage();
        }} onQuickSelect={(value) =>
        {
          setPreset("custom");
          setQuick(value);
          setCustom(null);
          setCustomOpen(false);
          resetPage();
        }} onCustomApply={(value) =>
        {
          setPreset("custom");
          setQuick(null);
          setCustom(value);
          setCustomOpen(false);
          resetPage();
        }} />
    </PageActions>
    <PageActions>
      <form className={styles.hostFilter} onSubmit={(event) =>
      {
        event.preventDefault();
        const value = hostDraft.trim();
        if (value !== host)
        {
          setHost(value);
          resetPage();
        }
      }}>
        <input className={`${controls.secondary} ${styles.host}`} aria-label={t("目标域名")} placeholder={t("目标域名")} value={hostDraft} onChange={(event) => setHostDraft(event.target.value)} />
        <button className={controls.secondary} type="submit">{t("查询")}</button>
      </form>
      <select className={controls.secondary} aria-label={t("请求类型")} value={kind} onChange={(event) => { setKind(event.target.value); resetPage(); }}>
        <option value="">{t("全部类型")}</option>
        <option value="http">HTTP</option>
        <option value="connect">CONNECT</option>
        <option value="websocket">WebSocket</option>
      </select>
      <select className={controls.secondary} aria-label={t("请求结果")} value={outcome} onChange={(event) => { setOutcome(event.target.value); resetPage(); }}>
        <option value="">{t("全部结果")}</option>
        <option value="in_progress">{t("进行中")}</option>
        <option value="completed">{t("传输完成")}</option>
        <option value="http_error">{t("HTTP 错误")}</option>
        <option value="failed">{t("失败")}</option>
        <option value="interrupted">{t("已中断")}</option>
      </select>
      <button type="button" className={controls.secondary} onClick={() => setVersion((value) => value + 1)}>{t("刷新")}</button>
      <button type="button" className={controls.secondary} disabled={!history} onClick={() => changePage(false)}>{t("上一页")}</button>
      <button type="button" className={controls.secondary} disabled={!result?.next_cursor} onClick={() => changePage(true)}>{t("下一页")}</button>
    </PageActions>
    <PageContent fixed title={t("Cursor 请求日志")} sections={[{ key: "requests", estimatedHeight: 640, content: list }]} />
  </>;
}

function UploadBlocks({ blocks }: { blocks: CursorUploadBlock[] })
{
  return <details className={styles.uploadBlocks} open>
    <summary>{t("上传超限记录（{count}）", { count: blocks.length })}</summary>
    {blocks.map((block) =>
    {
      return <div key={block.host + block.at_ms}>
        <strong>{block.host}</strong>
        {" · "}{t("本次 {attempted}，上限 {limit}", { attempted: formatBytes(block.attempted_bytes), limit: formatBytes(block.limit_bytes) })}
        {" · "}{block.blocked
          ? t("{time} 拦截，{retry} 后可重试", { time: requestDate(block.at_ms), retry: requestDate(block.retry_at_ms) })
          : t("{time} 超限，已记录", { time: requestDate(block.at_ms) })}
      </div>;
    })}
  </details>;
}

function TrafficSummary({ traffic }: { traffic: CursorRequestLogList["traffic"] })
{
  return <div className={styles.coverage} aria-label={t("筛选范围内的转发流量")} title={t("统计全部匹配记录的转发流量。HTTP 按代理读取的正文计数，直通隧道按传输字节计数。")}>
    <strong>{t("上传 {size}", { size: formatBytes(traffic.uploaded_bytes) })}</strong>
    <strong>{t("下载 {size}", { size: formatBytes(traffic.downloaded_bytes) })}</strong>
    {traffic.unmeasured_requests > 0 && <span className={styles.secondary}>{t("{count} 条请求缺少流量数据", { count: formatInteger(traffic.unmeasured_requests) })}</span>}
  </div>;
}

function CoverageNotice({ coverage }: { coverage: CursorRequestLogCoverage })
{
  return <div className={styles.coverage}>
    <span>{coverage.proxy_running ? t("本地代理运行中") : t("本地代理未运行")}</span>
    {coverage.checked_through_ms !== null && <span className={styles.secondary}>{t("已落盘至 {time}", { time: requestDate(coverage.checked_through_ms) })}</span>}
    {coverage.gaps.length > 0 && <details className={styles.warning}>
      <summary>{t("查询时段存在日志缺口")}</summary>
      <ul>
        {coverage.gaps.map((gap, index) => <li key={`${gap.reason}:${gap.from_ms}:${index}`}>
          {requestDate(gap.from_ms)} – {requestDate(gap.through_ms)} · {
            gap.reason === "expired" ? t("超出保留范围") :
              gap.reason === "events_lost" ? t("此采集会话共丢失 {count} 个日志事件", { count: gap.dropped_events_in_session ?? 0 }) :
                t("覆盖未知")
          }
        </li>)}
      </ul>
    </details>}
  </div>;
}
