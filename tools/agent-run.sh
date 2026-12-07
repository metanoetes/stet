#!/usr/bin/env bash
# agent-run.sh — run one prompt through the approved coding chain:
#   1. claude CLI (Claude Pro, sonnet-5-5)
#   2. agy CLI  (Gemini 4 Carbon, medium effort)
#   3. hermes   (zai / glm-5.4)
# Each stage resumes from whatever is on disk; nothing is rebuilt from scratch.
#
# Usage:  tools/agent-run.sh <prompt-file> [--from N] [--timeout SECONDS] [--verify CMD]
# Exit:   0 ok | 10 claude exhausted (now on carbon) | 20 carbon exhausted (now on glm)
#         30 every lane exhausted | 2 usage error
set -u

PROMPT_FILE=""
FROM=1
TMO=1800
VERIFY=""
while [ $# -gt 0 ]; do
  case "$1" in
    --from) FROM="$2"; shift 2 ;;
    --timeout) TMO="$2"; shift 2 ;;
    --verify) VERIFY="$2"; shift 2 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) PROMPT_FILE="$1"; shift ;;
  esac
done
[ -n "$PROMPT_FILE" ] && [ -f "$PROMPT_FILE" ] || { echo "usage: $0 <prompt-file> [--from N]" >&2; exit 2; }

RUN_DIR="$PWD/.agent-runs"
mkdir -p "$RUN_DIR"
STAMP="$(date +%Y%m%d-%H%M%S)-$$"
LOG="$RUN_DIR/$STAMP"
: > "$LOG.log"
say() { echo "$*" | tee -a "$LOG.log"; }

say "== agent-run $STAMP  prompt=$PROMPT_FILE  from=stage$FROM  cwd=$PWD"
say "-- disk before --"; git status --short 2>/dev/null | sed 's/^/   /' | tee -a "$LOG.log"

PROMPT="$(cat "$PROMPT_FILE")"
BEFORE=$(git status --porcelain 2>/dev/null)

verify() {
  [ -z "$VERIFY" ] && return 0
  say "-- verify: $VERIFY"
  bash -lc "$VERIFY" >>"$LOG.log" 2>&1
  local rc=$?
  say "-- verify exit=$rc"
  return $rc
}

