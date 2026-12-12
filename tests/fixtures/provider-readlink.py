#!/usr/bin/python3
"""Report descriptor paths without lsof's escaping of backslashes and controls."""

import fcntl
import os
from pathlib import Path
import sys

if sys.platform == "darwin" and sys.argv[1:] == ["/proc/self/fd/3"]:
    # Darwin F_GETPATH returns the open file's physical path, not a fresh
    # pathname lookup. This preserves the descriptor-containment race tests.
    path = fcntl.fcntl(3, 50, bytes(1024)).split(b"\0", 1)[0]
    sys.stdout.buffer.write(path + b"\n")
else:
    native = Path(__file__).with_name("readlink-native")
    os.execv(native, [str(native), *sys.argv[1:]])
