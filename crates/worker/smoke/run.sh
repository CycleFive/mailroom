#!/usr/bin/env bash
# Smoke test: builds mailroom-core, runs it next to a fake Feed under `wrangler dev`, and exercises it over HTTP.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
port=8797
base="http://127.0.0.1:$port"
# What the build should say it is (crates/worker/build.rs).
commit="$(git -C "$repo" rev-parse HEAD)"
[ -z "$(git -C "$repo" status --porcelain --untracked-files=no -- crates Cargo.toml Cargo.lock)" ] || commit="$commit-dirty"
log="$(mktemp)"
state="$(mktemp -d)" # fresh Durable Object storage on every run

if [ -x "$repo/door/node_modules/.bin/wrangler" ]; then
  wrangler=("$repo/door/node_modules/.bin/wrangler")
else
  wrangler=(npx --yes wrangler@4.157.0)
fi

fail() { echo "smoke: FAIL: $*" >&2; echo "--- wrangler log ---" >&2; tail -n 40 "$log" >&2; exit 1; }

# A fake wake endpoint: /ok answers 204, /fail answers 503; every POST is appended to $sink_log.
sink_port=8798
sink_log="$(mktemp)"
python3 - "$sink_port" "$sink_log" <<'PY' &
import http.server, json, sys
port, out = int(sys.argv[1]), sys.argv[2]
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length", 0))).decode()
        rec = {"path": self.path, "body": body,
               "ts": self.headers.get("x-mailroom-timestamp"),
               "sig": self.headers.get("x-mailroom-signature"),
               "auth": self.headers.get("authorization")}
        with open(out, "a") as f: f.write(json.dumps(rec) + "\n")
        self.send_response(204 if self.path == "/ok" else 503); self.end_headers()
    def log_message(self, *a): pass
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
PY
sink_pid=$!

cd "$here"
"${wrangler[@]}" dev -c wrangler.core.jsonc -c wrangler.feed.jsonc \
  --test-scheduled --port "$port" --local --persist-to "$state" >"$log" 2>&1 &
pid=$!

cleanup() {
  # Kill the whole process tree rooted at the wrangler we started (never pkill by pattern).
  kill_tree() {
    local p child
    for child in $(pgrep -P "$1" 2>/dev/null || true); do kill_tree "$child"; done
    kill "$1" 2>/dev/null || true
  }
  kill_tree "$pid"
  wait "$pid" 2>/dev/null || true
  kill "$sink_pid" 2>/dev/null || true
  wait "$sink_pid" 2>/dev/null || true
  rm -rf "$log" "$state" "$sink_log"
}
trap cleanup EXIT

ready=""
deadline=$((SECONDS + 150))
while [ "$SECONDS" -lt "$deadline" ]; do
  if curl -sS --max-time 5 -o /dev/null "$base/agents" 2>/dev/null; then ready=yes; break; fi
  kill -0 "$pid" 2>/dev/null || fail "wrangler dev exited early"
  sleep 1
done
[ -n "$ready" ] || fail "wrangler dev did not start listening on port $port"

# mcp AGENT BODY -> prints the response body; HTTP status goes to $status.
status=""
mcp() {
  local out
  out="$(curl -sS --max-time 30 -w '\n%{http_code}' -X POST "$base/mcp" \
    -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
    -H "x-mailroom-agent: $1" -H 'x-mailroom-user: smoke' -d "$2")"
  status="${out##*$'\n'}"
  printf '%s' "${out%$'\n'*}"
}
call() { # AGENT TOOL ARGS-JSON -> the tool result object
  mcp "$1" "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$2\",\"arguments\":$3}}"
}
payload() { jq -c '.result.content[0].text | fromjson'; }
tick() { curl -fsS --max-time 60 "$base/__scheduled?cron=*+*+*+*+*" >/dev/null || fail "scheduled trigger failed"; }

# 1. agents
agents="$(curl -sS --max-time 20 "$base/agents" | jq -c '.agents' 2>&1)" || agents="(request failed)"
[ "$agents" = '["alpha","beta","delta","epsilon","gamma","zeta"]' ] || fail "GET /agents gave $agents"

# 2. first contact records nothing
tick
n="$(call alpha read_mail '{}' | payload | jq '.records | length')"
[ "$n" = 0 ] || fail "alpha has $n records after first contact, want 0"

# 3. second poll
tick
read_a="$(call alpha read_mail '{}' | payload)"
[ "$(jq '.records | length' <<<"$read_a")" = 2 ] || fail "alpha records: $read_a"
[ "$(jq -c '[.records[].seq]' <<<"$read_a")" = '[1,2]' ] || fail "alpha seqs: $read_a"
[ "$(jq -c '.records[1].tags' <<<"$read_a")" = '["routed:mention"]' ] || fail "alpha tags: $read_a"
n="$(call beta read_mail '{}' | payload | jq '.records | length')"
[ "$n" = 0 ] || fail "beta has $n records, want 0"

