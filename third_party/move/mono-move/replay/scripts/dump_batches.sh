#!/usr/bin/env bash
# Copyright (c) Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
#
# Captures chain transactions with `mono-move-replay capture`, one batch of --batch-size versions
# (default 1,000,000, aligned to multiples of it) at a time, and compresses each finished batch into
# <root>/batch-<first>-<last>.tar.zst.
#
# A batch is captured in chunks of --chunk-size versions, each its own corpus, so an interrupted run
# loses at most one chunk: rerun the same command and it resumes where it stopped. Versions a chunk
# could not capture for a reason that may pass (in practice rate limits, `429 Too Many Requests`)
# are retried in up to --retry-passes extra corpora per chunk; those still failing are listed in
# failed-versions.txt. Versions skipped for a reason that does not change (a kind that is not
# replayed, a metering limit) are not retried.
#
# Archive layout (all of it readable by `compare` and `aggregate`):
#   batch-<first>-<last>/corpora/<s>-<e>[-retry<n>]/   one corpus per chunk and retry pass
#   batch-<first>-<last>/logs/                         capture output per corpus
#   batch-<first>-<last>/skipped/<s>-<e>.jsonl         each version the chunk left out, and why,
#                                                      after its last pass
#   batch-<first>-<last>/failed-versions.txt           versions never captured, with the last error
#   batch-<first>-<last>/summary.json                  counts for the batch, from skipped/
#
# scripts/compare_batches.sh compares the archives. By hand, after unpacking one:
#   tar -I zstd -xf batch-<first>-<last>.tar.zst
#   for c in batch-*/corpora/*; do mono-move-replay compare --corpus "$c" --out "results/$(basename "$c").jsonl"; done
#   mono-move-replay aggregate --results results --markdown report.md
#
# The API key is read from the X_API_KEY environment variable by the REST client. A contiguous
# chunk reads each state key from the node about once (capture derives the rest from the chunk's
# write sets), so throughput is bound by CPU, not the key's request quota: about 150
# transactions/s on 8 cores, so ~2 h per 1M versions.

set -euo pipefail

usage() {
    cat <<EOF
Usage: $(basename "$0") --root DIR [options]

  --root DIR           Where batches, archives and work directories go (required)
  --from VERSION       First version (default: start of the last complete batch on chain)
  --to VERSION         Last version  (default: end of the last complete batch on chain)
  --batches N          With no --from/--to: the N most recent complete batches (default 1)
  --batch-size N       Versions per batch and archive (default 1000000)
  --chunk-size N       Versions per capture corpus inside a batch (default 50000)
  --concurrency N      Transactions captured at once (default 32)
  --retry-passes N     Extra passes over versions a chunk failed to capture (default 3)
  --network NET        mainnet, testnet, devnet or a REST URL (default mainnet)
  --binary PATH        mono-move-replay binary (default: target/release/mono-move-replay)
  --zstd-level N       Compression level (default 10)
  --keep-raw           Keep a batch's directory after archiving it
  --fullnode-only      Skip (and list in <root>/skipped-pruned.txt) batches whose state the public
                       fullnode has pruned or soon will: capture would read them from the archive
                       node, about four times slower. Mainnet and testnet only
  -h, --help           This help
EOF
}

ROOT=""
FROM=""
TO=""
BATCHES=1
BATCH_SIZE=1000000
CHUNK_SIZE=50000
CONCURRENCY=32
RETRY_PASSES=3
NETWORK=mainnet
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../../.." && pwd)"
BINARY="$REPO_ROOT/target/release/mono-move-replay"
ZSTD_LEVEL=10
KEEP_RAW=0
FULLNODE_ONLY=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --root) ROOT="$2"; shift 2 ;;
        --from) FROM="$2"; shift 2 ;;
        --to) TO="$2"; shift 2 ;;
        --batches) BATCHES="$2"; shift 2 ;;
        --batch-size) BATCH_SIZE="$2"; shift 2 ;;
        --chunk-size) CHUNK_SIZE="$2"; shift 2 ;;
        --concurrency) CONCURRENCY="$2"; shift 2 ;;
        --retry-passes) RETRY_PASSES="$2"; shift 2 ;;
        --network) NETWORK="$2"; shift 2 ;;
        --binary) BINARY="$2"; shift 2 ;;
        --zstd-level) ZSTD_LEVEL="$2"; shift 2 ;;
        --keep-raw) KEEP_RAW=1; shift ;;
        --fullnode-only) FULLNODE_ONLY=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

