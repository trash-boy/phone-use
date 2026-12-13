import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("nas_migration", Path(__file__).parents[1] / "nas-migration.py")
nas = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nas)
SECRET = "synthetic-secret-do-not-log"
IMAGE = "iphone-control-gateway:original-tag"
ID = "sha256:" + "b" * 64


class MigrationTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.commands = []
        self.writes = []
        self.images = {IMAGE: ID}
        self.containers = {}
        self.fail_rename = None
        self.restart_on_rename = None
        self.alter_candidate = False
        self.fixture("acceptance")
        mocked = patch.object(nas.subprocess, "run", side_effect=self.fake_run)
        mocked.start()
        self.addCleanup(mocked.stop)

    def fixture(self, stack):
        self.stack = stack
        self.old, self.new = nas.STACKS[stack]
        self.directory = self.root / self.old
        self.directory.mkdir()
        self.link = self.root / self.new
        self.base = self.directory / "compose.yaml"
        self.override = self.directory / "compose.override.yaml"
        self.record = self.directory / nas.STATE
        self.alias = self.new + ":original-tag"
        (self.directory / ".env").write_text("TOKEN=" + SECRET)
        sources = [self.directory / "logs", self.directory / "runtime", self.root / "accounts", self.root / "ai"]
        for source in sources:
            source.mkdir(exist_ok=True)
        binds = [{"type": "bind", "source": str(p), "target": "/app/" + p.name} for p in sources]
        services = {"control": {"container_name": self.old, "image": IMAGE, "network_mode": "host",
                                "volumes": binds, "environment": {"TOKEN": SECRET}}}
        if stack == "acceptance":
            services["tunnel"] = {"container_name": self.old + "-tunnel", "image": "tunnel:keep",
                                  "network_mode": "host", "command": ["relay", SECRET]}
        else:
            services["database"] = {"container_name": "unrelated", "image": "database:keep"}
        self.base.write_text(json.dumps({"name": self.old, "services": services}))
        for key, service in services.items():
            name = service["container_name"]
            labels = {"project": self.old, "service": key, "project.working_dir": str(self.directory),
                      "project.config_files": str(self.base)}
            self.containers[name] = {
                "Id": "id-" + name, "Name": "/" + name, "Image": ID, "State": {"Running": True, "StartedAt": "initial"},
                "HostConfig": {"NetworkMode": "host"},
                "Config": {"Image": service["image"], "Env": ["TOKEN=" + SECRET],
                           "Labels": {"com.docker.compose." + k: v for k, v in labels.items()}},
                "Mounts": [{"Type": "bind", "Source": v["source"], "Destination": v["target"], "RW": True}
                           for v in service.get("volumes", [])],
            }

    def fake_run(self, cmd, *, cwd, env, input, **kwargs):
        self.assertEqual(cmd[:3], ["docker", "--host", "unix:///var/run/docker.sock"])
        self.assertEqual(cwd, self.directory)
        self.assertEqual(set(env), {"PATH", "HOME"})
        args = cmd[3:]
        self.commands.append(args)
        self.assertNotIn(SECRET, str(cmd) + input)
        op = args[:2]
        if op in (["image", "tag"], ["container", "rename"]):
            self.assertEqual(self.record.stat().st_mode & 0o777, 0o600)
            raw = self.record.read_text()
            self.assertNotIn(SECRET, raw)
            record = json.loads(raw)
            step = "alias" if op == ["image", "tag"] else "tunnel" if args[3].endswith("-tunnel") else "control"
            self.assertIsNone(record["progress"][step])
            self.assertEqual(record["original"]["members"]["control"],
                             {"Id": "id-" + self.old, "Image": ID, "StartedAt": "initial"})
        if args[0] == "compose":
            self.assertEqual(args[-3:], ["config", "--format", "json"])
            config = json.loads(self.base.read_text())
            if "-f" not in args and self.override.exists():
                input = self.override.read_text()
            if input:
                overlay = json.loads(input.split("\n", 1)[1])
                self.assertEqual(overlay["name"], self.old)
                for key, fields in overlay["services"].items():
                    config["services"][key].update(fields)
                if self.alter_candidate:
                    config["services"]["control"]["volumes"] = []
            out = json.dumps(config)
        elif op == ["container", "ls"]:
            self.assertIn("--all", args)
            out = "\n".join(self.containers)
        elif op == ["container", "inspect"]:
            out = json.dumps([self.containers[args[-1]]])
        elif op == ["image", "ls"]:
            out = "\n".join(f"{k} {v}" for k, v in self.images.items())
        elif op == ["image", "tag"]:
            self.writes.append(args)
            self.assertEqual(args[2], ID)
            self.images[args[3]] = ID
            out = ""
        elif op == ["container", "rename"]:
            self.writes.append(args)
            if self.fail_rename == args[-1]:
                raise subprocess.CalledProcessError(1, cmd, output=SECRET, stderr=SECRET)
            old, = (k for k, v in self.containers.items() if v.get("Id") == args[2])
            self.assertNotIn(args[3], self.containers)
            self.containers[args[3]] = self.containers.pop(old)
            self.containers[args[3]]["Name"] = "/" + args[3]
            if self.restart_on_rename == args[3]:
                self.containers[args[3]]["State"]["StartedAt"] = "restarted"
            out = ""
        else:
            self.fail(f"Unexpected Docker command {op}")
        return subprocess.CompletedProcess(cmd, 0, out, SECRET)

    def invoke(self, *flags, status=0):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            result = nas.main(["--root", str(self.root), "--stack", self.stack, *flags])
        self.assertNotIn(SECRET, output.getvalue())
        self.assertEqual(result, status, output.getvalue())
        return output.getvalue()

    def test_preview_is_read_only_and_redacted(self):
        with patch.dict(os.environ, {"DOCKER_HOST": "tcp://remote", "DOCKER_CONTEXT": "remote"}):
            output = self.invoke()
        self.assertIn("PREVIEW", output)
        self.assertIn("iphone-control-v2-tunnel -> phone-use-acceptance-tunnel", output)
        self.assertFalse(self.writes or self.override.exists() or os.path.lexists(self.link) or self.record.exists())

    def test_acceptance_apply_and_rollback_preserve_paths_and_other_stacks(self):
        self.containers["iphone-control"] = self.containers["unrelated-tunnel"] = {}
        original = self.base.read_bytes()
        runtime = self.directory / "runtime"
        marker = runtime / "state"
        marker.write_text(SECRET)
        self.invoke("--apply")
        self.assertEqual(self.base.read_bytes(), original)
        self.assertTrue((self.link / "runtime").samefile(runtime))
        self.assertNotIn(SECRET, self.override.read_text())
        overlay = json.loads(self.override.read_text().split("\n", 1)[1])
        self.assertEqual(overlay["services"], {"control": {"image": self.alias, "container_name": self.new},
                                               "tunnel": {"container_name": self.new + "-tunnel"}})
        self.assertEqual(self.images, {IMAGE: ID, self.alias: ID})
        self.assertEqual(self.containers[self.new]["Id"], "id-" + self.old)
        self.assertIn(self.new + "-tunnel", self.containers)
        self.writes.clear()
        self.invoke("--rollback")
        self.assertFalse(self.writes)
        self.invoke("--apply", status=1)
        self.assertFalse(self.writes)
        self.invoke("--rollback", "--apply")
        self.assertFalse(os.path.lexists(self.link) or self.override.exists() or self.record.exists())
        self.assertEqual(self.base.read_bytes(), original)
        self.assertEqual(marker.read_text(), SECRET)
        self.assertEqual(set(self.containers), {self.old, self.old + "-tunnel", "iphone-control", "unrelated-tunnel"})
        self.assertEqual(self.images[self.alias], ID)

    def test_existing_nas_image_namespace_preserves_the_exact_tag(self):
        image = "migration/iphone-control:20261205-v2-95cdbe3"
        alias = "migration/phone-use-acceptance:20261205-v2-95cdbe3"
        self.images = {image: ID}
        self.containers[self.old]["Config"]["Image"] = image
        config = json.loads(self.base.read_text())
        config["services"]["control"]["image"] = image
        self.base.write_text(json.dumps(config))
        self.invoke()
        self.assertFalse(self.writes)
        self.invoke("--apply")
        self.assertEqual(self.images, {image: ID, alias: ID})
        self.invoke("--rollback", "--apply")
        self.assertEqual(self.containers[self.old]["Image"], ID)

    def test_production_requires_confirmation_in_both_directions(self):
        self.fixture("production")
        self.invoke()
        self.invoke("--apply", status=1)
        self.assertFalse(self.writes)
        self.images[self.alias] = ID
        self.invoke("--apply", "--confirm-production")
        self.assertEqual(self.writes, [["container", "rename", "id-iphone-control", "phone-use"]])
        self.invoke("--apply", "--rollback", status=1)
        self.invoke("--apply", "--rollback", "--confirm-production")
        self.assertIn("unrelated", self.containers)
        self.assertIn("iphone-control-v2-tunnel", self.containers)

    def test_refuses_dependency_on_literal_name_but_keeps_service_dependencies(self):
        self.fixture("production")
        config = json.loads(self.base.read_text())
        config["services"]["control"]["depends_on"] = {"database": {"condition": "service_started"}}
        self.base.write_text(json.dumps(config))
        self.invoke()
        config["services"]["database"]["network_mode"] = "container:iphone-control"
        self.base.write_text(json.dumps(config))
        self.invoke("--apply", "--confirm-production", status=1)
        self.assertFalse(self.writes or self.override.exists())

    def test_refuses_wrong_tunnel_and_untagged_or_remote_gateway(self):
        original = json.loads(self.base.read_text())
        for service, field, value in [("tunnel", "container_name", "unrelated-tunnel"),
                                      ("tunnel", "network_mode", "bridge"),
                                      ("control", "image", "other/repo:tag"),
                                      ("control", "image", "untagged")]:
            with self.subTest(value=value), patch.dict(original["services"][service], {field: value}):
                self.base.write_text(json.dumps(original))
                self.invoke("--apply", status=1)
                self.assertFalse(self.writes or self.override.exists())

    def test_conflicts_and_drift_stop_before_writes(self):
        control = self.containers[self.old]
        cases = [(self.images, self.alias, "other"), (self.images, IMAGE, "other"),
                 (self.containers, self.new + "-tunnel", {}), (control["State"], "Running", False),
                 (control["Mounts"][0], "Source", "/elsewhere"), (control["Config"], "Image", SECRET),
                 (control["Config"]["Labels"], "com.docker.compose.project", "other"),
                 (self.containers[self.old + "-tunnel"]["Config"]["Labels"], "com.docker.compose.service", "other")]
        for obj, key, value in cases:
            with self.subTest(key=key), patch.dict(obj, {key: value}):
                self.invoke("--apply", status=1)
                self.assertFalse(self.writes or self.override.exists() or os.path.lexists(self.link))
        self.alter_candidate = True
        self.invoke("--apply", status=1)
        self.assertFalse(self.writes)

    def test_refuses_existing_paths_including_broken_links_and_multiple_files(self):
        for path in (self.link, self.override, self.directory / "docker-compose.yml",
                     self.directory / "docker-compose.override.yml"):
            with self.subTest(path=path):
                path.symlink_to("does-not-exist")
                self.invoke("--apply", status=1)
                self.assertTrue(path.is_symlink())
                path.unlink()
        self.link.mkdir()
        self.invoke("--apply", status=1)
        self.assertFalse(self.commands)

    def test_rollback_refuses_modified_override_or_redirected_link(self):
        self.invoke("--apply")
        self.writes.clear()
        self.link.unlink()
        self.link.symlink_to("other-stack")
        self.invoke("--rollback", "--apply", status=1)
        self.link.unlink()
        self.override.write_text(SECRET)
        self.invoke("--rollback", "--apply", status=1)
        self.assertEqual(self.override.read_text(), SECRET)
        self.assertFalse(self.writes)

    def test_unexpected_mount_or_permission_change_stops_before_writes(self):
        mounts = self.containers[self.old]["Mounts"]
        with patch.dict(mounts[0], {"RW": False}):
            self.invoke("--apply", status=1)
        mounts.append(dict(mounts[0], Destination="/extra"))
        self.invoke("--apply", status=1)
        self.assertFalse(self.writes or self.override.exists())

    def assert_rollback_refused_without_writes(self):
        self.writes.clear()
        with patch.object(nas, "publish", side_effect=AssertionError("unexpected publish")), \
             patch.object(Path, "unlink", side_effect=AssertionError("unexpected unlink")):
            self.invoke("--rollback", status=1)
            self.invoke("--rollback", "--apply", status=1)
        self.assertFalse(self.writes)

    def test_rollback_refuses_replacement_with_matching_labels_and_image(self):
        self.invoke("--apply")
        for name in (self.new, self.new + "-tunnel"):
            with self.subTest(name=name), patch.dict(self.containers[name], Id="replacement"):
                self.assert_rollback_refused_without_writes()
        self.assertTrue(self.record.exists() and self.link.is_symlink() and self.override.exists())

    def test_rollback_checks_unrenamed_member_after_partial_failure(self):
        self.fail_rename = self.new + "-tunnel"
        self.invoke("--apply", status=1)
        with patch.dict(self.containers[self.old + "-tunnel"], Id="replacement"):
            self.assert_rollback_refused_without_writes()
        self.invoke("--rollback", "--apply")
        self.assertFalse(self.record.exists())

    def test_rollback_rejects_new_start_time_and_image_drift_even_if_retagged(self):
        self.invoke("--apply")
        for name in (self.new, self.new + "-tunnel"):
            with self.subTest(name=name), patch.dict(self.containers[name]["State"], StartedAt="later"):
                self.assert_rollback_refused_without_writes()
            tags = {IMAGE: "changed", self.alias: "changed"} if name == self.new else {}
            with self.subTest(name=name), patch.dict(self.containers[name], Image="changed"), \
                 patch.dict(self.images, tags):
                self.assert_rollback_refused_without_writes()

    def test_rollback_binds_raw_and_interpolated_config_and_overlay(self):
        self.invoke("--apply")
        original = self.base.read_bytes()
        self.base.write_bytes(original + b"\n")
        self.assert_rollback_refused_without_writes()
        self.base.write_bytes(original)
        compose = nas.compose

        def changed_environment(*args, **kwargs):
            config = compose(*args, **kwargs)
            config["services"]["control"]["environment"]["TOKEN"] = SECRET + "-changed"
            return config

        with patch.object(nas, "compose", side_effect=changed_environment):
            self.assert_rollback_refused_without_writes()
        self.override.write_text(SECRET)
        self.assert_rollback_refused_without_writes()

    def test_default_config_drift_refused_but_failed_initial_load_is_recoverable(self):
        compose = nas.compose

        def default_drift(directory, *files, **kwargs):
            config = compose(directory, *files, **kwargs)
            if not files and self.override.exists():
                config["services"]["control"]["environment"]["TOKEN"] = "changed"
            return config

        with patch.object(nas, "compose", side_effect=default_drift):
            self.invoke("--apply", status=1)
            self.assertTrue(self.override.exists())
            self.assertFalse(os.path.lexists(self.link))
            self.invoke("--rollback", "--apply")
        self.invoke("--apply")
        with patch.object(nas, "compose", side_effect=default_drift):
            self.assert_rollback_refused_without_writes()

    def test_completed_steps_cannot_disappear_or_revert(self):
        self.invoke("--apply")
        alias_id = self.images.pop(self.alias)
        self.assert_rollback_refused_without_writes()
        self.images[self.alias] = alias_id
        self.link.unlink()
        self.assert_rollback_refused_without_writes()
        self.link.symlink_to(self.old)
        overlay = self.override.read_bytes()
        self.override.unlink()
        self.assert_rollback_refused_without_writes()
        self.override.write_bytes(overlay)
        self.containers[self.old] = self.containers.pop(self.new)
        self.containers[self.old]["Name"] = "/" + self.old
        self.assert_rollback_refused_without_writes()

    def test_record_creation_is_exclusive_even_if_path_appears_after_preview(self):
        link = os.link

        def race(temp, path):
            self.assertEqual(path, self.record)
            path.write_text(SECRET)
            link(temp, path)

        with patch.object(nas.os, "link", side_effect=race):
            self.invoke("--apply", status=1)
        self.assertEqual(self.record.read_text(), SECRET)
        self.invoke("--apply", status=1)
        self.record.unlink()
        self.record.symlink_to("absent")
        self.invoke("--apply", status=1)
        self.assertTrue(self.record.is_symlink())
        self.assertFalse(self.writes or self.override.exists() or os.path.lexists(self.link))

    def test_checkpoint_never_overwrites_record_changed_during_tag(self):
        docker = nas.docker

        def change_record(directory, *args, **kwargs):
            result = docker(directory, *args, **kwargs)
            if args[:2] == ("image", "tag"):
                self.record.write_text(SECRET)
            return result

        with patch.object(nas, "docker", side_effect=change_record):
            self.invoke("--apply", status=1)
        self.assertEqual(self.record.read_text(), SECRET)
        self.assertFalse(self.override.exists() or os.path.lexists(self.link))
        self.assertEqual(self.writes, [["image", "tag", ID, self.alias]])

    def test_missing_corrupt_or_unsafe_record_never_authorizes_rollback(self):
        self.invoke("--apply")
        data = self.record.read_bytes()
        self.assertNotIn(SECRET.encode(), data)
        self.record.chmod(0o644)
        self.assert_rollback_refused_without_writes()
        self.record.chmod(0o600)
        self.record.write_bytes(data.replace(b"initial", b"changed"))
        self.assert_rollback_refused_without_writes()
        self.record.write_bytes(data[:20])
        self.assert_rollback_refused_without_writes()
        self.record.unlink()
        self.assert_rollback_refused_without_writes()
        other = self.directory / "other"
        other.write_bytes(data)
        other.chmod(0o600)
        self.record.symlink_to(other)
        self.assert_rollback_refused_without_writes()
        self.record.unlink()
        os.link(other, self.record)
        self.assert_rollback_refused_without_writes()

    def test_recovery_after_tag_and_before_link_creation(self):
        with patch.object(nas.os, "replace", side_effect=OSError(SECRET)):
            self.invoke("--apply", status=1)
        self.assertTrue(self.record.exists())
        self.assertFalse(self.override.exists())
        self.assertEqual(self.images[self.alias], ID)
        self.writes.clear()
        self.invoke("--apply", status=1)
        self.invoke("--rollback", "--apply")
        self.assertFalse(self.record.exists() or self.writes)
        with patch.object(Path, "symlink_to", side_effect=OSError(SECRET)):
            self.invoke("--apply", status=1)
        self.assertTrue(self.record.exists() and self.override.exists())
        self.invoke("--rollback", "--apply")
        self.assertFalse(self.record.exists() or self.override.exists() or self.writes)

    def test_crash_between_rename_and_checkpoint_recovers_in_both_directions(self):
        save = nas.Recovery.save
        for rollback in (False, True):
            def interrupt(recovery, **changes):
                if changes.get("control") is (not rollback):
                    raise OSError(SECRET)
                save(recovery, **changes)

            flags = ["--rollback"] if rollback else []
            with patch.object(nas.Recovery, "save", interrupt):
                self.invoke("--apply", *flags, status=1)
            self.assertIsNone(json.loads(self.record.read_text())["progress"]["control"])
            self.invoke("--rollback")
        self.writes.clear()
        self.invoke("--rollback", "--apply")
        self.assertFalse(self.writes or self.record.exists() or self.override.exists() or self.link.exists())

    def test_failed_rollback_rechecks_already_restored_container_before_retry(self):
        self.invoke("--apply")
        self.fail_rename = self.old + "-tunnel"
        self.invoke("--rollback", "--apply", status=1)
        self.assertIn(self.old, self.containers)
        with patch.dict(self.containers[self.old], Id="replacement"):
            self.assert_rollback_refused_without_writes()
        self.fail_rename = None
        self.invoke("--rollback", "--apply")
        self.assertEqual(self.writes, [["container", "rename", "id-" + self.old + "-tunnel", self.old + "-tunnel"]])
        self.assertFalse(self.record.exists())

    def test_rollback_retry_after_cleanup_interruption(self):
        self.invoke("--apply")
        save = nas.Recovery.save
        for step in ("link", "override"):
            def interrupt(recovery, **changes):
                if changes.get(step) is False:
                    raise OSError(SECRET)
                save(recovery, **changes)

            with patch.object(nas.Recovery, "save", interrupt):
                self.invoke("--rollback", "--apply", status=1)
            self.assertTrue(self.record.exists())
            self.assertFalse(os.path.lexists(self.link))
            self.assertEqual(self.override.exists(), step == "link")
        self.writes.clear()
        self.invoke("--rollback", "--apply")
        self.assertFalse(self.record.exists() or self.writes)

    def test_restart_during_rename_stops_before_tunnel_and_preserves_rollback(self):
        self.restart_on_rename = self.new
        output = self.invoke("--apply", status=1)
        self.assertIn("start time changed", output)
        self.assertIn(self.old + "-tunnel", self.containers)
        self.assertTrue(self.override.exists())
        record = json.loads(self.record.read_text())
        self.assertEqual(record["original"]["members"]["control"]["StartedAt"], "initial")
        self.assertEqual(record["restart"], {"control": "restarted"})
        with patch.dict(self.containers[self.new]["State"], StartedAt="restarted-again"):
            self.assert_rollback_refused_without_writes()
        self.invoke("--rollback", "--apply")
        self.assertIn(self.old, self.containers)
        self.assertFalse(self.override.exists())

    def test_restart_during_rollback_stops_cleanup_and_blocks_retry(self):
        self.invoke("--apply")
        self.restart_on_rename = self.old
        self.invoke("--rollback", "--apply", status=1)
        self.assertIn(self.new + "-tunnel", self.containers)
        self.assertTrue(self.override.exists() and self.link.is_symlink() and self.record.exists())
        self.assert_rollback_refused_without_writes()

    def test_interrupted_rename_can_be_rolled_back_without_restarting(self):
        self.fail_rename = self.new + "-tunnel"
        self.invoke("--apply", status=1)
        self.assertIn(self.new, self.containers)
        self.assertIn(self.old + "-tunnel", self.containers)
        self.writes.clear()
        self.invoke("--rollback", "--apply")
        self.assertEqual(self.writes, [["container", "rename", "id-" + self.old, self.old]])
        self.assertFalse(self.override.exists() or os.path.lexists(self.link))


if __name__ == "__main__":
    unittest.main()
