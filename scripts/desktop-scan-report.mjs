// Pass one successful nextest capture per argument, in run order:
// node scripts/desktop-scan-report.mjs base1 new1 base2 new2 base3 new3
// Use a separate report for each history size and session count.
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";

const phases = [
  "cold",
  "unchanged",
  "one-percent",
  "all",
  "child",
  "delete-child",
  "equal-size",
  "partial",
  "restart",
];

function samples(text) {
  const marker = "desktop-scan ";
  const rows = text
    .split(/\r?\n/)
    .filter((line) => line.includes(marker + "{"))
    .map((line) =>
      JSON.parse(line.slice(line.indexOf(marker) + marker.length)),
    );
  if (
    rows.length !== phases.length ||
    phases.some((phase, i) => rows[i].phase !== phase)
  ) {
    throw new Error("Expected one complete scan sequence per file");
  }
  return rows;
}

function median(values) {
  values.sort((a, b) => a - b);
  const middle = Math.floor(values.length / 2);
  return values.length % 2
    ? values[middle]
    : (values[middle - 1] + values[middle]) / 2;
}

/** Compare medians for alternating baseline and candidate samples. */
export function compare(rows, read) {
  const values = rows.map(read);
  if (values.some((v) => !Number.isFinite(v) || v < 0)) return null;
  const baseline = median(values.filter((_, i) => i % 2 === 0));
  const candidate = median(values.filter((_, i) => i % 2 === 1));
  return { baseline, candidate, ratio: baseline ? candidate / baseline : null };
}

function hasImportRead(row) {
  const read = row.duringImport;
  return (
    read?.rows > 0 &&
    [row.firstReportUs, read.listUs, read.detailUs, read.evidenceUs].every(
      (us) => Number.isFinite(us) && us >= 0,
    ) &&
    row.firstReportUs + read.listUs + read.detailUs + read.evidenceUs <=
      row.elapsedUs
  );
}

/** Compare matched pairs. Withhold timings if either build missed work. */
export function report(captures) {
  if (captures.length < 6 || captures.length % 2) {
    throw new Error(
      "Supply at least three alternating baseline/candidate pairs",
    );
  }
  const runs = captures.map(samples);
  const { sessions, agent, history } = runs[0][0];
  if (
    ![100, 1000, 5000, 10000].includes(sessions) ||
    ![0, 100000].includes(history) ||
    !agent ||
    runs
      .flat()
      .some(
        (r) =>
          r.agent !== agent || r.sessions !== sessions || r.history !== history,
      )
  ) {
    throw new Error("Mismatched scan fixtures");
  }
  const results = phases.map((phase, i) => {
    const rows = runs.map((run) => run[i]);
    const eligible = phase === "partial" ? sessions / 2 : sessions;
    const { expectedChanges } = rows[0];
    if (
      !Number.isSafeInteger(expectedChanges) ||
      expectedChanges < 0 ||
      expectedChanges > eligible ||
      rows.some((row) => row.expectedChanges !== expectedChanges)
    ) {
      throw new Error(`Invalid or mismatched expectedChanges for ${phase}`);
    }
    const incomplete = rows.flatMap((r, j) =>
      r.complete === true &&
      !r.incompleteReason &&
      Number.isFinite(r.elapsedUs) &&
      r.elapsedUs > 0 &&
      (phase !== "cold" || hasImportRead(r)) &&
      r.eligible === eligible &&
      r.indexed === eligible &&
      r.pending === eligible &&
      r.analyzed === 0 &&
      r.changed === expectedChanges &&
      (phase !== "equal-size" || r.replacementCurrent === true)
        ? []
        : [j + 1],
    );
    if (incomplete.length) return { phase, incomplete };
    const cpuUs = compare(rows, (r) => r.usage?.cpuUs);
    return {
      phase,
      elapsedUs: compare(rows, (r) => r.elapsedUs),
      cpuUs,
      cpuUsPerSession: cpuUs && compare(rows, (r) => r.usage.cpuUs / eligible),
      cpuUsPerChange:
        cpuUs && expectedChanges
          ? compare(rows, (r) => r.usage.cpuUs / expectedChanges)
          : null,
      processPeakRssBytes: compare(rows, (r) => r.usage?.processPeakRssBytes),
    };
  });
  return { sessions, history, agent, pairs: runs.length / 2, results };
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(process.argv[1]).href
) {
  const paths = process.argv.slice(2);
  const captures = await Promise.all(
    paths.map((path) => readFile(path, "utf8")),
  );
  const summary = report(captures);
  console.log(JSON.stringify(summary, null, 2));
  if (summary.results.some((r) => !r.elapsedUs)) process.exitCode = 1;
}
