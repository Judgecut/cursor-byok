import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { stripTypeScriptTypes } from "node:module";
import { test } from "node:test";
import { createContext, SourceTextModule } from "node:vm";

const source = stripTypeScriptTypes(
  await readFile(new URL("../src/features/home/charts/contributionCalendar.ts", import.meta.url), "utf8"),
);
const context = createContext({ Date, Intl, Math, Number });
const module = new SourceTextModule(source, { context });
await module.link(async (specifier) =>
{
  assert.equal(specifier, "../../../shared/utils/costFormat");
  const source = stripTypeScriptTypes(await readFile(new URL("../src/shared/utils/costFormat.ts", import.meta.url), "utf8"));
  return new SourceTextModule(source, { context });
});
await module.evaluate();

const {
  CONTRIBUTION_LEVEL_COLORS,
  CONTRIBUTION_WINDOW_DAYS,
  buildCalendarLayout,
  buildContributionSeries,
  sliceContributionData,
  summarizeContribution,
} = module.namespace;

function makeSeries(startDate, count, tokenForIndex) {
  const startMs = Date.parse(`${startDate}T00:00:00Z`);
  const dayMs = 24 * 60 * 60 * 1000;
  return Array.from({ length: count }, (_, index) => {
    const date = new Date(startMs + index * dayMs).toISOString().slice(0, 10);
    return { date, tokens: tokenForIndex(index, date), totalCost: "0" };
  });
}

test("empty input returns empty slice and null layout/series/summary across all windows", () => {
  assert.deepEqual({ ...CONTRIBUTION_WINDOW_DAYS }, { year: 365, month: 30, week: 7 });
  assert.equal(CONTRIBUTION_LEVEL_COLORS.length, 5);

  for (const window of ["year", "month", "week"]) {
    assert.deepEqual([...sliceContributionData([], window)], []);
    assert.equal(buildCalendarLayout([], window, "en-US"), null);
    assert.equal(buildContributionSeries([], window, "en-US"), null);
    assert.equal(summarizeContribution([], window), null);
  }
});

test("sliceContributionData uses rolling calendar-day windows including the latest day", () => {
  // 400 days from 2025-10-14 through 2026-11-17 (Tuesday)
  const series = makeSeries("2025-10-14", 400, (index) => index * 10);
  const reversed = [...series].reverse();

  const yearSlice = sliceContributionData(reversed, "year");
  assert.equal(yearSlice.length, 365);
  assert.equal(yearSlice[0].date, "2025-11-18");
  assert.equal(yearSlice[364].date, "2026-11-17");

  const monthSlice = sliceContributionData(reversed, "month");
  assert.equal(monthSlice.length, 30);
  assert.equal(monthSlice[0].date, "2026-10-19");
  assert.equal(monthSlice[29].date, "2026-11-17");

  const weekSlice = sliceContributionData(reversed, "week");
  assert.equal(weekSlice.length, 7);
  assert.equal(weekSlice[0].date, "2026-11-11");
  assert.equal(weekSlice[6].date, "2026-11-17");

  // Week crossing month boundary: latest day is Sunday 2026-11-01 -> week starts Monday 2026-10-26
  const crossMonth = makeSeries("2026-10-20", 13, (index) => (index + 1) * 10);
  const crossMonthWeek = sliceContributionData(crossMonth, "week");
  assert.equal(crossMonthWeek.length, 7);
  assert.equal(crossMonthWeek[0].date, "2026-10-26");
  assert.equal(crossMonthWeek[6].date, "2026-11-01");

  assert.equal(sliceContributionData(crossMonth, "month").length, 13);

  const sparse = [series[0], series.at(-8), series.at(-7), series.at(-1)];
  assert.deepEqual(Array.from(sliceContributionData(sparse, "year"), (day) => day.date), ["2026-11-10", "2026-11-11", "2026-11-17"]);
  assert.deepEqual(Array.from(sliceContributionData(sparse, "week"), (day) => day.date), ["2026-11-11", "2026-11-17"]);
});

