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

The `pool/` folder holds the worker scripts that run bounded jobs on a FreeLLMAPI pool (`fla-run`, `poolrun`, `fla-worker`); see `pool/README.md`.

## Command

`caif farm [--kind TAG] [--json]` lists allowances from `farm.toml`, optionally
filtered to one lowercase kind tag (for example `embedding`). Without `--json`
it prints a plain-text table; with `--json` it prints pretty JSON. The global
`--farm <PATH>` option selects a different catalog file (default `farm.toml`
beside the working directory).

`caif farm --check-fresh [--max-age-days N] [--json]` reports catalog entries in
four buckets: `expired` (`expires` before today), `expiring` (`expires` on or
within 90 days after today), `stale` (`read_on` more than `max-age-days` before
today, default 90), and `off-list` (JSON: `off_list`; `source_url` host is not one
of the tracked source-list hosts). Each flagged line shows `vendor — what — <reason>`. The
command exits `0` when nothing is flagged and `1` when any entry is flagged, so
CI and scripts can consume it. With `--json` it prints the four buckets as JSON
arrays of full allowance rows. `--kind` cannot be combined with `--check-fresh`.

The reference day defaults to the system UTC date. Set `CAIF_TODAY=YYYY-MM-DD`
to override it (an invalid value is an error). The check is offline: it reads
only the catalog and never contacts the network.

## Colab GPU rounds (`caif colab`)

`caif colab run --go TEXT --gpu KIND --max-minutes N [--out DIR]
[--with SRC:DEST]... JOBFOLDER` requests one Colab GPU through Google's
own `colab` tool, runs one job folder there, fetches its output, and
always releases the GPU. Nothing is booked without a person's explicit
go for this very run: the go is written to a journal before anything is
requested and is never accepted twice. `--max-minutes` is required and
is a hard limit, and no GPU is requested when the unit balance is zero
or cannot be read. `caif colab usage`, `sessions`, `stop NAME`, `login`,
and `logout` look at the balance and sessions or stop one; nothing here
buys units. See `colab/README.md` for use, the exit codes, and the jobs
in `colab/jobs/`.

## Checks and releases

The checks in `.ci/ccid.toml` (`fmt`, `clippy`, `test`) run in CI on pushes to
`main` and pull requests. A release is dispatched on `main` and publishes the
static musl `caif` binary declared in `.ci/release.toml`.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception. See `LICENSE` and
`LICENSES/`.
