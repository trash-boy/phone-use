#!/usr/bin/env python3
"""Preview or apply a reversible, in-place rename of one local NAS stack."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile


STACKS = {
    "acceptance": ("iphone-control-v2", "phone-use-acceptance"),
    "production": ("iphone-control", "phone-use"),
}
COMPOSE_FILES = ("compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml")
OVERRIDE = "compose.override.yaml"
STATE = ".nas-migration.json"


class Refusal(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise Refusal(reason)


def sync_directory(directory):
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def publish(path, data, previous=None):
    # Publish complete files only. First creation (including the override) must
    # never replace an existing entry, even a dangling symlink.
    fd, temp = tempfile.mkstemp(dir=path.parent, prefix=path.name + ".")
    try:
        with os.fdopen(fd, "wb") as stream:
            os.fchmod(stream.fileno(), 0o600)
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        if previous is None:
            os.link(temp, path)
        else:
            # The stacks lock serializes updates to our own verified checkpoint.
            require(read_state(path) == previous, "Migration record changed")
            os.replace(temp, path)
            temp = None
    finally:
        if temp is not None:
            os.unlink(temp)
    sync_directory(path.parent)


def read_state(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
                and stat.S_IMODE(info.st_mode) == 0o600 and info.st_nlink == 1,
                "Unsafe migration record")
        return stream.read(65537)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


class Recovery:
    """Keep original identities immutable across forward and reverse checkpoints."""

    def __init__(self, path, rollback):
        self.path = path
        self.previous = None
        self.restart = {}
        if rollback:
            self.previous = read_state(path)
            require(len(self.previous) <= 65536, "Invalid migration record")
            record = json.loads(self.previous)
            self.original = record["original"]
            self.progress = record["progress"]
            self.restart = record["restart"]
            require(self.encode() == self.previous, "Invalid migration record")
        else:
            require(not os.path.lexists(path), "Existing migration record")

    def encode(self):
        record = {"version": 1, "original": self.original, "progress": self.progress,
                  "restart": self.restart}
        record["sha256"] = hashlib.sha256(canonical(record)).hexdigest()
        return canonical(record) + b"\n"

    def verify(self, original, progress):
        if self.previous is None:
            self.original = original
        else:
            expected = dict(self.original["members"])
            # Only an immediate post-rename observation may attest a restart.
            # Never adopt a new start time from a rollback preflight.
            require(len(self.restart) <= 1, "Invalid restart record")
            for key, started in self.restart.items():
                expected[key] = dict(expected[key], StartedAt=started)
            require(dict(self.original, members=expected) == original,
                    "Original container, start time or Compose configuration changed")
            require(self.progress.keys() == progress.keys()
                    and list(self.progress.values()).count(None) <= 1
                    and all(self.progress[k] is None or self.progress[k] is value
                            for k, value in progress.items()), "Migration progress does not match live state")
        self.progress = progress

    def save(self, **changes):
        # A single null entry records intent before a potentially interrupted
        # operation. On retry only that step may be on either side of the change.
        self.progress.update(changes)
        data = self.encode()
        require(len(data) <= 65536, "Invalid migration record")
        publish(self.path, data, self.previous)
        self.previous = data

    def remove(self):
        require(read_state(self.path) == self.previous, "Migration record changed")
        self.path.unlink()
        sync_directory(self.path.parent)


def docker(directory, *args, stdin=None):
    # Neither inherited Docker contexts nor a shell should select a remote daemon.
    result = subprocess.run(
        ["docker", "--host", "unix:///var/run/docker.sock", *args], cwd=directory,
        env={"PATH": os.environ.get("PATH", os.defpath), "HOME": str(Path.home())},
        input=stdin or "", capture_output=True, text=True, timeout=30, check=True,
    )
    return result.stdout


def compose(directory, *files, stdin=None):
    flags = [arg for file in files for arg in ("-f", file)]
    return json.loads(docker(directory, "compose", *flags, "config", "--format", "json", stdin=stdin))


def config_plan(directory, base, old, new, acceptance, rollback):
    config = compose(directory, base.name)
    # Bind recovery to the physical file, its bytes and its interpolated values
    # without storing the file, environment or rendered Compose configuration.
    source_hash = hashlib.sha256(base.read_bytes()).hexdigest()
    config_hash = hashlib.sha256(canonical([str(base), source_hash, config])).hexdigest()
    require(config["name"] == old, "Unexpected Compose project")
    if not rollback:
        require(compose(directory) == config, "Unexpected default Compose configuration")
    services = config["services"]
    names = {"control": (old, new)}
    if acceptance:
        names["tunnel"] = (old + "-tunnel", new + "-tunnel")
        require(services.keys() == names.keys(), "Unexpected acceptance services")
    reserved = {name for pair in names.values() for name in pair}
    for key, service in services.items():
        if key not in names:
            require(service.get("container_name") not in reserved, "Conflicting dependency name")
        references = [service.get(field, "") for field in ("network_mode", "pid", "ipc")]
        references += service.get("volumes_from", []) + service.get("external_links", [])
        for ref in references:
            require(ref.removeprefix("container:").split(":")[0] not in reserved,
                    "Dependency refers to a container by name")
    image = services["control"]["image"]
    # Earlier NAS builds share the local migration/iphone-control repository.
    # Only allow the known namespace, never rewrite an arbitrary registry path.
    match = re.fullmatch(r"(?:(migration/)iphone-control(?:-v2)?|[a-z0-9][a-z0-9._-]*):([a-zA-Z0-9_][a-zA-Z0-9_.-]{0,127})", image)
    require(match, "Expected a local gateway image with an explicit tag")
    alias = (match[1] or "") + new + ":" + match[2]
    changes = {}
    for key, (before, after) in names.items():
        service = services[key]
        require(service.get("container_name") == before and service.get("network_mode") == "host",
                "Unexpected container name or network mode")
        changes[key] = {"container_name": after}
    changes["control"]["image"] = alias
    overlay = "# Managed by nas-migration.py\n" + json.dumps({"name": old, "services": changes}, indent=2) + "\n"
    # Let Compose parse the original, including interpolation and bind paths. Never dump it.
    candidate = compose(directory, base.name, "-", stdin=overlay)
    for key, fields in changes.items():
        services[key].update(fields)
    require(candidate == config, "Compose override changes unrelated settings")
    return names, image, alias, overlay.encode(), config, config_hash


def inspect_member(directory, base, key, name, service):
    container, = json.loads(docker(directory, "container", "inspect", name))
    labels = container["Config"]["Labels"]
    expected = {"project": directory.name, "service": key, "project.working_dir": str(directory),
                "project.config_files": str(base)}
    require(all(labels.get("com.docker.compose." + k) == v for k, v in expected.items()),
            "Container does not belong to the selected Compose file and service")
    require(container["Name"] == "/" + name and container["State"]["Running"]
            and container["HostConfig"]["NetworkMode"] == "host"
            and labels.get("com.docker.compose.oneoff", "false").lower() == "false",
            "Unexpected live container state")
    mounts = {m["Destination"]: (m["Source"], m["RW"]) for m in container["Mounts"] if m["Type"] == "bind"}
    expected_mounts = {v["target"]: (v["source"], not v.get("read_only", False))
                       for v in service.get("volumes", []) if v["type"] == "bind"}
    require(mounts == expected_mounts and all(Path(source).exists() for source, _ in mounts.values()),
            "Missing or changed bind mount")
    return container


def identity(member):
    result = {"Id": member["Id"], "Image": member["Image"], "StartedAt": member["State"]["StartedAt"]}
    require(all(isinstance(value, str) and value for value in result.values()), "Missing container identity")
    return result


def check_images(directory, image, alias, live_id):
    rows = docker(directory, "image", "ls", "--all", "--no-trunc", "--format", "{{.Repository}}:{{.Tag}} {{.ID}}")
    images = dict(row.split() for row in rows.splitlines())
    require(images.get(image) == live_id, "Gateway tag no longer matches the running image")
    require(images.get(alias, live_id) == live_id, "Target image tag points to a different image")
    return alias in images


def migrate(args):
    old, new = STACKS[args.stack]
    if args.apply and args.stack == "production":
        require(args.confirm_production, "Production writes require --confirm-production")
    require(args.root.is_absolute(), "Use an absolute stacks root")
    root = args.root.resolve(strict=True)
    directory, link = root / old, root / new
    require(directory.is_dir() and not directory.is_symlink(), "Expected a real legacy stack directory")
    bases = [directory / f for f in COMPOSE_FILES if os.path.lexists(directory / f)]
    require(len(bases) == 1 and bases[0].is_file() and not bases[0].is_symlink(),
            "Expected one regular Compose file")
    base = bases[0]
    recovery = Recovery(directory / STATE, args.rollback)
    override = directory / OVERRIDE
    progress = {"override": os.path.lexists(override), "link": os.path.lexists(link)}
    for filename in COMPOSE_FILES:
        path = (directory / filename).with_suffix(".override" + Path(filename).suffix)
        if args.rollback and path == override and progress["override"]:
            require(path.is_file() and not path.is_symlink(), "Managed override unsafe")
        else:
            require(not os.path.lexists(path), "Existing Compose override")
    if progress["link"]:
        require(args.rollback and link.is_symlink() and os.readlink(link) == old, "Target path conflict")

    names, image, alias, overlay, candidate, config_hash = config_plan(
        directory, base, old, new, args.stack == "acceptance", args.rollback)
    if progress["override"]:
        require(override.read_bytes() == overlay, "Managed override was changed")
        # A link is only created after the default Compose load succeeded. An
        # interrupted first load must still allow removal of our exact override.
        if progress["link"]:
            require(compose(directory) == candidate, "Default Compose configuration changed")

    existing = set(docker(directory, "container", "ls", "--all", "--format", "{{.Names}}").splitlines())
    renames = []
    members = {}
    for key, (before, after) in names.items():
        current = after if args.rollback and after in existing else before
        require(existing.intersection((before, after)) == {current}, "Missing container or container name conflict")
        member = inspect_member(directory, base, key, current, candidate["services"][key])
        expected_image = image if key == "control" else candidate["services"][key]["image"]
        require(member["Config"]["Image"] == expected_image, "Unexpected container image reference")
        members[key] = identity(member)
        progress[key] = current == after
        target = before if args.rollback else after
        if current != target:
            renames.append((key, current, target))
    live_id = members["control"]["Image"]
    progress["alias"] = check_images(directory, image, alias, live_id)
    recovery.verify({"stack": args.stack, "config_sha256": config_hash,
                     "overlay_sha256": hashlib.sha256(overlay).hexdigest(), "members": members}, progress)
    print("APPLY" if args.apply else "PREVIEW", args.stack, "project", old)
    if recovery.restart:
        print("Warning: restart observed during forward rename. Verify service health.")
    print("Remove" if args.rollback else "Create", STATE)
    if not args.rollback or progress["link"]:
        print("Remove" if args.rollback else "Create", f"{new} -> {old}")
    if not args.rollback or progress["override"]:
        print("Remove" if args.rollback else "Create", OVERRIDE)
    if progress["alias"] or not args.rollback:
        print("Keep image alias" if progress["alias"] else "Tag running image", new, "(same tag)")
    for _, current, target in renames:
        print("Rename", current, "->", target)
    if not args.apply:
        return

    if not args.rollback:
        if not progress["alias"]:
            recovery.save(alias=None)
            docker(directory, "image", "tag", live_id, alias)
            require(check_images(directory, image, alias, live_id), "Image alias verification failed")
            recovery.save(alias=True)
        recovery.save(override=None)
        publish(override, overlay)
        recovery.save(override=True)
        require(compose(directory) == candidate, "Default Compose configuration did not load the override")
        recovery.save(link=None)
        link.symlink_to(old, target_is_directory=True)
        sync_directory(root)
        recovery.save(link=True)
    for key, current, target in renames:
        expected = members[key]
        service = candidate["services"][key]
        require(identity(inspect_member(directory, base, key, current, service)) == expected,
                "Container changed before rename")
        recovery.save(**{key: None})
        docker(directory, "container", "rename", expected["Id"], target)
        actual = identity(inspect_member(directory, base, key, target, service))
        require(actual["Id"] == expected["Id"] and actual["Image"] == expected["Image"],
                "Container identity changed during rename")
        if actual["StartedAt"] != expected["StartedAt"]:
            if not args.rollback:
                recovery.restart[key] = actual["StartedAt"]
                recovery.save(**{key: True})
            raise Refusal("Container start time changed during rename")
        recovery.save(**{key: not args.rollback})
    if args.rollback:
        for key, (before, _) in names.items():
            member = inspect_member(directory, base, key, before, candidate["services"][key])
            require(identity(member) == members[key], "Container changed during rollback")
        if progress["link"]:
            require(link.is_symlink() and os.readlink(link) == old, "Target path conflict")
            recovery.save(link=None)
            link.unlink()
            sync_directory(root)
            recovery.save(link=False)
        if progress["override"]:
            require(not override.is_symlink() and override.read_bytes() == overlay, "Managed override was changed")
            recovery.save(override=None)
            override.unlink()
            sync_directory(directory)
            recovery.save(override=False)
        recovery.remove()
    print("Done")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--root", type=Path, required=True, help="absolute local stacks directory")
    parser.add_argument("--stack", choices=STACKS, required=True)
    parser.add_argument("--apply", action="store_true", help="execute the plan (default is preview)")
    parser.add_argument("--rollback", action="store_true", help="plan the reverse operation")
    parser.add_argument("--confirm-production", action="store_true", help="allow production writes")
    args = parser.parse_args(argv)
    try:
        fd = os.open(args.root, os.O_RDONLY | os.O_DIRECTORY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            migrate(args)
        finally:
            os.close(fd)
    except Refusal as error:
        print("Stopped:", error, file=sys.stderr)
        return 1
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, AttributeError):
        print("Stopped. Check the local stack, lock, Docker and Compose. Command output withheld.", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
