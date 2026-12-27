#!/usr/bin/env bash
# Tests of poolrun with a stand-in for fla-run (no pool, no network, no key). Run: bash poolrun.test.sh
# The stand-in reads $STUB/<model>.out (the answer), <model>.rc (exit status, default 0), <model>.sleep (seconds), <model>.touch (a file it writes in
# the workdir) and counts its calls in $STUB/calls.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
scratch=${POOL_SCRATCH_DIR:-/tmp/claude-$(id -u)}
mkdir -p "$scratch"
t=$(mktemp -d "$scratch/poolrun-test.XXXXXX")
trap 'find "$t" -mindepth 1 -delete 2>/dev/null; rmdir "$t" 2>/dev/null' EXIT
STUB=$t/stub; mkdir -p "$STUB"
cat > "$t/fla-run" <<'STUBEOF'
#!/usr/bin/env bash
role=$1; model=$2; dir=$3
echo "$model" >> "$STUB/calls"
# <model>.busy holds N: the stand-in answers like fla-run with FLA_NOWAIT and no free provider slot (exit 75) for the next N calls
if [ -f "$STUB/$model.busy" ] && [ "$(cat "$STUB/$model.busy")" -gt 0 ]; then echo $(( $(cat "$STUB/$model.busy") - 1 )) > "$STUB/$model.busy"; [ "${FLA_NOWAIT:-}" = 1 ] && exit 75; fi
# like the real fla-run: it changes into the workdir, then reads the brief
cd "$dir" || exit 1
[ -s "$4" ] || { echo "cat: $4: No such file or directory" >&2; exit 1; }
[ -f "$STUB/$model.sleep" ] && sleep "$(cat "$STUB/$model.sleep")"
[ -f "$STUB/$model.touch" ] && echo edit > "$dir/$(cat "$STUB/$model.touch")"
[ -f "$STUB/$model.out" ] && cat "$STUB/$model.out"
exit "$(cat "$STUB/$model.rc" 2>/dev/null || echo 0)"
STUBEOF
chmod +x "$t/fla-run"
export STUB POOLRUN_FLARUN=$t/fla-run POOLRUN_STATE=$t/state POOL_SETTINGS="$t/no-settings"
export POOLRUN_DEMOTE_SECS=0   # the ordering by health is tested on its own below; the older tests keep the list order
printf 'brief text\n' > "$t/brief"
fail=0
ok() { echo "ok    $1"; }
bad() { echo "FAIL  $1"; fail=1; }
run() { # <name> <args...>: stdout to $t/stdout, stderr to $t/stderr, rc to $rc
  local n=$1; shift; : > "$STUB/calls"; "$here/poolrun" --name "$n" "$@" "$t/brief" >"$t/stdout" 2>"$t/stderr"; rc=$?
}
exitjson() { python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d[sys.argv[2]])' "$t/state/$1.exit" "$2"; }

# 1. first model refused (the pool's text as the answer), second answers
printf 'API Error: 429 all models exhausted: 1 route checked\n' > "$STUB/m1.out"; printf 'the report\n' > "$STUB/m2.out"
run t1 --model m1,m2
[ "$rc" = 0 ] && [ "$(cat "$t/stdout")" = "the report" ] && [ "$(tr '\n' , <"$STUB/calls")" = "m1,m2," ] && ok "refused model is skipped, the next answers" || bad "fallback (rc=$rc)"
[ "$(exitjson t1 model)" = m2 ] && [ "$(exitjson t1 exit)" = 0 ] && [ "$(exitjson t1 tried)" = m1,m2 ] && ok "exit file names the model and the tried list" || bad "exit file"
grep -q 'model=m2 cost_usd=0.0000 .* exit=ok' "$t/stderr" && ok "cost line on stderr" || bad "cost line"

# 2. a long report that merely mentions rate limiting is an answer, not a refusal
{ echo "# Docs check"; for i in $(seq 1 60); do echo "Line $i: the client handles a rate limit and an API Error by retrying after a cooldown."; done; } > "$STUB/m3.out"
run t2 --model m3,m2
[ "$rc" = 0 ] && [ "$(tr '\n' , <"$STUB/calls")" = "m3," ] && grep -q '^# Docs check' "$t/stdout" && ok "long report that mentions rate limit is kept" || bad "long report dropped (rc=$rc)"

