#!/usr/bin/env python3
"""dead-share.py [--inside] MOUNT... -- COMMAND...: runs COMMAND where every path below each MOUNT never answers.

It stands for a network share whose host is gone: a call on such a path (stat, open, list, chdir) neither works nor fails,
it waits. Each MOUNT is an empty folder that becomes a FUSE file system nobody serves. It lives in a mount namespace of the
command, so nothing is left behind when the command ends, and no root is needed.

--inside: COMMAND starts in the first MOUNT, which answers (it is an empty folder) until then. For a share that dies while a
program is in it.

Linux with /dev/fuse and unprivileged user namespaces. Where one is missing it exits 77 and says which (a test skips).
"""

import errno
import os
import select
import struct
import sys
import threading

SKIP = 77
FUSE_LOOKUP, FUSE_FORGET, FUSE_GETATTR, FUSE_STATFS, FUSE_INIT = 1, 2, 3, 17, 26
FUSE_OPENDIR, FUSE_READDIR, FUSE_RELEASEDIR, FUSE_ACCESS = 27, 28, 29, 34
FUSE_BATCH_FORGET = 42


def answer(fd, unique, error=0, body=b""):
    os.write(fd, struct.pack("<IiQ", 16 + len(body), -error, unique) + body)


def attributes():
    """struct fuse_attr_out of an empty folder; not kept by the kernel, so each look asks again."""
    head = struct.pack("<QII", 0, 0, 0)
    numbers = struct.pack("<QQQQQQIII", 1, 0, 0, 0, 0, 0, 0, 0, 0)
    return head + numbers + struct.pack("<IIIIIII", 0o040755, 2, 0, 0, 0, 4096, 0)


def serve(fd, dead):
    """Answers as an empty folder until `dead` is set; from then on nobody reads the requests."""
    while True:
        # Looked at before the read: a request that was read and has no answer cannot be interrupted, not even by a kill.
        select.select([fd], [], [])
        if dead.is_set():
            return
        request = os.read(fd, 1 << 17)
        _, opcode, unique = struct.unpack_from("<IIQ", request)
        if opcode == FUSE_INIT:
            body = struct.pack("<IIIIHHIIHHI28x", 7, 31, 1 << 16, 0, 12, 9, 1 << 16, 1, 0, 0, 0)
            answer(fd, unique, body=body)
        elif opcode == FUSE_GETATTR:
            answer(fd, unique, body=attributes())
        elif opcode == FUSE_OPENDIR:
            answer(fd, unique, body=struct.pack("<QII", 0, 0, 0))
        elif opcode in (FUSE_READDIR, FUSE_RELEASEDIR, FUSE_ACCESS):
            answer(fd, unique)
        elif opcode == FUSE_STATFS:
            answer(fd, unique, body=bytes(80))
        elif opcode in (FUSE_FORGET, FUSE_BATCH_FORGET):
            continue
        else:
            answer(fd, unique, errno.ENOENT if opcode == FUSE_LOOKUP else errno.ENOSYS)


def skip(why):
    print(f"dead-share: {why}", file=sys.stderr)
    sys.exit(SKIP)


def mount(folder):
    import ctypes

    fd = os.open("/dev/fuse", os.O_RDWR)
    options = f"fd={fd},rootmode=40000,user_id=0,group_id=0"
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.mount(b"dead-share", os.fsencode(folder), b"fuse", 0, options.encode()) != 0:
        skip(f"cannot mount: {os.strerror(ctypes.get_errno())}")
    return fd


def main():
    args = sys.argv[1:]
    inside = args[:1] == ["--inside"]
    if inside:
        args = args[1:]
    if "--" not in args:
        sys.exit(__doc__)
    split = args.index("--")
    folders, command = args[:split], args[split + 1 :]
    if os.environ.get("DEAD_SHARE_INSIDE") != "1":
        if not os.access("/dev/fuse", os.R_OK | os.W_OK):
            skip("no /dev/fuse here")
        os.environ["DEAD_SHARE_INSIDE"] = "1"
        # The probe says whether a namespace may be made: its own exit code would be the command's.
        if os.spawnvp(os.P_WAIT, "unshare", ["unshare", "-Urm", "true"]) != 0:
            skip("no unprivileged user namespaces here")
        os.execvp("unshare", ["unshare", "-Urm", sys.executable, os.path.abspath(__file__), *sys.argv[1:]])
    del os.environ["DEAD_SHARE_INSIDE"]
    fds = [mount(folder) for folder in folders]
    if inside:
        dead = threading.Event()
        threading.Thread(target=serve, args=(fds[0], dead), daemon=True).start()
        os.chdir(folders[0])
        os.environ["PWD"] = os.path.abspath(folders[0])
        dead.set()
    # The devices stay open here: a closed one would make the calls fail instead of wait. The command does not get them.
    sys.exit(os.waitstatus_to_exitcode(os.waitpid(os.posix_spawnp(command[0], command, os.environ), 0)[1]))


main()
