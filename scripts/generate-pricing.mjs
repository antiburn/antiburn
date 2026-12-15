// Run before a release. Review the official exceptions when changing the pin.
import { writeFile } from "node:fs/promises";

const revision = "6541ec12f6972185216c2d09686346d7b7b797b2";
const root = `https://raw.githubusercontent.com/BerriAI/litellm/${revision}/`;

async function read(path) {
  const response = await fetch(root + path);
  if (!response.ok) throw new Error(`${path}: ${response.status}`);
  return response.text();
}

const [source, license] = await Promise.all([
  read("model_prices_and_context_window.json"),
  read("LICENSE"),
]);
const models = JSON.parse(source);
const notice = license.slice(license.indexOf("MIT License"));
if (!notice.startsWith("MIT License\n\nCopyright (c) 2023 Berri AI"))
  throw new Error("Review the LiteLLM license before updating rates");

// Store integer microdollars per million tokens, equivalent to picodollars per token.
function rate(value) {
  const scaled = value * 1e12;
  if (
    !Number.isFinite(value) ||
    value < 0 ||
    !Number.isSafeInteger(Math.round(scaled)) ||
    Math.abs(scaled - Math.round(scaled)) > 1e-6
  ) {
    throw new Error(`Invalid price: ${value}`);
  }
  return Math.round(scaled);
}

const rates = {};
const supported =
  /^(gpt-[56](\.\d+)?(-sol|-astra|-terra|-luna|-mini|-nano|-codex)?|claude-(opus|haiku|sonnet|fable|mythos)-\d(-\d)?)$/;
const fields = [
  ["", ""],
  ["-fast", "_priority"],
  ["-ultrafast", "_ultrafast"],
];
for (const name of Object.keys(models).sort()) {
  const entry = models[name];
  const openaiTier =
    entry.litellm_provider === "openai" &&
    !name.includes("/") &&
    entry.input_cost_per_token_priority != null;
  const gemini = name === "gemini/gemini-2.5-pro";
  if (!supported.test(name) && !openaiTier && !gemini) continue;
  const id = gemini ? "gemini-2.5-pro" : name;
  const provider = gemini ? "google" : entry.litellm_provider;
  for (const [mode, suffix] of fields) {
    if (provider !== "openai" && suffix) continue;
    for (const threshold of [0, 200, 272]) {
      const tag = (threshold ? `_above_${threshold}k_tokens` : "") + suffix;
      const input = entry[`input_cost_per_token${tag}`];
      if (input == null) continue;
      const key = `${provider}/${id}${mode}${threshold ? `@${threshold * 1000}` : ""}`;
      rates[key] = [
        input,
        entry[`output_cost_per_token${tag}`],
        entry[`cache_read_input_token_cost${tag}`] ?? input,
        entry[`cache_creation_input_token_cost${tag}`] ?? input,
      ].map(rate);
    }
  }
}
for (const [mode, expected] of [
  ["", 2],
  ["-fast", 4],
  ["-ultrafast", 6],
]) {
  if (rates[`openai/gpt-6.2-sol${mode}`]?.[0] !== expected * 1e6)
    throw new Error("Review GPT-6.2 Sol pricing");
}
const data = {
  version: 1,
  revision,
  notice,
  aliases: {
    "claude-opus-4.6": "claude-opus-4-6",
    "claude-sonnet-4.6": "claude-sonnet-4-6",
    "claude-opus-5.5": "claude-opus-5-5",
    "claude-sonnet-5.5": "claude-sonnet-5-5",
    "claude-haiku-4.5": "claude-haiku-4-5",
  },
  modes: {
    standard: "standard",
    default: "standard",
    fast: "fast",
    ultrafast: "ultrafast",
    "openai/priority": "fast",
    "openai-codex/priority": "fast",
  },
  benchmark: "openai/gpt-6.2-sol",
  promotion: {
    models: ["gpt-6.2-astra", "gpt-6.2-sol"],
    start: Date.parse("2026-11-17T00:00:00-08:00"),
    end: Date.parse("2027-03-01T00:00:00-08:00"),
  },
  rates,
};
const path = new URL(
  "../crates/antiburn-local/src/pricing/rates.json",
  import.meta.url,
);
const text = `${JSON.stringify(data)}\n`;
if (process.argv.includes("--check")) {
  const { readFile } = await import("node:fs/promises");
  if ((await readFile(path, "utf8")) !== text)
    throw new Error("Bundled rates are stale");
} else {
  await writeFile(path, text);
}
