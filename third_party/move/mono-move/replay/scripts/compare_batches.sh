#!/usr/bin/env bash
# Copyright (c) Aptos Foundation
# Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

# Runs `mono-move-replay compare` over the batch archives `dump_batches.sh` writes, and keeps the
# verdicts next to them, in <out> (default <root>/compare-sample<N> for --shards-per-chunk N, or
# <root>/compare-all for 0):
#
#   <out>/<batch>/results/<chunk>.jsonl     one verdict per record (`compare --out`)
#   <out>/<batch>/logs/<chunk>.log          compare's stderr, ending with its summary
#   <out>/<batch>/summary.json, report.md   the batch's `aggregate`
#   <out>/summary.json, report.md           every compared batch's `aggregate`
#   <out>/settings.json                     the --shards-per-chunk the results were made with
#
# Each archive is extracted to a work directory under <out>/<batch>/ and removed once the batch is
# compared. A compared batch, or chunk, is skipped on a rerun, so the script resumes where it
# stopped. A rerun must use the same --shards-per-chunk as the results in <out>, which a different
# setting's default <out> keeps apart.
#
# Comparing costs about 0.25 CPU seconds a record, several times what capturing it did, so by
# default only a sample of each chunk is compared: --shards-per-chunk shards (of 1000 records),
# spread evenly over the chunk. --shards-per-chunk 0 compares every record.
#
# With --follow it keeps watching the root for new archives while a dump job holds the root's
# lock, and stops once the lock has been free at two polls in a row with nothing left to compare.
# Run it under `nice` to leave the CPU to a running dump.

set -euo pipefail

usage() {
    cat <<'EOF'
Usage: compare_batches.sh --root DIR [options]

  --root DIR               Directory dump_batches.sh writes the batch archives to (required)
  --shards-per-chunk N     Shards of each chunk to compare, spread evenly; 0 = all (default 1)
  --out DIR                Where the results go (default: <root>/compare-sample<N>, or
                           <root>/compare-all for --shards-per-chunk 0)
  --memory-budget-mb N     Memory all MonoMove replays may use at once (default 12288)
  --follow                 Keep comparing new archives while a dump job holds the root's lock
  --poll-secs N            How often --follow looks for new archives (default 300)
  --binary PATH            mono-move-replay binary (default: target/release/mono-move-replay)
  -h, --help               Show this help
EOF
}

ROOT=""
OUT=""
SHARDS_PER_CHUNK=1
MEMORY_BUDGET_MB=12288
FOLLOW=0
POLL_SECS=300
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../../.." && pwd)"
BINARY="$REPO_ROOT/target/release/mono-move-replay"

while (( $# )); do
    case "$1" in
        --root) ROOT="$2"; shift 2 ;;
        --shards-per-chunk) SHARDS_PER_CHUNK="$2"; shift 2 ;;
        --out) OUT="$2"; shift 2 ;;
        --memory-budget-mb) MEMORY_BUDGET_MB="$2"; shift 2 ;;
        --follow) FOLLOW=1; shift ;;
        --poll-secs) POLL_SECS="$2"; shift 2 ;;
        --binary) BINARY="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

log() { echo "[$(date -u '+%Y-%m-%d %H:%M:%S')] $*"; }
die() { log "error: $*" >&2; exit 1; }

[[ -n "$ROOT" ]] || { usage >&2; exit 2; }
[[ -d "$ROOT" ]] || die "no directory $ROOT"
[[ "$SHARDS_PER_CHUNK" =~ ^[0-9]+$ ]] || die "--shards-per-chunk must be a number"
[[ -x "$BINARY" ]] || die "no binary at $BINARY; build it with: cargo build --release -p mono-move-replay"
for tool in python3 tar zstd flock; do
    command -v "$tool" >/dev/null || die "$tool is required"
