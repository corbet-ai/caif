#!/usr/bin/env bash
# Tests of fla-run's job slots with stand-ins for curl and claude (no pool, no network, no key). Run: bash fla-run.test.sh
# The stand-in claude sleeps $STUB_SLEEP seconds and logs "<model> start|end <epoch.ns>"; the test computes the largest overlap per provider and in total.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
scratch=${POOL_SCRATCH_DIR:-/tmp/claude-$(id -u)}
mkdir -p "$scratch"
t=$(mktemp -d "$scratch/flarun-test.XXXXXX")
trap 'find "$t" -mindepth 1 -delete 2>/dev/null; rmdir "$t" 2>/dev/null' EXIT
mkdir -p "$t/bin" "$t/home" "$t/work"
cat > "$t/bin/curl" <<'S'
#!/usr/bin/env bash
case "$*" in
  *api/auth/login*) cat >/dev/null; echo '{"token":"t"}' ;;
  *api/settings/api-key*) cat >/dev/null 2>&1; echo '{"apiKey":"k"}' ;;
  *v1/models*) cat >/dev/null 2>&1; [ -n "${STUB_LIMIT:-}" ] && printf 'HTTP/1.1 200 OK\r\nX-RateLimit-Limit: %s\r\n\r\n' "$STUB_LIMIT" ;;
esac
S
cat > "$t/bin/claude" <<'S'
#!/usr/bin/env bash
[ -n "${STUB_ARGS:-}" ] && printf '%s\n' "$*" >> "$STUB_ARGS"
[ -n "${STUB_STDIN:-}" ] && cat > "$STUB_STDIN"
echo "$ANTHROPIC_MODEL start $(date +%s.%N)" >> "$STUB_LOG"
sleep "${STUB_SLEEP:-2}"
echo "$ANTHROPIC_MODEL end $(date +%s.%N)" >> "$STUB_LOG"
echo done
S
chmod +x "$t/bin/"*
printf 'brief\n' > "$t/brief"
printf 'ma pa 2\nmb pb 2\nmc pc 2\nmd pd 1\nme pd 1\nmf\n' > "$t/models"
export PATH="$t/bin:$PATH" HOME="$t/home" POOLRUN_MODELS="$t/models" STUB_LOG="$t/log" FLA_SLOT_POLL=1 FLA_SLOT_JITTER=1 STUB_SLEEP=2 FLA_BASE_URL=http://stub POOL_SETTINGS="$t/no-settings" CLAUDE_FLA_EMAIL=stub CLAUDE_FLA_PASSWORD=stub
fail=0; ok() { echo "ok    $1"; }; bad() { echo "FAIL  $1"; tail -n 5 "$t/err" 2>/dev/null | sed 's/^/      stderr: /'; fail=1; }
# run <jobs as model names...>: all at once, wait for all; returns the exit codes' sum in $sumrc
run() { : > "$t/log"; : > "$t/err"; local pids=() m; sumrc=0; for m in "$@"; do "$here/fla-run" read "$m" "$t/work" "$t/brief" 2 >/dev/null 2>>"$t/err" & pids+=($!); done; for p in "${pids[@]}"; do wait "$p" || sumrc=$((sumrc + 1)); done; }
# overlap <model-regex>: the largest number of jobs of the matching models running at once
overlap() { python3 -I - "$t/log" "$1" <<'PY'
import re, sys
ev = []
for line in open(sys.argv[1]):
    m, k, ts = line.split()
    if re.fullmatch(sys.argv[2], m):
        ev.append((float(ts), 1 if k == "start" else -1))
ev.sort(key=lambda e: (e[0], e[1]))
cur = best = 0
for _, d in ev:
    cur += d; best = max(best, cur)
print(best)
PY
}
count() { grep -c " end " "$t/log"; }

