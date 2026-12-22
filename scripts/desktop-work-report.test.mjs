import assert from "node:assert/strict";
import test from "node:test";
import { report } from "./desktop-work-report.mjs";

const evidence = {
  workload: "evidence",
  sessions: 100,
  turns: 3208,
  assessed: 100,
  pending: 0,
  firstUs: 1,
  editUs: 2,
  drainUs: 10,
  reportUs: 3,
  elapsedUs: 14,
  usage: { cpuUs: 1000, processPeakRssBytes: 4096 },
};
const upload = {
  workload: "upload",
  sessions: 8,
  team: 0,
  chunks: 2,
  rttMs: 20,
  confirmationMs: 0,
  receipts: 9,
  requests: 80,
  puts: 18,
  bytes: 10000,
  peakPuts: 2,
  statusReads: 9,
  admissionUs: 1,
  newestUs: 3,
  editUs: 2,
  elapsedUs: 20,
};

function pairs(row, overrides = {}) {
  return Array.from(
    { length: 6 },
    (_, i) =>
      `test ... desktop-work ${JSON.stringify(i % 2 ? { ...row, ...overrides } : row)}\r\n`,
  );
}

test("CPU uses the completed session count and stays absent without counters", () => {
  const usage = { ...evidence.usage, cpuUs: 500 };
  assert.deepEqual(report(pairs(evidence, { usage })).results.cpuUsPerSession, {
    baseline: 10,
    candidate: 5,
    ratio: 0.5,
  });
  assert.equal(report(pairs({ ...evidence, usage: null })).results.cpuUs, null);
});

test("reject incomplete work and mixed fixtures", () => {
  for (const change of [
    { turns: 3200 },
    { assessed: 99 },
    { pending: 1 },
    { editUs: 11 },
  ])
    assert.throws(() => report(pairs(evidence, change)), /sample 2/);
  for (const change of [
    { team: 1 },
    { rttMs: 100 },
    { receipts: 8 },
    { puts: 19 },
    { statusReads: 8 },
  ])
    assert.throws(() => report(pairs(upload, change)), /sample 2/);
  const runs = pairs(upload);
  assert.throws(() => report(runs.slice(1)), /three/);
  for (const text of ["", runs[0] + runs[1]])
    assert.throws(() => report([text, ...runs.slice(1)]), /one completed/);
});

test("compare transfer counts and delays for each reuse and size case", () => {
  for (const [chunks, puts] of [
    [0, 0],
    [1, 9],
    [2, 18],
    [16, 32],
    [32, 48],
  ]) {
    const row = {
      ...upload,
      chunks,
      puts,
      requests: 200,
      bytes: puts * 100,
      peakPuts: puts ? 2 : 0,
    };
    const { results } = report(pairs(row, { elapsedUs: 15 }));
    assert.equal(results.elapsedUs.ratio, 0.75);
    assert.equal(results.puts.baseline, puts);
  }
});