# 4. mailbox_info
info="$(call alpha mailbox_info '{}' | payload)"
want="$("$repo/scripts/version.py")"
[ "$(jq -r '.version' <<<"$info")" = "$want" ] || fail "version is not $want: $info"
[ "$(jq -r '.commit' <<<"$info")" = "$commit" ] || fail "commit is not $commit: $info"
bad="$(jq -c '.sources[0].targets[] | select(.target=="discord:FEED:30000")' <<<"$info")"
[ "$(jq '.last_error != null and .last_ok == null' <<<"$bad")" = true ] || fail "target 30000 status: $bad"
good="$(jq -c '.sources[0].targets[] | select(.target=="discord:FEED:10000")' <<<"$info")"
[ "$(jq '.last_ok != null' <<<"$good")" = true ] || fail "target 10000 status: $good"

# Reads that hang end at their deadline (2 s here), are recorded as that target's error, and
# hold up neither the next target nor the next tick. This was the second tick.
info="$(call zeta mailbox_info '{}' | payload)"
target() { jq -c --arg t "$1" '.sources[].targets[] | select(.target==$t)' <<<"$info"; }
for id in 60000 70000; do
  t="$(target "discord:FEED:$id")"
  [ "$(jq -r '.last_error' <<<"$t")" = "timed out: no complete answer within 2 s" ] || fail "target $id error: $t"
  [ "$(jq '.last_ok == null and .last_error_at != null' <<<"$t")" = true ] || fail "target $id status: $t"
done
t="$(target "discord:FEED:20000")"
[ "$(jq '.last_ok != null and .last_error == null' <<<"$t")" = true ] || fail "the target after the hung ones: $t"

# One item of the labels target cannot be read: the other one is mailed, and the target says so.
t="$(target "github:FEED:labels:smoke")"
[ "$(jq '.last_ok != null' <<<"$t")" = true ] || fail "labels target status: $t"
[[ "$(jq -r '.last_error' <<<"$t")" == "items not read: smoke/repo#1 failing, 2 in a row since "* ]] || fail "labels target error: $t"
r="$(call zeta read_mail '{}' | payload | jq -c '[.records[] | {ref, tags}]')"
[ "$r" = '[{"ref":"smoke/repo#2","tags":["routed:assigned"]}]' ] || fail "zeta mail: $r"

# 5. ack
r="$(call alpha ack '{"seq":2}' | payload)"
[ "$r" = '{"cursor":2,"unread":0}' ] || fail "ack gave $r"
[ "$(call alpha ack '{"seq":9}' | jq '.result.isError')" = true ] || fail "ack 9 should be an error"
n="$(call alpha read_mail '{}' | payload | jq '.records | length')"
[ "$n" = 0 ] || fail "read after ack gave $n records"
n="$(call alpha read_mail '{"after":0}' | payload | jq '.records | length')"
[ "$n" = 2 ] || fail "read after=0 gave $n records"

# 6. unknown mailbox
mcp nobody '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' >/dev/null
[ "$status" = 404 ] || fail "unknown agent gave status $status"

# 7. tools/list
n="$(mcp alpha '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' | jq '.result.tools | length')"
[ "$n" = 3 ] || fail "tools/list gave $n tools"

# 8. sign-in routes. signin_get/signin_post set $status and $resp (no subshell, so both survive).
signin_get() {
  local out
  out="$(curl -sS --max-time 30 -w '\n%{http_code}' "$base/signin/client$1")"
  status="${out##*$'\n'}"
  resp="${out%$'\n'*}"
}
signin_post() { # BODY
  local out
  out="$(curl -sS --max-time 30 -w '\n%{http_code}' -X POST "$base/signin" \
    -H 'content-type: application/json' -d "$1")"
  status="${out##*$'\n'}"
  resp="${out%$'\n'*}"
}

signin_get '?agent=alpha'
[ "$status" = 200 ] && [ "$(jq -r '.client_id' <<<"$resp")" = 424242 ] || fail "signin/client gave $status $resp"
signin_post '{"agent":"alpha","code":"good","redirect_uri":"https://door/callback"}'
[ "$status" = 200 ] && [ "$(jq -r '.username' <<<"$resp")" = op ] || fail "signin good gave $status $resp"
signin_post '{"agent":"alpha","code":"bad","redirect_uri":"https://door/callback"}'
[ "$status" = 502 ] && [ "$(jq -r '.error' <<<"$resp")" = "Discord did not return a token" ] || fail "signin bad code gave $status $resp"
signin_get '?agent=nobody' >/dev/null
[ "$status" = 404 ] || fail "signin/client unknown agent gave $status"
signin_get '' >/dev/null
[ "$status" = 404 ] || fail "signin/client without agent gave $status"
signin_post '{"agent":"nobody","code":"good","redirect_uri":"https://door/callback"}'
[ "$status" = 404 ] && [ "$(jq -r '.error' <<<"$resp")" = "unknown mailbox" ] || fail "signin unknown agent gave $status $resp"
signin_post 'not json' >/dev/null
[ "$status" = 400 ] || fail "signin non-JSON gave $status"
signin_post '{"agent":"alpha"}' >/dev/null
[ "$status" = 400 ] || fail "signin wrong shape gave $status"
signin_get '?agent=gamma'
[ "$status" = 500 ] && [[ "$resp" == *"is not bound"* ]] || fail "signin/client unbound gave $status $resp"
signin_post '{"agent":"gamma","code":"good","redirect_uri":"https://door/callback"}'
[ "$status" = 500 ] && [[ "$resp" == *"is not bound"* ]] || fail "signin unbound gave $status $resp"

