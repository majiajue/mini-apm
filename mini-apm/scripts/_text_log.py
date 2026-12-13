"""Plain UTF-8 application logs. Keep the file cursor at a logical event boundary."""

from datetime import datetime, timezone
import hashlib
import json
import os
import re
import time

from _application_log import parse_fields

DATE = re.compile(
    rb"^(\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:[.,]\d{1,9})?(?:Z|[+-]\d\d:?\d\d)?)(?=\s|$)"
)
THREAD = re.compile(rb"^\[[^\]\r\n]{1,128}\]\s+")
LEVEL = re.compile(rb"^\[?(TRACE|DEBUG|INFO|WARN(?:ING)?|ERROR|FATAL|CRITICAL)\]?(?=[\s:]|$)", re.I)
STACK = re.compile(
    rb"^(?:\s|Caused by:|Suppressed:|Traceback \(|\.\.\. \d+ more|(?:[\w$]+\.)*[\w$]*(?:Error|Exception|Throwable)(?:[:\s]|$))"
)
# Common Spring Boot and Logback prefixes. Do not treat arbitrary key=value
# fields as logger names, or strip them before collector-side redaction.
LOGGER = re.compile(
    r"^(?:\d+\s+---\s+)?(?:\[[^\]\n]{1,128}\]\s+){0,4}([\w.$/-]{1,256})(?:\s+-|\s*:)\s+"
)
TRACE = re.compile(r"\b(?:mini\.apm\.)?trace_?id\s*[=:]\s*([a-f0-9]{32})\b", re.I)
SPAN = re.compile(r"\b(?:mini\.apm\.)?span_?id\s*[=:]\s*([a-f0-9]{16})\b", re.I)


def parse_text(raw, prefixes, service, instance, offset, source):
    first, _, tail = raw.partition(b"\n")
    stamp = DATE.match(first)
    if stamp:
        value = stamp[1].decode().replace(",", ".")
        value = re.sub(r"([+-]\d\d)(\d\d)$", r"\1:\2", value)
        # Python 3.9 accepts only three or six fractional digits.
        value = re.sub(r"\.(\d+)", lambda m: "." + m[1][:3].ljust(3, "0"), value)
        dt = datetime.fromisoformat(value.replace("Z", "+00:00"))
        first = first[stamp.end() :].lstrip()
    else:
        dt = datetime.now(timezone.utc)
    level = LEVEL.match(first)
    if not level and (thread := THREAD.match(first)):
        if level := LEVEL.match(first[thread.end() :]):
            first = first[thread.end() :]
    severity = "INFO"
    if level:
        severity = level[1].decode().upper()
        severity = {"WARNING": "WARN", "CRITICAL": "FATAL"}.get(severity, severity)
        first = first[level.end() :].lstrip(b" :\t")
    header = first.decode("utf-8")
    trace, span = TRACE.search(header), SPAN.search(header)
    match = LOGGER.match(header)
    logger = match[1] if match and len(match[1].encode()) <= 256 else "stdout"
    # Retain ambiguous "name: value" pairs for key-based secret masking.
    strip_prefix = match and ("." in logger or "-" in match[0][match.end(1) :])
    message = (header[match.end() :] if strip_prefix else header) + "\n" + tail.decode("utf-8")
    data = {
        "@timestamp": dt.astimezone(timezone.utc).isoformat(),
        "level": severity,
        "logger_name": logger,
        "message": message,
    }
    if trace and span:
        data.update({"mini.apm.trace_id": trace[1], "mini.apm.span_id": span[1]})
    row = parse_fields(data, prefixes, service, instance, offset)
    if row:
        # Arrival time is not part of identity. Retrying timestamp-free output
        # must not create another row. Order tied, unlinked lines by offset.
        key = json.dumps([service, instance, source, offset]).encode()
        row["eventId"] = f"{offset:016x}" + hashlib.sha256(key + raw).hexdigest()[:48]
    return row


def read_text_batch(log, args, max_line, batch_size):
    entries, skipped = [], 0
    stat = os.fstat(log.fileno())
    source = (stat.st_dev, stat.st_ino)
    prefixes = tuple(args.logger_prefix or [""])
    follow = args.follow
    if follow:
        try:
            current = args.log.stat()
            follow = source == (current.st_dev, current.st_ino)
        except FileNotFoundError:
            pass
    for _ in range(batch_size):
        start = log.tell()
        raw = bytearray()
        oversized = False
        while True:
            pos = log.tell()
            line = log.readline(max_line + 1)
            if not line:
                if pos == start:
                    return entries, skipped
                # Wait for a quiet period before sealing a trailing stack.
                # No unacknowledged bytes are persisted in the checkpoint.
                if follow and time.time() - os.fstat(log.fileno()).st_mtime < 1:
                    log.seek(start)
                    return entries, skipped
                break
            if pos != start:
                new = DATE.match(line) if args.multiline == "timestamp" else not STACK.match(line)
                if new:
                    log.seek(pos)
                    break
            if len(raw) + len(line) > max_line:
                oversized = True
            if not oversized:
                raw.extend(line)
            if len(line) > max_line:
                while line and not line.endswith(b"\n"):
                    line = log.readline(max_line + 1)
            if follow and not line.endswith(b"\n"):
                log.seek(start)
                return entries, skipped
            if args.multiline == "off":
                break
        try:
            row = (
                None
                if oversized
                else parse_text(bytes(raw), prefixes, args.service, args.instance, start, source)
            )
        except (UnicodeError, ValueError, OverflowError, OSError):
            row = None
        if row is None:
            skipped += 1
        else:
            entries.append(row)
    return entries, skipped
