#!/usr/bin/env python3
"""Ship correlated application ERROR records from Spring Boot Logstash JSON files."""
import argparse
from datetime import datetime
import hashlib
import json
import re

from _log_shipping import cli_options, run_cli

MAX_LINE = 128 * 1024
TRACE_ID = re.compile(r"[0-9a-fA-F]{32}")
SPAN_ID = re.compile(r"[0-9a-fA-F]{16}")
STAMP = re.compile(r"(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d{1,9}))?(Z|[+-]\d{2}:\d{2})")


def parse(raw, logger_prefixes):
    data = json.loads(raw)
    if not isinstance(data, dict) or data.get("level") != "ERROR":
        return None
    trace = data.get("mini.apm.trace_id")
    span = data.get("mini.apm.span_id")
    logger = data.get("logger_name")
    if not (isinstance(trace, str) and TRACE_ID.fullmatch(trace)
            and isinstance(span, str) and SPAN_ID.fullmatch(span)
            and isinstance(logger, str) and logger.startswith(logger_prefixes)
            and len(logger.encode()) <= 256 and all(c.isprintable() for c in logger)):
        return None
    original_time = data.get("@timestamp")
    match = STAMP.fullmatch(original_time) if isinstance(original_time, str) else None
    if match is None:
        return None
    whole, fraction, zone = match.groups()
    wall = datetime.fromisoformat(whole + ("+00:00" if zone == "Z" else zone))
    timestamp = int(wall.timestamp()) * 1000 + int((fraction or "").ljust(3, "0")[:3])
    if not 1 <= timestamp <= 253402300799999:
        return None
    original_message = data.get("message")
    if not isinstance(original_message, str):
        return None
    clean = "".join(c for c in original_message if c.isprintable() or c in "\n\t").strip()
    message = clean.encode("utf-8")[:8192].decode("utf-8", errors="ignore")
    if not message:
        return None
    # Include the original precise timestamp and full, allowed message so visually truncated rows stay distinct.
    identity = json.dumps([trace, span, original_time, logger, original_message], ensure_ascii=False).encode("utf-8")
    return {"traceId": trace, "spanId": span, "eventId": hashlib.sha256(identity).hexdigest(),
            "timestamp": timestamp, "level": "ERROR", "logger": logger, "message": message}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    cli_options(parser, "Spring Boot Logstash JSON file")
    parser.add_argument("--logger-prefix", action="append", required=True,
                        help="Application logger prefix to include (repeat for multiple packages)")
    args = parser.parse_args()
    if any(not prefix.strip() for prefix in args.logger_prefix):
        parser.error("--logger-prefix must be non-empty")
    prefixes = tuple(args.logger_prefix)
    run_cli(parser, args, "/v1/application-errors", lambda raw: parse(raw, prefixes), MAX_LINE, batch_size=32)


if __name__ == "__main__":
    main()
