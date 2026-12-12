"""Find disposable fixture containers without depending on their name format."""

import json
import subprocess as sp


def workspace_containers(workspace, provider):
    labels = {"sshpod.managed": "true", "sshpod.workspace": workspace,
              "sshpod.provider": provider}
    args = ["podman", "ps", "--all", "--no-trunc", "--format", "{{.ID}}"]
    for key, value in labels.items():
        args.extend(["--filter", f"label={key}={value}"])
    ids = sp.check_output(args).decode().splitlines()
    if not ids:
        return []
    entries = json.loads(sp.check_output(["podman", "container", "inspect", *ids]))
    for entry in entries:
        actual = entry["Config"]["Labels"]
        if any(actual.get(key) != value for key, value in labels.items()):
            raise AssertionError("container lookup returned a foreign container")
    return entries
