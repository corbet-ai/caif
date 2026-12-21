# Farm (`farm.toml`)
Machine-readable catalog of free AI model allowances collected from public sources.
Each `[[allowance]]` block records one provider offer with published limits, claim method, renewal cadence, expiry, prompt-training policy, supported kinds, `source_url`, and `read_on`.
Allowed enums: `claim` (`api key signup` | `oauth` | `promotion code` | `none`), `renewal` (`daily` | `monthly` | `one-off` | `unknown`), `trains_on_prompts` (`yes` | `no` | `unknown`).
Write only what a published source states; use `"unknown"` when a source is silent, leave `expires` empty when no date is published, and never add an entry without `source_url`.
To add an entry: verify the offer at a public source, append one `[[allowance]]` block to `farm.toml` with a unique `(vendor, what)` pair, and set `read_on` to `YYYY-MM-DD`.
Use lowercase capability tags in `kinds` (for example: `text`, `code`, `image`, `speech`, `audio`, `embedding`, `video`, `decision`).
Keep entries current by updating `limits`, `expires`, and `read_on` when a provider changes or retires a free tier.
Validate all edits offline with `cargo test` from the repository root.
Sources tracked: `mnfst/awesome-free-llm-apis`, `ClawLabsAI/free-ai-models`, and `tashfeenahmed/freellmapi`.

## Command

`caif farm [--kind TAG] [--json]` lists allowances from `farm.toml`, optionally
filtered to one lowercase kind tag (for example `embedding`). Without `--json`
it prints a plain-text table; with `--json` it prints pretty JSON. The global
`--farm <PATH>` option selects a different catalog file (default `farm.toml`
beside the working directory).

## Checks and releases

The checks in `.ci/ccid.toml` (`fmt`, `clippy`, `test`) run in CI on every
push. A release publishes the static musl `caif` binary declared in
`.ci/release.toml`; the release tag is cut by the lead after landing.
