from datetime import datetime
import hashlib
import json
import re

MAX_LINE = 128 * 1024
TRACE_ID = re.compile(r"[0-9a-fA-F]{32}")
SPAN_ID = re.compile(r"[0-9a-fA-F]{16}")
STAMP = re.compile(r"(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d{1,9}))?(Z|[+-]\d{2}:\d{2})")


def parse_record(raw, logger_prefixes, service=None, instance=None, offset=0):
    return parse_fields(json.loads(raw), logger_prefixes, service, instance, offset)


def parse_fields(data, logger_prefixes, service, instance, offset):
    if not isinstance(data, dict):
        return None
    level = data.get("level")
    if level not in ("TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"):
        return None
    if service is None and level != "ERROR":
        return None
    trace = data.get("mini.apm.trace_id")
    span = data.get("mini.apm.span_id")
    logger = data.get("logger_name")
    if service is None or trace is not None or span is not None:
        if not (isinstance(trace, str) and TRACE_ID.fullmatch(trace)
                and isinstance(span, str) and SPAN_ID.fullmatch(span)):
            return None
    if not (isinstance(logger, str) and logger.strip() and logger.startswith(logger_prefixes)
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
    row = {"traceId": trace, "spanId": span, "timestamp": timestamp,
           "level": level, "logger": logger, "message": message}
    if service is not None:
        # Stable byte offsets preserve repeated identical lines within one file.
        identity += json.dumps([service, instance, level, offset]).encode("utf-8")
        row.update(service=service, instance=instance)
    row["eventId"] = hashlib.sha256(identity).hexdigest()
    return row