log() { echo "[$(date -u '+%Y-%m-%d %H:%M:%S')] $*"; }
die() { log "error: $*" >&2; exit 1; }

[[ -n "$ROOT" ]] || { usage >&2; exit 2; }
[[ -x "$BINARY" ]] || die "no binary at $BINARY; build it with: cargo build --release -p mono-move-replay"
for tool in curl python3 tar zstd flock; do
    command -v "$tool" >/dev/null || die "$tool is required"
done
(( CHUNK_SIZE > 0 && BATCH_SIZE > 0 && BATCH_SIZE % CHUNK_SIZE == 0 )) \
    || die "--batch-size must be a positive multiple of --chunk-size"
[[ -n "${X_API_KEY:-}" ]] || log "warning: X_API_KEY is not set; capture runs on the anonymous rate limit"

# The ledger is read from the archive node, which holds every version. `mono-move-replay capture`
# reads each shard from the public fullnode while it still holds the shard's state, and from the
# archive node (which rate-limits harder) only otherwise.
case "$NETWORK" in
    mainnet) REST_URL=https://archive.mainnet.aptoslabs.com/v1; FULLNODE_URL=https://api.mainnet.aptoslabs.com/v1 ;;
    testnet) REST_URL=https://archive.testnet.aptoslabs.com/v1; FULLNODE_URL=https://api.testnet.aptoslabs.com/v1 ;;
    devnet) REST_URL=https://api.devnet.aptoslabs.com/v1; FULLNODE_URL="" ;;
    *) REST_URL="${NETWORK%/}"; FULLNODE_URL="" ;;
esac
(( ! FULLNODE_ONLY )) || [[ -n "$FULLNODE_URL" ]] || die "--fullnode-only needs --network mainnet or testnet"

# How far past the fullnode's oldest version a batch must start for --fullnode-only to capture it:
# capture's own margin (5M versions) plus what the fullnode prunes while a batch is captured.
FULLNODE_MARGIN=7000000

mkdir -p "$ROOT"
ROOT="$(cd "$ROOT" && pwd)"
exec 9>"$ROOT/.lock"
flock -n 9 || die "another run is using $ROOT"

# The ledger info of the node at $1 (default: the archive node): "<ledger_version> <oldest>".
ledger_info() {
    local url="${1:-$REST_URL}"
    # The API key goes to curl on stdin, not its command line, where `ps` would show it.
    local header=""
    [[ -n "${X_API_KEY:-}" ]] && header="Authorization: Bearer $X_API_KEY"
    curl -fsS --retry 5 -H @- "$url/" <<<"$header" \
        | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["ledger_version"], d["oldest_ledger_version"])'
}

read -r LEDGER OLDEST < <(ledger_info) || die "cannot read the ledger info from $REST_URL"
if [[ -z "$FROM" && -z "$TO" ]]; then
    TO=$(( LEDGER / BATCH_SIZE * BATCH_SIZE - 1 ))
    FROM=$(( TO + 1 - BATCHES * BATCH_SIZE ))
elif [[ -z "$FROM" || -z "$TO" ]]; then
    die "give both --from and --to, or neither"
