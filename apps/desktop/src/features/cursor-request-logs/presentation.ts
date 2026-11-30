import type { CursorRequestLog } from "../../shared/api";

export function requestTarget(row: CursorRequestLog)
{
  if (!row.host) return "—";
  if (row.port === null) return row.host;
  const host = row.host.includes(":") ? `[${row.host}]` : row.host;
  return `${host}:${row.port}`;
}

export function requestSource(source: CursorRequestLog["source"])
{
  switch (source)
  {
    case "proxy_direct": return t("代理直接转发");
    case "proxy_local": return t("交给 BYOK 后端");
    case "backend_forward": return t("后端代发");
    case "backend_direct": return t("直达后端后代发");
  }
}

export function requestOutcome(row: CursorRequestLog)
{
  switch (row.outcome)
  {
    case "pending": return t("已收到");
    case "headers": return t("已收到响应头");
    case "connected": return t("TCP 已连通");
    case "intercepted": return t("由代理解析");
    case "completed":
      if (row.kind === "connect") return row.connected_ms !== null ? t("隧道已结束") : t("代理解析已结束");
      if (row.kind === "websocket") return t("握手成功");
      return t("传输完成");
    case "failed": return row.error_category === "outbound_policy" ? t("出站策略已拦截") : t("失败");
    case "interrupted": return t("已中断");
  }
}

export function requestError(category: string)
{
  switch (category)
  {
    case "upload_limit": return t("上传已熔断");
    case "connection_refused": return t("目标拒绝连接");
    case "connect": return t("连接失败");
    case "timeout": return t("请求超时");
    case "tls": return t("TLS 握手失败");
    case "tunnel_transfer": return t("隧道传输失败");
    case "websocket_handshake": return t("WebSocket 上游握手失败");
    case "client_upgrade": return t("客户端升级失败");
    case "client_read": return t("读取客户端数据失败");
    case "invalid_target": return t("目标地址无效");
    case "transport": return t("网络传输失败");
    case "request_body": return t("请求体传输失败");
    case "response_body": return t("响应体传输失败");
    case "upstream_configuration": return t("上游连接配置失败");
    case "interrupted": return t("已中断");
    case "outbound_policy": return t("出站策略已拦截");
    default: return category;
  }
}

export function requestDate(timestamp: number)
{
  return new Date(timestamp).toLocaleString(document.documentElement.lang || undefined, { dateStyle: "short", timeStyle: "medium" });
}

export function requestDuration(value: number)
{
  return `${value} ms`;
}
