#!/usr/bin/env python3
"""Offline backup, verification and restore of an embedded Rust Collector."""
import argparse
from contextlib import ExitStack
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys

DB = "mini-apm.duckdb"
MIB = 1024 * 1024


def require(ok, message):
    if not ok:
        raise ValueError(message)


def directory(path):
    require(stat.S_ISDIR(path.lstat().st_mode), f"expected a real directory: {path}")
    return path


def regular(path, limit=None):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, f"expected a private regular file: {path}")
    require(0 < info.st_size and (limit is None or info.st_size <= limit), f"invalid size: {path}")
    return info.st_size


def tenants(data):
    found = {}
    directory(data)
    if os.path.lexists(data / DB) or os.path.lexists(data / (DB + ".wal")):
        found["default"] = Path(DB)
    nested = data / "tenants"
    if os.path.lexists(nested):
        for item in sorted(directory(nested).iterdir()):
            directory(item)
            require(item.name != "default" and re.fullmatch("[a-z][a-z0-9-]{0,47}", item.name),
                    f"unexpected tenant: {item.name}")
            found[item.name] = item.relative_to(data) / DB
    require(found, "no tenant databases found")
    return found


def partitions(folder):
    manifest = directory(folder) / "manifest.json"
    regular(manifest, 4 * MIB)
    body = manifest.read_bytes()
    parts = json.loads(body)
    require(isinstance(parts, list), "invalid archive manifest")
    seen = set()
    for part in parts:
        hour, rows, size = part["hour"], part["rows"], part["bytes"]
        require(all(type(x) is int and x > 0 for x in (rows, size)), "invalid partition counts")
        require(type(hour) is int and 0 <= hour <= 253402300799999 // 3600000 and hour not in seen,
                "invalid or duplicate archive hour")
        seen.add(hour)
        generation = part["generation"]
        require(re.fullmatch("[a-fA-F0-9]{32}", generation), "expected managed archive generation")
        slices = part.get("slices", [])
        require(isinstance(slices, list) and len(slices) <= 12
                and all(type(x) is int and x > 0 for x in slices)
                and (not slices or sum(slices) == size), "invalid shard lengths")
        for i, expected in enumerate(slices or [size]):
            suffix = f"-{i}" if slices else ""
            path = folder / f"hour-{hour}-{generation}{suffix}.parquet"
            require(regular(path) == expected, f"truncated partition: {path}")
            yield path
    require(manifest.read_bytes() == body, "archive changed during backup")
    yield manifest


def transfer(source, destination=None):
    digest = hashlib.sha256()
    with ExitStack() as stack:
        target = None
        if destination:
            destination.parent.mkdir(parents=True, exist_ok=True)
            target = stack.enter_context(destination.open("xb"))
        while chunk := source.read(MIB):
            digest.update(chunk)
            if target:
                target.write(chunk)
        if target:
            target.flush()
            os.fsync(target.fileno())
    return digest.hexdigest()


def collect(data, archive, target=None):
    paths = tenants(data)
    handles, hashes = {}, {}
    with ExitStack() as stack:
        for tenant, rel in paths.items():
            path = data / rel
            regular(path)
            handle = stack.enter_context(path.open("rb"))
            # Hold the same descriptor through all copies. Closing another
            # descriptor for that inode would drop this process's POSIX lock.
            try:
                fcntl.lockf(handle, fcntl.LOCK_SH | fcntl.LOCK_NB)
            except BlockingIOError as exc:
                raise ValueError(f"stop the Collector before copying {tenant}") from exc
            require(not os.path.lexists(str(path) + ".wal"), f"recover WAL before copying {tenant}")
            handles[tenant] = handle
        for tenant, rel in paths.items():
            name = Path("data") / rel
            hashes[str(name)] = transfer(handles[tenant], target / name if target else None)
            if archive:
                for path in partitions(directory(archive) / tenant):
                    name = Path("archive") / tenant / path.name
                    with path.open("rb") as source:
                        hashes[str(name)] = transfer(source, target / name if target else None)
        require(paths == tenants(data), "tenant list changed")
    return {"version": 1, "managed": bool(archive), "tenants": sorted(paths), "sha256": hashes}


def sync_dir(folder):
    fd = os.open(folder, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    backup = commands.add_parser("backup")
    backup.add_argument("--data", type=Path, required=True)
    source = backup.add_mutually_exclusive_group(required=True)
    source.add_argument("--archive-root", type=Path)
    source.add_argument("--hot-only", action="store_true", help="Only for deployments without cold storage")
    backup.add_argument("--output", type=Path, required=True)
    for operation in ("verify", "restore"):
        command = commands.add_parser(operation)
        command.add_argument("--snapshot", type=Path, required=True)
        command.add_argument("--digest", required=True, help="Trusted SHA-256 printed at backup time")
        if operation == "restore":
            command.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    os.umask(0o077)
    expected = None
    if args.action == "backup":
        data, archive = args.data, args.archive_root
    else:
        inventory = directory(args.snapshot) / "snapshot.json"
        regular(inventory, 64 * MIB)
        body = inventory.read_bytes()
        require(hashlib.sha256(body).hexdigest() == args.digest, "snapshot inventory digest mismatch")
        expected = json.loads(body)
        data = args.snapshot / "data"
        archive = args.snapshot / "archive" if expected["managed"] else None

    stage = None
    if args.action != "verify":
        dest = args.output
        for folder in (data, archive):
            if folder:
                require(not dest.resolve().is_relative_to(folder.resolve()), "output inside source")
        dest.mkdir(mode=0o700)
        stage = dest / ".partial"
        stage.mkdir()
    report = collect(data, archive, stage)
    require(expected is None or expected == report, "snapshot payload mismatch")
    body = json.dumps(report, sort_keys=True, separators=(",", ":")).encode()
    require(len(body) <= 64 * MIB, "snapshot inventory too large")
    if stage:
        # Read the new files independently before publishing the directory.
        require(report == collect(stage / "data", stage / "archive" if archive else None),
                "copy verification failed")
        with (stage / "snapshot.json").open("xb") as stream:
            stream.write(body)
            stream.flush()
            os.fsync(stream.fileno())
        for path, _, _ in os.walk(stage, topdown=False):
            sync_dir(path)
        stage.rename(dest / "snapshot")
        sync_dir(dest)
        sync_dir(dest.parent)
    print(json.dumps(dict(action=args.action, tenants=report["tenants"], managed=report["managed"],
                          files=len(report["sha256"]), digest=hashlib.sha256(body).hexdigest())))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, KeyError) as exc:
        sys.exit(f"snapshot failed: {exc}")
