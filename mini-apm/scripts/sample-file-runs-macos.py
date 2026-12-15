#!/usr/bin/env python3
"""Count contiguous device runs of a regular test file on macOS without reading its contents."""
import argparse
import json
import os
import stat
import struct
import sys
import time


def sample(file):
    import fcntl
    # Darwin sys/fcntl.h: F_LOG2PHYS_EXT and struct log2phys, packed on 4 bytes.
    log2phys = struct.Struct("=Iqq")
    initial = os.fstat(file.fileno())
    if not stat.S_ISREG(initial.st_mode):
        raise ValueError("expected a regular file")
    offset = runs = unmapped = calls = 0
    previous_end = None
    while offset < initial.st_size:
        if calls >= 50_000:
            raise ValueError("mapping probe budget exhausted")
        size = min(64 << 20, initial.st_size - offset)
        query = log2phys.pack(0, size, offset)
        _, length, device = log2phys.unpack(fcntl.fcntl(file.fileno(), 65, query))
        calls += 1
        if length <= 0:
            raise ValueError("no mapping progress")
        length = min(length, size)
        # Includes sparse holes and delayed allocations on a live file.
        if device < 0:
            unmapped += length
            previous_end = None
        else:
            # Adjacent mappings may be returned separately. Count only breaks.
            if previous_end != device:
                runs += 1
            previous_end = device + length
        offset += length
    if os.fstat(file.fileno()).st_size != initial.st_size:
        raise ValueError("file resized during sampling, retry later")
    return dict(timestampMs=time.time_ns() // 1_000_000, fileBytes=initial.st_size,
                allocatedBytes=initial.st_blocks * 512, unmappedBytes=unmapped, runs=runs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file")
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("requires macOS F_LOG2PHYS_EXT")
    try:
        with open(args.file, "rb") as source:
            print(json.dumps(sample(source)))
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
