# Local API cost estimates

Local estimates work offline with no setup. Builds and releases embed the
[checked-in rates](../crates/antiburn-local/src/pricing/rates.json). You do
not need a pricing script, API key or configuration file.

Desktop checks [models.dev](https://models.dev/api.json) at startup and
hourly. It keeps the last valid snapshot with a matching rate schema.
An exact dated model ID takes precedence over its undated price. If the
snapshot lists only dated editions with `-YYYYMMDD` suffixes, the newest
edition supplies the undated price.
Estimates use API prices in US dollars. They do not measure subscription
credits, throughput or provider charges.

## How to read an estimate

1. Use the served speed, then the requested speed, then a recognized model
   variant. A Standard response to a Fast request costs the Standard price.
   OpenAI `priority` means Fast. A model name containing `fast` alone does not
   prove a premium.
2. Select a context band using the request's input, cache reads and writes.
   The larger band starts **above** its threshold. Never combine requests
   to reach that threshold.
3. Use the tier price once. If a tier has no price, multiply the base rates
   by 2 for Fast or 6 for Ultrafast. GPT-6.2 Sol and Astra use 3 times the
   Standard rate for Ultrafast from November 17, 2026 through February 28,
   2027 Pacific time. The cutoff is March 1 at 08:00 UTC. Use the request
   time, turn time, session start or first estimate time, in that order.
   The saved pricing key retains the band and promotion decision on refresh.
4. Use recorded usage before estimates. Split each remaining session counter
   among turns missing that counter. Use input characters for input and
   cache counts, and output characters for output counts.
   Use equal shares if all weights are zero. Assign spare tokens in source
   order. If no turn can receive the remainder, use the session model's base
   band. Without counters, total the missing input and output characters
   separately. Round each total up to one token per four characters before
   splitting it among turns. Measured counts stay separate.

## Examples

The [rate cases](../fixtures/pricing/rates.json) use counts per request and
Unix milliseconds. Ten short GPT-6.2 Sol requests with 100,000 input and
100,000 output tokens each cost $12 Standard, $24 Fast or $36 promotional
Ultrafast. After the promotion, Ultrafast costs $72. A single Standard request
with 272,000 input tokens and one output token costs $0.54401. One more input
token changes the price to $1.088019.

The [mixed-model case](../fixtures/pricing/mixed-model.json) leaves 10 input
tokens and 10 cache reads for two turns with 4 and 12 characters. Each split
gives the first turn 3 tokens and the second 7. Only the second lacks output,
so it receives all 20 remaining output tokens. The total is $0.0012924.

`claude-opus-4.6` maps to `claude-opus-4-6`. A free rate stays zero. If a
catalog model costs $2 per million input tokens and omits both cache prices,
1,000 cache reads and 500 default writes cost $0.003. A one-hour Claude
write costs twice the input rate. GPT-4.1 Priority costs $3.50 per million
input tokens and $14 per million output tokens.

If the exact model has no price, the estimate uses a comparison model from
the same family where available. For example, GPT-4 models use GPT-4.1 and
GPT-5 models use GPT-5.4. If the model name is missing or the family is
unknown, the estimate uses GPT-6.2 Sol. Its Standard base rates are $2 input
and $10 output per million tokens. Comparison prices do not change the
recorded model or fill gaps in measured usage.

## Maintainers only: update the bundled rates

Run `node scripts/generate-pricing.mjs` from the repository root only when
updating prices. Review and commit the generated table. The script
reads [LiteLLM at the pinned revision](https://github.com/BerriAI/litellm/blob/6541ec12f6972185216c2d09686346d7b7b797b2/model_prices_and_context_window.json).
The root file uses the MIT license. The generated table includes its notice.
The script stores integer microdollars per million tokens in input, output,
cache read and default write order. LiteLLM input prices of $0.000002,
$0.000004 and $0.000006 per token equal $2, $4 and $6 per million.

Review the [OpenAI rates](https://developers.openai.com/api/docs/pricing),
[OpenAI Fast mode](https://developers.openai.com/api/docs/guides/fast-mode)
and [Claude Fast mode](https://platform.claude.com/docs/en/build-with-claude/fast-mode)
before updating the pin or dates. Run
`cargo nextest run --manifest-path crates/antiburn-local/Cargo.toml --lib pricing`
to check the examples.
