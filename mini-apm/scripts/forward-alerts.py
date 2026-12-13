#!/usr/bin/env python3
"""Forward one tenant's alert transitions to independent HTTPS webhooks, with durable receipts."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from dataclasses import dataclass
from http.client import HTTPException
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import sqlite3
import ssl
import sys
import threading
import time
from urllib.error import HTTPError
from urllib.parse import urlencode, urlsplit
from urllib.request import build_opener, HTTPSHandler, Request

from _log_shipping import NoRedirect, ingest_headers


def https_client(ca):
    return build_opener(NoRedirect(), HTTPSHandler(context=ssl.create_default_context(cafile=ca)))


def deliver(client, webhook, event, key, record, check=None):
    request = Request(webhook, json.dumps(event, ensure_ascii=False).encode(),
                      {"Content-Type": "application/json", "Idempotency-Key": key})
    for attempt in range(4):
        if check is not None and not check():
            return False
        try:
            with client.open(request, timeout=10) as reply:
                if 200 <= reply.status < 300:
                    record(reply.status, attempt + 1)
                    return True
                raise RuntimeError("unexpected webhook response")
        except HTTPError as error:
            error.close()
            record(error.code, attempt + 1)
            if error.code not in (408, 429) and error.code < 500:
                raise
        except (OSError, HTTPException):
            record(0, attempt + 1)
        if attempt < 3:
            time.sleep(2 ** attempt)
    raise RuntimeError("delivery retry limit reached")


@dataclass
class Route:
    name: str
    webhook: str
    ca: object
    match: dict
    minutes: int = 0
    schedule: object = None

    def accepts(self, event):
        return all(event.get(field) in values for field, values in self.match.items())


def check_url(url):
    parsed = urlsplit(url)
    if (parsed.scheme != "https" or not parsed.hostname or parsed.username is not None
            or parsed.fragment or parsed.port == 0 or any(c.isspace() for c in url)):
        raise ValueError("invalid endpoint")


def routes(args):
    if args.collector:
        check_url(args.collector)
    if args.webhook_file:
        url = args.webhook_file.read_text().strip()
        check_url(url)
        return [Route("default", url, args.webhook_ca, {})]
    path = args.routes_file
    config = json.loads(path.read_text())
    if set(config) != {"tenant", "receivers"} or config["tenant"] != args.tenant:
        raise ValueError("invalid tenant")
    entries = config["receivers"]
    if not isinstance(entries, list) or not 1 <= len(entries) <= 8:
        raise ValueError("expected 1 to 8 receivers")
    result = []
    endpoints = set()

    def endpoint(file):
        url = (path.parent / file).read_text().strip()
        check_url(url)
        if url in endpoints:
            raise ValueError("duplicate endpoint")
        endpoints.add(url)
        return url

    for entry in entries:
        if set(entry) - {"name", "webhookFile", "webhookCa", "match", "escalateAfterMinutes", "rotation"}:
            raise ValueError("unknown receiver field")
        name, match = entry["name"], entry["match"]
        if not re.fullmatch(r"[a-zA-Z0-9._-]{1,64}", name):
            raise ValueError("invalid receiver name")
        if not isinstance(match, dict) or set(match) - {"ruleId", "severity", "service", "instance", "metric", "consumerGroup", "topic", "device"}:
            raise ValueError("invalid match field")
        for values in match.values():
            if (not isinstance(values, list) or not values or
                    not all(isinstance(v, str) and v.strip() and v != "*" for v in values)):
                raise ValueError("expected a list of exact values")
        if any(r.name == name for r in result):
            raise ValueError("duplicate receiver")
        if ("rotation" in entry) == ("webhookFile" in entry):
            raise ValueError("expected either webhookFile or rotation")
        schedule = None
        if "rotation" in entry:
            from _on_call import Schedule
            members = {}
            roster = entry["rotation"]["members"]
            if not isinstance(roster, list) or not 1 <= len(roster) <= 32:
                raise ValueError("expected 1 to 32 rotation members")
            for member in roster:
                if set(member) != {"name", "webhookFile"}:
                    raise ValueError("invalid member")
                label = member["name"]
                if not re.fullmatch(r"[a-zA-Z0-9._-]{1,64}", label) or label in members:
                    raise ValueError("invalid member name")
                members[label] = endpoint(member["webhookFile"])
            schedule = Schedule(entry["rotation"], members)
            url = None
        else:
            url = endpoint(entry["webhookFile"])
        ca = path.parent / entry["webhookCa"] if "webhookCa" in entry else args.webhook_ca
        minutes = entry.get("escalateAfterMinutes", 0)
        if "escalateAfterMinutes" in entry and (type(minutes) is not int or not 1 <= minutes <= 10080):
            raise ValueError("invalid escalation delay")
        result.append(Route(name, url, ca, match, minutes, schedule))
    return result


def history(args):
    if not 1 <= args.history <= 1000:
        raise ValueError("history limit must be 1 to 1000")
    with closing(sqlite3.connect(args.state.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        for row in db.execute("""
            SELECT at_ms AS atMs, receiver, event_id AS eventId, phase, attempt, http_status AS httpStatus
            FROM attempts WHERE tenant=? ORDER BY seq DESC LIMIT ?
        """, (args.tenant, args.history)):
            print(json.dumps(dict(row)))


def get_page(args, collector, headers, params):
    url = args.collector.rstrip("/") + "/api/alerts?" + urlencode(params)
    with collector.open(Request(url, headers=headers), timeout=15) as reply:
        page = json.load(reply)
    if page.get("tenant") != args.tenant:
        raise RuntimeError("wrong tenant or unsupported collector")
    return page


def release(db, stream, event_id):
    db.execute("DELETE FROM assigned WHERE stream=? AND event_id=?", (stream, event_id))
    db.execute("DELETE FROM escalated WHERE stream=? AND event_id=?", (stream, event_id))


def send_event(args, db, receiver, route, stream, event, failed, check=None):
    event["tenant"] = args.tenant
    identity = [args.tenant, event["id"], event["status"]]
    if route.minutes:
        event["escalateAfterMinutes"] = route.minutes
        identity.extend(["escalation", stream])
    key = hashlib.sha256(json.dumps(identity).encode()).hexdigest()
    if not route.minutes and db.execute("SELECT 1 FROM delivered WHERE stream=? AND key=?", (stream, key)).fetchone():
        return 0

    webhook, label = route.webhook, route.name
    opening = event["status"] in ("firing", "escalated")
    if route.schedule:
        if opening:
            member = route.schedule.at(event["notifyAtMs"])
        else:
            owner = db.execute("SELECT member FROM assigned WHERE stream=? AND event_id=?",
                               (stream, event["id"])).fetchone()
            if not owner:
                # Never send a recovery to someone who missed the opening.
                return 0
            member = owner[0]
        if member in failed:
            return 0
        webhook = route.schedule.members.get(member)
        if not webhook:
            # A removed member must not silently redirect an old incident.
            failed.add(member)
            return 0
        event["onCall"] = {"rotation": route.name, "member": member}
        label += "/" + member

    def record(status, attempt):
        # Log only the outcome. Commit a success with its receipt in one transaction.
        with db:
            seq = db.execute("""
                INSERT INTO attempts(at_ms,tenant,receiver,event_id,phase,attempt,http_status)
                VALUES (?,?,?,?,?,?,?)
            """, (time.time_ns() // 1_000_000, args.tenant, label, event["id"],
                  event["status"], attempt, status)).lastrowid
            if seq > 10_000:
                db.execute("DELETE FROM attempts WHERE seq<=?", (seq - 10_000,))
            if 200 <= status < 300:
                if not route.minutes:
                    due = event.get("notifyAtMs", event["changedAtMs"])
                    db.execute("INSERT OR IGNORE INTO delivered VALUES (?,?,?)", (stream, key, due))
                elif event["status"] == "escalated":
                    db.execute("INSERT OR IGNORE INTO escalated VALUES (?,?)", (stream, event["id"]))
                if route.schedule and opening:
                    db.execute("INSERT INTO assigned VALUES (?,?,?)", (stream, event["id"], member))
                elif not opening and (route.minutes or route.schedule):
                    release(db, stream, event["id"])

    try:
        return int(deliver(receiver, webhook, event, key, record, check))
    except (HTTPException, OSError, RuntimeError):
        if not route.schedule:
            raise
        # A failed shift must not prevent the next member receiving new alerts.
        # Keep the watermark unchanged, replaying only unreceipted deliveries.
        failed.add(member)
        return 0


def escalate(args, db, collector, receiver, route, stream, stop):
    failed = set()
    headers = ingest_headers(args.token_file)

    def read(**params):
        page = get_page(args, collector, headers, dict(view="escalations", minutes=route.minutes, **params))
        if page.get("minutes") != route.minutes or "nextCursor" not in page:
            raise RuntimeError("unsupported escalation API")
        return page

    def send(event):
        # A page may be stale by the time a previous webhook finishes. Check
        # again before each attempt, including retries after a receiver outage.
        def current():
            if stop.is_set():
                return False
            rows = read(ids=event["id"])["events"]
            return any(row["id"] == event["id"] and row["status"] == event["status"]
                       and route.accepts(row) for row in rows)
        return send_event(args, db, receiver, route, stream, event, failed, current)

    sent = 0
    after = ""
    # Only follow up incidents this endpoint received. Keep receipts through
    # acknowledgement and process restarts, until the terminal delivery succeeds.
    while not stop.is_set():
        ids = [row[0] for row in db.execute("""
            SELECT event_id FROM escalated WHERE stream=? AND event_id>? ORDER BY event_id LIMIT 100
        """, (stream, after))]
        if not ids:
            break
        after = ids[-1]
        for event in read(ids=",".join(ids))["events"]:
            if event["status"] not in ("resolved", "closed") or event["id"] not in ids:
                continue
            if route.accepts(event):
                sent += send(event)
            else:
                with db:
                    release(db, stream, event["id"])

    after = ""
    while not stop.is_set():
        page = read(after=after, limit=100)
        for event in page["events"]:
            if stop.is_set():
                return sent
            if event["status"] != "escalated" or not route.accepts(event):
                continue
            if not db.execute("SELECT 1 FROM escalated WHERE stream=? AND event_id=?",
                              (stream, event["id"])).fetchone():
                sent += send(event)
        after = page["nextCursor"]
        if not after:
            break
    if failed:
        raise RuntimeError("undelivered rotation escalation")
    return sent


def forward(args, db, collector, receiver, route, stream, stop):
    since = db.execute("SELECT since_ms FROM progress WHERE stream=?", (stream,)).fetchone()[0]
    params = {"view": "changes", "delivery": 1, "limit": 100, "fromMs": since}
    failed = set()
    headers = ingest_headers(args.token_file)
    sent = 0
    while True:
        page = get_page(args, collector, headers, params)
        params["toMs"] = page["toMs"]
        for event in page["changes"]:
            if stop.is_set():
                return sent
            due = event.get("notifyAtMs", event["changedAtMs"])
            params.update(fromMs=due, after=event.pop("marker"))
            if not route.accepts(event):
                if route.schedule and event["status"] in ("resolved", "closed"):
                    with db:
                        release(db, stream, event["id"])
                continue
            sent += send_event(args, db, receiver, route, stream, event, failed)
        if not page["hasMore"]:
            break
    if failed:
        raise RuntimeError("undelivered rotation notification")
    # Rescan the last five minutes for commits concurrent with a poll.
    cutoff = max(since, page["toMs"] - 300_000)
    with db:
        db.execute("UPDATE progress SET since_ms=max(since_ms,?) WHERE stream=?", (cutoff, stream))
        db.execute("DELETE FROM delivered WHERE stream=? AND changed_ms<?", (stream, cutoff))
    return sent


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--collector")
    parser.add_argument("--tenant", required=True)
    parser.add_argument("--token-file", type=Path, help="Collector query token")
    parser.add_argument("--ca-file", type=Path)
    destination = parser.add_mutually_exclusive_group()
    destination.add_argument("--webhook-file", type=Path, help="File containing an HTTPS URL")
    destination.add_argument("--routes-file", type=Path, help="Tenant-scoped JSON receiver configuration")
    parser.add_argument("--webhook-ca", type=Path)
    parser.add_argument("--state", type=Path)
    parser.add_argument("--preview-at", help="Preview duty at now or an ISO time with UTC offset, offline")
    parser.add_argument("--since-ms", type=int, help="Initial inclusive timestamp, default now")
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--history", type=int, help="Show last N delivery attempts from local state and exit")
    args = parser.parse_args()
    if args.preview_at is not None:
        if not args.routes_file or args.history is not None:
            parser.error("preview requires --routes-file and cannot be combined with history")
        try:
            from _on_call import instant
            ms = time.time_ns() // 1_000_000 if args.preview_at == "now" else instant(args.preview_at)
            preview = [{"receiver": r.name, "member": r.schedule.at(ms),
                        "timeZone": r.schedule.zone.key, "escalateAfterMinutes": r.minutes}
                       for r in routes(args) if r.schedule]
            print(json.dumps({"tenant": args.tenant, "atMs": ms, "rotations": preview}))
            return 0
        except (ImportError, OSError, OverflowError, ValueError, TypeError, KeyError):
            parser.error("invalid preview time, timezone or routes")
    if not args.state:
        parser.error("delivery and history require --state")
    if args.history is not None:
        try:
            history(args)
            return 0
        except (sqlite3.Error, ValueError):
            parser.error("history requires a readable delivery state and a limit of 1 to 1000")
    if not args.collector or not args.token_file or not (args.routes_file or args.webhook_file):
        parser.error("delivery requires --collector, --token-file and one of --routes-file or --webhook-file")
    try:
        receivers = routes(args)
    except (ImportError, OSError, ValueError, TypeError, KeyError):
        parser.error("invalid or unreadable HTTPS receiver configuration")
    since = args.since_ms if args.since_ms is not None else time.time_ns() // 1_000_000
    os.umask(0o077)
    with closing(sqlite3.connect(args.state)) as db:
        db.executescript("""
            CREATE TABLE IF NOT EXISTS attempts(seq INTEGER PRIMARY KEY, at_ms INTEGER,
                tenant TEXT, receiver TEXT, event_id TEXT, phase TEXT, attempt INTEGER, http_status INTEGER);
            CREATE TABLE IF NOT EXISTS escalated(stream TEXT, event_id TEXT, PRIMARY KEY(stream,event_id));
            CREATE TABLE IF NOT EXISTS assigned(stream TEXT, event_id TEXT, member TEXT,
                                                 PRIMARY KEY(stream,event_id));
            CREATE TABLE IF NOT EXISTS progress(stream TEXT PRIMARY KEY, since_ms INTEGER);
            CREATE TABLE IF NOT EXISTS delivered(stream TEXT, key TEXT, changed_ms INTEGER,
                                                 PRIMARY KEY(stream,key));
        """)
    stop = threading.Event()
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, lambda *_: stop.set())

    def worker(route):
        # One connection and watermark per receiver. Never hold SQLite locks during HTTP.
        destination = ["rotation", route.name] if route.schedule else route.webhook
        identity = [args.collector, args.tenant, destination]
        if route.minutes:
            identity.append("escalation")
        stream = hashlib.sha256(json.dumps(identity).encode()).hexdigest()
        while not stop.is_set():
            try:
                with closing(sqlite3.connect(args.state, timeout=10)) as db:
                    if not route.minutes:
                        with db:
                            db.execute("INSERT OR IGNORE INTO progress VALUES (?,?)", (stream, since))
                    collector = https_client(args.ca_file)
                    receiver = https_client(route.ca)
                    while not stop.is_set():
                        poll = escalate if route.minutes else forward
                        count = poll(args, db, collector, receiver, route, stream, stop)
                        if count or args.once:
                            prefix = f"receiver={route.name} " if args.routes_file else ""
                            print(f"{prefix}delivered={count}", flush=True)
                        if args.once:
                            return 0
                        stop.wait(10)
            except (HTTPException, OSError, RuntimeError, ValueError, sqlite3.Error, KeyError, TypeError) as error:
                # Exception text can include private webhook URLs and response bodies.
                print("alert delivery failed", route.name, type(error).__name__,
                      getattr(error, "code", ""), file=sys.stderr, flush=True)
                if args.once:
                    return 1
                stop.wait(10)
        return 0

    with ThreadPoolExecutor(max_workers=len(receivers)) as pool:
        return max(pool.map(worker, receivers))


if __name__ == "__main__":
    sys.exit(main())
