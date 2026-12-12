"""Container lookup regressions that need no live runtime."""

import json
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


if __name__ == "__main__":
    unittest.main()
