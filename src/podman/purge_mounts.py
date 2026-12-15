# Called under the checkout lock. Inspect stopped containers as well as
# running ones, including an external root filesystem, and named volumes
# whose storage a local driver binds to a host directory even while unused.
# Keep each response private and bounded. Return the dependent kind or None.
# An incomplete inventory raises Failed with a fixed cause: a runtime that
# cannot be observed never decides whether the checkout is kept.
CONTAINER_LIMIT = 4096


def runtime_dependents(runtime, own_id, overlaps):
    def unique_object(pairs):
        fields = dict(pairs)
        if len(fields) != len(pairs):
            raise ValueError()
        return fields

    def query(args, limit, failure, overflow):
        try:
            proc = subprocess.Popen([runtime, *args], stdin=subprocess.DEVNULL,
                                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        except OSError:
            raise Failed(failure)
        try:
            data = proc.stdout.read(limit + 1)
            if len(data) > limit:
                raise Failed(overflow)
            if proc.wait() != 0:
                raise Failed(failure)
            return data
        finally:
            proc.kill()
            proc.wait()
            proc.stdout.close()

    def sources(mounts, rootfs):
        if not isinstance(mounts, (list, type(None))) or not isinstance(rootfs, str):
            raise TypeError()
        for mount in mounts or ():
            kind, source = mount["Type"], mount["Source"]
            if (kind not in ("bind", "volume", "tmpfs", "image", "overlay", "devpts", "glob")
                    or not isinstance(source, str)):
                raise TypeError()
            # Podman reports OCI devpts mounts (e.g. toolbox/distrobox) with
            # Type "bind", Source "devpts", and Destination "/dev/pts".
            if (kind == "bind" and source == "devpts"
                    and mount.get("Destination") == "/dev/pts"):
                continue
            # A bind mount always names a host path; without one the record
            # is incomplete, never evidence of no dependency.
            if kind == "bind" and not os.path.isabs(source):
                raise ValueError()
            # Image and similar mounts name no host path.
            if kind != "tmpfs" and os.path.isabs(source):
                yield source
        # Podman records an overlay root filesystem with its :O option.
        if rootfs:
            yield rootfs[:-2] if rootfs.endswith(":O") else rootfs

    listed = query(["ps", "--all", "--quiet", "--no-trunc"], 65 * CONTAINER_LIMIT,
                   "containers", "container-limit").split()
    try:
        ids = [container.decode() for container in listed]
    except UnicodeDecodeError:
        raise Failed("malformed-containers")
    if (len(set(ids)) != len(ids)
            or not all(re.fullmatch("[0-9a-f]{64}", container) for container in ids)):
        raise Failed("malformed-containers")
    others = [container for container in ids if container != own_id]
    if others:
        # One call for every container; each result is one line of JSON.
        lines = query(["container", "inspect", "--format", "[{{json .ID}},{{json .Mounts}},{{json .Rootfs}}]",
                       "--", *others], 16 << 20, "inspect", "inspect-limit").splitlines()
        remaining = set(others)
        found = []
        try:
            for line in lines:
                record = json.loads(line.decode("utf-8"), object_pairs_hook=unique_object)
                if not isinstance(record, list):
                    raise TypeError()
                container, mounts, rootfs = record
                remaining.remove(container)
                found.extend(sources(mounts, rootfs))
        except (ValueError, TypeError, KeyError):
            raise Failed("malformed-containers")
        if remaining:
            raise Failed("malformed-containers")
        if any(overlaps(source) for source in found):
            return "container"
    try:
        volumes = json.loads(query(["volume", "inspect", "--all"], 4 << 20, "volumes",
                                   "volume-limit").decode("utf-8"), object_pairs_hook=unique_object)
        if not isinstance(volumes, list):
            raise TypeError()
        stored = []
        for volume in volumes:
            options = volume["Options"]
            mountpoint = volume["Mountpoint"]
            # Podman reports no options as null or an empty mapping. Any other
            # shape is unknown, never "no options".
            if options is None:
                options = {}
            if (not isinstance(options, dict) or not isinstance(mountpoint, (str, type(None)))
                    or not all(isinstance(value, str) for value in options.values())):
                raise TypeError()
            if mountpoint:
                stored.append(mountpoint)
            device = options.get("device", "")
            bound = any(option.strip() in ("bind", "rbind")
                        for option in options.get("o", "").split(","))
            # A bind-backed volume without a device names no storage at all.
            if bound and not device:
                raise ValueError()
            if device and (os.path.isabs(device) or bound):
                stored.append(device)
    except (ValueError, TypeError, KeyError):
        raise Failed("malformed-volumes")
    if not all(os.path.isabs(source) for source in stored):
        raise Failed("malformed-volumes")
    return "volume" if any(overlaps(source) for source in stored) else None
