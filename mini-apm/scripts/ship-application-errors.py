#!/usr/bin/env python3
"""Ship correlated application ERROR records from Spring Boot Logstash JSON files."""
import argparse
from _application_log import MAX_LINE, parse_record as parse
from _log_shipping import cli_options, run_cli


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
