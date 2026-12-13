"""Bounded file reader and acknowledged checkpoint for correlated log shippers."""
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
import ssl
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPRedirectHandler, HTTPSHandler, Request, build_opener

BATCH_SIZE = 128


def read_batch(log, parse, max_line, batch_size=BATCH_SIZE, *, with_offset=False):
    entries, skipped = [], 0
    for _ in range(batch_size):
        start = log.tell()
        raw = log.readline(max_line + 1)
        if not raw:
            break
        if len(raw) > max_line:
            # Drain long physical lines in bounded chunks so their suffix cannot be parsed as a separate record.
            tail = raw
            while tail and not tail.endswith(b"\n"):
                tail = log.readline(max_line)
            if not tail:
                log.seek(start)
                break
            skipped += 1
            continue
        if not raw.endswith(b"\n"):
            log.seek(start)
            break
        try:
            row = parse(raw, start) if with_offset else parse(raw)
        except (UnicodeError, ValueError, OverflowError, RecursionError, OSError):
            row = None
        if row is None:
            skipped += 1
        else:
            entries.append(row)
    return entries, skipped


def position(stat, offset):
    return {"device": stat.st_dev, "inode": stat.st_ino, "offset": offset}


def resume(log, checkpoint):
    stat = os.fstat(log.fileno())
    offset = checkpoint.get("offset", 0)
    if 0 <= offset <= stat.st_size and checkpoint == position(stat, offset):
        log.seek(offset)


def save_checkpoint(path, stat, offset):
    fd, pending = tempfile.mkstemp(prefix=path.name + ".", dir=path.parent)
    try:
        with os.fdopen(fd, "w") as handle:
            json.dump(position(stat, offset), handle)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(pending, path)
    finally:
        Path(pending).unlink(missing_ok=True)


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def ingest_headers(path):
    headers = {"Content-Type": "application/json"}
    if path is not None:
        if not path.is_file():
            raise ValueError("invalid ingest token file")
        with path.open("rb") as file:
            value = file.read(257)
        if len(value) > 256 or not re.fullmatch(rb"[A-Za-z0-9_-]{32,128}", value.strip()):
            raise ValueError("invalid ingest token file")
        headers["Authorization"] = "Bearer " + value.strip().decode("ascii")
    return headers


def post(url, entries, headers, open_request):
    data = json.dumps({"entries": entries}, ensure_ascii=False).encode("utf-8")
    request = Request(url, data, headers)
    with open_request(request, timeout=15) as response:
        if response.status != 200 or response.read(3) != b"ok":
            raise RuntimeError("collector did not acknowledge the log batch")


def ship(args, endpoint, parse, max_line, batch_size):
    state = args.checkpoint or args.log.with_name(args.log.name + ".mini-apm.cursor.json")
    checkpoint = json.loads(state.read_text()) if state.exists() else {}
    url = args.collector.rstrip("/") + endpoint
    headers = ingest_headers(args.token_file)
    handlers = [NoRedirect()]
    if args.ca_file is not None:
        handlers.append(HTTPSHandler(context=ssl.create_default_context(cafile=str(args.ca_file))))
    open_request = build_opener(*handlers).open
    while True:
        try:
            log = args.log.open("rb")
        except FileNotFoundError:
            if not args.follow:
                raise
            time.sleep(0.5)
            continue
        with log:
            resume(log, checkpoint)
            while True:
                stat = os.fstat(log.fileno())
                start = log.tell()
                if start > stat.st_size:
                    log.seek(0)
                    start = 0
                if getattr(args, "format", None) == "text":
                    from _text_log import read_text_batch
                    entries, skipped = read_text_batch(log, args, max_line, batch_size)
                else:
                    entries, skipped = read_batch(log, parse, max_line, batch_size,
                                                  with_offset=endpoint == "/v1/application-logs")
                end = log.tell()
                if end != start:
                    # Freeze the bounded batch until acknowledged. In particular,
                    # an appended line cannot change a retried multiline event.
                    while entries:
                        try:
                            post(url, entries, headers, open_request)
                            break
                        except (URLError, TimeoutError, HTTPException) as error:
                            retryable = not isinstance(error, HTTPError) or error.code in (408, 429, 500, 502, 503, 504)
                            if isinstance(error, URLError) and isinstance(error.reason, ssl.SSLCertVerificationError):
                                retryable = False
                            if not args.follow or not retryable:
                                raise
                            print("log delivery unavailable; retrying", file=sys.stderr, flush=True)
                            time.sleep(1)
                    save_checkpoint(state, stat, end)
                    checkpoint = position(stat, end)
                    print(f"logs sent={len(entries)} skipped={skipped}", flush=True)
                    continue
                if not args.follow:
                    return
                try:
                    current = args.log.stat()
                    if (current.st_dev, current.st_ino) != (stat.st_dev, stat.st_ino):
                        break
                except FileNotFoundError:
                    pass
                time.sleep(0.25)


def cli_options(parser, description):
    parser.add_argument("log", type=Path, help=description)
    parser.add_argument("--collector", default=os.environ.get("MINI_COLLECTOR", "https://127.0.0.1:7072"))
    parser.add_argument("--token-file", type=Path, default=os.environ.get("MINI_INGEST_TOKEN_FILE"),
                        help="Bearer credential file (default: MINI_INGEST_TOKEN_FILE)")
    parser.add_argument("--ca-file", type=Path, default=os.environ.get("MINI_COLLECTOR_CA_FILE"),
                        help="Collector CA PEM (default: MINI_COLLECTOR_CA_FILE or system trust)")
    parser.add_argument("--checkpoint", type=Path, help="cursor file (default: beside the log)")
    parser.add_argument("--follow", action="store_true", help="keep forwarding appended logs")


def run_cli(parser, args, endpoint, parse, max_line, batch_size=BATCH_SIZE):
    try:
        ship(args, endpoint, parse, max_line, batch_size)
    except KeyboardInterrupt:
        return
    except (OSError, ValueError, RuntimeError) as error:
        parser.exit(1, f"log shipping failed: {error}\n")
