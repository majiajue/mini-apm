#!/usr/bin/env python3
"""Ship correlated Tomcat access log rows to the Rust Collector."""
import argparse
from datetime import datetime
import re

from _log_shipping import cli_options, run_cli

MAX_LINE = 4096
LINE = 4096
BATCH_SIZE = 128
LINE = re.compile(
    r"\[(?P<time>[^\]]+)\] (?P<method>[A-Z-]{1,16}) (?P<path>\S+) "
    r"(?P<status>[1-5][0-9]{2}) traceId=(?P<traceId>[0-9a-fA-F]{32}) "
    r"spanId=(?P<spanId>[0-9a-fA-F]{16})"
)


def parse(raw):
    match = LINE.fullmatch(raw.decode("utf-8").rstrip("\r\n"))
    if not match:
        return None
    row = match.groupdict()
    path = row["path"]
    if (len(path.encode("utf-8")) > 2048 or not (path.startswith("/") or path == "*")
            or any(c in "?#" or not c.isprintable() for c in path)):
        return None
    timestamp = int(datetime.strptime(row.pop("time"), "%d/%b/%Y:%H:%M:%S %z").timestamp()) * 1000
    if not 1 <= timestamp <= 253402300799999:
        return None
    row.update(timestamp=timestamp, status=int(row["status"]))
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    cli_options(parser, "Tomcat access log with mini.apm request attributes")
    run_cli(parser, parser.parse_args(), "/v1/request-logs", parse, MAX_LINE)


if __name__ == "__main__":
    main()
