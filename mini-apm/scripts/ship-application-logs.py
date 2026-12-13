#!/usr/bin/env python3
"""Forward all application levels from Logstash JSON Lines or plain UTF-8 text, with or without a span."""
import argparse
from _application_log import MAX_LINE, parse_record
from _log_shipping import cli_options, run_cli


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    cli_options(parser, "application log file")
    parser.add_argument("--format", choices=("jsonl", "text"), default="jsonl")
    parser.add_argument("--multiline", choices=("auto", "timestamp", "off"),
                        help="text framing: stack traces (default), timestamp starts, or single lines")
    parser.add_argument("--service", required=True)
    parser.add_argument("--instance", required=True)
    parser.add_argument("--logger-prefix", action="append",
                        help="Include only these logger prefixes (default: all)")
    args = parser.parse_args()
    if args.multiline and args.format != "text":
        parser.error("--multiline requires --format text")
    args.multiline = args.multiline or "auto"
    for value in [args.service, args.instance, *(args.logger_prefix or [])]:
        if not value.strip() or not value.isprintable() or len(value.encode()) > 256:
            parser.error("service, instance and prefixes must be printable and 1–256 bytes")
    prefixes = tuple(args.logger_prefix or [""])
    if args.checkpoint is None:
        args.checkpoint = args.log.with_name(args.log.name + ".mini-apm.application.cursor.json")

    def parse(raw, offset):
        return parse_record(raw, prefixes, args.service, args.instance, offset)

    run_cli(parser, args, "/v1/application-logs", parse, MAX_LINE, batch_size=32)


if __name__ == "__main__":
    main()
