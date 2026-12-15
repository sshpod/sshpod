# Fixed Linux provider operation, anchored at the provider account home.
# Keep all authority-bearing descriptors until this short-lived process exits.
# The receipt arrives on stdin, never in an argument vector, and the private
# names derived from it carry only its digest.
import datetime
import fcntl
import hashlib
import itertools
import json
import os
import pwd
import re
import shutil
import stat
import subprocess
import sys

DIR = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
FILE = os.O_NOFOLLOW | os.O_NONBLOCK | os.O_RDONLY
# Relative entries would resolve inside whatever directory a tool runs in.
SEARCH = ":".join(entry for entry in os.environ.get("PATH", "").split(":")
                  if entry.startswith("/")) or "/usr/bin:/bin"
GUARD_TOOLS = ("git", "timeout", "id", "stat", "mktemp", "rm", "cp", "mv", "ln", "mkdir",
               "find", "grep", "cut", "cat", "env", "sha256sum")
place = None


class Missing(Exception):
    """A provider prerequisite is absent."""


class Failed(Exception):
    """An observation could not be completed. Nothing is decided from it."""


class Keep(Exception):
    """A mandatory tree veto, even with --force."""


def tool(name):
    found = shutil.which(name, path=SEARCH)
    if found is None:
        raise Missing(name)
    return found


def mount_id(fd):
    with open("/proc/self/fdinfo/%d" % fd, "rb") as info:
        return int(next(line.split()[1] for line in info if line.startswith(b"mnt_id:")))


def trusted(fd, mount, mode=None):
    info = os.fstat(fd)
    if (info.st_uid != os.getuid() or info.st_mode & 0o002
            or (info.st_mode & 0o020 and info.st_gid != pwd.getpwuid(info.st_uid).pw_gid)
            or (mode is not None and stat.S_IMODE(info.st_mode) != mode)
            or mount_id(fd) != mount):
        raise ValueError()


def entry_stat(parent, name):
    return os.stat(name, dir_fd=parent, follow_symlinks=False)


def exists(parent, name):
    try:
        entry_stat(parent, name)
        return True
    except FileNotFoundError:
        return False


def same_entry(fd, parent, name):
    try:
        return os.path.samestat(os.fstat(fd), entry_stat(parent, name))
    except FileNotFoundError:
        return False


def identity(fd):
    # Match the creation receipt, including birth time to reject recycled inodes.
    result = subprocess.run(
        [tool("stat"), "-Lc", "%d %i\n%w", "--", "/proc/self/fd/%d" % fd],
        pass_fds=(fd,), env={"LC_ALL": "C", "TZ": "UTC0", "PATH": SEARCH},
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    # A successful stat may still print "-" for an unavailable birth time.
    if result.returncode or not re.fullmatch(
            rb"\d+ \d+\n\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(?:\.\d{1,9})? \+0000\n",
            result.stdout):
        raise Failed("stat")
    # The shape check accepts impossible dates and times, such as month 99.
    try:
        datetime.datetime.strptime(result.stdout.split(b"\n")[1][:19].decode(),
                                   "%Y-%m-%d %H:%M:%S")
    except ValueError:
        raise Failed("stat") from None
    return result.stdout


def submodule_target(fd, path, original):
    # Only accept ordinary relative gitfiles or their absolute spelling at
    # publication. Match against directories actually visited, never realpath
    # a gitfile or consult a replacement at the original checkout name.
    file = os.open(".git", FILE, dir_fd=fd)
    try:
        data = os.read(file, 4097)
    finally:
        os.close(file)
    named = re.fullmatch(rb"gitdir: ([^\0\r\n]+)\r?\n?", data)
    if len(data) > 4096 or not named:
        raise Keep("gitfile")
    target = os.fsdecode(named[1])
    if os.path.isabs(target):
        if not target.startswith(original + "/"):
            raise Keep("gitfile")
        target = target[len(original) + 1:]
        path = ()
    # Only leading .. components can climb the already verified parents.
    # Folding x/.. could conceal a symlink.
    while path and target.startswith("../"):
        path = path[:-1]
        target = target[3:]
    parts = path + tuple(target.split("/"))
    if parts[:2] != (".git", "modules") or len(parts) < 3 or ".." in parts:
        raise Keep("gitfile")
    return parts


def checked_entry(fd, name, device, mount):
    info = entry_stat(fd, name)
    if info.st_dev != device:
        raise Keep("mount")
    if not (stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode)
            or stat.S_ISLNK(info.st_mode)):
        raise Keep("special")
    # A same-device bind mount (including a single file) has its own mount
    # ID. O_PATH never opens a device for I/O or follows the final symlink.
    handle = os.open(name, os.O_PATH | os.O_NOFOLLOW, dir_fd=fd)
    try:
        if mount_id(handle) != mount:
            raise Keep("mount")
        if not os.path.samestat(info, os.fstat(handle)):
            raise Keep("scan")
    finally:
        os.close(handle)
    return info


