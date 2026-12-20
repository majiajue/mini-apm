#!/usr/bin/env python3
"""Recheck a completed 10M / 32-client / 600-second mixed-load report offline."""
import argparse
import json
import math
from pathlib import Path
import runpy
import sys

limits = runpy.run_path(str(Path(__file__).with_name("benchmark-log-search.py")))["check_limits"]


def overlapping_checkpoints(fixed, batch):
    # The scheduled request can start just before the checkpoint begins.
    # Keep overlap separate from attribution: it includes HTTP and queuing.
    matches = []
    for item in fixed["writeStalls"]["checkpoint"]:
        end = item["endOffsetMs"]
        start = end - item["elapsedMs"]
        overlap = min(end, batch["receiptOffsetMs"]) - max(start, batch["startOffsetMs"])
        if overlap > 0:
            matches.append(dict(endOffsetMs=end, elapsedMs=item["elapsedMs"], overlapMs=round(overlap, 3)))
    return matches


def split_evidence(report):
    fixed = report["fixed"]
    pids = [fixed.get(k) for k in ("queryPid", "writerPid", "collectorPid")]
    if not all(type(pid) is int and pid > 0 for pid in pids) or len(set(pids)) != 3:
        return False
    if fixed.get("writerExitCode") != 0 or fixed["startDelay"]["n"] != 12000:
        return False
    for window in [fixed, *report["moves"]]:
        for stream in ("logs", "spans"):
            expected = 6000 if window is fixed else window["during"][stream]["n"]
            timing = window.get("writeStages", {}).get(stream, {})
            for stage in ("wakeDelay", "prepare", "request"):
                if timing.get(stage, {}).get("n") != expected or expected <= 0:
                    return False
    return True


def evaluate(r, min_search_qps=None, max_trace_p95_ms=None, max_archive_trace_p95_ms=None,
             require_split=False):
    failures = []

    def check(ok, message):
        if not ok:
            failures.append(message)

    fixed = r["fixed"]
    during = r["phases"]["during"]
    split = split_evidence(r)
    if require_split or "writerPid" in fixed:
        check(split, "missing distinct processes, clean writer exit or complete stage samples")
    check(r["clients"] == 32 and r["fixtureLogs"] == 10_000_000 and r["application"]
          and r["windowHours"] == 10 and r["uniqueMisses"] and r["segmented"],
          "expected 10M application logs, 10 hours, 32 clients, segmented search and unique misses")
    check(fixed["seconds"] == 600 and r["elapsedSeconds"] >= 600
          and fixed["batchesPerSecondPerStream"] == 10
          and fixed["logsPerBatch"] == fixed["spansPerBatch"] == 32, "wrong fixed-rate workload")
    check(r["ok"] == r["total"] == r["latency"]["n"] > 0 and r["codes"] == {"200": r["total"]},
          "missing or failed searches")
    check(all(r["aiops"][k]["n"] > 0 for k in ("report", "evidence", "evaluate")), "no AIOps activity")
    check(all(r["traceGroups"][k][stage]["n"] > 0 for k in ("distinct", "repeat")
              for stage in ("full", "during")), "missing trace groups")
    check(r["concurrentWrites"]["n"] == r["spanWrites"]["n"] == 6000, "missing fixed-rate writes")
    check(all(r["queue"][k] == 0 for k in ("queueDepth", "failedWrites", "rejectedWrites",
                                            "rolledBackBatches")), "queue, failure or rollback")
    check(r["admission"]["rejected"] == r["logAdmission"]["rejected"] == 0, "query rejection")
    check([m["movedRows"] for m in r["moves"]] == [1000000, 2000000, 3000000]
          and r["archiveRows"] == r["tiering"]["movedRows"] == 3000000, "incomplete archive")
    for stream, aggregate in (("logs", "write"), ("spans", "spanWrites")):
        samples = sum(m["during"][stream]["n"] for m in r["moves"])
        check(samples == during[aggregate]["n"] > 0, f"{stream} archive sample count mismatch")
    check(r["tiering"]["failures"] == r["tiering"]["checkpointFailures"] == 0
          and fixed["checkpointSamples"], "missing checkpoints or maintenance failure")
    counts, seeded = r["finalCounts"], r["aiops"]["seedTraces"]
    check(counts["applicationLogs"] == 7192000 and counts["traces"] == 1024000 + seeded
          and counts["spans"] == 1192000 + seeded * 2, "unexpected hot counts")
    if r.get("diskGuard") is not None:
        guard = r["diskGuard"]
        check(guard["writerRunning"] and guard["rejectedRequests"] == guard["deferredTierTicks"] == 0
              and all(guard[k]["enabled"] and guard[k]["reason"] is None for k in ("data", "archive")),
              "storage guard disabled, unavailable or triggered")
    rss = [r[k] for k in ("startupSampleRssMiB", "warmupSampleRssMiB", "peakRssMiB", "idleSampleRssMiB")]
    check(min(rss) > 0, "missing RSS samples")
    try:
        limits(r, 100, 500, 100, 100, 100)
    except RuntimeError as error:
        failures.append(str(error))
    if min_search_qps is not None:
        check(r["qps"] >= min_search_qps, "search QPS below minimum")
    if max_trace_p95_ms is not None:
        check(r["concurrentTraceReads"]["p95Ms"] < max_trace_p95_ms, "trace P95 at or above limit")
    if max_archive_trace_p95_ms is not None:
        check(during["trace"]["p95Ms"] < max_archive_trace_p95_ms, "archive trace P95 at or above limit")
    return dict(passed=not failures, failures=failures, splitWriter=split, searchQps=r["qps"], searchP95Ms=r["latency"]["p95Ms"],
                traceP95Ms=r["concurrentTraceReads"]["p95Ms"], archiveTraceP95Ms=during["trace"]["p95Ms"],
                peakRssMiB=max(rss), diskGuardRecorded=r.get("diskGuard") is not None,
                archiveP99Ms=dict(logs=during["write"]["p99Ms"], spans=during["spanWrites"]["p99Ms"]),
                worstMinuteP99Ms={k: max((w[k]["p99Ms"] for w in r["intervals"]), default=None)
                                  for k in ("logs", "spans")},
                individualArchiveP99Ms=[{k: m["during"][k]["p99Ms"] for k in ("logs", "spans")}
                                        for m in r["moves"]],
                worstBatchMs=r["worstScheduledMs"],
                worstBatchCheckpoints={k: overlapping_checkpoints(fixed, r["worstBatch"][k])
                                       for k in ("logs", "spans")})


def finite(value):
    number = float(value)
    if not math.isfinite(number):
        raise ValueError("non-finite number")
    return number


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("--require-split", action="store_true",
                        help="Require separate query and write processes with complete stage samples")
    for option in ("min-search-qps", "max-trace-p95-ms", "max-archive-trace-p95-ms"):
        parser.add_argument("--" + option, type=finite)
    args = vars(parser.parse_args())
    path = args.pop("report")
    if any(v is not None and v <= 0 for k, v in args.items() if k != "require_split"):
        parser.error("limits must be positive")
    try:
        result = evaluate(json.loads(path.read_bytes(), parse_float=finite, parse_constant=finite), **args)
    except (OSError, ValueError, KeyError, TypeError) as error:
        result = dict(passed=False, failures=[f"invalid or incomplete report: {error}"])
    print(json.dumps(result, indent=2))
    sys.exit(0 if result["passed"] else 1)