# 3. every model is refused as exhausted: exit 4 (pool exhausted), no stdout, exit file says so
printf 'API Error: 429 all models exhausted\n' > "$STUB/m4.out"
run t3 --model m1,m4
[ "$rc" = 4 ] && [ ! -s "$t/stdout" ] && [ "$(exitjson t3 exit)" = 4 ] && grep -q 'exit=error' "$t/stderr" && ok "all exhausted: exit 4, nothing on stdout" || bad "all exhausted (rc=$rc)"
# 3b. every model fails for another reason (unknown model): exit 1, not 4; a mix of exhausted and other failures is 1 too
printf 'API Error: 404 model_not_found\n' > "$STUB/u1.out"; printf 'API Error: 404 model_not_found\n' > "$STUB/u2.out"
run t3b --model u1,u2
[ "$rc" = 1 ] && [ "$(exitjson t3b exit)" = 1 ] && ok "all fail, not exhausted: exit 1" || bad "all fail (rc=$rc)"
run t3c --model m4,u1
[ "$rc" = 1 ] && ok "mixed exhausted and other failure: exit 1" || bad "mixed (rc=$rc)"
# 3d. the soonest reset the pool names ends up in the exit file as seconds (smallest of the attempts)
printf 'API Error: Request rejected (429) · All models exhausted: 3 routes checked. Soonest reset ~23h.\n' > "$STUB/x1.out"; printf 'All models rate-limited after 1 attempt. Soonest cooldown reset ~87s.\n' > "$STUB/x2.out"
run t3d --model x1,x2
[ "$rc" = 4 ] && [ "$(exitjson t3d retry_after)" = 87 ] && ok "retry_after is the smallest named reset in seconds" || bad "retry_after ($(exitjson t3d retry_after))"
run t3e --model x1
[ "$rc" = 4 ] && [ "$(exitjson t3e retry_after)" = 82800 ] && ok "retry_after: hours become seconds" || bad "retry_after hours ($(exitjson t3e retry_after))"
run t3f --model m4
[ "$rc" = 4 ] && [ "$(exitjson t3f retry_after)" = 0 ] && ok "retry_after is 0 when the pool names no reset" || bad "retry_after none"

# 4. a model that returns nothing is skipped; a non-zero exit is skipped
: > "$STUB/e1.out"; printf '1\n' > "$STUB/e2.rc"; printf 'late answer\n' > "$STUB/e3.out"
run t4 --model e1,e2,e3
[ "$rc" = 0 ] && [ "$(cat "$t/stdout")" = "late answer" ] && ok "empty answer and non-zero exit are skipped" || bad "empty/non-zero (rc=$rc)"

# 5. time limit: the stand-in sleeps past 1 minute; the outer timeout ends it (exit 3)
printf '90\n' > "$STUB/slow.sleep"; printf 'never\n' > "$STUB/slow.out"
start=$(date +%s); run t5 --minutes 1 --model slow,m2; dur=$(( $(date +%s) - start ))
[ "$rc" = 3 ] && [ "$(exitjson t5 exit)" = 3 ] && [ "$dur" -lt 100 ] && ok "time limit: exit 3 after ${dur}s, no later model started" || bad "time limit (rc=$rc, ${dur}s)"
grep -q '^m2$' "$STUB/calls" && bad "a model started after the limit"

# 6. usage errors
"$here/poolrun" --role bogus "$t/brief" >/dev/null 2>&1; [ $? = 2 ] && ok "bad role: exit 2" || bad "bad role"
"$here/poolrun" --minutes 0 "$t/brief" >/dev/null 2>&1; [ $? = 2 ] && ok "bad minutes: exit 2" || bad "bad minutes"
"$here/poolrun" "$t/nothing" >/dev/null 2>&1; [ $? = 2 ] && ok "missing brief: exit 2" || bad "missing brief"
"$here/poolrun" --name 'a b' "$t/brief" >/dev/null 2>&1; [ $? = 2 ] && ok "bad name: exit 2" || bad "bad name"

# 7. default model list is the ranked file (comments and blanks ignored)
printf '# c\n\nx1 note\nx2\n' > "$t/models"; printf 'ok\n' > "$STUB/x1.out"
: > "$STUB/calls"; POOLRUN_MODELS=$t/models "$here/poolrun" --name t7 "$t/brief" >/dev/null 2>&1; rc=$?
[ "$rc" = 0 ] && [ "$(tr '\n' , <"$STUB/calls")" = "x1," ] && ok "default list read from poolrun.models" || bad "model file"