test("buildCalendarLayout computes year 7-row grid, month ticks, and levels", () => {
  // 2025-11-13 is Thursday -> 365 days ending 2026-11-12
  const series = makeSeries("2025-11-13", 365, (index) => {
    if (index === 0) return 0;
    if (index === 1) return 100;
    if (index === 2) return 400;
    if (index === 3) return 750;
    if (index === 4) return 1000;
    return 250;
  });

  const layout = buildCalendarLayout(series, "year", "en-US");
  assert.ok(layout);
  assert.equal(layout.window, "year");
  assert.equal(layout.rowCount, 7);
  assert.equal(layout.cells.length, 365);
  assert.ok(layout.columnCount >= 52 && layout.columnCount <= 54);

  // First day 2025-11-13 is Thursday -> Monday-first row 3
  assert.equal(layout.cells[0].row, 3);
  assert.equal(layout.cells[0].column, 0);
  assert.equal(layout.cells[0].level, 0);

  // Levels scaled against window max (1000): 100->1, 400->2, 750->3, 1000->4
  assert.equal(layout.cells[1].level, 1);
  assert.equal(layout.cells[2].level, 2);
  assert.equal(layout.cells[3].level, 3);
  assert.equal(layout.cells[4].level, 4);

  // Next Monday (2025-11-17, index 4) starts column 1, row 0
  assert.equal(layout.cells[4].row, 0);
  assert.equal(layout.cells[4].column, 1);

  // Month ticks span Nov 2025 through Nov 2026 -> 13 unique YYYY-MM entries
  assert.equal(layout.axisTicks.length, 13);
  assert.equal(layout.axisTicks[0].key, "2025-10");
  assert.equal(layout.axisTicks[0].text, "Nov");
  assert.equal(layout.axisTicks[0].column, 0);
});

test("buildCalendarLayout computes a rolling 30-day grid and weekly date ticks", () => {
  const series = makeSeries("2026-10-14", 35, (index) => (index + 1) * 10);
  const layout = buildCalendarLayout(series, "month", "en-US");
  assert.ok(layout);
  assert.equal(layout.window, "month");
  assert.equal(layout.rowCount, 7);
  assert.equal(layout.cells.length, 30);
  assert.equal(layout.columnCount, 5);

  assert.equal(layout.cells[0].date, "2026-10-19");
  assert.equal(layout.cells[0].row, 0);
  assert.equal(layout.cells[0].column, 0);
  assert.equal(layout.cells[13].date, "2026-11-01");
  assert.equal(layout.cells[13].row, 6);
  assert.equal(layout.cells[13].column, 1);

  // One tick per column using the first cell date in that column
  assert.deepEqual(
    Array.from(layout.axisTicks, (tick) => ({ key: tick.key, text: tick.text, column: tick.column })),
    [
      { key: "2026-10-19", text: "10/19", column: 0 },
      { key: "2026-10-26", text: "10/26", column: 1 },
      { key: "2026-11-02", text: "11/2", column: 2 },
      { key: "2026-11-09", text: "11/9", column: 3 },
      { key: "2026-11-16", text: "11/16", column: 4 },
    ],
  );
});

test("buildCalendarLayout uses the last seven days in the single-row heatmap and handles invalid data", () => {
  const series = makeSeries("2026-11-01", 15, (index) => {
    if (index === 0) return 10000;
    if (index === 8) return -50;
    if (index === 9) return Number.NaN;
    if (index === 10) return 100;
    if (index === 14) return 400;
    return 200;
  });

  const weekLayout = buildCalendarLayout(series, "week", "en-US");
  assert.ok(weekLayout);
  assert.equal(weekLayout.window, "week");
  assert.equal(weekLayout.rowCount, 1);
  assert.equal(weekLayout.columnCount, 7);
  assert.equal(weekLayout.cells.length, 7);

  // Every cell is row 0, sequential column 0..6
  weekLayout.cells.forEach((cell, index) => {
    assert.equal(cell.row, 0);
    assert.equal(cell.column, index);
  });

  // Invalid/negative tokens become 0 with level 0; level is scaled to week max (400), not earlier 10000
  assert.equal(weekLayout.cells[0].tokens, 0);
  assert.equal(weekLayout.cells[0].level, 0);
  assert.equal(weekLayout.cells[1].tokens, 0);
  assert.equal(weekLayout.cells[1].level, 0);
  assert.equal(weekLayout.cells[2].tokens, 100);
  assert.equal(weekLayout.cells[2].level, 1);
  assert.equal(weekLayout.cells[6].tokens, 400);
  assert.equal(weekLayout.cells[6].level, 4);

  // One tick per cell with short weekday + date starting on Monday
  assert.equal(weekLayout.axisTicks.length, 7);
  assert.equal(weekLayout.axisTicks[0].column, 0);
  assert.equal(weekLayout.axisTicks[0].key, "2026-11-09");
  assert.match(weekLayout.axisTicks[0].text, /Mon.*11\/9/);

  // A window ending on Wednesday starts on the previous Thursday.
  const partial = makeSeries("2026-11-05", 7, (index) => (index + 1) * 50);
  const partialWeek = buildCalendarLayout(partial, "week", "zh-CN");
  assert.ok(partialWeek);
  assert.equal(partialWeek.rowCount, 1);
  assert.equal(partialWeek.columnCount, 7);
  assert.equal(partialWeek.cells.length, 7);
  assert.equal(partialWeek.cells[0].date, "2026-11-05");
  assert.equal(partialWeek.axisTicks.length, 7);
});

