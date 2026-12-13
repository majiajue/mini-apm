#!/usr/bin/env python3
"""Read a local rotation run without opening its database or contacting the server."""
import argparse
import json
import os
from pathlib import Path
import time


def alive(pid):
    if not isinstance(pid, int) or pid <= 0:
        return False
    if os.name != "posix":
        return None
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return None
    return True


def inspect(directory):
    # result.json is atomically published before the last progress update.
    receipt = (directory / "result.json").is_file()
    path = directory / ("result.json" if receipt else "progress.json")
    with path.open() as stream:
        state = json.load(stream)
        age = max(0, time.time() - os.fstat(stream.fileno()).st_mtime)
    phase = state["phase"]
    report = {k: state[k] for k in (
        "phase", "startedAt", "plannedRotationAt", "rotationPublishedAt", "plannedEndAt",
        "elapsedSeconds", "peakRssMiB", "statusSamples", "loadPassed", "statusPassed",
        "countsPassed", "real500ExitCode", "error") if k in state}
    report["receipt"] = receipt
    report["errors"] = {
        key: sum(n for code, n in stream["responses"].items() if code != "200")
        for key, stream in state.get("streams", {}).items()
    }
    if receipt:
        passed = (phase == "finished"
                  and all(state.get(k) is True for k in ("loadPassed", "statusPassed", "countsPassed"))
                  and not any(report["errors"].values())
                  and (not state.get("completionRequested") or "real500ExitCode" in state)
                  and state.get("real500ExitCode", 0) == 0)
        return {**report, "status": "passed" if passed else "failed"}, 0 if passed else 1
    if phase not in ("starting", "running", "load-finished"):
        return {**report, "status": "incomplete"}, 1

    report["ageSeconds"] = round(age, 1)
    # The collector is expected to exit before the completion script runs.
    processes = ["pid", "collectorPid"] if phase == "running" else ["pid"]
    report["alive"] = {key: alive(state.get(key)) for key in processes}
    grace = max(300, 3 * state.get("sampleSeconds", 10))
    if False in report["alive"].values():
        return {**report, "status": "interrupted"}, 1
    if age > grace:
        return {**report, "status": "stale"}, 1
    return {**report, "status": "pending"}, 2


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    try:
        result, code = inspect(parser.parse_args().directory)
    except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError) as exc:
        result, code = {"status": "unreadable", "error": type(exc).__name__}, 1
    print(json.dumps(result, indent=2))
    raise SystemExit(code)