def scan_tree(root, mount, original, directories_only):
    """Inspect the entire tree, including objects, and bind consent to its metadata."""
    device = os.fstat(root).st_dev
    remaining = 1 << 20
    modules = set()
    targets = set()
    digest = hashlib.sha256()

    def visit(fd, path):
        nonlocal remaining
        if len(path) > 128:
            raise Keep("limit")
        # Even an empty directory must be searchable as well as listable.
        entry_stat(fd, ".")
        with os.scandir(fd) as entries:
            names = sorted(e.name for e in itertools.islice(entries, remaining + 1))
        remaining -= len(names)
        if remaining < 0:
            raise Keep("limit")
        top = path == (".git",)
        store = path[:2] == (".git", "modules")
        if not path and ".git" not in names and not directories_only:
            raise Keep("top")
        if path == (".git", "worktrees") and names:
            raise Keep("worktrees")
        if top and "commondir" in names:
            raise Keep("layout")
        if store:
            modules.add(path)
        repository_dirs = set()
        # ctime catches same-size edits even if mtime is restored. Reading
        # the repository can itself change atime, so omit it.
        for name in names:
            info = checked_entry(fd, name, device, mount)
            digest.update(os.fsencode(name) + b"\0")
            digest.update(str((info.st_dev, info.st_ino, info.st_mode, info.st_size,
                               info.st_mtime_ns, info.st_ctime_ns)).encode())
            directory = stat.S_ISDIR(info.st_mode)
            if directories_only:
                if not directory:
                    raise Keep("top")
            elif name == ".git":
                if not path and not directory:
                    raise Keep("top")
                if path:
                    if directory:
                        raise Keep("repository")
                    if not stat.S_ISREG(info.st_mode):
                        raise Keep("gitfile")
                    targets.add(submodule_target(fd, path, original))
            if top and name == "worktrees" and not directory:
                raise Keep("worktrees")
            if directory:
                if name in ("objects", "refs"):
                    repository_dirs.add(name)
                child = os.open(name, DIR, dir_fd=fd)
                try:
                    if mount_id(child) != mount:
                        raise Keep("mount")
                    visit(child, path + (name,))
                finally:
                    os.close(child)
            elif path and path[0] == ".git" and stat.S_ISREG(info.st_mode):
                if not os.access(name, os.R_OK, dir_fd=fd, follow_symlinks=False):
                    raise Keep("scan")
        if not directories_only and not top and "HEAD" in names and (
                "commondir" in names or repository_dirs == {"objects", "refs"}):
            if not store:
                raise Keep("repository")
            if "worktrees" in names:
                raise Keep("worktrees")
        digest.update(b"\0")

    visit(root, ())
    if not targets.issubset(modules):
        raise Keep("gitfile")
    return digest.hexdigest()


def remove_contents(parent, mount, device, directories_only, top=True):
    # Leave .git until last, so retries can verify the layout even after a
    # partial failure removing working files or submodule gitfiles.
    with os.scandir(parent) as entries:
        names = sorted((entry.name for entry in entries), key=lambda n: top and n == ".git")
    for name in names:
        info = checked_entry(parent, name, device, mount)
        if stat.S_ISDIR(info.st_mode):
            child = os.open(name, DIR, dir_fd=parent)
            try:
                if mount_id(child) != mount or not os.path.samestat(info, os.fstat(child)):
                    raise Keep("scan")
                remove_contents(child, mount, device, directories_only, False)
                if not same_entry(child, parent, name):
                    raise Keep("scan")
                os.rmdir(name, dir_fd=parent)
            finally:
                os.close(child)
        elif directories_only:
            # Never unlink a file added after the directory-only scan.
            raise Keep("top")
        else:
            os.unlink(name, dir_fd=parent)