# 8. draft role in a clean git workdir: a failed attempt's edit is rolled back before the next model
wd=$t/wd; mkdir "$wd"; git -C "$wd" init -q; git -C "$wd" -c user.name=t -c user.email=t@t commit -q --allow-empty -m init; echo base > "$wd/f"; git -C "$wd" add f; git -C "$wd" -c user.name=t -c user.email=t@t commit -q -m base
printf 'half.txt\n' > "$STUB/d1.touch"; printf 'API Error: 429 all models exhausted\n' > "$STUB/d1.out"; printf 'done\n' > "$STUB/d2.out"
run t8 --role draft --workdir "$wd" --model d1,d2
[ "$rc" = 0 ] && [ ! -e "$wd/half.txt" ] && ok "draft: the failed attempt's file is gone before the next model" || bad "draft rollback (rc=$rc)"
# 8a. workdir under scratch but repository top outside scratch: no rollback, the changed file in the repo survives
repo=$(mktemp -d /tmp/poolrun-outside.XXXXXX); git -C "$repo" init -q; echo base > "$repo/f"; git -C "$repo" add f; git -C "$repo" -c user.name=t -c user.email=t@t commit -q -m base
wt=$(mktemp -d "$scratch/poolrun-wt.XXXXXX"); rmdir "$wt"; git -C "$repo" worktree add -q "$wt" HEAD
printf 'edit.txt\n' > "$STUB/d1.touch"; printf 'API Error: 429 all models exhausted\n' > "$STUB/d1.out"; printf 'done\n' > "$STUB/d2.out"
run t8a --role draft --workdir "$wt" --model d1,d2
[ "$rc" = 0 ] && [ "$(cat "$wt/f")" = base ] && [ -e "$wt/edit.txt" ] && [ "$(cat "$repo/f")" = base ] && ok "workdir under scratch, repo top outside: no rollback, outside repo untouched" || bad "rollback guard top-outside (rc=$rc f=$(cat "$wt/f" 2>/dev/null) edit=$(test -e "$wt/edit.txt" && echo yes))"
for d in "$wt" "$repo"; do find "$d" -mindepth 1 -delete; rmdir "$d"; done
# 8b. dirty at the start: no rollback, the chain stops
echo more >> "$wd/f"; printf 'half.txt\n' > "$STUB/d1.touch"
run t8b --role draft --workdir "$wd" --model d1,d2
[ "$rc" = 1 ] && [ -e "$wd/half.txt" ] && ! grep -q '^d2$' "$STUB/calls" && ok "draft: dirty start, no reset, no second model" || bad "draft dirty start (rc=$rc)"

# 9. a relative brief path and a relative workdir work although fla-run changes directory first
mkdir -p "$t/rel/w"; printf 'rel brief\n' > "$t/rel/b.md"; printf 'relative ok\n' > "$STUB/r1.out"; : > "$STUB/calls"
( cd "$t/rel" && "$here/poolrun" --name t9 --role read --workdir w --model r1 b.md >"$t/stdout" 2>"$t/stderr" ); rc=$?
[ "$rc" = 0 ] && [ "$(cat "$t/stdout")" = "relative ok" ] && ok "relative brief and workdir paths" || bad "relative paths (rc=$rc)"

# 10. a model refused as exhausted a moment ago goes to the end of the list; an old refusal and an ok line do not
: > "$t/state/health"; printf '%s h1 exhausted\n' "$(date +%s)" >> "$t/state/health"; printf '%s h2 exhausted\n' "$(( $(date +%s) - 3000 ))" >> "$t/state/health"
printf 'one\n' > "$STUB/h1.out"; printf 'two\n' > "$STUB/h2.out"; printf 'three\n' > "$STUB/h3.out"
POOLRUN_DEMOTE_SECS=600 run t10 --model h1,h2,h3
[ "$rc" = 0 ] && [ "$(tr '\n' , <"$STUB/calls")" = "h2," ] && ok "recently exhausted model is demoted, an old refusal is not" || bad "demotion (calls: $(tr '\n' , <"$STUB/calls"))"
# 10b. all of them recently exhausted: still tried (in list order), never dropped
: > "$t/state/health"; printf '%s h1 exhausted\n%s h2 exhausted\n' "$(date +%s)" "$(date +%s)" >> "$t/state/health"
POOLRUN_DEMOTE_SECS=600 run t10b --model h1,h2
[ "$rc" = 0 ] && [ "$(tr '\n' , <"$STUB/calls")" = "h1," ] && ok "all demoted: list order kept, none dropped" || bad "all demoted (calls: $(tr '\n' , <"$STUB/calls"))"
# 10c. a later ok line of the same model lifts the demotion
printf '%s h1 ok\n' "$(date +%s)" >> "$t/state/health"
POOLRUN_DEMOTE_SECS=600 run t10c --model h1,h2
[ "$rc" = 0 ] && [ "$(tr '\n' , <"$STUB/calls")" = "h1," ] && ok "an ok after the refusal lifts the demotion" || bad "ok lifts"
# 10d. runs write their outcome to the health file
: > "$t/state/health"
run t10d --model h1
[ "$rc" = 0 ] && grep -q ' h1 ok$' "$t/state/health" && ok "health file records the outcome" || bad "health file"

