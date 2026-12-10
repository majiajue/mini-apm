#!/usr/bin/env python3
"""Validate and atomically publish a versioned TLS bundle for the Collector."""
import argparse
import fcntl
import ipaddress
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


PEM_CERT = re.compile(rb"-----BEGIN CERTIFICATE-----\s+.+?\s+-----END CERTIFICATE-----", re.S)


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_limited(path, body, mode):
    with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, mode), "wb") as file:
        file.write(body)
        file.flush()
        os.fsync(file.fileno())


def read_limited(path, max_bytes):
    if not path.is_file():
        raise ValueError("TLS source must be a regular file")
    with path.open("rb") as file:
        data = file.read(max_bytes + 1)
    if not 1 <= len(data) <= max_bytes:
        raise ValueError("TLS source exceeds size limits")
    return data


def validate(args, stage):
    def run(*cmd, data=None):
        try:
            return subprocess.run([args.openssl, *cmd], input=data, capture_output=True,
                                  timeout=15, check=True).stdout
        except subprocess.CalledProcessError as error:
            raise ValueError(f"OpenSSL {cmd[0]} validation failed") from error

    chain = read_limited(args.chain, 256 * 1024)
    key = read_limited(args.key, 64 * 1024)
    certificates = PEM_CERT.findall(chain)
    if not certificates or PEM_CERT.sub(b"", chain).strip():
        raise ValueError("full chain must contain only PEM certificates with the leaf first")
    write_limited(stage / "fullchain.pem", chain, 0o644)
    write_limited(stage / "key.pem", key, 0o600)

    public = run("x509", "-noout", "-pubkey", data=certificates[0])
    key_public = run("pkey", "-passin", "pass:", "-pubout", data=key)
    if public != key_public:
        raise ValueError("leaf certificate and private key do not match")
    run("x509", "-noout", "-checkend", str(args.minimum_seconds), data=certificates[0])
    try:
        ipaddress.ip_address(args.name)
        flag = "-verify_ip"
    except ValueError:
        flag = "-verify_hostname"
    with tempfile.TemporaryDirectory() as temporary:
        leaf = Path(temporary) / "leaf.pem"
        leaf.write_bytes(certificates[0] + b"\n")
        verify = ["verify", "-CAfile", str(args.ca), "-purpose", "sslserver", flag, args.name]
        if len(certificates) > 1:
            intermediates = Path(temporary) / "intermediates.pem"
            intermediates.write_bytes(b"\n".join(certificates[1:]) + b"\n")
            verify.extend(("-untrusted", str(intermediates)))
        run(*verify, str(leaf))
    return run("x509", "-noout", "-fingerprint", "-sha256", data=certificates[0]).decode().strip()


def publish(args):
    args.directory.mkdir(parents=True, mode=0o700, exist_ok=True)
    revisions = args.directory / "revisions"
    revisions.mkdir(mode=0o700, exist_ok=True)
    for path in (args.directory, revisions):
        if path.is_symlink() or path.stat().st_mode & 0o077:
            raise ValueError("TLS bundle directories must be private and owned by the deployment account")
    fd = os.open(args.directory / ".publish.lock", os.O_CREAT | os.O_NOFOLLOW | os.O_RDWR, 0o600)
    with os.fdopen(fd, "rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        destination = revisions / args.revision
        if os.path.lexists(destination):
            raise ValueError("revision already exists")
        stage = Path(tempfile.mkdtemp(dir=revisions, prefix=".staging-"))
        with tempfile.TemporaryDirectory(dir=args.directory, prefix=".activate-") as activation:
            try:
                fingerprint = validate(args, stage)
                sync_directory(stage)
                stage.rename(destination)
                sync_directory(revisions)
                pointer = Path(activation) / "current"
                pointer.symlink_to(Path("revisions") / args.revision, target_is_directory=True)
                os.replace(pointer, args.directory / "current")
                sync_directory(args.directory)
                return fingerprint
            finally:
                if stage.exists():
                    shutil.rmtree(stage)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for flag in ("directory", "chain", "key", "ca"):
        p.add_argument("--" + flag, type=Path, required=True)
    p.add_argument("--revision", required=True)
    p.add_argument("--name", required=True, help="hostname/IP clients use")
    p.add_argument("--openssl", default="openssl")
    p.add_argument("--minimum-seconds", type=int, default=86400)
    args = p.parse_args()
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,79}", args.revision) or not 1 <= args.minimum_seconds <= 31_536_000:
        p.error("invalid revision or minimum remaining certificate lifetime")
    try:
        print(publish(args))
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        p.exit(1, f"bundle publication failed: {error}\n")


if __name__ == "__main__":
    main()
