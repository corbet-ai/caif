#!/usr/bin/env bash
# Tests of fla-worker with stand-ins for curl and claude in an isolated tmux server (no pool, no network, no key).
# Run: bash fla-worker.test.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
real_jq=$(command -v jq) || { echo "jq is needed"; exit 1; }
t=$(mktemp -d "${TMPDIR:-/tmp}/flaworker-test.XXXXXX")
mkdir -p "$t/tmux" "$t/bin" "$t/home" "$t/w1" "$t/d1" "$t/d2" "$t/jqbin"
cleanup() {
  for d in "$t/tmux" "$t/tmux2" "$t/tmux3"; do
    [ -d "$d" ] && TMUX_TMPDIR="$d" tmux kill-server 2>/dev/null || true
  done
  rm -rf "$t" 2>/dev/null || true
}
trap cleanup EXIT

cat > "$t/bin/curl" <<'S'
#!/usr/bin/env bash
case "$*" in
  *api/ping*) echo ok ;;
  *api/auth/login*) cat >/dev/null; echo '{"token":"t"}' ;;
  *api/settings/api-key*) cat >/dev/null 2>&1; echo '{"apiKey":"k"}' ;;
esac
S
env_out="$t/api_key.out"
cat > "$t/bin/claude" <<S
#!/usr/bin/env bash
printf '%s' "\${ANTHROPIC_API_KEY:-<unset>}" > "$env_out"
sleep 30
S
chmod +x "$t/bin/curl" "$t/bin/claude"

printf 'prompt text\n' > "$t/prompt"

export TMUX_TMPDIR="$t/tmux"
export XDG_RUNTIME_DIR="$t"
export PATH="$t/bin:$PATH"
export HOME="$t/home"
export POOL_SETTINGS="$t/no-settings"
export FLA_BASE_URL="http://127.0.0.1:1"
export CLAUDE_FLA_EMAIL="stub"
export CLAUDE_FLA_PASSWORD="stub"

fail=0
ok() { echo "ok    $1"; }
bad() { echo "FAIL  $1"; fail=1; }

# 1. ANTHROPIC_API_KEY must not reach the claude process inside tmux,
# even when set in both the caller and the tmux server environment.
tmux kill-server 2>/dev/null || true
ANTHROPIC_API_KEY="leaked-paid-key" tmux new-session -d -s keeper 'sleep 60'
rm -f "$env_out"
ANTHROPIC_API_KEY="leaked-paid-key" \
  "$here/fla-worker" w1 "$t/w1" auto >"$t/t1.out" 2>"$t/t1.err"
rc1=$?
for _ in $(seq 1 50); do [ -f "$env_out" ] && break; sleep 0.1; done
got_key=$(cat "$env_out" 2>/dev/null || echo "<missing>")
if [ "$rc1" = 0 ] && [ "$got_key" = "<unset>" ]; then
  ok "ANTHROPIC_API_KEY is unset inside tmux worker"
else
  bad "ANTHROPIC_API_KEY leaked (rc=$rc1, got=$got_key, err=$(cat "$t/t1.err"))"
fi
tmux kill-server 2>/dev/null || true

# 2. tmux target matching must be exact: fla-a must not match fla-ab.
mkdir -p "$t/tmux2"
export TMUX_TMPDIR="$t/tmux2"
tmux new-session -d -s fla-ab 'echo MARKER; sleep 60'
for _ in $(seq 1 20); do tmux has-session -t '=fla-ab' 2>/dev/null && break; sleep 0.1; done
tmux has-session -t '=fla-ab' 2>/dev/null || bad "test setup: fla-ab did not start"
"$here/fla-worker" send a "$t/prompt" >"$t/t2s.out" 2>"$t/t2s.err"; rcs=$?
if [ "$rcs" = 1 ] && grep -q 'no session fla-a' "$t/t2s.err"; then
  ok "send uses exact tmux target"
else
  bad "send matched prefix (rc=$rcs, out=$(cat "$t/t2s.out"), err=$(cat "$t/t2s.err"))"
fi

