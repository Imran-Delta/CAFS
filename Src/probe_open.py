#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary
"""Probes for the OS-touching lines of `open` (Part 1 of io_engine.pseudo.md).

One claim per probe, one output line:  ID | claim | what the OS did.

  python3 -I probe_open.py              file probes only, no root needed
  python3 -I probe_open.py /dev/loopN   adds block-device probes (loop devices only)

Block-device probes need a loop device. Nothing is ever written to it, and any
device that is not a loop device is refused, so real partitions are safe.
  truncate -s 64M /tmp/cafs_probe.img
  sudo losetup --find --show /tmp/cafs_probe.img      (prints /dev/loopN)
  sudo python3 -I probe_open.py /dev/loopN
  sudo losetup -d /dev/loopN
Add --sector-size 4096 to the losetup line to see the sector probes change.
"""
import errno
import fcntl
import os
import shutil
import stat
import struct
import sys
import tempfile

BLKSSZGET, BLKPBSZGET, BLKGETSIZE64 = 0x1268, 0x127B, 0x80081272


def try_(fn):
    try:
        r = fn()
        return "ok" if r is None else f"ok ({r!r})"
    except OSError as e:
        return errno.errorcode.get(e.errno, str(e.errno))


def show(pid, claim, got):
    print(f"{pid} | {claim} | {got}")


tmp = tempfile.mkdtemp(prefix="cafs_probe_")
img = os.path.join(tmp, "img")
with open(img, "wb") as f:
    f.truncate(1 << 20)  # a 1 MiB image file

# open: mode and error mapping (steps 1 and 2)
fd = os.open(img, os.O_RDONLY)
show("P1", "a write on a read-only handle is refused by the OS (so the engine says ReadOnly itself)",
     try_(lambda: os.pwrite(fd, b"x", 0)))
os.close(fd)

show("P2", "a missing path (NotFound)",
     try_(lambda: os.close(os.open(os.path.join(tmp, "nope"), os.O_RDONLY))))

if os.geteuid() == 0:
    show("P3", "a file without permission (Permission)", "skipped: root ignores permissions, run as a normal user")
else:
    locked = os.path.join(tmp, "locked")
    open(locked, "wb").close()
    os.chmod(locked, 0)
    show("P3", "a file without permission (Permission)", try_(lambda: os.close(os.open(locked, os.O_RDWR))))

# open: what the path is (step 3)
show("P4", "a directory opened read-only", try_(lambda: os.close(os.open(tmp, os.O_RDONLY))))
show("P4", "a directory opened read-write", try_(lambda: os.close(os.open(tmp, os.O_RDWR))))
d = os.open(tmp, os.O_RDONLY)
st = os.fstat(d)
show("P4b", "a read-only directory handle still reports a size; is it a file or block device?",
     f"st_size={st.st_size} regular={stat.S_ISREG(st.st_mode)} block={stat.S_ISBLK(st.st_mode)} "
     f"pread={try_(lambda: os.pread(d, 1, 0))}")
os.close(d)

# open: the exclusive claim on a plain image file
a = os.open(img, os.O_RDWR | os.O_EXCL)
show("P5", "O_EXCL on a plain image file: a second exclusive open",
     try_(lambda: os.close(os.open(img, os.O_RDWR | os.O_EXCL))))
os.close(a)

a = os.open(img, os.O_RDWR)
b = os.open(img, os.O_RDWR)
fcntl.flock(a, fcntl.LOCK_EX | fcntl.LOCK_NB)
show("P6", "flock: a second handle asks for the lock while the first holds it",
     try_(lambda: fcntl.flock(b, fcntl.LOCK_EX | fcntl.LOCK_NB)))
os.close(a)
show("P6b", "flock: the same ask after the holder closed (the claim dies with the handle)",
     try_(lambda: fcntl.flock(b, fcntl.LOCK_EX | fcntl.LOCK_NB)))
os.close(b)

# open: size and sector sizes (steps 3 and 4)
fd = os.open(img, os.O_RDWR)
before = os.fstat(fd).st_size
os.truncate(img, 2 << 20)
show("P7", "fstat size on an image, and again after someone else resized it",
     f"before={before} after={os.fstat(fd).st_size}")
os.close(fd)

fd = os.open(img, os.O_RDONLY)
show("P8", "the sector-size ioctl on a plain file (so 4096 is the default)",
     try_(lambda: fcntl.ioctl(fd, BLKSSZGET, b"\0\0\0\0")))
os.close(fd)

shutil.rmtree(tmp)

# block-device probes
if len(sys.argv) > 1:
    real = os.path.realpath(sys.argv[1])
    if not (real.startswith("/dev/loop") and stat.S_ISBLK(os.stat(real).st_mode)):
        sys.exit(f"refused: {sys.argv[1]} is not a loop device (see the top of this file)")
    try:
        fd = os.open(real, os.O_RDONLY)
    except OSError as e:
        sys.exit(f"cannot open {real}: {errno.errorcode.get(e.errno)}; run with sudo")
    size = struct.unpack("Q", fcntl.ioctl(fd, BLKGETSIZE64, b"\0" * 8))[0]
    show("B1", "block device: fstat size versus the BLKGETSIZE64 ioctl",
         f"st_size={os.fstat(fd).st_size} ioctl={size}")
    logical = struct.unpack("i", fcntl.ioctl(fd, BLKSSZGET, b"\0" * 4))[0]
    physical = struct.unpack("I", fcntl.ioctl(fd, BLKPBSZGET, b"\0" * 4))[0]
    show("B2", "block device: logical and physical sector size", f"logical={logical} physical={physical}")
    os.close(fd)

    a = os.open(real, os.O_RDWR | os.O_EXCL)
    show("B3", "O_EXCL on a block device: a second exclusive open",
         try_(lambda: os.close(os.open(real, os.O_RDWR | os.O_EXCL))))
    show("B4", "a plain open while the claim is held",
         try_(lambda: os.close(os.open(real, os.O_RDWR))))
    os.close(a)
    show("B5", "an exclusive open after the holder closed",
         try_(lambda: os.close(os.open(real, os.O_RDWR | os.O_EXCL))))
