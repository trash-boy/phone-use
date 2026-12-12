"""Check first-party dependency directions, including optional and target-specific edges.

Run from any directory with `python3 -I tests/check_architecture.py`. No registry
access or Rust compilation is required. Integration tests may link peer apps.
"""
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
LAYERS = {
    "core": {"core"},
    "platforms": {"core", "platforms"},
    "interfaces": {"core", "interfaces"},
    "console": {"core", "platforms", "interfaces"},
    "apps": {"core", "platforms", "interfaces"},
}


def check(packages):
    paths = {p["name"]: Path(p["manifest_path"]).parent.relative_to(ROOT) for p in packages}
    for pkg in packages:
        name = pkg["name"]
        location = paths[name]
        layer = location.parts[0]
        if layer not in LAYERS:
            yield f"{location}: unknown workspace layer"
            continue
        expected = {"apps/cli": "phone-use", "console/wasm": "phone-use-console"}.get(
            location.as_posix(), "phone-use-" + location.name
        )
        if name != expected:
            yield f"{location}: expected package {expected}, found {name}"
        for dep in pkg["dependencies"]:
            target = dep["name"]
            if dep["kind"] == "dev" or target not in paths:
                continue
            other = paths[target].parts[0]
            # The installed CLI hosts the daemon and optionally embeds the gateway.
            if name == "phone-use" and target in {"phone-use-daemon", "phone-use-gateway"}:
                continue
            if other not in LAYERS[layer]:
                yield f"{name} -> {target}: {layer} cannot depend on {other}"
            if name == "phone-use-gateway" and other == "platforms":
                if target != "phone-use-ios-sign" or not dep["optional"]:
                    yield f"{name} -> {target}: only optional signing belongs on the gateway"


def main():
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--no-deps", "--format-version=1", "--locked", "--offline",
    ], cwd=ROOT))
    errors = list(check(metadata["packages"]))
    for error in errors:
        print(error, file=sys.stderr)
    print(f"Checked {len(metadata['packages'])} workspace packages: {len(errors)} boundary violations")
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
