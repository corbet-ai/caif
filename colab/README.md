# Colab rounds from the command line (`caif colab`)

> **Nothing is booked without a person's explicit go for this very run.**
> That holds for a test and for an included quota too. `caif colab run` refuses without `--go "<their words, date>"`,
> writes every go to a journal file before anything is requested, and never
> accepts the same go text a second time. Looking at the balance or the
> sessions, and stopping a session, are always allowed.

One command requests a Colab GPU, copies a job in, runs it, fetches the
output, and releases the GPU. It uses Google's own `colab` tool
(<https://github.com/googlecolab/google-colab-cli>), found on `PATH` or
named by the `CAIF_COLAB` environment variable. Nothing here buys compute
units, and there is no command for it.

Status: tested against a fake tool only. No real runtime has been requested
with this program yet.

## Sign in once

    caif colab login

This forwards to the tool's `usage` command with the terminal attached
(the tool has no separate login command): it prints a Google address,
you open it, approve, and paste the code back. It then prints the
compute-unit balance. `caif colab logout` removes the sign-in token.

## Use

    caif colab run --go "<their words, date>" --max-minutes 10 jobs/hello-gpu
    caif colab run --go "<their words, date>" --gpu L4 --max-minutes 30 jobs/batch-inference
    caif colab usage | sessions | stop NAME

A job is a folder with `job.py`. Its files (and subfolders) are copied to
the runtime, `job.py` runs there, and whatever it writes to `$CAI_OUT`
comes back to `<result>/out/`, next to `job.log` and `round.json`. Without
`--out`, results go to `results/<job>-<time>-<id>/` in the working
directory. Treat results as untrusted files: only plain files and folders
are unpacked, paths may not leave the output folder, and links in the
results are refused. Only put invented or public data into a job:
everything in the folder is sent to Google.

Options of `run`:

- `--go TEXT` (required): the person's own words for this very run. Empty
  is refused, exit 2, and nothing is asked of the tool. One go is one run:
  the trimmed text is looked up in the journal and never accepted twice.
- `--gpu KIND` (default `T4`): one of `T4`, `L4`, `A100`, `G4`, `H100`
  (case-insensitive). The tool may still give a different GPU than asked for.
- `--max-minutes N` (required, no default, at most 720): a hard limit for
  the whole round. Releasing the GPU comes on top of it.
- `--max-units U`: shorten the limit so the usage rate shown after the
  request cannot use more than U units.
- `--out DIR`: result folder; its existing `out/` is sent along and placed
  in `$CAI_OUT` before the job starts, so a job can continue where it stopped.
- `--with SRC:DEST`: copy one file into the job folder (`DEST` optional,
  defaults to the file name; it may name a subfolder but may not leave
  the job folder).

A job can hand over lines while it runs, so a cut session keeps them:

    CAI-KEEP <file> <line>    append <line> to out/<file> here
    CAI-WRITE <file> <text>   replace out/<file> with <text>

Exit codes: 0 done, 1 job or allocation failed, 2 wrong arguments or a
refused go, 3 release NOT verified (the GPU may still be running — the
message says so in capitals), 4 refused before requesting (not signed in,
no units, sessions or balance unreadable, journal unwritable), 124 time
limit, 128+n interrupted by signal n.

## The journal

Before anything is requested, one line is appended to the journal with
the time (UTC), the GPU, the limit, the job folder, and the go text. If
the journal cannot be written, nothing is requested. The journal is
`$CAIF_COLAB_JOURNAL` when set, else
`$XDG_STATE_HOME/caif/colab/bookings.log`, else
`$HOME/.local/state/caif/colab/bookings.log`, else `./bookings.log`.
A run that is refused later (for example zero balance) has still spent
its go: use new words for the next try.

## What protects the quota

- Nothing here buys anything.
- No GPU is requested when the unit balance is zero or cannot be read,
  or when the session list cannot be read.
- `--max-minutes` is a hard limit for the round; releasing comes on top.
- The GPU is released after success, job errors, the time limit, Ctrl-C,
  SIGTERM, and SIGHUP. If the release cannot be confirmed, the exit code
  is 3 and the timer stays armed.
- A systemd user timer (`systemd-run --user`, 10 minutes after the limit)
  runs `caif colab stop <session>` if this program itself was killed. It
  does not help if this machine is off; then Colab's own idle and lifetime
  limits end the runtime. Check with `caif colab sessions`.
- Ctrl-C while the GPU is being requested takes effect after the request
  returns, so no runtime is left unknown. An unnamed runtime left behind
  by a failed request is released too; other sessions are left alone.

`caif colab usage` prints the balance and changes nothing else: it does
not touch the journal.

## Jobs in this folder

- `hello-gpu` prints the GPU's name and memory and does one short calculation.
- `batch-inference` runs one open model over a file of tasks with vLLM,
  offline. One task per line in `tasks.jsonl`:

      {"id": "a1", "system": "optional", "prompt": "...", "max_tokens": 200}

  Run it with the tasks and a model config handed in, and give the same
  command with the same `--out` again to do only the missing tasks:

      caif colab run --go "<their words, date>" --gpu L4 --max-minutes 60 \
          --out results/my-batch \
          --with tasks.jsonl:tasks.jsonl \
          --with jobs/batch-inference/models/qwen3.8-27b.json:model.json \
          jobs/batch-inference

  `out/answers.jsonl` holds one answer per line as it comes, and
  `out/summary.json` the measurement (model, GPU, setup/load/run seconds,
  tokens, failed tasks); this program adds the held time, the usage rate,
  an estimate of the units used, and the balance difference (Colab may
  book usage late). Every start pays for installing the engine and
  downloading the model again, so large files are cheaper than many small
  ones. The vLLM path has not yet run on a real GPU.

  | File | Model (Apache-2.0, no login) | Download | Meant for |
  |---|---|---|---|
  | `gemma-4-12b.json` | google/gemma-4-12B-it-qat-w4a16-ct, INT4 | 10.3 GB | T4 |
  | `qwen3.8-27b.json` | RedHatAI/Qwen3.8-27B-INT4 | 19.5 GB | L4 (tight), A100 |

  Without `--with`, it runs the tasks in `sample-tasks.jsonl` with the
  model that fits the GPU.

## What it costs, and Colab's limits

Google publishes no hourly rates, and units are spent while a runtime is
held, measured in fractions of an hour. Third-party measurements put a T4
at about 1.1 to 1.3 units per hour and an L4 at about 1.5 to 1.9; treat
those as rough only. From Google's Colab FAQ and terms: runtimes time out
when idle (no number published), notebooks run at most 12 hours in
general, and file hosting, media serving, proxies, and working around
access limits with multiple accounts are disallowed, as is sharing
access to your account.

## Tests

    cargo test

The tests use a small fake `colab` program in a temporary directory (plus
fake `systemd-run` and `systemctl`): no network, no sign-in, no GPU.

## Environment

| Variable | Meaning |
|---|---|
| `CAIF_COLAB` | path to the `colab` tool (default: `colab` on `PATH`) |
| `CAIF_COLAB_JOURNAL` | path of the journal file (see above) |
| `CAI_RETRY_SECONDS` | pause between release attempts (default 10; used by the tests) |