test("summarizeContribution computes window-scoped totals, streaks, peaks, averages, and ranges", () => {
  const series = [
    { date: "2026-10-31", tokens: 50000, totalCost: "1" },
    { date: "2026-11-01", tokens: 9000, totalCost: "0.1" },
    { date: "2026-11-02", tokens: 9000, totalCost: "0.1" },
    { date: "2026-11-03", tokens: 9000, totalCost: "0.1" },
    { date: "2026-11-04", tokens: 0, totalCost: "0" },
    { date: "2026-11-05", tokens: 100, totalCost: "0.1" },
    { date: "2026-11-06", tokens: 300, totalCost: "0.1" },
    { date: "2026-11-07", tokens: 0, totalCost: "0" },
    { date: "2026-11-08", tokens: 0, totalCost: "0" },
    { date: "2026-11-09", tokens: 100, totalCost: "0.1" },
    { date: "2026-11-10", tokens: 300, totalCost: "0.3" },
    { date: "2026-11-11", tokens: 0, totalCost: "0.5" },
    { date: "2026-11-12", tokens: 200, totalCost: "0" },
  ];

  const weekSummary = summarizeContribution(series, "week");
  assert.ok(weekSummary);
  assert.equal(weekSummary.windowDays, 7);
  assert.equal(weekSummary.totalTokens, 900);
  assert.equal(weekSummary.activeDays, 4);
  assert.equal(weekSummary.activeRateLabel, "57.1%");
  assert.equal(weekSummary.averageActiveTokens, 225);
  assert.equal(weekSummary.totalCost, "1");
  assert.equal(weekSummary.longestStreak, 2);
  assert.deepEqual({ ...weekSummary.peakDay }, { date: "2026-11-06", tokens: 300 });
  assert.equal(weekSummary.dateRangeLabel, "2026-11-06 ~ 2026-11-12");

  const monthSummary = summarizeContribution(series, "month");
  assert.ok(monthSummary);
  assert.equal(monthSummary.windowDays, 13);
  assert.equal(monthSummary.totalTokens, 78000);
  assert.equal(monthSummary.activeDays, 9);
  assert.equal(monthSummary.activeRateLabel, "69.2%");
  assert.equal(monthSummary.averageActiveTokens, 8667);
  assert.equal(monthSummary.totalCost, "2.4");
  assert.equal(monthSummary.longestStreak, 4);
  assert.deepEqual({ ...monthSummary.peakDay }, { date: "2026-10-31", tokens: 50000 });
  assert.equal(monthSummary.dateRangeLabel, "2026-10-31 ~ 2026-11-12");

  // Single inactive day
  const singleZero = summarizeContribution([{ date: "2026-11-10", tokens: 0, totalCost: "0" }], "week");
  assert.ok(singleZero);
  assert.equal(singleZero.windowDays, 1);
  assert.equal(singleZero.totalTokens, 0);
  assert.equal(singleZero.activeDays, 0);
  assert.equal(singleZero.activeRateLabel, "0%");
  assert.equal(singleZero.averageActiveTokens, null);
  assert.equal(singleZero.totalCost, "0");
  assert.equal(singleZero.longestStreak, 0);
  assert.equal(singleZero.peakDay, null);
  assert.equal(singleZero.dateRangeLabel, "2026-11-10");
});

