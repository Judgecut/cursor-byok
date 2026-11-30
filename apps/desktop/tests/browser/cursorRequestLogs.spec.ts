import type { CursorRequestLog, CursorRequestLogDetail, CursorRequestLogList } from "../../src/shared/api";
import { expect, test } from "./fixtures";

test("filters proxy logs, shows coverage and opens related model calls", async ({ page, management }) =>
{
  await page.setViewportSize({ width: 820, height: 558 });
  const now = Date.now();
  const ingress: CursorRequestLog = {
    id: "ingress", parent_id: null, host: "api2.cursor.sh", port: 443, started_at_ms: now - 2000,
    kind: "http", method: "GET", route: "/aiserver.v1.NetworkService/IsConnected",
    source: "proxy_local", outcome: "completed", status: 204, headers_ms: 15, duration_ms: 16,
    connected_ms: null, error_category: null, uploaded_bytes: null, downloaded_bytes: null,
  };
  const forward: CursorRequestLog = { ...ingress, id: "forward", parent_id: ingress.id, source: "backend_forward", host: "backup.example.test", status: 503 };
  const tunnel: CursorRequestLog = { ...ingress, id: "tunnel", kind: "connect", method: "CONNECT", route: null, source: "proxy_direct", host: "example.test", status: null, headers_ms: null, connected_ms: 10, uploaded_bytes: 20, downloaded_bytes: 64 };
  const queries: URLSearchParams[] = [];
  await page.route("**/api/cursor-request-logs?**", async (route) =>
  {
    const query = new URL(route.request().url()).searchParams;
    queries.push(query);
    const next = query.get("before") !== null;
    const filtered = query.get("host") === "api2.cursor.sh";
    const response: CursorRequestLogList = {
      items: next ? [tunnel] : [ingress],
      upload_blocks: next || filtered ? [] : [{
        host: "model.example.test", at_ms: now - 1000, retry_at_ms: now + 299000,
        attempted_bytes: 129 * 1024 * 1024, limit_bytes: 128 * 1024 * 1024, reason: "burst", blocked: true,
      }],
      next_cursor: next || filtered ? null : "next",
      traffic: { uploaded_bytes: 20, downloaded_bytes: 10240, unmeasured_requests: 1 },
      coverage: { proxy_running: true, checked_through_ms: now, gaps: [{ from_ms: now - 9000, through_ms: now - 7000, reason: "events_lost", dropped_events_in_session: 3 }] },
    };
    await route.fulfill({ json: response });
  });
  await page.route("**/api/cursor-request-logs/ingress", async (route) =>
  {
    const detail: CursorRequestLogDetail = { entry: ingress, parent: null, forwards: [forward], call_ids: ["smoke-call"] };
    await route.fulfill({ json: detail });
  });
  await page.goto("#/cursor-request-logs");
  await expect(page.getByRole("heading", { name: "Cursor Request Logs" })).toBeVisible();
  await expect(page.getByText("204 · Transfer completed")).toBeVisible();
  await expect(page.getByText("Upload 20 B", { exact: true })).toBeVisible();
  await expect(page.getByText("Upload threshold events (1)", { exact: true })).toBeVisible();
  await expect(page.getByText("model.example.test", { exact: true })).toBeVisible();
  await expect(page.getByText(/129 MB.*128 MB/)).toBeVisible();
  await expect(page.getByText("Download 10 KB", { exact: true })).toBeVisible();
  await page.getByText("Log gaps in the selected time range").click();
  await expect(page.getByText(/This session lost 3 log events/)).toBeVisible();
  await page.getByRole("button", { name: "Next page" }).click();
  await expect(page.getByText("Tunnel closed", { exact: true })).toBeVisible();
  await expect(page.getByText("Download 10 KB", { exact: true })).toBeVisible();
  expect(queries.at(-1)?.get("before")).toBe("next");
  await page.getByRole("button", { name: "Previous page" }).click();
  await expect(page.getByText("204 · Transfer completed")).toBeVisible();
  await page.getByLabel("Target domain").fill("api2.cursor.sh");
  await page.getByRole("button", { name: "Search", exact: true }).click();
  await expect.poll(() => queries.at(-1)?.get("host")).toBe("api2.cursor.sh");
  await page.getByRole("button", { name: /api2\.cursor\.sh:443/ }).click();
  await expect(page.getByText("backup.example.test:443", { exact: true })).toBeVisible();
  await expect(page.getByText("503", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "View call details" }).click();
  await expect.poll(() => management.openedUrls.at(-1)).toContain("#/calls/smoke-call");
  await page.getByRole("button", { name: "Back to requests" }).click();
  await expect(page.getByLabel("Target domain")).toHaveValue("api2.cursor.sh");
});