# 11. a model whose provider has no free slot (exit 75 with FLA_NOWAIT) is skipped at once; the next model answers; the busy one is not a verdict
printf '5\n' > "$STUB/b1.busy"; printf 'from b2\n' > "$STUB/b2.out"; printf 'from b1\n' > "$STUB/b1.out"
run t11 --model b1,b2
[ "$rc" = 0 ] && [ "$(cat "$t/stdout")" = "from b2" ] && [ "$(tr '\n' , <"$STUB/calls")" = "b1,b2," ] && [ "$(exitjson t11 tried)" = b2 ] && ok "busy provider: skipped without a verdict, next model answers" || bad "busy skip (rc=$rc calls=$(tr '\n' , <"$STUB/calls"))"
# 11b. every provider busy in the first pass: a later pass takes the first model that frees up (the stand-in is busy for 2 calls)
printf '1\n' > "$STUB/c1.busy"; printf '1\n' > "$STUB/c2.busy"; printf 'from c1\n' > "$STUB/c1.out"; printf 'from c2\n' > "$STUB/c2.out"
run t11b --model c1,c2
[ "$rc" = 0 ] && [ "$(cat "$t/stdout")" = "from c1" ] && [ "$(tr '\n' , <"$STUB/calls")" = "c1,c2,c1," ] && ok "all busy: second pass starts the first model again" || bad "all busy (rc=$rc calls=$(tr '\n' , <"$STUB/calls"))"
# 11c. an exhausted model is not asked again in a later pass; busy elsewhere does not turn exit 4 into anything else until the others are done
printf '1\n' > "$STUB/d9.busy"; printf 'API Error: 429 all models exhausted\n' > "$STUB/d8.out"; printf 'API Error: 429 all models exhausted\n' > "$STUB/d9.out"
run t11c --model d8,d9
[ "$rc" = 4 ] && [ "$(tr '\n' , <"$STUB/calls")" = "d8,d9,d9," ] && ok "exhausted model asked once; busy one retried; then exit 4" || bad "exhausted + busy (rc=$rc calls=$(tr '\n' , <"$STUB/calls"))"

# 12. refused() matches 429 / usage limit / too many requests; whitespace-only output is treated as empty
printf '429 Too Many Requests\n' > "$STUB/r429.out"
printf 'Usage limit reached\n' > "$STUB/rul.out"
printf '   \n\t\n' > "$STUB/rws.out"
printf 'real report\n' > "$STUB/rok.out"
run t12a --model r429,rul,rws,rok
[ "$rc" = 0 ] && [ "$(cat "$t/stdout")" = "real report" ] && [ "$(tr '\n' , <"$STUB/calls")" = "r429,rul,rws,rok," ] && ok "429, usage limit, and whitespace-only output are skipped" || bad "refusal/whitespace skip (rc=$rc calls=$(tr '\n' , <"$STUB/calls") out=$(cat "$t/stdout"))"
run t12b --model r429,rul
[ "$rc" = 4 ] && [ ! -s "$t/stdout" ] && ok "429 and usage limit count as exhausted (exit 4)" || bad "429/usage limit exhausted (rc=$rc)"

# 13. sub-minute remainder with --minutes 1 still tries the next model
printf 'API Error: 429 all models exhausted\n' > "$STUB/ff1.out"; printf '1\n' > "$STUB/ff1.sleep"
printf 'second worked\n' > "$STUB/ff2.out"
run t13 --minutes 1 --model ff1,ff2
[ "$rc" = 0 ] && [ "$(cat "$t/stdout")" = "second worked" ] && [ "$(tr '\n' , <"$STUB/calls")" = "ff1,ff2," ] && ok "sub-minute remainder still tries the next model" || bad "sub-minute remainder (rc=$rc calls=$(tr '\n' , <"$STUB/calls"))"

[ "$fail" = 0 ] && echo "poolrun.test: all passed" || { echo "poolrun.test: FAILED"; exit 1; }