test("buildContributionSeries aligns slicing, levels, maxTokens, and averageActiveTokens across year, month, and week", () => {
  // 400 days from 2025-10-14 through 2026-11-17 (Tuesday), passed unsorted
  const raw = makeSeries("2025-10-14", 400, (index) => {
    if (index === 399) return 1000;
    if (index === 398) return 200;
    if (index % 5 === 0) return 0;
    return ((index % 4) + 1) * 200;
  });
  const reversed = [...raw].reverse();

  for (const window of ["year", "month", "week"]) {
    const layout = buildCalendarLayout(reversed, window, "en-US");
    const summary = summarizeContribution(reversed, window);
    const series = buildContributionSeries(reversed, window, "en-US");

    assert.ok(layout);
    assert.ok(summary);
    assert.ok(series);
    assert.equal(series.window, window);
    assert.equal(series.points.length, layout.cells.length);
    assert.equal(series.maxTokens, summary.peakDay?.tokens ?? 0);
    assert.equal(series.averageActiveTokens, summary.averageActiveTokens);

    series.points.forEach((point, index) => {
      assert.equal(point.date, layout.cells[index].date);
      assert.equal(point.tokens, layout.cells[index].tokens);
      assert.equal(point.level, layout.cells[index].level);
    });
  }

  const weekSeries = buildContributionSeries(reversed, "week", "en-US");
  assert.ok(weekSeries);
  assert.equal(weekSeries.points.length, 7);
  assert.equal(weekSeries.maxTokens, 1000);
  assert.equal(weekSeries.averageActiveTokens, 467);
  assert.match(weekSeries.points[0].axisLabel, /Wed.*11\/11/);
  assert.match(weekSeries.points[6].axisLabel, /Tue.*11\/17/);
  assert.match(weekSeries.points[0].tooltipLabel, /^2026-11-11 Wed/);
  assert.match(weekSeries.points[6].tooltipLabel, /^2026-11-17 Tue/);

  const monthSeries = buildContributionSeries(reversed, "month", "en-US");
  assert.ok(monthSeries);
  assert.equal(monthSeries.points.length, 30);
  assert.equal(monthSeries.points[0].axisLabel, "10/19");
  assert.equal(monthSeries.points[29].axisLabel, "11/17");

  const yearSeries = buildContributionSeries(reversed, "year", "zh-CN");
  assert.ok(yearSeries);
  assert.equal(yearSeries.points.length, 365);
  assert.equal(yearSeries.points[0].date, "2025-11-18");
  assert.equal(yearSeries.points[0].axisLabel, "11/18");
  assert.equal(yearSeries.points[364].date, "2026-11-17");
  assert.equal(yearSeries.points[364].axisLabel, "11/17");
  assert.match(yearSeries.points[364].tooltipLabel, /^2026-11-17 /);
});

test("buildContributionSeries sanitizes invalid tokens and handles inactive or single-day windows", () => {
  const invalidSeries = [
    { date: "2026-11-09", tokens: -25, totalCost: "0" },
    { date: "2026-11-10", tokens: Number.NaN, totalCost: "0" },
    { date: "2026-11-11", tokens: Number.POSITIVE_INFINITY, totalCost: "0" },
  ];
  const allZero = buildContributionSeries(invalidSeries, "week", "en-US");
  assert.ok(allZero);
  assert.equal(allZero.maxTokens, 0);
  assert.equal(allZero.averageActiveTokens, null);
  allZero.points.forEach((point) => {
    assert.equal(point.tokens, 0);
    assert.equal(point.level, 0);
  });

  const singleActive = buildContributionSeries([{ date: "2026-11-12", tokens: 450, totalCost: "0" }], "week", "en-US");
  assert.ok(singleActive);
  assert.equal(singleActive.points.length, 1);
  assert.equal(singleActive.maxTokens, 450);
  assert.equal(singleActive.averageActiveTokens, 450);
  assert.equal(singleActive.points[0].level, 4);
  assert.match(singleActive.points[0].axisLabel, /Thu.*11\/12/);
  assert.match(singleActive.points[0].tooltipLabel, /^2026-11-12 Thu/);
});
