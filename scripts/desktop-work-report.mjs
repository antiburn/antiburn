// Save one passing, isolated nextest run per file. Use --run-ignored only
// --no-capture with synthetic_burn_check_backlog or synthetic_upload_backfill.
// The upload test needs the cloud feature and debug assertions.
// node scripts/desktop-work-report.mjs base1 new1 base2 new2 base3 new3
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { compare } from "./desktop-scan-report.mjs";

function sample(capture) {
  const matches = [...capture.matchAll(/desktop-work (\{[^\r\n]*\})/g)];
  if (matches.length !== 1) throw new Error("Expected one completed workload");
  return JSON.parse(matches[0][1]);
}

const positive = (n) => Number.isSafeInteger(n) && n > 0;
const count = (n) => Number.isSafeInteger(n) && n >= 0;

function complete(row) {
  const { sessions, chunks, elapsedUs, editUs } = row;
  if (!positive(elapsedUs) || !positive(editUs) || editUs > elapsedUs)
    return false;
  if (row.workload === "evidence") {
    return (
      [100, 1000, 5000, 10000].includes(sessions) &&
      row.assessed === sessions &&
      row.turns === sessions * 32 + 8 &&
      row.pending === 0 &&
      positive(row.firstUs) &&
      positive(row.reportUs) &&
      positive(row.drainUs) &&
      row.firstUs + editUs <= row.drainUs &&
      row.drainUs + row.reportUs <= elapsedUs &&
      (row.usage === null ||
        (positive(row.usage?.cpuUs) &&
          positive(row.usage?.processPeakRssBytes)))
    );
  }
  return (
    row.workload === "upload" &&
    [8, 960, 2500].includes(sessions) &&
    [0, 1].includes(row.team) &&
    [0, 20, 100, 200].includes(row.rttMs) &&
    [0, 100, 500].includes(row.confirmationMs) &&
    [0, 1, 2, 16, 32].includes(chunks) &&
    row.receipts === sessions + 1 &&
    row.puts === sessions * Math.min(chunks, 2) + chunks &&
    count(row.bytes) &&
    count(row.peakPuts) &&
    row.bytes > 0 === chunks > 0 &&
    row.peakPuts > 0 === chunks > 0 &&
    positive(row.statusReads) &&
    row.statusReads >= row.receipts &&
    positive(row.requests) &&
    row.requests >= 3 * row.receipts + row.statusReads + row.puts &&
    positive(row.admissionUs) &&
    positive(row.newestUs) &&
    row.admissionUs <= row.newestUs &&
    row.newestUs + editUs <= elapsedUs
  );
}

/** Reject unmatched work before reporting any timing or resource ratios. */
export function report(captures) {
  if (captures.length < 6 || captures.length % 2)
    throw new Error(
      "Supply at least three alternating baseline/candidate pairs",
    );
  const rows = captures.map(sample);
  const first = rows[0];
  const evidence = first.workload === "evidence";
  const fixture = ["workload", "sessions"];
  if (!evidence) fixture.push("team", "chunks", "rttMs", "confirmationMs");
  for (const [index, row] of rows.entries()) {
    if (!complete(row) || fixture.some((field) => row[field] !== first[field]))
      throw new Error(
        `Incomplete or mismatched workload in sample ${index + 1}`,
      );
  }
  const metrics = evidence
    ? ["firstUs", "drainUs", "reportUs"]
    : [
        "admissionUs",
        "newestUs",
        "requests",
        "statusReads",
        "puts",
        "bytes",
        "peakPuts",
      ];
  const results = Object.fromEntries(
    ["elapsedUs", "editUs", ...metrics].map((key) => [
      key,
      compare(rows, (row) => row[key]),
    ]),
  );
  if (evidence) {
    results.cpuUs = compare(rows, (row) => row.usage?.cpuUs);
    results.cpuUsPerSession = compare(
      rows,
      (row) => row.usage?.cpuUs / row.assessed,
    );
    results.processPeakRssBytes = compare(
      rows,
      (row) => row.usage?.processPeakRssBytes,
    );
  }
  return {
    ...Object.fromEntries(fixture.map((key) => [key, first[key]])),
    pairs: rows.length / 2,
    results,
  };
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(process.argv[1]).href
) {
  const files = process.argv.slice(2);
  const captures = await Promise.all(
    files.map((path) => readFile(path, "utf8")),
  );
  console.log(JSON.stringify(report(captures), null, 2));
}
