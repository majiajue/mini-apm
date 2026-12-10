#!/usr/bin/env python3
"""Archive 7072 audit JSONL into a versioned S3 Object Lock bucket."""
import argparse
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
import base64
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

FIELDS = frozenset(("timestampMs", "requestId", "tenant", "actor", "role", "category",
                    "method", "route", "phase", "status"))
ZERO_HASH = "0" * 64


class ArchiveError(RuntimeError):
    pass


class StorageUnavailable(ArchiveError):
    pass


def atomic_state(path, state):
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False) as file:
        pending = Path(file.name)
        try:
            json.dump(state, file, separators=(",", ":"))
            file.flush()
            os.fsync(file.fileno())
            os.replace(pending, path)
            directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
        finally:
            pending.unlink(missing_ok=True)


@contextmanager
def locked(directory):
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    if directory.stat().st_mode & 0o077:
        raise ArchiveError("state directory must be accessible only to its owner")
    fd = os.open(directory / "lock", os.O_CREAT | os.O_NOFOLLOW | os.O_RDWR, 0o600)
    with os.fdopen(fd, "rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def serialize_checksum(hex_digest):
    return base64.b64encode(bytes.fromhex(hex_digest)).decode("ascii")


def confirm(head, object_metadata, pending):
    if not head.get("VersionId") or head["VersionId"] == "null":
        raise ArchiveError("central object lacks a version ID")
    if head.get("ObjectLockMode") != "COMPLIANCE":
        raise ArchiveError("central object lacks COMPLIANCE retention")
    confirmed = datetime.fromisoformat(head["ObjectLockRetainUntilDate"].replace("Z", "+00:00"))
    needed = datetime.fromisoformat(pending["retain_until"])
    if confirmed < needed or confirmed <= datetime.now(timezone.utc):
        raise ArchiveError("central object retention is shorter than required")
    if (head.get("Metadata") != object_metadata
            or head.get("ContentLength") != pending["end"] - pending["start"]
            or head.get("ChecksumSHA256") != serialize_checksum(pending["digest"])):
        raise ArchiveError("central object differs from local audit chunk")


class S3:
    def __init__(self, args):
        self.args = args

    def call(self, method, *values):
        command = ["aws", "--no-cli-pager", "--output", "json", "--region", self.args.region]
        if self.args.profile:
            command.extend(("--profile", self.args.profile))
        command.extend(("s3api", method, "--bucket", self.args.bucket,
                        "--expected-bucket-owner", self.args.owner, *values))
        try:
            result = subprocess.run(command, capture_output=True, timeout=45, check=True)
        except subprocess.CalledProcessError as error:
            raise StorageUnavailable(f"S3 {method} failed (AWS CLI exit {error.returncode})") from None
        return json.loads(result.stdout) if result.stdout else {}

    def check_bucket(self):
        versioning = self.call("get-bucket-versioning")
        lock = self.call("get-object-lock-configuration")
        if (versioning.get("Status") != "Enabled"
                or lock.get("ObjectLockConfiguration", {}).get("ObjectLockEnabled") != "Enabled"):
            raise ArchiveError("destination must have versioning and Object Lock enabled")

    def put(self, key, body, metadata, pending):
        with tempfile.NamedTemporaryFile() as file:
            file.write(body)
            file.flush()
            try:
                self.call("put-object", "--key", key, "--body", file.name,
                          "--content-type", "application/x-ndjson", "--if-none-match", "*",
                          "--checksum-algorithm", "SHA256",
                          "--checksum-sha256", serialize_checksum(pending["digest"]),
                          "--metadata", json.dumps(metadata, separators=(",", ":")),
                          "--object-lock-mode", "COMPLIANCE",
                          "--object-lock-retain-until-date", pending["retain_until"])
            except (StorageUnavailable, subprocess.TimeoutExpired):
                # The PUT may have succeeded before its response was lost. The conditional
                # write cannot replace that version. Verify the object before moving the cursor.
                pass
        head = self.head(key)
        confirm(head, metadata, pending)
        return head["VersionId"]

    def head(self, key):
        return self.call("head-object", "--key", key, "--checksum-mode", "ENABLED")


def object_key(args, offset):
    return "/".join(part for part in (args.prefix, args.stream, f"{offset:020d}.jsonl") if part)


def destination(args):
    return [args.owner, args.region, args.bucket, args.prefix, args.stream]


def verify_chain(args, state_path, sink):
    state = json.loads(state_path.read_text())
    if state["target"] != destination(args):
        raise ArchiveError("state belongs to another archive target")
    at, previous, count = 0, ZERO_HASH, 0
    current_version = None
    while at < state["next"]:
        head = sink.head(object_key(args, at))
        fields = head["Metadata"]
        end = int(fields["end"])
        digest = fields["sha256"]
        if not at < end <= state["next"] or not re.fullmatch("[a-f0-9]{64}", digest):
            raise ArchiveError("invalid archived chunk boundary or digest")
        metadata = {"stream": args.stream, "start": str(at), "end": str(end), "sha256": digest,
                    "previous-sha256": previous}
        confirm(head, metadata, {"start": at, "end": end, "digest": digest,
                                 "retain_until": datetime.now(timezone.utc).isoformat()})
        current_version = head["VersionId"]
        at, previous, count = end, digest, count + 1
    if previous != state["previous"] or current_version != state.get("version"):
        raise ArchiveError("central archive does not match the confirmed checkpoint")
    return {"chunks": count, "confirmedBytes": at, "sha256": previous, "versionId": current_version}


def complete_chunk(source, limit):
    data = source.read(limit)
    end = data.rfind(b"\n") + 1
    if not end and len(data) == limit:
        raise ArchiveError("audit record exceeds chunk limit")
    return data[:end]


def validate(data):
    for line in data.split(b"\n")[:-1]:
        obj = json.loads(line)
        if not isinstance(obj, dict) or set(obj) != FIELDS:
            raise ArchiveError("source is not a recognized 7072 audit stream")
        if (not isinstance(obj["timestampMs"], int)
                or not isinstance(obj["requestId"], str)
                or obj["category"] not in ("login", "logout", "query", "management")
                or obj["phase"] not in ("start", "complete")):
            raise ArchiveError("source contains an invalid audit record")


def archive_one(args, state_path, sink):
    with args.source.open("rb") as source:
        info = os.fstat(source.fileno())
        identity = [info.st_dev, info.st_ino]
        target = destination(args)
        state = json.loads(state_path.read_text()) if state_path.exists() else {
            "file": identity, "target": target, "next": 0, "previous": ZERO_HASH, "pending": None,
        }
        if state["target"] != target:
            raise ArchiveError("state belongs to another archive target")
        if state["file"] != identity or info.st_size < state["next"]:
            raise ArchiveError("audit stream was replaced or truncated")
        source.seek(state["next"])
        pending = state["pending"]
        if pending:
            data = source.read(pending["end"] - pending["start"])
            if hashlib.sha256(data).hexdigest() != pending["digest"]:
                raise ArchiveError("pending audit bytes changed on disk")
        else:
            data = complete_chunk(source, args.chunk_bytes)
            if not data:
                return None
            validate(data)
            start = state["next"]
            pending = {
                "start": start, "end": start + len(data), "digest": hashlib.sha256(data).hexdigest(),
                "retain_until": (datetime.now(timezone.utc).replace(microsecond=0)
                                 + timedelta(days=args.retention_days, minutes=5)).isoformat(),
            }
            state["pending"] = pending
            atomic_state(state_path, state)

        key = object_key(args, pending["start"])
        metadata = {"stream": args.stream, "start": str(pending["start"]), "end": str(pending["end"]),
                    "sha256": pending["digest"], "previous-sha256": state["previous"]}
        version = sink.put(key, data, metadata, pending)
        state.update(next=pending["end"], previous=pending["digest"], version=version, pending=None)
        atomic_state(state_path, state)
        return {"key": key, "versionId": version, "offset": state["next"], "bytes": len(data),
                "sha256": state["previous"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--state-dir", type=Path, required=True)
    parser.add_argument("--stream", required=True, help="unique ID for one physical audit file")
    parser.add_argument("--bucket", required=True)
    parser.add_argument("--owner", required=True, help="expected AWS bucket owner account ID")
    parser.add_argument("--region", required=True)
    parser.add_argument("--prefix", default="apm-audit")
    parser.add_argument("--profile")
    parser.add_argument("--retention-days", type=int, required=True)
    parser.add_argument("--chunk-bytes", type=int, default=256 * 1024)
    parser.add_argument("--poll-seconds", type=int, default=60)
    parser.add_argument("--once", action="store_true", help="drain the currently complete lines and exit")
    parser.add_argument("--verify-only", action="store_true", help="verify remote chunks through the confirmed checkpoint")
    args = parser.parse_args()
    if (not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,79}", args.stream)
            or not re.fullmatch(r"[0-9]{12}", args.owner)
            or not 1 <= args.retention_days <= 3650
            or not 1 <= args.poll_seconds <= 3600
            or not 4096 <= args.chunk_bytes <= 8 * 1024**2):
        parser.error("invalid stream ID, bucket owner, retention or chunk size")

    sink = S3(args)
    try:
        with locked(args.state_dir):
            sink.check_bucket()
            checkpoint = args.state_dir / "checkpoint.json"
            if args.verify_only:
                print(json.dumps(verify_chain(args, checkpoint, sink)), flush=True)
                return
            delay = 5
            while True:
                try:
                    receipt = archive_one(args, checkpoint, sink)
                except (StorageUnavailable, subprocess.TimeoutExpired):
                    if args.once:
                        raise
                    print(f"archive status: S3 unavailable; retry in {delay}s; cursor retained", flush=True)
                    time.sleep(delay)
                    delay = min(delay * 2, 60)
                    continue
                delay = 5
                if receipt:
                    print(json.dumps(receipt), flush=True)
                elif args.once:
                    return
                else:
                    time.sleep(args.poll_seconds)
    except (ArchiveError, OSError, ValueError, subprocess.TimeoutExpired) as error:
        raise SystemExit(f"audit archive stopped: {error}")


if __name__ == "__main__":
    main()
