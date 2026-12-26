# pool: run Claude Code on a FreeLLMAPI pool

Scripts that run one bounded job on a [FreeLLMAPI](https://github.com/tashfeenahmed/freellmapi)
pool — a pool of free model accounts behind an OpenAI-style address — instead of a paid
subscription. Nothing here is part of the `caif` crate; `pool/` is excluded in `Cargo.toml`.

- `fla-run <role> <model> <workdir> <prompt-file> [minutes]` — one job, answer on stdout.
  Role `read` / `research` runs in plan mode (no edits; `research` also allows WebFetch);
  role `draft` edits only inside a throwaway workdir, with no shell. A hard timeout ends
  the job in any case. It holds per-provider and total job slots before it starts, and
  with `FLA_NOWAIT=1` exits 75 at once instead of waiting for a slot.
- `poolrun [--name N] [--role R] [--workdir DIR] [--minutes M] [--model ID[,ID...]]
  [--exit-file F] BRIEF_FILE` — one unattended worker: tries the models in order
  (`poolrun.models` by default), skips refusals and empty answers, demotes a model the
  pool just ran dry, and rolls back a failed draft attempt in a clean git workdir.
  Exit 0 ok, 1 every model failed, 2 usage, 3 time limit, 4 pool exhausted.
- `fla-worker <name> [workdir] [model] [--prompt-file FILE]` — an interactive worker in a
  tmux session (`fla-<name>`), plus `send`, `wait`, `tail` and `kill` subcommands.
- `poolrun.models` — `<model id> <provider> <parallel jobs>` per line, preference order.
- `fla-run.test.sh`, `poolrun.test.sh` — offline tests with stand-ins for `curl`, `claude`
  and `fla-run`; no pool, no network, no key: `bash fla-run.test.sh`, `bash poolrun.test.sh`.

Each run fetches the pool key at start by logging in as an admin user; the key lives only
in that process's environment and is never printed or written to disk. Pool providers see
every prompt: never give a pool job secrets or personal data.

Requires `claude`, `curl` and `python3` on PATH; `fla-worker` also `tmux`, `git` and `jq`.

## Settings

Set a variable, or `<variable>_COMMAND` to a command that prints the value, in the
environment or in the shell settings file named by `POOL_SETTINGS`
(default `~/.config/cai/pool.sh`). Write `: "${NAME:=value}"` so the environment wins.
The `_COMMAND` form works for the settings that carry a value from outside:
`FLA_BASE_URL`, `CLAUDE_FLA_EMAIL` and `CLAUDE_FLA_PASSWORD` (read by `value()` in
`fla-run` and `fla-worker`; `poolrun` itself fetches no key). The other variables below are read directly and have no
`_COMMAND` form.

| Variable | Meaning |
|---|---|
| `FLA_BASE_URL` | pool address, e.g. `https://freellmapi.example.com` (required) |
| `CLAUDE_FLA_EMAIL`, `CLAUDE_FLA_PASSWORD` | admin login used to fetch the pool key |
| `POOL_SCRATCH_DIR` | scratch root for throwaway workdirs (default `/tmp/claude-<uid>`) |
| `POOLRUN_MODELS` | models file for `poolrun` (default `poolrun.models` beside the script) |
| `POOLRUN_STATE` | log, health and exit-file dir (default `~/.local/state/poolrun`) |
| `POOLRUN_FLARUN` | `fla-run` program for `poolrun` (default `fla-run` beside the script) |
| `POOLRUN_DEMOTE_SECS` | seconds a dry model stays demoted (default 600) |
| `FLA_MAX_JOBS`, `FLA_MAX_JOBS_CAP`, `FLA_MAX_JOBS_PER_PROVIDER` | job-slot limits of `fla-run` |
| `FLA_NOWAIT`, `FLA_SLOT_POLL`, `FLA_SLOT_JITTER` | slot waiting of `fla-run` (set by `poolrun`) |
| `FLA_RESULT` | result file a `fla-worker` prompt is told to write |
| `NODE_EXTRA_CA_CERTS` | CA bundle for a pool endpoint with a private CA |