fi
(( FROM <= TO )) || die "--from $FROM is after --to $TO"
(( TO <= LEDGER )) || die "--to $TO is past the ledger version $LEDGER"
(( FROM >= OLDEST )) || die "--from $FROM is pruned on this node (oldest version $OLDEST); use an archive node"
log "ledger $LEDGER (oldest $OLDEST); capturing $FROM..$TO into $ROOT"

# Captures versions [$2, $3] (or the versions in file $4, if given) into corpus directory $1, at
# concurrency $6, logging to $5 and listing the versions it skipped, with their reasons, in
# <$5 without .log>.skipped.jsonl. Retries the whole capture if the command itself fails; returns
# non-zero if it never succeeds.
capture_corpus() {
    local out="$1" first="$2" last="$3" versions_file="${4:-}" logfile="$5" concurrency="$6"
    local range_args=(--begin-version "$first" --end-version "$last")
    [[ -n "$versions_file" ]] && range_args=(--versions-file "$versions_file")
    local attempt
    for attempt in 1 2 3 4 5; do
        # A failed run leaves <out> and possibly <out>.partial*: start each attempt clean.
        rm -rf "$out" "$out".partial*
        if "$BINARY" capture "${range_args[@]}" --out "$out" --corpus-id "$(basename "$out")" \
            --network "$NETWORK" --concurrency "$concurrency" --shard-size 1000 \
            --skipped-out "${logfile%.log}.skipped.jsonl" >"$logfile" 2>&1; then
            return 0
        fi
        log "  capture of $(basename "$out") failed (attempt $attempt): $(tail -1 "$logfile")"
        sleep $(( attempt * 30 ))
    done
    return 1
}

# Skip reasons a retry may clear: the node failed a read (a rate limit, say). The others (a kind
# that is not replayed, a metering limit, a framework module outside its release) do not change.
RETRYABLE_REASONS='["capture failed", "framework release lookup failed"]'

# Merges the versions skipped by a capture pass ($2, a --skipped-out file) into a chunk's outcomes
# ($1, the same format): a version the pass retried takes the pass's outcome, captured if the pass
# does not list it. With $3, the pass covered the versions listed in that file, else all of them.
# Prints the versions whose outcome is retryable, one per line.
merge_skipped() {
    python3 -I - "$1" "$2" "${3:-}" "$RETRYABLE_REASONS" <<'EOF'
import json, sys
outcomes_path, pass_path, retried_path, retryable = sys.argv[1], sys.argv[2], sys.argv[3], set(json.loads(sys.argv[4]))
def load(path):
    try:
        return {r["version"]: r["reason"] for r in map(json.loads, open(path)) if r}
    except FileNotFoundError:
        return {}
outcomes = load(outcomes_path) if retried_path else {}
if retried_path:
    for line in open(retried_path):
        if line.strip():
            outcomes.pop(int(line), None)
outcomes.update(load(pass_path))
with open(outcomes_path, "w") as out:
    for version in sorted(outcomes):
        out.write(json.dumps({"version": version, "reason": outcomes[version]}) + "\n")
for version in sorted(outcomes):
    if outcomes[version] in retryable:
        print(version)
EOF
}

