"""Run the fixed provider operations against an isolated Linux checkout."""

import fcntl
import hashlib
import json
import os
import secrets
import shlex
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

PROJECT = Path(__file__).resolve().parents[2]
WORKSPACE = PROJECT / "src/workspace"
CLONE = ((WORKSPACE / "git_ssh_url.sh").read_text() +
         (WORKSPACE / "source_clone.sh").read_text())
GUARD = (WORKSPACE / "purge_git.sh").read_text()
PROBE = ((PROJECT / "src/podman/purge_mounts.py").read_text() +
         (WORKSPACE / "purge_checkout.py").read_text())
LEAF = "demo-remote.94d851341f16c36d0a0b3988"
# Answers every runtime query of an empty provider.
EMPTY_RUNTIME = "#!/bin/sh\ncase \"$1\" in volume) echo '[]';; esac\n"
INSPECT_FORMAT = "[{{json .ID}},{{json .Mounts}},{{json .Rootfs}}]"


def git(cwd, *args):
    env = dict(PATH="/usr/bin:/bin", GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null")
    return subprocess.check_output(["git", "-c", "user.name=Fixture", "-c",
                                    "user.email=fixture@example.invalid", "-c",
                                    "protocol.file.allow=always", *args],
                                   cwd=cwd, stderr=subprocess.DEVNULL, env=env)


class Checkout(unittest.TestCase):
    """A provider login directory with one published, receipted clone."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.parent = self.home / ".local/share/sshpod/workspaces"
        self.parent.mkdir(parents=True)
        # sshpod creates this directory private; only then is a receipt issued.
        self.parent.chmod(0o700)
        self.root = self.parent / LEAF
        self.key = hashlib.sha256(os.fsencode(self.root)).hexdigest()
        origin = self.home / "origin"
        git(self.home, "init", "-q", "-b", "main", origin)
        (origin / "tracked").write_text("original")
        (origin / ".gitignore").write_text("ignored\n")
        git(origin, "add", ".")
        git(origin, "commit", "-qm", "Fixture")
        git(origin, "tag", "-a", "-m", "Release", "v1")
        result = subprocess.run(["dash", "-c", CLONE, "sshpod-clone", self.key, origin,
                                 self.root, "", "record"], cwd=self.parent,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True)
        self.token = result.stdout.decode().strip()
        self.assertRegex(self.token, r"^[0-9a-f]{32}$")
        self.owners = self.parent / ".sshpod-owners"
        digest = hashlib.sha256(self.token.encode()).hexdigest()
        self.record = self.owners / (self.key + "." + digest)
        # The quarantine is a private directory holding the checkout.
        self.tree = self.owners / (self.key + "." + digest + ".tree")
        self.runtime = self.home / "runtime"
        self.runtime.write_text(EMPTY_RUNTIME)
        self.runtime.chmod(0o700)
        self.origin = origin

    def probe(self, *, mode="observe", leaf=LEAF, token=None, pending="initial", consent="force",
              guard=GUARD, aliases=(), prefix="", runtime=None, env=None, transmitted=None,
              local_home="", cwd=None):
        # Prefixes inject fixture-only failures at precise syscall boundaries.
        payload = b"".join(os.fsencode(value) + b"\0" for value in
                            (self.token if token is None else token, *aliases))
        result = subprocess.run([sys.executable, "-I", "-S", "-c", prefix + PROBE, mode, leaf,
                                 pending, consent, "", runtime or self.runtime, guard, str(len(payload)),
                                 local_home], cwd=self.home if cwd is None else cwd, input=payload if transmitted is None else transmitted, capture_output=True,
                                check=True, timeout=60, env=env)
        self.assertEqual(result.stderr, b"")
        return result.stdout.decode().strip()


class Provider(Checkout):
    def tags(self):
        return self.record.read_text().splitlines()[-1]

    def guard(self, env=None, guard=GUARD):
        return subprocess.check_output(["dash", "-c", guard, "guard", self.root, self.tags()],
                                       cwd=self.home, env=env, timeout=10).decode().strip()

    def runtime_answers(self, *, mounts=(), rootfs="", volumes=(), listed=None, inspected=None,
                        volume_list=None, failing=""):
        # Stopped containers and named volumes. Every container is inspected in one call.
        answers = {
            "listed": "b" * 64 + "\n" if listed is None else listed,
            "inspected": json.dumps(["b" * 64, list(mounts), rootfs]) + "\n" if inspected is None else inspected,
            "volumes": json.dumps(list(volumes)) if volume_list is None else volume_list,
        }
        for name, text in answers.items():
            (self.home / name).write_bytes(text if isinstance(text, bytes) else text.encode())
        home = shlex.quote(str(self.home))
        self.runtime.write_text(
            "#!/bin/sh\nfailing=" + shlex.quote(failing) + "\ncase \"$1\" in\n"
            " ps) [ \"$*\" = 'ps --all --quiet --no-trunc' ] && [ \"$failing\" != ps ] || exit 1\n"
            "     cat " + home + "/listed;;\n"
            " container) [ \"$2 $3 $4 $5\" = " + shlex.quote("inspect --format " + INSPECT_FORMAT + " --") +
            " ] && [ \"$failing\" != inspect ] || exit 1\n"
            "     cat " + home + "/inspected;;\n"
            " volume) [ \"$*\" = 'volume inspect --all' ] && [ \"$failing\" != volume ] || exit 1\n"
            "     cat " + home + "/volumes;;\n *) exit 1;;\nesac\n")

    def test_git_worktree_changes(self):
        self.assertEqual(self.guard(), "clean")
        for file in ("untracked", "ignored", "tracked"):
            with self.subTest(file=file):
                (self.root / file).write_text("changed")
                self.assertEqual(self.guard(), "risk")
                if file != "tracked":
                    (self.root / file).unlink()
        git(self.root, "add", "tracked")
        self.assertEqual(self.guard(), "risk")
        git(self.root, "stash", "push")
        self.assertEqual(self.guard(), "risk")

    def test_staged_change_with_working_copy_restored_needs_consent(self):
        tracked = self.root / "tracked"
        original = tracked.read_bytes()
        tracked.write_text("staged work")
        git(self.root, "add", "tracked")
        tracked.write_bytes(original)
        self.assertEqual(self.guard(), "risk")
        self.assertEqual(git(self.root, "show", ":tracked"), b"staged work")

    def test_git_cached_publication_and_index_flags(self):
        git(self.root, "checkout", "-qb", "side", "--track", "origin/main")
        git(self.root, "commit", "--allow-empty", "-qm", "Unpublished")
        git(self.root, "checkout", "-q", "main")
        self.assertEqual(self.guard(), "risk")
        git(self.root, "branch", "-D", "side")
        self.assertEqual(self.guard(), "risk")
        git(self.root, "reflog", "expire", "--expire=now", "--all")
        git(self.root, "branch", "--unset-upstream")
        self.assertEqual(self.guard(), "risk")
        git(self.root, "branch", "--set-upstream-to=origin/main")
        git(self.root, "update-index", "--assume-unchanged", "tracked")
        (self.root / "tracked").write_text("changed")
        self.assertEqual(self.guard(), "unverifiable")
        git(self.root, "update-index", "--no-assume-unchanged", "tracked")
        git(self.root, "checkout", "--", "tracked")
        self.assertEqual(self.guard(), "clean")
        git(self.root, "checkout", "--detach")
        self.assertEqual(self.guard(), "unverifiable")

    def test_git_filter_and_submodule(self):
        sentinel = self.home / "invoked"
        driver = self.home / "driver"
        driver.write_text("#!/usr/bin/python3\nfrom pathlib import Path\nPath(__file__).with_name('invoked').touch()\n")
        driver.chmod(0o700)
        git(self.root, "config", "filter.fixture.clean", shlex.quote(str(driver)))
        (self.root / ".gitattributes").write_text("tracked filter=fixture\n")
        (self.root / "tracked").write_text("changed")
        self.assertEqual(self.guard(), "unverifiable")
        self.assertFalse(sentinel.exists())
        git(self.root, "config", "--remove-section", "filter.fixture")
        (self.root / ".gitattributes").unlink()
        git(self.root, "checkout", "--", "tracked")
        git(self.root, "submodule", "add", self.origin, "sub")
        git(self.root, "commit", "-qam", "Add submodule")
        (self.root / "sub/tracked").write_text("submodule change")
        self.assertEqual(self.guard(), "unverifiable")
        # The submodule's gitfile names this checkout's own module store.
        self.assertEqual(self.probe(), "ready")

    def test_gitlinks_in_index_or_head_are_unverifiable(self):
        commit = git(self.root, "rev-parse", "HEAD").decode().strip()
        git(self.root, "update-index", "--add", "--cacheinfo", "160000", commit, "sub")
        self.assertEqual(self.guard(), "unverifiable")
        git(self.origin, "update-index", "--add", "--cacheinfo", "160000", commit, "sub")
        git(self.origin, "commit", "-qm", "Published gitlink")
        git(self.root, "fetch", "origin")
        git(self.root, "update-ref", "HEAD", "origin/main")
        git(self.root, "rm", "--cached", "sub")
        (self.root / "sub").mkdir()
        sentinel = self.root / "sub/work"
        sentinel.write_text("unsaved")
        self.assertEqual(self.guard(), "unverifiable")
        self.assertRegex(self.probe(mode="remove", pending="pending", consent="clean"),
                         r"^unverifiable:")
        self.assertEqual(sentinel.read_text(), "unsaved")

    def test_git_local_tags_and_recoverable_commits_need_consent(self):
        self.assertEqual(self.guard(), "clean")
        git(self.root, "tag", "-a", "-m", "Only copy", "local")
        self.assertEqual(self.guard(), "risk")
        git(self.root, "tag", "-d", "local")
        self.assertEqual(self.guard(), "clean")
        git(self.root, "commit", "--allow-empty", "-qm", "Unpublished")
        git(self.root, "reset", "-q", "--hard", "origin/main")
        self.assertEqual(self.guard(), "risk")
        git(self.root, "reflog", "expire", "--expire=now", "--all")
        self.assertTrue((self.root / ".git/ORIG_HEAD").is_file())
        self.assertEqual(self.guard(), "risk")
        (self.root / ".git/ORIG_HEAD").unlink()
        self.assertEqual(self.guard(), "clean")
        (self.root / ".git/AUTO_MERGE").write_text("0" * 40 + "\n")
        self.assertEqual(self.guard(), "unverifiable")

    def test_git_tags_published_at_clone_time_are_tracked_when_moved_or_deleted(self):
        published = git(self.root, "rev-parse", "refs/tags/v1").decode().strip()
        self.assertEqual(self.guard(), "clean")
        git(self.root, "tag", "-f", "v1", "HEAD")
        self.assertEqual(self.guard(), "risk")
        git(self.root, "update-ref", "refs/tags/v1", published)
        self.assertEqual(self.guard(), "clean")
        git(self.root, "tag", "-d", "v1")
        self.assertEqual(self.guard(), "risk")

    def test_git_commit_recoverable_only_from_fetch_head_needs_consent(self):
        git(self.root, "commit", "--allow-empty", "-qm", "Only in FETCH_HEAD")
        commit = git(self.root, "rev-parse", "HEAD").decode().strip()
        git(self.root, "reset", "-q", "--hard", "origin/main")
        git(self.root, "reflog", "expire", "--expire=now", "--all")
        (self.root / ".git/ORIG_HEAD").unlink()
        fetch_head = self.root / ".git/FETCH_HEAD"
        fetch_head.write_text(commit + "\t\tbranch 'topic' of elsewhere\n")
        self.assertEqual(self.guard(), "risk")
        cat = self.home / "cat"
        cat.write_text('#!/bin/sh\n[ "$1" != recoverable ] || exit 1\nexec /bin/cat "$@"\n')
        cat.chmod(0o700)
        env = dict(os.environ, PATH=f"{self.home}:{os.environ['PATH']}")
        self.assertEqual(self.guard(env=env), "unverifiable")
        self.assertRegex(self.probe(mode="remove", pending="pending", consent="clean", env=env),
                         r"^unverifiable:")
        self.assertTrue(fetch_head.is_file())
        fetch_head.unlink()
        self.assertEqual(self.guard(), "clean")

    def test_git_local_attributes_are_unverifiable(self):
        attributes = self.root / ".git/info/attributes"
        attributes.parent.mkdir(exist_ok=True)
        attributes.write_text("tracked -ident\n")
        self.assertEqual(self.guard(), "unverifiable")
        attributes.write_text("")
        self.assertEqual(self.guard(), "clean")

    def test_git_settings_never_execute(self):
        sentinel = self.home / "invoked"
        program = self.home / "program"
        program.write_text("#!/bin/sh\ntouch " + shlex.quote(str(sentinel)) + "\n")
        program.chmod(0o700)
        command = shlex.quote(str(program))
        hooks = self.root / ".git/hooks"
        for hook in ("post-checkout", "post-index-change", "reference-transaction",
                     "fsmonitor-watchman", "pre-auto-gc"):
            shutil.copy(program, hooks / hook)
        self.assertEqual(self.guard(), "clean")
        included = self.home / "included"
        included.write_text("[core]\n\tfsmonitor = " + command + "\n")
        (self.root / ".gitattributes").write_text("tracked diff=fixture merge=fixture\n")
        (self.root / "tracked").write_text("changed")
        for key, value in (("include.path", str(included)), ("core.fsmonitor", command),
                           ("diff.fixture.command", command), ("diff.fixture.textconv", command),
                           ("merge.fixture.driver", command)):
            with self.subTest(key=key):
                git(self.root, "config", key, value)
                self.assertEqual(self.guard(), "unverifiable")
                git(self.root, "config", "--unset", key)
        self.assertEqual(self.guard(), "risk")
        self.assertFalse(sentinel.exists())

    def test_guard_requires_provider_ownership_even_with_safe_directory(self):
        # Keep the real checkout and Git configuration. Model a provider user with
        # a different uid for the ownership observation (no privileged chown).
        config = self.home / "global"
        config.write_text("[safe]\n    directory = *\n")
        env = dict(os.environ, GIT_CONFIG_GLOBAL=str(config))
        self.assertEqual(self.guard(env=env), "clean")
        foreign = GUARD.replace("uid=$(id -u)", "uid=foreign")
        self.assertEqual(self.guard(env=env, guard=foreign), "unverifiable")

    def test_consent_is_bound_to_the_observed_dirty_tree(self):
        work = self.root / "ignored"
        work.write_text("before")
        consent = self.probe(consent="clean")
        self.assertRegex(consent, r"^risk:[0-9a-f]{64}$")
        work.write_text("after!")
        revised = self.probe(consent=consent, mode="remove", pending="pending")
        self.assertRegex(revised, r"^risk:[0-9a-f]{64}$")
        self.assertNotEqual(revised, consent)
        self.assertEqual(work.read_text(), "after!")
        self.assertEqual(self.probe(consent=revised, mode="remove", pending="pending"), "removed")

    def test_identity_and_containment(self):
        for leaf in ("..", "../" + LEAF, str(self.root), ".", ""):
            self.assertEqual(self.probe(leaf=leaf), "unsafe")
        self.assertEqual(self.probe(token="0" * 32), "ownership")
        self.record.chmod(0o644)
        self.assertEqual(self.probe(), "unsafe")
        self.record.chmod(0o600)
        self.parent.chmod(0o775)
        self.assertEqual(self.probe(), "ready")
        self.parent.chmod(0o777)
        self.assertEqual(self.probe(), "unsafe")
        self.parent.chmod(0o775)
        self.assertEqual(self.probe(prefix="import pwd, types\npwd.getpwuid = lambda uid: types.SimpleNamespace(pw_gid=-1)\n"), "unsafe")
        self.assertEqual(self.probe(prefix="import os\nos.getuid = lambda: -1\n"), "unsafe")
        self.record.unlink()
        self.assertEqual(self.probe(), "ownership")
        # Without the checkout parent neither a checkout nor a quarantine exists.
        shutil.rmtree(self.home / ".local")
        self.assertEqual(self.probe(), "absent")

    def test_same_origin_replacement_never_inherits_ownership(self):
        self.root.rename(self.home / "old")
        git(self.home, "clone", "-q", self.origin, self.root)
        self.assertEqual(self.probe(mode="remove", pending="pending"), "ownership")
        self.assertTrue((self.root / "tracked").exists())

    def test_missing_runtime_is_reported_before_any_change(self):
        result = self.probe(mode="remove", pending="pending", runtime=self.home / "absent")
        self.assertEqual(result, "missing:podman")
        self.assertTrue((self.root / "tracked").exists())

    def test_missing_git_check_tools_are_named_only_when_the_check_runs(self):
        for tool in ("git", "cp", "mktemp", "grep", "sha256sum", "timeout"):
            with self.subTest(tool=tool):
                hide = ("import shutil\nreal_which = shutil.which\nshutil.which = lambda name, path=None: "
                        "None if name == " + repr(tool) + " else real_which(name, path=path)\n")
                self.assertEqual(self.probe(consent="clean", mode="remove", pending="pending",
                                            prefix=hide), "missing:" + tool)
                self.assertTrue((self.root / "tracked").exists())
                self.assertEqual(self.probe(prefix=hide), "ready")

    @unittest.skipUnless(shutil.which("busybox"), "requires BusyBox")
    def test_busybox_userland_without_fixed_tool_paths(self):
        # Every tool comes from PATH; nothing may be looked up in /usr/bin.
        shims = self.home / "busybox-bin"
        shims.mkdir()
        busybox = shutil.which("busybox")
        for name in ("timeout", "id", "mktemp", "rm", "cp", "mv", "ln", "mkdir", "find", "grep",
                     "cut", "cat", "env", "sha256sum"):
            (shims / name).symlink_to(busybox)
        # BusyBox stat has no birth time, which the creation receipt records.
        for name in ("stat", "git"):
            (shims / name).symlink_to(shutil.which(name))
        hide = ("import os\nreal_access = os.access\n"
                "os.access = lambda path, mode, **kw: False if str(path).startswith('/usr/bin/') "
                "else real_access(path, mode, **kw)\n")
        env = dict(os.environ, PATH=str(shims))
        self.assertEqual(self.probe(consent="clean", prefix=hide, env=env), "ready")
        (self.root / "untracked").write_text("work")
        consent = self.probe(consent="clean", prefix=hide, env=env)
        self.assertRegex(consent, r"^risk:[0-9a-f]{64}$")
        self.assertEqual(self.probe(consent=consent, mode="remove", pending="pending",
                                    prefix=hide, env=env), "removed")
        self.assertFalse(self.root.exists())

    def test_runtime_inventory_failures_decide_nothing(self):
        for failing, cause in (("ps", "containers"), ("inspect", "inspect"), ("volume", "volumes")):
            with self.subTest(failing=failing):
                self.runtime_answers(failing=failing)
                self.assertEqual(self.probe(mode="remove", pending="pending"), "failed:" + cause)
        for answers, cause in (({"listed": "not-an-id\n"}, "malformed-containers"),
                               ({"inspected": "{\n"}, "malformed-containers"),
                               ({"inspected": ""}, "malformed-containers"),
                               ({"volume_list": "{"}, "malformed-volumes"),
                               ({"volume_list": '[{"Options": {}}]'}, "malformed-volumes"),
                               ({"listed": b"\xff" * 64 + b"\n"}, "malformed-containers"),
                               ({"mounts": [{"Type": "", "Source": ""}]}, "malformed-containers"),
                               ({"mounts": [{"Type": "bind"}]}, "malformed-containers"),
                               ({"mounts": [{"Type": "bind ", "Source": ""}]}, "malformed-containers"),
                               ({"mounts": [{"Type": " bind", "Source": "rel"}]}, "malformed-containers"),
                               ({"mounts": [{"Type": "unknown", "Source": "/v"}]}, "malformed-containers"),
                               ({"inspected": b'["' + b'b' * 64 + b'", [], "/\xed\xa0\x80"]\n'},
                                "malformed-containers"),
                               ({"volume_list": b'[{"Mountpoint":"/\xed\xa0\x80","Options":{}}]'},
                                "malformed-volumes"),
                               ({"volumes": [{"Mountpoint": "/v", "Options": {"o": "rbind"}}]},
                                "malformed-volumes"),
                               ({"mounts": [{"Type": "bind", "Source": ""}]},
                                "malformed-containers"),
                               ({"mounts": [{"Type": "bind", "Source": "rel"}]},
                                "malformed-containers"),
                               ({"mounts": [{"Type": "bind", "Source": "devpts",
                                             "Destination": "/other"}]},
                                "malformed-containers"),
                               ({"volume_list": '[{"Mountpoint": "/v", "Options": []}]'},
                                "malformed-volumes"),
                               ({"volume_list": '[{"Mountpoint": "/v", "Options": {"o": 1}}]'},
                                "malformed-volumes"),
                               ({"volume_list": '[{"Mountpoint": "/v", "Options": {"o": "bind"}}]'},
                                "malformed-volumes"),
                               ({"listed": ("c" * 64 + "\n") * 4097}, "container-limit")):
            with self.subTest(cause=cause, answers=sorted(answers)):
                self.runtime_answers(**answers)
                self.assertEqual(self.probe(mode="remove", pending="pending"), "failed:" + cause)
        self.assertTrue((self.root / "tracked").exists())

    def test_inventory_requires_each_container_exactly_once(self):
        first, second, other = ("b" * 64, "c" * 64, "d" * 64)
        for listed, inspected in (((first, first), (first, first)),
                                  ((first, second), (first, first)),
                                  ((first, second), (first, other)),
                                  ((first, second), (second,))):
            self.runtime_answers(listed="\n".join(listed),
                                 inspected="\n".join(json.dumps([i, [], ""]) for i in inspected))
            self.assertEqual(self.probe(), "failed:malformed-containers")
        self.runtime_answers(listed=first + "\n" + second,
                             inspected="\n".join(json.dumps([i, [], ""]) for i in (second, first)))
        self.assertEqual(self.probe(), "ready")
        # Podman inspects OCI devpts mounts (e.g. toolbox/distrobox) as bind/devpts.
        self.runtime_answers(mounts=[{"Type": "bind", "Source": "devpts",
                                      "Destination": "/dev/pts"}])
        self.assertEqual(self.probe(), "ready")

    def test_duplicate_inventory_fields_cannot_hide_dependencies(self):
        path = json.dumps(str(self.root))
        mount = '{"Type":"bind","Source":%s,"Source":"/other"}' % path
        self.runtime_answers(inspected='["%s",[%s],""]' % ("b" * 64, mount))
        self.assertEqual(self.probe(), "failed:malformed-containers")
        for options in ('"Options":{"device":%s},"Options":{}',
                        '"Options":{"device":%s,"device":"/other"}'):
            self.runtime_answers(volume_list='[{"Mountpoint":"/v",%s}]' % (options % path))
            self.assertEqual(self.probe(), "failed:malformed-volumes")

    def test_private_names_never_carry_the_receipt(self):
        self.assertEqual(self.probe(mode="remove", pending="pending"), "removed")
        self.assertEqual([p.name for p in self.owners.iterdir() if self.token in p.name], [])

    def test_substituted_staging_never_earns_a_receipt(self):
        shims = self.home / "clone-shims"
        shims.mkdir()
        # Replace the staging directory with a copy once the clone finishes.
        (shims / "git").write_text(
            "#!/bin/sh\n" + shlex.quote(shutil.which("git")) + " \"$@\" || exit\n"
            "case \" $* \" in *' clone '*)\n    for last; do :; done\n"
            "    mv -- \"$last\" \"$last.orig\" && cp -a -- \"$last.orig\" \"$last\";;\nesac\n")
        (shims / "git").chmod(0o700)
        destination = self.parent / "other-remote.0123456789abcdef01234567"
        key = hashlib.sha256(os.fsencode(destination)).hexdigest()
        result = subprocess.run(["dash", "-c", CLONE, "sshpod-clone", key, self.origin,
                                 destination, "", "record"], cwd=self.parent,
                                env=dict(os.environ, PATH=f"{shims}:{os.environ['PATH']}"),
                                capture_output=True, check=True)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"could not be recorded", result.stderr)
        self.assertTrue((destination / "tracked").exists())

    def test_staging_replaced_after_creation_under_a_shared_parent_earns_no_receipt(self):
        # Another account in the group could swap the staging directory
        # before the clone script opens it.
        shims = self.home / "mktemp-shims"
        shims.mkdir()
        (shims / "mktemp").write_text(
            "#!/bin/sh\nmade=$(" + shlex.quote(shutil.which("mktemp")) + " \"$@\") || exit\n"
            "mv -- \"$made\" \"$made.orig\" && mkdir -- \"$made\" && printf '%s\\n' \"$made\"\n")
        (shims / "mktemp").chmod(0o700)
        self.parent.chmod(0o770)
        destination = self.parent / "other-remote.0123456789abcdef01234567"
        key = hashlib.sha256(os.fsencode(destination)).hexdigest()
        result = subprocess.run(["dash", "-c", CLONE, "sshpod-clone", key, self.origin,
                                 destination, "", "record"], cwd=self.parent,
                                env=dict(os.environ, PATH=f"{shims}:{os.environ['PATH']}"),
                                capture_output=True, check=True)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"chmod go-w", result.stderr)
        self.assertTrue((destination / "tracked").exists())

    def test_force_unlinks_an_external_symlink_without_following_it(self):
        outside = self.home / "outside"
        outside.mkdir()
        (outside / "keep").write_text("unrelated work")
        (self.root / "link").symlink_to(outside)
        self.assertEqual(self.probe(mode="remove", pending="pending"), "removed")
        self.assertFalse(self.root.exists() or self.tree.exists())
        self.assertEqual((outside / "keep").read_text(), "unrelated work")

    def test_force_skips_the_git_probe(self):
        marker = self.home / "probe-ran"
        guard = "touch " + shlex.quote(str(marker)) + "; echo unverifiable"
        self.assertEqual(self.probe(mode="remove", pending="pending", guard=guard), "removed")
        self.assertFalse(marker.exists())

    def reuse(self, *, token="", origin=None, path=None):
        args = ["dash", WORKSPACE / "source_reuse.sh", self.parent, self.key, LEAF,
                str(origin or self.origin), ""]
        env = dict(os.environ, PATH=path) if path else None
        return subprocess.run(args, input=(token + "\n").encode(), capture_output=True, env=env)

    def test_reuse_synchronizes_with_publication_before_a_receipt_is_visible(self):
        current = self.owners / (self.key + ".current")
        current.unlink()
        with (self.parent / (".sshpod-checkout-" + self.key + ".lock")).open() as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            refused = self.reuse()
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn(b"busy", refused.stderr)
            os.link(self.record, current)
        self.assertEqual(self.reuse().returncode, 0)
        self.assertEqual(self.probe(), "shared")

    def test_reuse_validates_under_the_lock_and_makes_the_marker_durable(self):
        self.assertEqual(self.reuse(token=self.token).returncode, 0)
        refused = self.reuse(origin="git@example.invalid:org/other.git")
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn(b"changed", refused.stderr)
        self.assertEqual(self.probe(), "ready")
        shims = self.home / "sync-shims"
        shims.mkdir()
        log = self.home / "synced"
        real = shlex.quote(shutil.which("sync"))
        (shims / "sync").write_text("#!/bin/sh\nexit 1\n")
        (shims / "sync").chmod(0o700)
        path = f"{shims}:{os.environ['PATH']}"
        failed = self.reuse(path=path)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn(b"durably", failed.stderr)
        (shims / "sync").write_text(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >" + shlex.quote(str(log)) + "\nexec " + real + " \"$@\"\n")
        self.assertEqual(self.reuse(path=path).returncode, 0)
        self.assertEqual(log.read_text().splitlines(), ["--", self.record.name + ".shared", "."])
        self.assertEqual(self.probe(), "shared")

    def test_reuse_of_a_replacement_never_revokes_the_original(self):
        aside = self.home / "aside"
        self.root.rename(aside)
        git(self.home, "clone", "-q", self.origin, self.root)
        self.assertEqual(self.reuse().returncode, 0)
        self.assertFalse((self.owners / (self.record.name + ".shared")).exists())
        shutil.rmtree(self.root)
        aside.rename(self.root)
        self.assertEqual(self.probe(), "ready")

    def test_reuse_requires_readable_ownership_and_observed_birth_time(self):
        for entry, mode in ((self.owners, 0o600), (self.record, 0)):
            with self.subTest(entry=entry):
                original = entry.stat().st_mode
                entry.chmod(mode)
                try:
                    result = self.reuse()
                finally:
                    entry.chmod(original)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b"ownership", result.stderr)
        stat = self.home / "stat"
        stat.write_text('#!/bin/sh\nif [ "$2" = %w ]; then echo -; exit; fi\n'
                        'exec /usr/bin/stat "$@"\n')
        stat.chmod(0o700)
        failed = self.reuse(path=f"{self.home}:{os.environ['PATH']}")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn(b"ownership", failed.stderr)
        self.assertEqual(self.probe(), "ready")
        self.assertEqual(self.reuse().returncode, 0)
        self.assertEqual(self.probe(), "shared")

    def test_symlinked_ancestor_and_leaf(self):
        ancestor = self.home / ".local"
        relocated = self.home / "relocated"
        ancestor.rename(relocated)
        ancestor.symlink_to(relocated)
        self.assertEqual(self.probe(), "unsafe")
        ancestor.unlink()
        relocated.rename(ancestor)
        self.root.rename(relocated)
        self.root.symlink_to(relocated)
        self.assertEqual(self.probe(), "unsafe:checkout")
        self.root.unlink()
        self.root.symlink_to(self.home / "absent")
        self.assertEqual(self.probe(), "unsafe:checkout")
        self.assertTrue((relocated / "tracked").is_file())

    def test_local_home_is_independent_of_cwd_and_refuses_linked_checkout_parent(self):
        self.assertEqual(self.probe(local_home=self.home, cwd=self.origin), "ready")
        relocated = self.home / "relocated"
        self.parent.rename(relocated)
        self.parent.symlink_to(relocated)
        self.assertEqual(self.probe(mode="remove", local_home=self.home,
                                    cwd=self.origin), "unsafe")
        self.assertTrue((relocated / LEAF / "tracked").is_file())

    def test_alias_payload_requires_exact_length_before_observation(self):
        aliases = ("/unrelated", self.root / "tracked")
        receipt = self.token.encode() + b"\0"
        first = receipt + b"/unrelated\0"
        extra = first + os.fsencode(aliases[1]) + b"\0/extra\0"
        for payload in (receipt, first, extra):
            for mode in ("observe", "remove"):
                self.assertEqual(self.probe(mode=mode, pending="pending", aliases=aliases,
                                            transmitted=payload, runtime="/missing"), "unsafe")
        self.assertTrue((self.root / "tracked").exists())
        self.assertFalse(self.tree.exists())

    def test_force_respects_container_and_binding_overlap(self):
        link = self.home / "current"
        link.symlink_to(self.root)
        for source in (self.root, self.root / "subdir", self.parent, link, link / "tracked"):
            self.assertEqual(self.probe(aliases=[source]), "shared")
            # A stopped container is visible only with the all-containers query.
            self.runtime_answers(mounts=[{"Type": "bind", "Source": str(source)}])
            self.assertEqual(self.probe(), "container")
        self.assertTrue(self.root.exists())

    def test_binding_through_a_symlink_inside_the_checkout_vetoes(self):
        projects = self.home / "projects"
        (projects / "project").mkdir(parents=True)
        (self.root / "link").symlink_to(projects)
        self.assertEqual(self.probe(aliases=[self.root / "link/project"], mode="remove",
                                    pending="pending"), "shared")
        self.assertTrue((self.root / "link").is_symlink())
        self.assertEqual(self.probe(aliases=[projects / "project"]), "ready")
        self.runtime_answers(mounts=[{"Type": "bind", "Source": str(self.root / "link/project")}])
        self.assertEqual(self.probe(), "container")
        self.runtime_answers()
        self.assertEqual(self.probe(mode="remove", pending="pending"), "removed")
        self.assertTrue((projects / "project").is_dir())

    def test_container_root_filesystem_and_volume_storage_veto(self):
        inside = str(self.root / "subdir")
        for rootfs in (inside, inside + ":O"):
            self.runtime_answers(rootfs=rootfs)
            self.assertEqual(self.probe(), "container")
        storage = str(self.home / "storage/data")
        bound = {"Name": "data", "Mountpoint": storage,
                 "Options": {"type": "none", "o": "bind", "device": inside}}
        self.runtime_answers(volumes=[bound])
        self.assertEqual(self.probe(mode="remove", pending="pending"), "volume")
        self.runtime_answers(volumes=[dict(bound, Options={})])
        self.assertEqual(self.probe(), "ready")
        self.assertTrue(self.root.exists())

    def assert_kept(self, reason, prefix=""):
        self.assertEqual(self.probe(mode="remove", pending="pending", prefix=prefix), reason)
        self.assertTrue((self.root / "tracked").is_file())
        self.assertFalse(self.tree.exists())

    def test_top_level_git_directory_is_mandatory(self):
        meta = self.root / ".git"
        meta.rename(self.home / "metadata")
        self.assert_kept("top")
        meta.write_text("gitdir: ../metadata\n")
        self.assert_kept("top")
        meta.unlink()
        meta.symlink_to(self.home / "metadata")
        self.assert_kept("top")

    def test_nested_git_directories_and_independent_stores(self):
        for path in ("tools/.git", ".git/hooks/tool/.git", ".git/modules/tool/.git"):
            nested = self.root / path
            nested.mkdir(parents=True)
            self.assert_kept("repository")
            nested.rmdir()
        for path in ("bare", ".git/info/archive.git", ".git/objects/archive"):
            bare = self.root / path
            git(self.home, "init", "-q", "--bare", bare)
            self.assert_kept("repository")
            shutil.rmtree(bare)

    def test_repository_layout_requires_objects_and_refs_directories(self):
        checkout = self.root / "fixtures"
        checkout.mkdir()
        (checkout / "HEAD").touch()
        for name in ("objects", "refs"):
            (checkout / name).mkdir()
        self.assert_kept("repository")
        shutil.rmtree(checkout)

        fixtures = self.origin / "fixtures"
        fixtures.mkdir()
        for name in ("HEAD", "objects", "refs"):
            (fixtures / name).write_text("ordinary content")
        git(self.origin, "add", "fixtures")
        git(self.origin, "commit", "-qm", "Ordinary files")
        git(self.root, "pull", "--ff-only")
        self.assertEqual(self.probe(mode="remove", pending="pending", consent="clean"), "removed")
        self.assertFalse(self.root.exists())

    def test_gitfiles_cannot_escape_via_symlinks(self):
        modules = self.root / ".git/modules"
        modules.mkdir()
        (modules / "link").symlink_to(self.origin / ".git")
        linked = self.root / "linked"
        linked.mkdir()
        for target in ("../.git/modules/link", "../.git/modules/missing", "../../outside"):
            (linked / ".git").write_text("gitdir: " + target + "\n")
            self.assert_kept("gitfile")

    def test_special_files_and_metadata_errors(self):
        fifo = self.root / ".git/objects/fifo"
        os.mkfifo(fifo)
        self.assert_kept("special")
        fifo.unlink()
        self.assert_kept("scan", """import os
real_stat = os.stat
def fail(name, **kw):
    if name == "tracked": raise OSError()
    return real_stat(name, **kw)
os.stat = fail
""")

    @unittest.skipIf(os.geteuid() == 0, "root ignores directory permissions")
    def test_inaccessible_directories_and_metadata_cannot_be_forced(self):
        (self.root / "empty").mkdir()
        for path, mode in (("empty", 0o400), (".git/hooks", 0o100), (".git/config", 0)):
            private = self.root / path
            saved = private.stat().st_mode
            private.chmod(mode)
            try:
                self.assert_kept("scan")
            finally:
                private.chmod(saved)

    def test_separated_git_directories_include_metadata(self):
        for path in ("separate", ".git/hooks/separate"):
            store = self.root / path
            work = self.home / "outside"
            git(self.home, "init", "-q", "--separate-git-dir", store, work)
            self.assert_kept("repository")
            git(work, "status", "--porcelain")
            shutil.rmtree(work)
            shutil.rmtree(store)

    def test_linked_worktree_and_mount_veto(self):
        git(self.root, "worktree", "add", "-q", self.home / "linked")
        self.assert_kept("worktrees")
        git(self.root, "worktree", "remove", self.home / "linked")
        (self.root / ".git/worktrees").mkdir(exist_ok=True)
        self.assertEqual(self.probe(), "ready")
        self.assert_kept("mount", """import os
real_stat = os.stat
def mounted(name, **kw):
    info = real_stat(name, **kw)
    if name == "tracked":
        return os.stat_result((*info[:2], info.st_dev + 1, *info[3:]))
    return info
os.stat = mounted
""")

    @unittest.skipUnless(os.environ.get("SSHPOD_TEST_BIND_MOUNT") == "1",
                         "requires a private Linux mount namespace")
    def test_same_device_bind_mount(self):
        source = self.home / "unrelated"
        source.mkdir()
        sentinel = source / "sentinel"
        sentinel.touch()
        target = self.root / "mounted"
        target.mkdir()
        subprocess.run(["mount", "--bind", source, target], check=True)
        try:
            self.assertEqual(source.stat().st_dev, self.root.stat().st_dev)
            self.assertEqual(self.probe(mode="remove", pending="pending"), "mount")
            self.assertTrue(sentinel.exists())
        finally:
            subprocess.run(["umount", target], check=True)

    def test_rename_rechecks_tree_and_inventory_before_first_unlink(self):
        # Introduce a hazard only after the checkout is in quarantine.
        root = self.tree / "checkout"
        self.runtime_answers(listed="", mounts=[{"Type": "bind", "Source": str(self.root)}])
        for change, reason in (("os.mkfifo(root / 'fifo')", "special"),
                               ("(root / 'nested/.git').mkdir(parents=True)", "repository"),
                               ("Path('listed').write_text('b' * 64)", "container")):
            inject = f"""import os
from pathlib import Path
rename = os.rename
def change(*args, **kw):
    rename(*args, **kw)
    root = Path({str(root)!r})
    {change}
os.rename = change
"""
            self.assertEqual(self.probe(mode="remove", pending="pending", prefix=inject),
                             "pending:" + reason)
            self.assertTrue((root / "tracked").exists())
            root.rename(self.root)
            self.tree.rmdir()
            self.assertFalse((self.owners / (self.record.name + ".moved")).exists())
            if reason == "special":
                (self.root / "fifo").unlink()
            elif reason == "repository":
                shutil.rmtree(self.root / "nested")

    def test_new_work_at_rename_needs_fresh_consent(self):
        def snapshot(root):
            return {path.relative_to(root): path.read_bytes()
                    for path in root.rglob("*") if path.is_file()}

        before = snapshot(self.root)
        for occupied in (False, True):
            inject = f"""import os
from pathlib import Path
rename = os.rename
def change(*args, **kw):
    os.rename = rename
    rename(*args, **kw)
    Path({str(self.tree / 'checkout/new')!r}).write_text('new work')
    if {occupied}: Path({str(self.root)!r}).mkdir()
os.rename = change
"""
            self.assertEqual(self.probe(mode="remove", pending="pending", consent="clean",
                                        prefix=inject), "changed")
            root = self.tree / "checkout" if occupied else self.root
            self.assertFalse(self.tree.with_suffix(".moved").exists())
            self.assertEqual(snapshot(root), {**before, Path("new"): b"new work"})
            self.assertRegex(self.probe(mode="remove", pending="pending", consent="clean"),
                             "^risk:[a-f0-9]{64}$")
            self.assertEqual(snapshot(root), {**before, Path("new"): b"new work"})
            if occupied:
                self.assertEqual(list(self.root.iterdir()), [])
            else:
                (root / "new").unlink()

    def test_inventory_failure_after_rename_preserves_every_file_until_retry(self):
        self.runtime_answers(listed="", inspected="malformed\n")
        inject = """import os
from pathlib import Path
rename = os.rename
def change(*args, **kw):
    rename(*args, **kw)
    Path('listed').write_text('b' * 64)
os.rename = change
"""
        def snapshot(root):
            return {path.relative_to(root): path.read_bytes()
                    for path in root.rglob("*") if path.is_file()}

        before = snapshot(self.root)
        self.assertEqual(self.probe(mode="remove", pending="pending", prefix=inject),
                         "failed:malformed-containers")
        self.assertFalse(self.root.exists())
        self.assertEqual(snapshot(self.tree / "checkout"), before)
        self.runtime_answers(listed="")
        self.assertEqual(self.probe(mode="remove", pending="pending"), "removed")
        self.assertFalse(self.tree.exists())

    def test_swap_at_quarantine_never_removes_the_referent(self):
        elsewhere = self.home / "preserved"
        before_move = f"""
import os
real_rename = os.rename
def swap(source, destination, **kw):
    os.rename = real_rename
    real_rename({str(self.root)!r}, {str(elsewhere)!r})
    os.symlink({str(elsewhere)!r}, {str(self.root)!r})
    return real_rename(source, destination, **kw)
os.rename = swap
"""
        self.assertEqual(self.probe(mode="remove", pending="pending", prefix=before_move), "conflict")
        self.assertTrue((self.tree / "checkout").is_symlink())
        self.assertTrue((elsewhere / "tracked").exists())
        self.assertEqual(self.probe(mode="remove", pending="pending"), "unsafe:quarantine")

    def quarantine(self):
        # The state an interrupted removal leaves right after the rename.
        self.tree.mkdir(mode=0o700)
        self.root.rename(self.tree / "checkout")

    def test_empty_checkout_without_moved_marker_still_requires_git(self):
        self.quarantine()
        root = self.tree / "checkout"
        shutil.rmtree(root / ".git")
        (root / "tracked").unlink()
        (root / ".gitignore").unlink()
        self.assertEqual(self.probe(mode="remove", pending="pending"), "pending:top")
        self.assertTrue(root.is_dir())

    def test_interruption_before_moved_marker_requires_fresh_guard(self):
        interrupt = """import os
rename = os.rename
def interrupt(*args, **kw):
    rename(*args, **kw)
    raise OSError()
os.rename = interrupt
"""
        self.assertEqual(self.probe(mode="remove", pending="pending", consent="clean",
                                    prefix=interrupt), "unsafe:checkout")
        self.assertFalse(self.tree.with_suffix(".moved").exists())
        root = self.tree / "checkout"
        (root / "tracked").write_text("new work")
        self.root.symlink_to(self.root)
        self.assertRegex(self.probe(mode="remove", pending="pending", consent="clean"),
                         "^risk:[a-f0-9]{64}$")
        self.assertEqual((root / "tracked").read_text(), "new work")
        self.assertEqual(self.probe(mode="remove", pending="pending"), "removed")
        self.assertTrue(self.root.is_symlink())
        self.assertFalse(self.tree.exists())

    def test_marked_quarantine_resumes_without_git_or_a_replacement(self):
        self.quarantine()
        os.link(self.record, self.tree.with_suffix(".moved"))
        # Even an unresolvable replacement must not enter recovery.
        self.root.symlink_to(self.root)
        result = self.probe(mode="remove", pending="pending", consent="clean", guard="exit 99")
        self.assertEqual(result, "removed")
        self.assertTrue(self.root.is_symlink())
        self.assertFalse(self.tree.exists())

    def test_an_empty_quarantine_from_an_interrupted_rename_is_discarded(self):
        self.tree.mkdir(mode=0o700)
        self.runtime_answers(mounts=[{"Type": "bind", "Source": str(self.root / "subdir")}])
        # The checkout never moved, so the retry settles with it kept.
        self.assertEqual(self.probe(mode="remove", pending="pending"), "container")
        self.assertFalse(self.tree.exists())
        self.assertTrue((self.root / "tracked").exists())

    def test_a_quarantined_veto_names_its_reason(self):
        self.quarantine()
        self.runtime_answers(mounts=[{"Type": "bind", "Source": str(self.parent)}])
        self.assertEqual(self.probe(mode="remove", pending="pending"), "pending:container")
        self.assertTrue((self.tree / "checkout/tracked").exists())

    def test_unsupported_layout_at_the_original_path_settles_with_it_kept(self):
        (self.root / "linked").mkdir()
        (self.root / "linked/.git").write_text("gitdir: " + str(self.home / "elsewhere") + "\n")
        self.assert_kept("gitfile")
        deep = self.root.joinpath(*["d"] * 130)
        shutil.rmtree(self.root / "linked")
        deep.mkdir(parents=True)
        self.assert_kept("limit")
        self.assertFalse(self.tree.exists())

    def test_absolute_submodule_gitfile_survives_an_interrupted_quarantine(self):
        git(self.root, "submodule", "add", self.origin, "sub")
        git(self.root, "commit", "-qam", "Add submodule")
        modules = self.root / ".git/modules/sub"
        (self.root / "sub/.git").write_text("gitdir: " + str(modules) + "\n")
        self.assertEqual(self.probe(), "ready")
        interrupt = ("import os\nreal_link = os.link\n"
                     "def interrupted(*args, **kw):\n    raise OSError('interrupted')\n"
                     "os.link = interrupted\n")
        self.assertEqual(self.probe(mode="remove", pending="pending", prefix=interrupt),
                         "unsafe:quarantine")
        self.assertTrue((self.tree / "checkout/sub/.git").is_file())
        # A replacement at the original path is never consulted.
        self.root.mkdir()
        self.assertEqual(self.probe(mode="remove", pending="pending"), "removed")
        self.assertFalse(self.tree.exists())
        self.assertTrue(self.root.is_dir())


@unittest.skipUnless(os.environ.get("SSHPOD_TEST_LIVE_PODMAN") == "1",
                     "requires rootless Linux Podman; run the ignored live purge test")
class LivePodman(Checkout):
    """Real Podman inventory in a disposable store with uniquely named resources."""

    def setUp(self):
        super().setUp()
        self.prefix = "sshpod-purge-test-" + secrets.token_hex(4)
        store = self.home / "podman"
        for name in ("storage", "run", "tmp", "config", "data", "rootfs"):
            (store / name).mkdir(parents=True)
        self.store = store
        podman = shutil.which("podman")
        self.runtime.write_text(
            "#!/bin/sh\nXDG_CONFIG_HOME=" + shlex.quote(str(store / "config")) +
            " XDG_DATA_HOME=" + shlex.quote(str(store / "data")) +
            " exec " + shlex.quote(podman) + " --remote=false --root " +
            shlex.quote(str(store / "storage")) + " --runroot " + shlex.quote(str(store / "run")) +
            " --tmpdir " + shlex.quote(str(store / "tmp")) + " \"$@\"\n")
        self.addCleanup(self.remove_store)

    def podman(self, *args):
        return subprocess.run([self.runtime, *args], stdin=subprocess.DEVNULL,
                              capture_output=True, check=True, timeout=120).stdout.decode()

    def remove_store(self):
        # Only resources of this disposable store, and only by this test's names.
        for name in self.podman("ps", "--all", "--format", "{{.Names}}").split():
            if name.startswith(self.prefix):
                self.podman("rm", "--force", "--", name)
        for name in self.podman("volume", "ls", "--format", "{{.Name}}").split():
            if name.startswith(self.prefix):
                self.podman("volume", "rm", "--force", "--", name)
        subprocess.run([shutil.which("podman"), "--remote=false", "unshare", "rm", "-rf", "--",
                        self.store], stdin=subprocess.DEVNULL, check=True, timeout=120)

    def container(self, name, rootfs, *options):
        # Created, never started: a stopped container still holds its mounts.
        self.podman("create", "--name", self.prefix + "-" + name, "--network", "none",
                    *options, "--rootfs", str(rootfs), "true")
        return self.prefix + "-" + name

    def test_real_inventory_vetoes_and_an_eligible_purge(self):
        inside = self.root / "sub"
        inside.mkdir()
        rootfs = self.store / "rootfs"
        bound = self.container("bind", rootfs, "--volume", f"{inside}:/mnt")
        self.assertEqual(self.probe(mode="remove", pending="pending"), "container")
        self.podman("rm", "--", bound)
        volume = self.prefix + "-bound"
        self.podman("volume", "create", "--opt", "type=none", "--opt", "o=bind",
                    "--opt", f"device={inside}", volume)
        self.assertEqual(self.probe(mode="remove", pending="pending"), "volume")
        self.podman("volume", "rm", "--", volume)
        external = self.container("rootfs", inside)
        self.assertEqual(self.probe(mode="remove", pending="pending"), "container")
        self.podman("rm", "--", external)

        unrelated = self.parent / "other-remote.0123456789abcdef01234567"
        unrelated.mkdir()
        (unrelated / "work").write_text("keep")
        kept = [self.container("one", rootfs), self.container("two", rootfs, "--volume",
                                                                 f"{self.home / 'origin'}:/src")]
        volumes = [self.prefix + "-data", self.prefix + "-elsewhere"]
        self.podman("volume", "create", volumes[0])
        self.podman("volume", "create", "--opt", "type=none", "--opt", "o=bind",
                    "--opt", f"device={self.home / 'origin'}", volumes[1])
        self.assertEqual(self.probe(mode="remove", pending="pending"), "removed")
        self.assertFalse(self.root.exists())
        self.assertEqual((unrelated / "work").read_text(), "keep")
        for name in kept:
            self.podman("container", "exists", name)
        for name in volumes:
            self.podman("volume", "exists", name)
        self.assertTrue((self.home / "origin/tracked").exists())


if __name__ == "__main__":
    unittest.main()