# 1. the provider cap: six jobs of one model whose provider carries 2, total cap 10: never more than 2 at once, all finish
FLA_MAX_JOBS=10 run ma ma ma ma ma ma
[ "$sumrc" = 0 ] && [ "$(count)" = 6 ] && [ "$(overlap 'ma')" = 2 ] && ok "provider cap 2: six jobs, at most 2 at once, all finished" || bad "provider cap (rc sum $sumrc, ended $(count), overlap $(overlap 'ma'))"
# 2. two models on one provider share its slots (pd carries 1)
FLA_MAX_JOBS=10 run md me md me
[ "$sumrc" = 0 ] && [ "$(count)" = 4 ] && [ "$(overlap 'md|me')" = 1 ] && ok "two models of one provider share its single slot" || bad "shared provider slot (overlap $(overlap 'md|me'))"
# 3. different providers run side by side; the total cap (FLA_MAX_JOBS=3) holds
FLA_MAX_JOBS=3 run ma ma mb mb mc mc
[ "$sumrc" = 0 ] && [ "$(count)" = 6 ] && [ "$(overlap 'm[abc]')" = 3 ] && ok "total cap 3 over three providers" || bad "total cap (overlap $(overlap 'm[abc]'))"
# 4. no deadlock when the provider and the total cap pull against each other (provider cap 1, total 2)
FLA_MAX_JOBS=2 run md md md ma ma ma
[ "$sumrc" = 0 ] && [ "$(count)" = 6 ] && ok "mixed caps: every job finishes" || bad "mixed caps (ended $(count))"
# 5. a model without a row is its own provider with FLA_MAX_JOBS_PER_PROVIDER slots
FLA_MAX_JOBS=10 FLA_MAX_JOBS_PER_PROVIDER=3 run mf mf mf mf mf
[ "$sumrc" = 0 ] && [ "$(count)" = 5 ] && [ "$(overlap 'mf')" = 3 ] && ok "no row: own provider, default 3 here" || bad "no row (overlap $(overlap 'mf'))"
# 6. the total defaults to the pool's proxy limit divided by 15 (60 -> 4); without the header it is 2; 0 means the cap
STUB_LIMIT=60 FLA_MAX_JOBS_PER_PROVIDER=9 run m1 m2 m3 m4 m5 m6 m7 m8
[ "$sumrc" = 0 ] && [ "$(count)" = 8 ] && [ "$(overlap 'm[1-8]')" = 4 ] && ok "limit 60 -> 4 jobs in total" || bad "limit 60 (overlap $(overlap 'm[1-8]'))"
STUB_LIMIT= FLA_MAX_JOBS_PER_PROVIDER=9 run m1 m2 m3 m4 m5
[ "$sumrc" = 0 ] && [ "$(overlap 'm[1-5]')" = 2 ] && ok "no limit header -> 2 jobs in total" || bad "no header (overlap $(overlap 'm[1-5]'))"
STUB_LIMIT=0 FLA_MAX_JOBS_CAP=5 FLA_MAX_JOBS_PER_PROVIDER=9 run m1 m2 m3 m4 m5 m6 m7
[ "$sumrc" = 0 ] && [ "$(overlap 'm[1-7]')" = 5 ] && ok "limit 0 (off) -> FLA_MAX_JOBS_CAP" || bad "limit 0 (overlap $(overlap 'm[1-7]'))"
# 7. FLA_NOWAIT=1: no free provider slot is exit 75 at once (not a wait); a free one runs normally
STUB_SLEEP=3 "$here/fla-run" read md "$t/work" "$t/brief" 2 >/dev/null 2>&1 & hp=$!
python3 -c 'import time; time.sleep(1)'
FLA_NOWAIT=1 "$here/fla-run" read me "$t/work" "$t/brief" 2 >/dev/null 2>&1; rc75=$?   # me shares pd (1 slot) with md
wait "$hp"
FLA_NOWAIT=1 "$here/fla-run" read ma "$t/work" "$t/brief" 2 >/dev/null 2>&1; rcfree=$?
[ "$rc75" = 75 ] && [ "$rcfree" = 0 ] && ok "FLA_NOWAIT: busy provider exits 75, free provider runs" || bad "FLA_NOWAIT (busy rc=$rc75, free rc=$rcfree)"
# 8. draft: no Edit/Write in --allowedTools, mode acceptEdits; a relative prompt file is found after cd
dwarf=$(mktemp -d "$scratch/flarun-draft.XXXXXX")
printf 'do it\n' > "$t/relbrief.md"
: > "$t/args"; : > "$t/err"; : > "$t/stdin"
( cd "$t" && STUB_SLEEP=0 STUB_ARGS="$t/args" STUB_STDIN="$t/stdin" "$here/fla-run" draft ma "$dwarf" relbrief.md 1 >/dev/null 2>>"$t/err" ); rcd=$?
[ "$rcd" = 0 ] && [ "$(cat "$t/stdin")" = "do it" ] && [ ! -s "$t/err" ] && grep -q -- '--permission-mode acceptEdits' "$t/args" && ! grep -qE -- '--allowedTools [^ ]*\b(Edit|Write)\b|--allowedTools (.* )?(Edit|Write)( |$)' "$t/args" && ok "draft: acceptEdits, no Edit/Write in allowedTools, relative prompt found" || bad "draft tools/mode or relative prompt (rc=$rcd args=$(cat "$t/args" 2>/dev/null))"
find "$dwarf" -mindepth 1 -delete; rmdir "$dwarf"
# 9. minutes: only whole numbers from 1, else exit 2
"$here/fla-run" read ma "$t/work" "$t/brief" 0 >/dev/null 2>&1; [ $? = 2 ] && ok "minutes 0: exit 2" || bad "minutes 0"
"$here/fla-run" read ma "$t/work" "$t/brief" abc >/dev/null 2>&1; [ $? = 2 ] && ok "minutes abc: exit 2" || bad "minutes abc"
"$here/fla-run" read ma "$t/work" "$t/brief" 1x >/dev/null 2>&1; [ $? = 2 ] && ok "minutes 1x: exit 2" || bad "minutes 1x"
"$here/fla-run" read ma "$t/work" "$t/brief" -1 >/dev/null 2>&1; [ $? = 2 ] && ok "minutes -1: exit 2" || bad "minutes -1"
"$here/fla-run" read ma "$t/work" "$t/brief" 08 >/dev/null 2>&1; [ $? = 2 ] && ok "minutes 08: exit 2" || bad "minutes 08"
# 10. slot wait ends after minutes: exit 75 with one line on stderr. A fake date advances 20s per call, so 1 minute passes in a few loop turns.
mkdir -p "$t/datebin"
cat > "$t/datebin/date" <<'S'
#!/usr/bin/env bash
if [ "${1:-}" = "+%s" ]; then
  c=$(cat "$FAKE_DATE_COUNT" 2>/dev/null || echo 0); c=$((c + 1)); echo "$c" > "$FAKE_DATE_COUNT"
  echo $(( $(cat "$FAKE_DATE_BASE") + c * 20 ))
else
  exec /usr/bin/date "$@"
fi
S
chmod +x "$t/datebin/date"
printf '%s' "$(/usr/bin/date +%s)" > "$t/datebase"; : > "$t/datecount"
STUB_SLEEP=10 "$here/fla-run" read md "$t/work" "$t/brief" 1 >/dev/null 2>&1 & hp=$!
python3 -c 'import time; time.sleep(1)'
PATH="$t/datebin:$PATH" FAKE_DATE_COUNT="$t/datecount" FAKE_DATE_BASE="$t/datebase" FLA_SLOT_POLL=1 FLA_SLOT_JITTER=1 timeout 15 "$here/fla-run" read me "$t/work" "$t/brief" 1 >"$t/ovout" 2>"$t/overr"; rcov=$?
wait "$hp" 2>/dev/null
[ "$rcov" = 75 ] && [ "$(wc -l < "$t/overr")" = 1 ] && grep -q 'no free slot' "$t/overr" && ok "slot wait: exit 75 with one stderr line after minutes" || bad "slot wait deadline (rc=$rcov err=$(cat "$t/overr" 2>/dev/null))"
[ "$fail" = 0 ] && echo "fla-run.test: all passed" || { echo "fla-run.test: FAILED"; exit 1; }
