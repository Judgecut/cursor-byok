import { useEffect, useState } from "react";
import { api, type CursorRequestLog, type CursorRequestLogDetail as RequestDetail } from "../../shared/api";
import { appStore } from "../../shared/store/appStore";
import { Card } from "../../shared/ui/Card";
import controls from "../../shared/ui/Controls.module.scss";
import { PageActions } from "../../shell/PageActions";
import { PageContent } from "../../shell/layout/PageContent";
import type { VirtualPageSection } from "../../shell/layout/VirtualPage";
import { requestDate, requestDuration, requestError, requestOutcome, requestSource, requestTarget } from "./presentation";
import styles from "./CursorRequestLogs.module.scss";

export function CursorRequestLogDetail({ id, active, onBack }: { id: string; active: boolean; onBack: () => void })
{
  const [detail, setDetail] = useState<RequestDetail | null>(null);
  const [failed, setFailed] = useState(false);
  const [version, setVersion] = useState(0);
  useEffect(() =>
  {
    if (!active) return;
    const controller = new AbortController();
    void api.cursorRequestLog(id, controller.signal).then((response) =>
    {
      if (controller.signal.aborted) return;
      setDetail(response);
      setFailed(false);
    }).catch(() =>
    {
      if (!controller.signal.aborted) setFailed(true);
    });
    return () => controller.abort();
  }, [id, active, version]);

  const sections: VirtualPageSection[] = [];
  if (failed || !detail)
  {
    sections.push({ key: "state", estimatedHeight: 80, content: <Card className={styles.empty} role="status">{failed ? t("请求日志详情加载失败") : t("加载中…")}</Card> });
  }
  if (detail)
  {
    const rows = [detail.parent, detail.entry, ...detail.forwards.filter((row) => row.id !== detail.entry.id)];
    for (const row of rows)
    {
      if (row) sections.push({ key: row.id, estimatedHeight: 224, content: <RequestFields row={row} /> });
    }
    if (detail.call_ids.length)
    {
      sections.push({ key: "calls", estimatedHeight: 96, content: <Card className={styles.detailCard}>
        <h2>{t("关联模型调用")}</h2>
        <div className={styles.callLinks}>
          {detail.call_ids.map((callId) => <button key={callId} type="button" title={callId} className={controls.secondary} onClick={() => void appStore.openCallDetails(callId)}>
            {detail.call_ids.length === 1 ? t("查看调用详细") : t("查看调用 {id}", { id: callId })}
          </button>)}
        </div>
      </Card> });
    }
  }
  return <>
    <PageActions>
      <button type="button" className={controls.secondary} onClick={onBack}>{t("返回请求列表")}</button>
      <button type="button" className={controls.secondary} onClick={() => setVersion((value) => value + 1)}>{t("刷新")}</button>
    </PageActions>
    <PageContent title={t("请求日志详情")} sections={sections} />
  </>;
}

function RequestFields({ row }: { row: CursorRequestLog })
{
  const fields: [string, string | number | null][] = [
    [t("目标"), requestTarget(row)],
    [t("时间"), requestDate(row.started_at_ms)],
    [t("请求方法"), row.method],
    [t("路由"), row.route],
    [t("状态"), requestOutcome(row)],
    [t("HTTP 状态"), row.status],
    [t("响应头耗时"), row.headers_ms === null ? null : requestDuration(row.headers_ms)],
    [t("TCP 建连耗时"), row.connected_ms === null ? null : requestDuration(row.connected_ms)],
    [t("总耗时"), row.duration_ms === null ? null : requestDuration(row.duration_ms)],
    [t("错误类别"), row.error_category ? requestError(row.error_category) : null],
    [t("上传字节数"), row.uploaded_bytes],
    [t("下载字节数"), row.downloaded_bytes],
    [t("日志 ID"), row.id],
  ];
  return <Card className={styles.detailCard}>
    <h2>{requestSource(row.source)}</h2>
    <dl className={styles.fields}>
      {fields.filter(([, value]) => value !== null).map(([label, value]) => <div key={label}>
        <dt>{label}</dt>
        <dd>{value}</dd>
      </div>)}
    </dl>
  </Card>;
}