# 9. wake webhook. Ticks 1 and 2 above already ran for delta and epsilon: the second poll
# stored a routed:mention, so each made exactly one POST (batch_secs is 0).
posts() { jq -s -c --arg p "$1" '[.[] | select(.path == $p)]' "$sink_log"; }
ok_posts="$(posts /ok)"
[ "$(jq length <<<"$ok_posts")" = 1 ] || fail "delta wake POSTs: $ok_posts"
ok_body="$(jq -r '.[0].body' <<<"$ok_posts")"
[ "$(jq -c '{mailbox, unread, routed, why, last_seq, via, by_tag}' <<<"$ok_body")" = \
  '{"mailbox":"delta","unread":2,"routed":1,"why":"new","last_seq":2,"via":"mailroom","by_tag":{"routed:mention":1}}' ] \
  || fail "delta wake body: $ok_body"
[ "$(jq -c 'keys' <<<"$ok_body")" = '["by_tag","last_seq","mailbox","routed","unread","via","why"]' ] \
  || fail "delta wake body carries more than counts: $ok_body"
[ "$(jq -r '.[0].auth' <<<"$ok_posts")" = "Bearer smoke-auth-delta" ] || fail "delta wake auth header"
ts="$(jq -r '.[0].ts' <<<"$ok_posts")"
want="sha256=$(printf '%s.%s' "$ts" "$ok_body" | openssl dgst -sha256 -hmac smoke-hmac-delta -r | cut -d' ' -f1)"
[ "$(jq -r '.[0].sig' <<<"$ok_posts")" = "$want" ] || fail "delta wake signature does not verify"
w="$(call delta mailbox_info '{}' | payload | jq -c '.wake')"
[ "$(jq -c '{configured, shadow, last_status, waked_max_seq, failures, wakes, next_try}' <<<"$w")" = \
  '{"configured":true,"shadow":false,"last_status":"2xx","waked_max_seq":2,"failures":0,"wakes":1,"next_try":null}' ] \
  || fail "delta wake info: $w"
[[ "$w" != *8798* && "$w" != *smoke-hmac* && "$w" != *smoke-auth* ]] || fail "mailbox_info leaks a wake secret: $w"

fail_posts="$(posts /fail)"
[ "$(jq length <<<"$fail_posts")" = 1 ] || fail "epsilon wake POSTs: $fail_posts"
[ "$(jq -r '.[0].auth' <<<"$fail_posts")" = null ] || fail "epsilon sent an auth header it was never given"
w="$(call epsilon mailbox_info '{}' | payload | jq -c '.wake')"
[ "$(jq -c '{configured, last_status, waked_max_seq, failures, wakes}' <<<"$w")" = \
  '{"configured":true,"last_status":"5xx","waked_max_seq":0,"failures":1,"wakes":0}' ] \
  || fail "epsilon wake info: $w"
[ "$(jq '.next_try != null' <<<"$w")" = true ] || fail "epsilon has no retry time: $w"
n="$(call epsilon read_mail '{}' | payload | jq '.records | length')"
[ "$n" = 2 ] || fail "a failed wake changed epsilon's inbox: $n records"

# Another tick: delta is already woken for these, epsilon is backing off. No new POSTs.
tick
[ "$(jq -s length "$sink_log")" = 2 ] || fail "a tick inside the floor or the backoff POSTed: $(cat "$sink_log")"
[ "$(call delta mailbox_info '{}' | payload | jq -r '.wake.last_reason')" = "wake in flight" ] \
  || fail "delta reason after a third tick"

# The delivered wake is in flight until an ack covers it (waked_max_seq is 2).
[ "$(call delta mailbox_info '{}' | payload | jq '.wake.in_flight_since != null')" = true ] \
  || fail "delta wake is not in flight after a delivered POST"
call delta ack '{"seq":1}' >/dev/null
[ "$(call delta mailbox_info '{}' | payload | jq '.wake.in_flight_since != null')" = true ] \
  || fail "a partial ack ended delta's in-flight wake"
call delta ack '{"seq":2}' >/dev/null
w="$(call delta mailbox_info '{}' | payload | jq -c '.wake')"
[ "$(jq -c '{in_flight_since, in_flight_timeouts}' <<<"$w")" = '{"in_flight_since":null,"in_flight_timeouts":0}' ] \
  || fail "an ack that covers the wake did not end it: $w"
[ "$(jq -s length "$sink_log")" = 2 ] || fail "acking rang the endpoint: $(cat "$sink_log")"

# An agent without a wake block shows none, and nothing was POSTed for it.
[ "$(call alpha mailbox_info '{}' | payload | jq 'has("wake")')" = false ] || fail "alpha shows a wake block"

echo "smoke: ok"
