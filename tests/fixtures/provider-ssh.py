#!/usr/bin/python3
"""Adapt the simulated Linux provider without changing production shell scripts."""

import os
from pathlib import Path
import sys

bin_dir = Path(__file__).resolve().parent.parent
root = bin_dir.parent
args = sys.argv[1:]
if args:
    command = args[-1]
    # The prerequisite tests install their own read-path adapter and deliberately
    # remove timeout. Leave that adapter in charge of the trusted search path.
    if not (root / "read-path.py").exists():
        os.environ["SSHPOD_FIXTURE_TRUSTED_PATH"] = f"{bin_dir}:/usr/bin:/bin:/usr/sbin:/sbin"
        command = command.replace(
            "PATH=/usr/bin:/bin:/usr/sbin:/sbin", 'PATH="$SSHPOD_FIXTURE_TRUSTED_PATH"'
        )
    # macOS has descriptor nodes under /dev/fd; the dedicated readlink shim
    # asks F_GETPATH for the physical name that Linux exposes through procfs.
    command = command.replace("[ ! -d /proc/self/fd ]", "[ ! -d /dev/fd ]")
    command = command.replace("[ ! -f /proc/self/fd/3 ]", "[ ! -f /dev/fd/3 ]")
    args[-1] = command
os.execv(root / "ssh", [str(root / "ssh"), *args])