# ---------- stage 1: claude ----------
if [ "$FROM" -le 1 ]; then
  say "== stage 1: claude sonnet-5-5 (effort high, acceptEdits)"
  out="$LOG.claude.json"
  attempt=0
  while :; do
    attempt=$((attempt+1))
    timeout -k 30 "$TMO" claude -p "$PROMPT" \
        --model sonnet --effort high \
        --permission-mode acceptEdits \
        --add-dir "$HOME/.cargo" \
        --allowedTools "Read,Write,Edit,Glob,Grep,Bash(cargo:*),Bash(npm:*),Bash(npx:*),Bash(rustc:*),Bash(git status:*),Bash(git diff:*),Bash(git log:*),Bash(git add:*),Bash(ls:*),Bash(cat:*),Bash(sed:*),Bash(grep:*),Bash(rg:*),Bash(wc:*),Bash(find:*),Bash(mkdir:*)" \
        --output-format json > "$out" 2>"$LOG.claude.err"
    rc=$?
    after=$(git status --porcelain 2>/dev/null)
    if [ "$after" = "$BEFORE" ] && [ "$rc" -eq 0 ]; then
      say "-- claude exited 0 but the tree is unchanged: this is a declined-permission or no-op run, NOT success"
      say "== FAIL (no-op, not exhaustion)"; exit 3
    fi
    subtype=$(python3 -c 'import json,sys
try: d=json.load(open(sys.argv[1])); print(d.get("subtype") or "")
except Exception: print("")' "$out" 2>/dev/null)
    limited=$(python3 -c 'import json,sys,re
try:
    d=json.load(open(sys.argv[1]))
except Exception:
    sys.exit(1)
r=(d.get("result") or "")
if d.get("api_error_status")==429 or re.search(r"session limit|usage limit|resets ", r): print("yes")' "$out" 2>/dev/null)
    transient=$(python3 -c 'import json,sys,re
try:
    d=json.load(open(sys.argv[1]))
except Exception:
    sys.exit(1)
r=(d.get("result") or "") + " " + str(d.get("api_error_status") or "")
if re.search(r"ECONNRESET|ECONNREFUSED|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|socket hang up|overloaded|Connection dropped|Can.t reach the API server|502|503|529|fetch failed", r, re.I): print("yes")' "$out" 2>/dev/null)
    say "-- claude rc=$rc attempt=$attempt subtype=${subtype:-none} limited=${limited:-no} transient=${transient:-no}"
    if [ "$rc" -eq 0 ] && [ -z "$limited" ] && verify; then
      say "== DONE on stage 1 (claude)"; exit 0
    fi
    # A transient transport error is not exhaustion: retry the same lane before burning the ladder.
    if [ -n "$transient" ] && [ "$attempt" -lt 3 ]; then
      say "-- transient transport failure; retrying claude in 20s (attempt $attempt/3)"
      sleep 20; continue
    fi
    break
  done
  if [ -z "$limited" ]; then
    say "-- stage 1 failed for a non-limit reason after $attempt attempt(s); leaving disk as-is"
    say "== STOP (claude error, not exhaustion)"; exit 1
  fi
  say "== stage 1 exhausted -> escalating to carbon"
  # a limit exit still leaves finished files on disk
  git status --short 2>/dev/null | sed 's/^/   surviving: /' | tee -a "$LOG.log"
  FROM=2
fi

# ---------- stage 2: gemini carbon ----------
if [ "$FROM" -le 2 ]; then
  say "== stage 2: agy gemini-4-carbon-medium (accept-edits)"
  out="$LOG.carbon.json"
  timeout -k 30 "$TMO" agy -p "$PROMPT" \
      --model gemini-4-carbon-medium \
      --mode accept-edits \
      --dangerously-skip-permissions \
      --output-format json > "$out" 2>"$LOG.carbon.err"
  rc=$?
  status=$(python3 -c 'import json,sys
try: d=json.load(open(sys.argv[1])); print((d.get("status") or "").lower())
except Exception: print("")' "$out" 2>/dev/null)
  # A headless CLI that cannot prompt produces an EMPTY response with status SUCCESS. That is a
  # permission failure, not a finished run (measured: 1 turn, 482 tokens, empty response).
  said=$(python3 -c 'import json,sys
try:
    d=json.load(open(sys.argv[1])); print(len((d.get("response") or "").strip()))
except Exception: print(0)' "$out" 2>/dev/null)
  say "-- carbon rc=$rc status=${status:-none} response_chars=${said:-0}"
  # Quota/limit FIRST: an exhausted plan also produces an empty response, and it must escalate
  # rather than be reported as a plain failure.
  if grep -qiE 'quota|RESOURCE_EXHAUSTED|limit reached|429|exhaust' "$out" "$LOG.carbon.err" 2>/dev/null; then
    say "== stage 2 exhausted -> escalating to glm"
    git status --short 2>/dev/null | sed 's/^/   surviving: /' | tee -a "$LOG.log"
    FROM=3
  elif [ "${said:-0}" -lt 20 ] 2>/dev/null; then
    say "-- carbon produced no output; see $LOG.carbon.err (headless permission denial?)"
    say "== FAIL (empty response, not exhaustion)"; exit 1
  elif [ "$rc" -eq 0 ] && [ "$status" = "success" ] && verify; then
    say "== DONE on stage 2 (carbon)"; exit 0
  else
    say "-- carbon failed for a non-quota reason (rc=$rc); inspect $out"
    say "== STOP (carbon error, not exhaustion)"; exit 1
  fi
fi

# ---------- stage 3: glm ----------
if [ "$FROM" -le 3 ]; then
  say "== stage 3: hermes -z glm-5.4 (provider zai)"
  out="$LOG.glm.log"
  timeout "$TMO" hermes -z "$PROMPT" -m glm-5.4 --provider zai --yolo > "$out" 2>&1
  rc=$?
  say "-- glm rc=$rc"
  if [ "$rc" -eq 0 ] && verify; then
    say "== DONE on stage 3 (glm)"; exit 0
  fi
  say "== every lane exhausted or failed; disk state left for the author"
  exit 30
fi