done
ROOT="$(cd "$ROOT" && pwd)"
SHARDS_PER_CHUNK=$(( 10#$SHARDS_PER_CHUNK ))
if [[ -z "$OUT" ]]; then
    if (( SHARDS_PER_CHUNK == 0 )); then OUT="$ROOT/compare-all"; else OUT="$ROOT/compare-sample$SHARDS_PER_CHUNK"; fi
fi
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
exec 8>"$OUT/.lock"
flock -n 8 || die "another compare run is using $OUT"
# Results made with another sample would be skipped as done, or ask for shards never extracted.
settings="{\"shards_per_chunk\": $SHARDS_PER_CHUNK}"
if [[ -f "$OUT/settings.json" ]]; then
    [[ "$(cat "$OUT/settings.json")" == "$settings" ]] \
        || die "$OUT holds results made with $(cat "$OUT/settings.json"), not $settings; use another --out"
else
    echo "$settings" >"$OUT/settings.json"
fi

# The shard indices of the corpus at $1 to compare, comma-separated; empty for all of them.
pick_shards() {
    python3 -I - "$1/manifest.json" "$SHARDS_PER_CHUNK" <<'EOF'
import json, sys
n = len(json.load(open(sys.argv[1]))["shards"])
want = int(sys.argv[2])
if want == 0 or want >= n:
    print("")
else:
    # Evenly spread, starting half a step in so a single shard is the chunk's middle one.
    print(",".join(str((2 * i + 1) * n // (2 * want)) for i in range(want)))
EOF
}

# The corpora of the extracted batch $1 (its directory under the work directory), one per line,
# as the batch's summary.json lists them.
batch_corpora() {
    python3 -I -c 'import json, sys; print("\n".join(json.load(open(sys.argv[1]))["corpora"]))' \
        "$1/summary.json"
}

# Compares the batch archived at $1. Returns 0 once the batch is done. Called from an `if`, where
# `set -e` does not apply, so every step that can fail is checked.
compare_batch() {
    local archive="$1"
    local name
    name="$(basename "$archive" .tar.zst)"
    local dir="$OUT/$name"
    [[ -f "$dir/done" ]] && return 0
    mkdir -p "$dir/results" "$dir/logs" || return 1

    local work="$dir/work"
    local corpora=() corpus
    if [[ ! -f "$work/.extracted" ]]; then
        log "$name: extracting"
        rm -rf "$work" && mkdir -p "$work" || return 1
        # A sample needs only the corpus metadata and the sampled shards, but which shards depends
        # on each manifest: take the metadata first, then the shards.
        if ! zstd -q -dc --long=27 "$archive" \
            | tar -x -C "$work" --wildcards "$name/summary.json" '*/manifest.json' '*/modules.pack'; then
            log "$name: extracting the metadata failed; a rerun retries it"
            return 1
        fi
        mapfile -t corpora < <(batch_corpora "$work/$name") && (( ${#corpora[@]} )) \
            || { log "$name: no corpora listed in its summary.json"; return 1; }
        local members=() shards s
        for corpus in "${corpora[@]}"; do
            [[ -f "$work/$name/corpora/$corpus/manifest.json" ]] \
                || { log "$name: corpus $corpus is not in the archive"; return 1; }
            shards="$(pick_shards "$work/$name/corpora/$corpus")" || return 1
            if [[ -z "$shards" ]]; then
                members+=("$name/corpora/$corpus/shards")
            else
                for s in ${shards//,/ }; do
                    members+=("$name/corpora/$corpus/shards/$s.bcs")
                done
            fi
        done
        if ! zstd -q -dc --long=27 "$archive" | tar -x -C "$work" "${members[@]}"; then
            log "$name: extracting the shards failed; a rerun retries it"
            return 1
        fi
        touch "$work/.extracted" || return 1
    fi
    mapfile -t corpora < <(batch_corpora "$work/$name") && (( ${#corpora[@]} )) || return 1

    local chunk shards
    for chunk in "${corpora[@]}"; do
        corpus="$work/$name/corpora/$chunk"
        [[ -f "$dir/results/$chunk.jsonl" ]] && continue
        shards="$(pick_shards "$corpus")" || return 1
        local shard_args=()
        [[ -n "$shards" ]] && shard_args=(--shards "$shards")
        local started=$SECONDS
        if "$BINARY" compare --corpus "$corpus" "${shard_args[@]}" \
            --v2-memory-budget-mb "$MEMORY_BUDGET_MB" \
            --out "$dir/results/$chunk.jsonl" 2>"$dir/logs/$chunk.log"; then
            log "$name: $chunk: $(wc -l <"$dir/results/$chunk.jsonl") records in $((SECONDS - started))s"
        else
            log "$name: $chunk: compare failed (see $dir/logs/$chunk.log); a rerun retries it"
        fi
    done

    # Done only once every corpus the batch's summary lists has its results.
    local compared=0
    for chunk in "${corpora[@]}"; do
        [[ -f "$dir/results/$chunk.jsonl" ]] && compared=$(( compared + 1 ))
    done
    if (( compared < ${#corpora[@]} )); then
        log "$name: $compared of ${#corpora[@]} corpora compared; keeping $work for a rerun"
        return 1
    fi
    # `aggregate` exits non-zero when a record mismatched: that is a result, not a failure. It
    # appends to the report, which is rewritten here.
    rm -f "$dir/report.md"
    "$BINARY" aggregate --results "$dir/results" --summary-out "$dir/summary.json" \
        --markdown "$dir/report.md" >/dev/null 2>"$dir/logs/aggregate.log" || true
    [[ -f "$dir/summary.json" ]] || die "aggregate wrote no summary for $name (see $dir/logs/aggregate.log)"
    rm -rf "$work"
    touch "$dir/done"
    log "$name: done; $(python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print(", ".join(f"{k} {d[k]}" for k in ("records","matches","known_differences","mismatches") if k in d))' "$dir/summary.json")"
}

# Aggregates every compared batch into one summary and report.
aggregate_all() {
    local dirs=()
    local d
    for d in "$OUT"/batch-*/; do
        [[ -f "$d/done" ]] && dirs+=("${d%/}/results")
    done
    (( ${#dirs[@]} )) || return 0
    rm -f "$OUT/report.md"
    "$BINARY" aggregate --results "${dirs[@]}" --summary-out "$OUT/summary.json" \
        --markdown "$OUT/report.md" >/dev/null 2>"$OUT/aggregate.log" || true
    log "all: ${#dirs[@]} batch(es) aggregated into $OUT/summary.json and $OUT/report.md"
}

# Whether a dump job holds the root's lock.
dump_running() {
    [[ -f "$ROOT/.lock" ]] || return 1
    ! flock -n "$ROOT/.lock" true
}

log "comparing $ROOT ($(( SHARDS_PER_CHUNK )) shard(s) per chunk; 0 = all)"
idle_polls=0
while true; do
    progressed=0
    for archive in "$ROOT"/batch-*.tar.zst; do
        [[ -f "$archive" && -f "$archive.sha256" ]] || continue
        [[ -f "$OUT/$(basename "$archive" .tar.zst)/done" ]] && continue
        if compare_batch "$archive"; then
            progressed=1
        fi
    done
    (( progressed )) && aggregate_all
    (( FOLLOW )) || break
    if dump_running; then
        idle_polls=0
    else
        idle_polls=$(( idle_polls + 1 ))
        (( idle_polls >= 2 )) && break
    fi
    sleep "$POLL_SECS"
done
log "done"