# Captures one chunk [$2, $3] of batch directory $1, with its retry passes. Idempotent: a chunk
# with a .done marker is skipped.
capture_chunk() {
    local batch_dir="$1" first="$2" last="$3"
    local name="$first-$last"
    local done_marker="$batch_dir/state/$name.done"
    local outcomes="$batch_dir/skipped/$name.jsonl"
    if [[ -f "$done_marker" ]]; then
        [[ -f "$outcomes" ]] && return 0
        # Captured by an older version of this script, which kept no per-version outcomes.
        log "  chunk $name: no skipped/$name.jsonl, capturing it again"
        rm -f "$done_marker"
    fi

    local started=$SECONDS
    rm -rf "$batch_dir/corpora/$name"* "$batch_dir/logs/$name"* "$outcomes"
    mkdir -p "$batch_dir/skipped"
    capture_corpus "$batch_dir/corpora/$name" "$first" "$last" "" "$batch_dir/logs/$name.log" "$CONCURRENCY" \
        || die "chunk $name failed 5 times; see $batch_dir/logs/$name.log"
    local pending="$batch_dir/state/$name.pending"
    merge_skipped "$outcomes.tmp" "$batch_dir/logs/$name.skipped.jsonl" >"$pending" \
        || die "cannot read the versions chunk $name skipped"

    local pass
    for (( pass = 1; pass <= RETRY_PASSES; pass++ )); do
        [[ -s "$pending" ]] || break
        log "  chunk $name: retry pass $pass for $(wc -l <"$pending") version(s)"
        sleep 20
        local retry="$name-retry$pass"
        # Retries run gently: the versions left are the ones the rate limit hit.
        capture_corpus "$batch_dir/corpora/$retry" 0 0 "$pending" "$batch_dir/logs/$retry.log" \
            "$(( CONCURRENCY < 4 ? CONCURRENCY : 4 ))" || die "retry $retry failed 5 times; see $batch_dir/logs/$retry.log"
        merge_skipped "$outcomes.tmp" "$batch_dir/logs/$retry.skipped.jsonl" "$pending" >"$pending.next" \
            || die "cannot read the versions retry $retry skipped"
        mv "$pending.next" "$pending"
        # A retry corpus that captured nothing would only clutter the batch.
        if grep -q '"captured": 0' "$batch_dir/logs/$retry.log"; then
            rm -rf "$batch_dir/corpora/$retry"
        fi
    done

    local last_log
    last_log="$(ls -1 "$batch_dir/logs/$name"*.log | sort -V | tail -1)"
    while read -r v; do
        [[ -n "$v" ]] || continue
        grep -m1 "^version $v: skip:" "$last_log" | cut -c1-300 \
            || echo "version $v: skip: (no detail in $(basename "$last_log"))"
    done <"$pending" >>"$batch_dir/failed-versions.txt"
    rm -f "$pending"
    mv "$outcomes.tmp" "$outcomes"

    local captured
    captured=$(cat "$batch_dir/logs/$name"*.log | sed -n 's/.*"captured": \([0-9]*\).*/\1/p' \
        | awk "{s += \$1} END {print s + 0}")
    echo "{\"first\": $first, \"last\": $last, \"captured\": $captured, \"seconds\": $(( SECONDS - started ))}" \
        >"$done_marker"
    log "  chunk $name: $captured captured in $(( SECONDS - started ))s"
}

# Writes the batch summary from its chunk markers and each version's final outcome (skipped/).
write_summary() {
    local batch_dir="$1" first="$2" last="$3"
    python3 -I - "$batch_dir" "$first" "$last" "$RETRYABLE_REASONS" <<'EOF'
import json, os, sys
batch_dir, first, last = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
retryable = set(json.loads(sys.argv[4]))
state = os.path.join(batch_dir, "state")
chunks = [json.load(open(os.path.join(state, f))) for f in sorted(os.listdir(state)) if f.endswith(".done")]
outcomes = {}
skipped_dir = os.path.join(batch_dir, "skipped")
for f in sorted(os.listdir(skipped_dir)):
    for line in open(os.path.join(skipped_dir, f)):
        if line.strip():
            record = json.loads(line)
            outcomes[record["version"]] = record["reason"]
skipped, failed = {}, 0
for reason in outcomes.values():
    if reason in retryable:
        failed += 1
    else:
        skipped[reason] = skipped.get(reason, 0) + 1
captured = sum(c["captured"] for c in chunks)
versions = last - first + 1
summary = {
    "first_version": first,
    "last_version": last,
    "versions": versions,
    "captured": captured,
    "skipped_by_tool": dict(sorted(skipped.items())),
    "failed_after_retries": failed,
    "chunks": len(chunks),
    "capture_seconds": sum(c["seconds"] for c in chunks),
    "corpora": sorted(os.listdir(os.path.join(batch_dir, "corpora"))),
}
# Every version is captured or has exactly one final outcome.
if captured + len(outcomes) != versions:
    summary["unaccounted"] = versions - captured - len(outcomes)
json.dump(summary, open(os.path.join(batch_dir, "summary.json"), "w"), indent=2)
print(json.dumps({k: v for k, v in summary.items() if k != "corpora"}))
EOF
}

