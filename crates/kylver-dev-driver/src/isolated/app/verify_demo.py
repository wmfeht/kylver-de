# SPDX-License-Identifier: MIT

import os
import stat
import sys
from contextlib import contextmanager


@contextmanager
def directory(path, parent=None):
    fd = os.open(path, os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
    try:
        yield fd
    finally:
        os.close(fd)


def matches(parent, name, data):
    fd = os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=parent)
    try:
        info = os.fstat(fd)
        return (stat.S_ISREG(info.st_mode) and info.st_size == len(data)
                and os.read(fd, len(data) + 1) == data)
    finally:
        os.close(fd)


def verify(root, expected):
    remaining = expected.copy()
    with directory(root) as base, directory("Projects", base) as projects:
        with os.scandir(projects) as entries:
            for entry in entries:
                data = remaining.pop(entry.name, None)
                if data is None or not matches(projects, entry.name, data):
                    sys.exit(1)
    if remaining:
        sys.exit(1)


files = {
    "Launch.txt": b"Launch Strata on Wayland.\n",
    "Notes.txt": b"Open this file in the preview pane.\n",
}
verify("/tmp/Demo", files)
if sys.argv[1] == "create":
    files["Report.txt"] = b""
elif sys.argv[1] == "rename":
    files["Brief.txt"] = files.pop("Launch.txt")
else:
    sys.exit(1)
verify("/tmp/Workspace", files)