timeout 10 "$here/fla-worker" wait a "$t/no-result" 20 >"$t/t2w.out" 2>"$t/t2w.err"; rcw=$?
if [ "$rcw" = 1 ]; then
  ok "wait uses exact tmux target (fails at once)"
else
  bad "wait matched prefix or timed out (rc=$rcw, err=$(cat "$t/t2w.err"))"
fi

"$here/fla-worker" tail a 5 >"$t/t2t.out" 2>"$t/t2t.err"; rct=$?
if [ "$rct" != 0 ] && ! grep -q 'MARKER' "$t/t2t.out"; then
  ok "tail uses exact tmux target"
else
  bad "tail matched prefix (rc=$rct, out=$(cat "$t/t2t.out"))"
fi

"$here/fla-worker" kill a >"$t/t2k.out" 2>"$t/t2k.err"; rck=$?
alive_after_kill=0
tmux has-session -t '=fla-ab' 2>/dev/null && alive_after_kill=1
if [ "$rck" != 0 ] && [ "$alive_after_kill" = 1 ]; then
  ok "kill uses exact tmux target (fla-ab survives)"
else
  bad "kill matched prefix (rc=$rck, fla-ab alive=$alive_after_kill)"
fi

# The exact name must still reach its own session: text in, screen out, closed at the end.
tmux new-session -d -s fla-a 'cat'
"$here/fla-worker" send a "$t/prompt" >"$t/t2p.out" 2>&1; rcs=$?
"$here/fla-worker" tail a 20 >"$t/t2q.out" 2>&1; rct=$?
"$here/fla-worker" kill a >"$t/t2r.out" 2>&1; rck=$?
if [ "$rcs$rct$rck" = 000 ] && grep -q 'prompt text' "$t/t2q.out" && ! tmux has-session -t '=fla-a' 2>/dev/null; then
  ok "send, tail and kill reach the session of that name"
else
  bad "the named session is not reached (send=$rcs tail=$rct kill=$rck, $(cat "$t/t2p.out" "$t/t2q.out" "$t/t2r.out"))"
fi
tmux kill-server 2>/dev/null || true

# 3. Concurrent starts updating ~/.claude.json must not lose entries or leave bad mode.
mkdir -p "$t/tmux3"
export TMUX_TMPDIR="$t/tmux3"
cat > "$t/jqbin/jq" <<S
#!/usr/bin/env bash
sleep 0.3
exec "$real_jq" "\$@"
S
chmod +x "$t/jqbin/jq"
home6="$t/home6"
mkdir -p "$home6"
(
  umask 022
  export HOME="$home6"
  export PATH="$t/jqbin:$PATH"
  "$here/fla-worker" c1 "$t/d1" auto >"$t/t3a.out" 2>"$t/t3a.err" & p1=$!
  "$here/fla-worker" c2 "$t/d2" auto >"$t/t3b.out" 2>"$t/t3b.err" & p2=$!
  wait "$p1"; r1=$?
  wait "$p2"; r2=$?
  printf '%s %s\n' "$r1" "$r2" > "$t/t3.rc"
)
read -r r1 r2 < "$t/t3.rc"
state="$home6/.claude.json"
mode=$(stat -c '%a' "$state" 2>/dev/null || echo "missing")
d1_real=$(realpath "$t/d1")
d2_real=$(realpath "$t/d2")
has_both=$("$real_jq" -r --arg a "$d1_real" --arg b "$d2_real" \
  'if (.projects[$a].hasTrustDialogAccepted == true) and (.projects[$b].hasTrustDialogAccepted == true) then "yes" else "no" end' \
  "$state" 2>/dev/null || echo "invalid")
if [ "$r1" = 0 ] && [ "$r2" = 0 ] && [ "$mode" = 600 ] && [ "$has_both" = yes ]; then
  ok "concurrent ~/.claude.json updates preserve both entries with mode 600"
else
  bad "concurrent ~/.claude.json update (r1=$r1 r2=$r2 mode=$mode has_both=$has_both err1=$(cat "$t/t3a.err") err2=$(cat "$t/t3b.err"))"
fi

[ "$fail" = 0 ] && echo "fla-worker.test: all passed" || { echo "fla-worker.test: FAILED"; exit 1; }