# Captures and archives the batch [$1, $2]. Idempotent: an archived batch is skipped.
run_batch() {
    local first="$1" last="$2"
    local name="batch-$first-$last"
    local batch_dir="$ROOT/$name"
    local archive="$ROOT/$name.tar.zst"
    if [[ -f "$archive" && -f "$archive.sha256" ]]; then
        log "$name: already archived, skipping"
        return 0
    fi
    mkdir -p "$batch_dir/corpora" "$batch_dir/logs" "$batch_dir/state"
    local total=$(( (last - first) / CHUNK_SIZE + 1 ))
    log "$name: $((last - first + 1)) versions in $total chunk(s)"

    local chunk_first i=0
    for (( chunk_first = first; chunk_first <= last; chunk_first += CHUNK_SIZE )); do
        i=$(( i + 1 ))
        local chunk_last=$(( chunk_first + CHUNK_SIZE - 1 ))
        (( chunk_last > last )) && chunk_last=$last
        if [[ ! -f "$batch_dir/state/$chunk_first-$chunk_last.done" ]]; then
            log "$name: chunk $i/$total ($chunk_first-$chunk_last)"
        fi
        capture_chunk "$batch_dir" "$chunk_first" "$chunk_last"
    done

    local summary
    summary="$(write_summary "$batch_dir" "$first" "$last")" || die "$name: cannot write the summary"
    log "$name: summary $summary"
    log "$name: compressing (zstd -$ZSTD_LEVEL)"
    # An interrupted earlier run may have left a partial temp archive behind.
    rm -f "$archive.tmp"
    tar -C "$ROOT" --exclude="$name/state" -cf - "$name" \
        | zstd -q -f -T0 -"$ZSTD_LEVEL" --long=27 -o "$archive.tmp"
    zstd -q -t --long=27 "$archive.tmp" || die "$archive.tmp does not verify"
    mv "$archive.tmp" "$archive"
    (cd "$ROOT" && sha256sum "$name.tar.zst" >"$name.tar.zst.sha256")
    log "$name: wrote $archive ($(du -h "$archive" | cut -f1); raw $(du -sh "$batch_dir" | cut -f1))"
    (( KEEP_RAW )) || rm -rf "$batch_dir"
}

# Split [FROM, TO] at multiples of BATCH_SIZE.
batch_first=$FROM
while (( batch_first <= TO )); do
    batch_last=$(( (batch_first / BATCH_SIZE + 1) * BATCH_SIZE - 1 ))
    (( batch_last > TO )) && batch_last=$TO
    if (( FULLNODE_ONLY )) && [[ ! -f "$ROOT/batch-$batch_first-$batch_last.tar.zst" ]]; then
        read -r _ fullnode_oldest < <(ledger_info "$FULLNODE_URL") \
            || die "cannot read the ledger info from $FULLNODE_URL"
        if (( batch_first - 1 < fullnode_oldest + FULLNODE_MARGIN )); then
            log "batch-$batch_first-$batch_last: skipped, the fullnode has pruned or will soon prune it (oldest $fullnode_oldest)"
            echo "$batch_first $batch_last" >>"$ROOT/skipped-pruned.txt"
            batch_first=$(( batch_last + 1 ))
            continue
        fi
    fi
    run_batch "$batch_first" "$batch_last"
    batch_first=$(( batch_last + 1 ))
done
log "done"
