import assert from "node:assert/strict";
import test from "node:test";
import { report } from "./desktop-scan-report.mjs";

function capture(elapsedUs, overrides = {}) {
  const changes = {
    cold: 100,
    unchanged: 0,
    "one-percent": 1,
    all: 100,
    child: 1,
    "delete-child": 1,
    "equal-size": 1,
    partial: 50,
    restart: 50,
  };
  return Object.entries(changes)
    .map(([phase, changed]) => {
      const eligible = phase === "partial" ? 50 : 100;
      const row = {
        agent: "claude-code",
        history: 0,
        sessions: 100,
        phase,
        changed,
        expectedChanges: changed,
        eligible,
        indexed: eligible,
        pending: eligible,
        analyzed: 0,
        complete: true,
        replacementCurrent: phase === "equal-size",
        firstReportUs: 1,
        duringImport: { rows: 1, listUs: 1, detailUs: 1, evidenceUs: 1 },
        elapsedUs,
        ...overrides[phase],
      };
      return `test synthetic ... desktop-scan ${JSON.stringify(row)}`;
    })
    .join("\r\n");
}

const runs = [200, 50, 100, 40, 80, 60].map((us) => capture(us));

test("compares alternating medians and leaves unavailable CPU time empty", () => {
  const summary = report(runs);
  assert.equal(summary.results.length, 9);
  assert.deepEqual(summary.results[0].elapsedUs, {
    baseline: 100,
    candidate: 50,
    ratio: 0.5,
  });
  assert.equal(summary.results[0].cpuUs, null);
  assert.equal(summary.results[0].cpuUsPerSession, null);
  assert.equal(summary.results[0].processPeakRssBytes, null);
});

test("uses each phase's submitted and changed session counts", () => {
  const usage = { cpuUs: 500 };
  const run = capture(100, {
    unchanged: { usage },
    "one-percent": { usage },
    partial: { usage },
  });
  const { results } = report(Array(6).fill(run));
  assert.equal(results[1].cpuUsPerChange, null);
  assert.equal(results[2].cpuUsPerSession.baseline, 5);
  assert.equal(results[2].cpuUsPerChange.baseline, 500);
  assert.equal(results[7].cpuUsPerSession.baseline, 10);
});

test("checks the benchmark's expected counts across runs and against completed work", () => {
  const sample = capture(100, { child: { expectedChanges: 2, changed: 2 } });
  const matched = Array(6).fill(sample);
  assert.ok(report(matched).results[4].elapsedUs);
  assert.throws(
    () => report([sample, ...runs.slice(1)]),
    /expectedChanges for child/,
  );
  for (const expectedChanges of [-1, 0.5, 101, null]) {
    const invalid = capture(100, { child: { expectedChanges } });
    assert.throws(
      () => report(Array(6).fill(invalid)),
      /expectedChanges for child/,
    );
  }
  matched[5] = capture(100, { child: { expectedChanges: 2, changed: 1 } });
  assert.deepEqual(report(matched).results[4], {
    phase: "child",
    incomplete: [6],
  });
});

test("rejects short runs, truncated captures and different fixtures", () => {
  assert.throws(() => report(runs.slice(2)), /three alternating/);
  assert.throws(() => report(["", ...runs.slice(1)]), /complete scan/);
  const other = capture(1, { cold: { history: 100000 } });
  assert.throws(() => report([other, ...runs.slice(1)]), /Mismatched/);
});

test("withholds timings for dropped records and stale equal-size edits", () => {
  const missed = capture(100, {
    cold: { indexed: 99 },
    "equal-size": { replacementCurrent: false },
  });
  const { results } = report([...runs.slice(0, 5), missed]);
  assert.deepEqual(results[0], { phase: "cold", incomplete: [6] });
  assert.deepEqual(results[6], { phase: "equal-size", incomplete: [6] });
});

test("withholds cold timings for missing and late reads", () => {
  const missing = capture(100, { cold: { duringImport: null } });
  const late = capture(100, { cold: { firstReportUs: 99 } });
  const flagged = capture(100, {
    cold: { complete: false, incompleteReason: "reader finished after import" },
  });
  const { results } = report([missing, late, flagged, ...runs.slice(3)]);
  assert.deepEqual(results[0], { phase: "cold", incomplete: [1, 2, 3] });
  assert.equal(results[1].phase, "unchanged");
  assert.ok(results[1].elapsedUs);
});
