"""Container lookup regressions that need no live runtime."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from containers import workspace_containers


class ContainerLookup(unittest.TestCase):
    def entry(self, provider="sandbox"):
        return {"Id": "a" * 64, "Name": "sshpod-loop-sandbox.0123456789abcdef",
                "Config": {"Labels": {"sshpod.managed": "true",
                                      "sshpod.workspace": "loop",
                                      "sshpod.provider": provider}}}

    @patch("containers.sp.check_output")
    def test_uses_exact_labels_and_returns_the_real_name(self, output):
        for provider in ("sandbox", "local"):
            with self.subTest(provider=provider):
                entry = self.entry(provider)
                output.side_effect = [(entry["Id"] + "\n").encode(),
                                      json.dumps([entry]).encode()]
                self.assertEqual(workspace_containers("loop", provider), [entry])
                self.assertEqual(output.call_args_list[-2].args[0], [
                    "podman", "ps", "--all", "--no-trunc", "--format", "{{.ID}}",
                    "--filter", "label=sshpod.managed=true",
                    "--filter", "label=sshpod.workspace=loop",
                    "--filter", f"label=sshpod.provider={provider}"])
                self.assertEqual(output.call_args.args[0],
                                 ["podman", "container", "inspect", entry["Id"]])

    @patch("containers.sp.check_output", return_value=b"")
    def test_absence_does_not_inspect_an_invented_name(self, output):
        self.assertEqual(workspace_containers("loop", "sandbox"), [])
        self.assertEqual(output.call_count, 1)

    @patch("containers.sp.check_output")
    def test_foreign_containers_are_never_returned_for_cleanup(self, output):
        for label in ("sshpod.managed", "sshpod.workspace", "sshpod.provider"):
            with self.subTest(label=label):
                entry = self.entry()
                entry["Config"]["Labels"][label] = "foreign"
                output.side_effect = [(entry["Id"] + "\n").encode(),
                                      json.dumps([entry]).encode()]
                with self.assertRaisesRegex(AssertionError, "foreign container"):
                    workspace_containers("loop", "sandbox")


class RebuildFaults(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        (self.root / "bin").mkdir()
        podman = self.root / "bin/podman"
        podman.write_text('''#!/usr/bin/env bash
set -eu
if [[ $1 == container ]]; then
    case ${!#} in
        owned) echo 'true|workspace|fault' ;;
        foreign) echo 'true|elsewhere|fault' ;;
        *) echo '||' ;;
    esac
else
    printf '%s\\n' "$@" > "$SSHPOD_WORKFLOW_ROOT/invocation"
fi
''')
        podman.chmod(0o700)
        # Observe the fault's kill call without signalling the test runner.
        startup = self.root / "bash-env"
        startup.write_text('kill() { printf "%s\\n" "$*" > "$SSHPOD_WORKFLOW_ROOT/signalled"; }\n')
        self.environment = dict(os.environ, SSHPOD_WORKFLOW_ROOT=str(self.root),
                                SSHPOD_WORKFLOW_WORKSPACE="workspace", BASH_ENV=str(startup))

    def invoke(self, args, **environment):
        signal = self.root / "signalled"
        signal.unlink(missing_ok=True)
        result = subprocess.run(["bash", str(Path(__file__).with_name("rebuild_fault.sh")), *args],
                                env=dict(self.environment, **environment),
                                capture_output=True, text=True, timeout=10, check=False)
        return result, signal.exists(), (self.root / "invocation").read_text().splitlines()

    def test_concurrent_create_changes_only_a_rebuild_label(self):
        for label, code in (("sshpod.probe=token", 0), ("sshpod.rebuild=token", 125)):
            with self.subTest(label=label):
                args = ["create", "--name", "recorded-name", "--label", label, "image"]
                result, signalled, actual = self.invoke(args, CONCURRENT_CREATE="1")
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertFalse(signalled)
                expected = ["sshpod.rebuild=competing" if arg == "sshpod.rebuild=token" else arg
                            for arg in args]
                self.assertEqual(actual, expected)

    def test_create_interrupt_waits_until_the_replacement_is_created(self):
        for label, expected in (("sshpod.probe=token", False), ("sshpod.rebuild=token", True)):
            with self.subTest(label=label):
                result, signalled, _ = self.invoke(["create", "--label", label, "image"],
                                                  INTERRUPT_AFTER="create")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(signalled, expected)

    def test_interrupts_target_owned_workspaces_not_probe_cleanup(self):
        for operation in ("rm", "start", "rename"):
            for target in ("probe", "foreign", "owned"):
                with self.subTest(operation=operation, target=target):
                    args = [operation, "--", target]
                    if operation == "rename":
                        args.append("recorded-destination")
                    result, signalled, actual = self.invoke(args, INTERRUPT_AFTER=operation)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(signalled, target == "owned")
                    self.assertEqual(actual, args)


if __name__ == "__main__":
    unittest.main()