def git_check(location, tags, guard):
    timeout = tool("timeout")
    for name in GUARD_TOOLS:
        tool(name)
    result = subprocess.run([timeout, "-k", "2", "45", "/bin/sh", "-c", guard, "sshpod-git-guard",
                             location, tags[:64].decode()],
                            env=dict(os.environ, PATH=SEARCH), stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL)
    if result.returncode or result.stdout not in (b"clean\n", b"risk\n", b"unverifiable\n"):
        return "unverifiable"
    return result.stdout.decode().strip()


def operation():
    global place
    mode, leaf, pending, consent, own_id, runtime, guard, length, local_home = sys.argv[1:]
    # stdin: the receipt, then explicit paths of other bindings on this
    # destination, each NUL terminated.
    payload = sys.stdin.buffer.read(65537)
    if len(payload) > 65536 or str(len(payload)) != length or not payload.endswith(b"\0"):
        return "unsafe"
    fields = payload[:-1].split(b"\0")
    token = fields[0].decode("ascii")
    aliases = [os.fsdecode(alias) for alias in fields[1:]]
    if not all(os.path.isabs(alias) for alias in aliases):
        return "unsafe"
    if not re.fullmatch(r"[a-z0-9_-]+-[a-z0-9_-]+\.[0-9a-f]{24}", leaf):
        return "unsafe"
    if not re.fullmatch(r"[0-9a-f]{32}", token):
        return "ownership"
    tool("stat")
    if shutil.which(runtime, path=SEARCH) is None:
        raise Missing("podman")
    home = local_home or os.getcwd()
    parent_path = os.path.join(home, ".local/share/sshpod/workspaces")
    original = os.path.join(parent_path, leaf)
    key = hashlib.sha256(os.fsencode(original)).hexdigest()
    receipt = key + "." + hashlib.sha256(token.encode()).hexdigest()
    tree = receipt + ".tree"
    quarantined_path = os.path.join(parent_path, ".sshpod-owners", tree, "checkout")
    moved = receipt + ".moved"
    owners = None
    box = None

    def veto(reason):
        # Never settle a veto by dropping the binding of a quarantined tree.
        if pending != "pending":
            return reason
        if owners is None:
            return "unsafe"
        quarantined = box is not None or any(
            name.startswith(key + ".") and name.endswith(".tree") for name in os.listdir(owners))
        return "pending:" + reason if quarantined else reason

    parent = os.open(local_home or ".", DIR)
    # O_NOFOLLOW protects the final component. Also reject an ancestor
    # redirected between Rust's physical resolution and this descriptor open.
    if local_home and os.readlink("/proc/self/fd/%d" % parent) != local_home:
        return "unsafe"
    mount = mount_id(parent)
    trusted(parent, mount)
    for part in (".local", "share", "sshpod", "workspaces"):
        try:
            parent = os.open(part, DIR, dir_fd=parent)
        except FileNotFoundError:
            # A missing ancestor can hide the quarantine and its journal.
            return "unsafe" if pending == "pending" else "absent"
        trusted(parent, mount)

    try:
        lock = os.open(".sshpod-checkout-" + key + ".lock", FILE, dir_fd=parent)
        trusted(lock, mount, 0o600)
        if not stat.S_ISREG(os.fstat(lock).st_mode):
            return "unsafe"
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        owners = os.open(".sshpod-owners", DIR, dir_fd=parent)
        trusted(owners, mount, 0o700)
        # A completed generation's .moved marker says nothing about a
        # different generation still waiting for this binding to recover.
        if pending == "pending" and any(
                name != tree and name.startswith(key + ".") and name.endswith(".tree")
                for name in os.listdir(owners)):
            return "pending:ownership"
        if exists(owners, tree):
            box = os.open(tree, DIR, dir_fd=owners)
            trusted(box, mount, 0o700)
            if not exists(box, "checkout"):
                # Interrupted before rename or after removing the checkout.
                os.rmdir(tree, dir_fd=owners)
                os.fsync(owners)
                os.close(box)
                box = None
        record = os.open(receipt, FILE, dir_fd=owners)
        trusted(record, mount, 0o600)
        if not stat.S_ISREG(os.fstat(record).st_mode):
            return veto("ownership")
        saved = os.read(record, 256)
        if len(saved) == 256 or not saved.startswith(token.encode() + b"\n"):
            return veto("ownership")
    except FileNotFoundError:
        return veto("ownership")

    resumed = box is not None
    was_moved = exists(owners, moved)
    if was_moved and not same_entry(record, owners, moved):
        return "conflict"
    if (resumed or was_moved) and pending != "pending":
        return "conflict"
    if not resumed and was_moved:
        return "absent"
    if not resumed and not same_entry(record, owners, key + ".current"):
        return veto("ownership")
    if exists(owners, receipt + ".shared"):
        return veto("shared")
    directory, name = (box, "checkout") if resumed else (parent, leaf)
    place = "quarantine" if resumed else "checkout"
    if not exists(directory, name):
        return "unsafe" if pending == "pending" else "absent"
    try:
        root = os.open(name, DIR, dir_fd=directory)
    except PermissionError:
        return veto("scan")
    trusted(root, mount)
    created = token.encode() + b"\n" + identity(root)
    tags = saved[len(created):]
    if not saved.startswith(created) or not re.fullmatch(rb"[0-9a-f]{64}\n", tags):
        return veto("ownership")
    # Only a matching, previously moved checkout may have reached the
    # interval between removing .git and removing the checkout itself.
    directories_only = resumed and was_moved and not exists(root, ".git")

    def inspect_tree():
        # Check both names after rename: stopped containers may still
        # record the old source. Only recorded and final real paths count.
        paths = [original]
        if box is not None:
            paths.append(quarantined_path)

        def overlaps(source):
            for normalize in (os.path.normpath, os.path.realpath):
                candidate = normalize(source)
                for path in paths:
                    if os.path.commonpath((candidate, path)) in (candidate, path):
                        return True
            return False

        try:
            proof = scan_tree(root, mount, original, directories_only)
        except (OSError, ValueError, StopIteration):
            raise Keep("scan")
        if any(overlaps(alias) for alias in aliases):
            raise Keep("shared")
        dependent = runtime_dependents(runtime, own_id, overlaps)
        if dependent:
            raise Keep(dependent)
        return proof

    try:
        proof = inspect_tree()
        # Only a durable moved marker authorizes resuming a partial unlink.
        # Before that point an interruption may have hidden new work.
        if not was_moved and consent != "force":
            classification = git_check(quarantined_path if resumed else original, tags, guard)
            if classification != "clean":
                evidence = classification + ":" + proof
                if mode == "observe" or consent != evidence:
                    return evidence
        if mode == "observe":
            return "ready"
        if mode != "remove" or pending != "pending":
            return "conflict"
        if not resumed:
            # A freshly created private directory reserves the destination
            # so rename cannot replace an existing entry.
            os.mkdir(tree, 0o700, dir_fd=owners)
            box = os.open(tree, DIR, dir_fd=owners)
            trusted(box, mount, 0o700)
            os.rename(leaf, "checkout", src_dir_fd=parent, dst_dir_fd=box)
            place = "quarantine"
        if not same_entry(root, box, "checkout"):
            return "conflict"
        if not was_moved:
            if inspect_tree() != proof:
                # Return new work to the original name without replacing a
                # new occupant. If unavailable, leave the unmarked quarantine
                # for a fresh Git check on retry.
                if not resumed and not exists(parent, leaf):
                    result = subprocess.run(
                        [tool("mv"), "-nT", "--", "/proc/self/fd/%d/checkout" % box,
                         "/proc/self/fd/%d/%s" % (parent, leaf)], pass_fds=(box, parent),
                        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    if result.returncode == 0 and same_entry(root, parent, leaf):
                        place = "checkout"
                        os.rmdir(tree, dir_fd=owners)
                        os.fsync(parent)
                        os.fsync(owners)
                return "changed"
            if not same_entry(root, box, "checkout"):
                return "conflict"
            os.link(receipt, moved, src_dir_fd=owners, dst_dir_fd=owners, follow_symlinks=False)
        for directory in (box, owners, parent):
            os.fsync(directory)
        remove_contents(root, mount, os.fstat(root).st_dev, directories_only)
    except Keep as reason:
        return veto(reason.args[0])
    if not same_entry(root, box, "checkout"):
        return "conflict"
    os.rmdir("checkout", dir_fd=box)
    os.rmdir(tree, dir_fd=owners)
    os.fsync(owners)
    return "removed"


try:
    print(operation())
except Missing as missing:
    print("missing:" + missing.args[0])
except Failed as failed:
    print("failed:" + failed.args[0])
except BlockingIOError:
    print("busy")
except (OSError, ValueError, StopIteration, IndexError, KeyError, TypeError,
        RecursionError, subprocess.SubprocessError):
    # The caller retains a pending binding for any unacknowledged mutation.
    print("unsafe:" + place if place else "unsafe")
