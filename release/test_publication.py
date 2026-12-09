"""Offline regression tests for release admission, digest binding and retries."""
import argparse
from contextlib import contextmanager
import copy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import call, patch

import yaml

from check_workflow import WorkflowLoader, validate
from publication import METADATA, ROOT, check_ref, compare_tested, git, github, handoff, platform_digest, prepare_pypi


class ReleaseContracts(unittest.TestCase):
    def setUp(self):
        self.addCleanup(patch.stopall)
        patch("publication.os.environ", {**os.environ, "GITHUB_REPOSITORY":"example/release-test"}).start()
        self.tag = patch("publication.verify_remote_tag").start()
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.directory = Path(self.tmp.name)
        self.version = "2.13.1"
        self.commit = "9" * 40
        self.folder = self.directory / "assets"
        self.folder.mkdir()
        self.names = ["ontobase-x86_64-unknown-linux-gnu", "ontobase-x86_64-pc-windows-msvc.exe",
                      *[f"ontobase-{self.version}-cp310-abi3-{tag}.whl" for tag in ("win_amd64", "manylinux_2_28_x86_64")]]
        self.hashes = {}
        artifacts = []
        for n in self.names:
            data = n.encode()
            (self.folder / n).write_bytes(data)
            self.hashes[n] = hashlib.sha256(data).hexdigest()
            artifacts.append({"name": n, "bytes": len(data), "sha256": self.hashes[n]})
        for n in METADATA:
            (self.folder / n).write_text(n)
        (self.folder / "manifest.json").write_text(json.dumps({"artifacts": artifacts, "engine_revision": self.commit, "status":"released", "version":self.version}))
        (self.folder / "SHA256SUMS").write_text("\n".join(f"{digest}  {n}" for n,digest in self.hashes.items())+"\n")
        self.args = argparse.Namespace(folder=self.folder, version=self.version, commit=self.commit,
                                       status="released", expected=None, channel="testpypi", pending=self.directory / "pending")
        with patch("publication.output") as output:
            self.release_hashes = handoff(self.args)
            self.args.expected = output.call_args.args[1]

    def release(self, count=9, *, draft=True):
        assets = [{"name": name, "state": "uploaded", "digest": "sha256:" + digest}
                  for name, digest in self.release_hashes.items()]
        return {"tag_name": "v" + self.version, "draft": draft, "prerelease": False,
                "body": "Release notes", "assets": assets[:count], "html_url": "https://example.invalid/release"}

    @contextmanager
    def github_api(self, initial, **after_write):
        """Each write changes the sequence of visible snapshots. The last one persists."""
        visible = [initial]
        writes = []

        def read(argv, **kwargs):
            release = visible.pop(0) if len(visible) > 1 else visible[0]
            if release is None:
                return subprocess.CompletedProcess(argv, 1, "", "gh: Not Found (HTTP 404)")
            return subprocess.CompletedProcess(argv, 0, json.dumps(release), "")

        def command(argv, **kwargs):
            if argv[:2] == ["gh", "api"]:
                return "[[]]"  # No matching draft in the paginated release list.
            self.assertEqual(argv[:2], ["gh", "release"])
            writes.append(argv[2])
            visible[:] = after_write[argv[2]]
            return ""

        with (patch("publication.output"),
              patch("publication.release_notes", return_value="Release notes"),
              patch("publication.subprocess.run", side_effect=read) as reads,
              patch("publication.subprocess.check_output", side_effect=command),
              patch("publication.time.sleep") as sleep):
            yield reads, sleep
        self.assertEqual(writes, list(after_write))

    def test_github_waits_for_created_draft(self):
        with self.github_api(None, create=[None, self.release(0)], upload=[self.release()],
                             edit=[self.release(draft=False)]) as (_, sleep):
            github(self.args)
            sleep.assert_called_once_with(1)

    def test_github_waits_for_all_uploaded_assets(self):
        with self.github_api(self.release(1), upload=[self.release(8), self.release()],
                             edit=[self.release(draft=False)]) as (_, sleep):
            github(self.args)
            sleep.assert_called_once_with(1)

    def test_github_waits_for_published_release(self):
        snapshots = [self.release(), self.release(8, draft=False), self.release(draft=False)]
        with self.github_api(self.release(), edit=snapshots) as (_, sleep):
            github(self.args)
            self.assertEqual(sleep.call_args_list, [call(1), call(1)])

    def test_github_invisible_draft_times_out_after_ten_reads(self):
        with self.github_api(None, create=[None]) as (reads, sleep):
            with self.assertRaises(RuntimeError):
                github(self.args)
            self.assertEqual(reads.call_count, 11)  # Initial lookup plus ten after create.
            self.assertEqual(sleep.call_args_list, [call(1)] * 9)

    def test_github_rejects_tampered_partial_upload_without_retry(self):
        for field, value in [("digest", "sha256:" + "0" * 64), ("name", "extra"), ("body", "changed")]:
            with self.subTest(field=field):
                partial = self.release(1)
                target = partial if field == "body" else partial["assets"][0]
                target[field] = value
                with self.github_api(self.release(0), upload=[partial, self.release()]) as (reads, sleep):
                    with self.assertRaises(ValueError):
                        github(self.args)
                    self.assertEqual(reads.call_count, 2)
                    sleep.assert_not_called()

    def test_changed_sidecar_rejected_at_handoff(self):
        (self.folder / "sbom.cdx.json").write_text("changed bytes")
        with self.assertRaises(ValueError):
            handoff(self.args)

    def test_assembly_rejects_substituted_platform_bytes(self):
        manifest_file = self.folder / "manifest.json"
        manifest = json.loads(manifest_file.read_bytes())
        for item in manifest["artifacts"]:
            windows = "windows" in item["name"] or "win_amd64" in item["name"]
            item.update(platform="windows-x86_64" if windows else "linux-x86_64",
                        kind="wheel" if item["name"].endswith(".whl") else "cli")
        self.args.windows = platform_digest(manifest["artifacts"], "windows-x86_64")
        self.args.linux = platform_digest(manifest["artifacts"], "linux-x86_64")
        manifest_file.write_text(json.dumps(manifest))
        compare_tested(self.args)
        manifest["artifacts"][0]["sha256"] = "0" * 64
        manifest_file.write_text(json.dumps(manifest))
        with self.assertRaises(ValueError):
            compare_tested(self.args)

    def test_extra_and_missing_assets_rejected(self):
        (self.folder / "extra").write_bytes(b"")
        with self.assertRaises(ValueError):
            handoff(self.args)
        (self.folder / "extra").unlink()
        (self.folder / self.names[0]).unlink()
        with self.assertRaises(ValueError):
            handoff(self.args)

    def test_only_missing_wheel_is_staged(self):
        win, linux = self.names[-2:]
        remote = {"urls":[{"filename":win,"digests":{"sha256":self.hashes[win]}}]}
        with patch("publication.remote_json",return_value=remote):
            prepare_pypi(self.args)
        self.assertEqual([p.name for p in self.args.pending.iterdir()], [linux])
        self.assertEqual((self.args.pending/linux).read_bytes(), (self.folder/linux).read_bytes())

    def test_moved_tag_blocks_registry_before_upload(self):
        self.tag.side_effect = ValueError("tag moved")
        with patch("publication.remote_json") as network, self.assertRaises(ValueError):
            prepare_pypi(self.args)
        network.assert_not_called()
        self.assertFalse(self.args.pending.exists())

    def test_same_filename_mismatched_hash_stops(self):
        remote = {"urls":[{"filename":self.names[-1],"digests":{"sha256":"0"*64}}]}
        with patch("publication.remote_json",return_value=remote), self.assertRaises(ValueError):
            prepare_pypi(self.args)
        self.assertFalse(self.args.pending.exists())

    def test_dispatch_is_read_only_for_every_ref(self):
        head = git("rev-parse","HEAD")
        with patch("publication.output") as out:
            check_ref("workflow_dispatch","refs/tags/v0.2.0","true","pypi",head)
            self.assertIn(("status","release-candidate"), [c.args for c in out.call_args_list])
        for event,ref,dry in [("workflow_dispatch","refs/heads/main","false"),("push","refs/heads/main","true"),
                              ("push","refs/tags/v1.0.0-rc.1","true"),("push","refs/tags/v01.0.0","false")]:
            with self.subTest(ref=ref), self.assertRaises(ValueError):
                check_ref(event,ref,dry,"pypi",head)

    def test_stable_tag_requires_ancestry_and_protection(self):
        repo = self.directory / "repo"
        repo.mkdir()
        def command(*args):
            return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()
        command("init", "-q", "-b", "main")
        command("config", "user.email", "release-test@example.invalid")
        command("config", "user.name", "Release contract")
        (repo / "Cargo.toml").write_text('[workspace.package]\nversion="1.2.3"\n')
        project = repo / "crates/ontobase-python"
        project.mkdir(parents=True)
        (project / "pyproject.toml").write_text('[project]\nversion="1.2.3"\n')
        (repo / "CHANGELOG.md").write_text("## v1.2.3 (2026-12-06)\n\nSample changes.\n")
        command("add", ".")
        command("commit", "-qm", "base")
        parent = command("rev-parse", "HEAD")
        command("commit", "-q", "--allow-empty", "-m", "candidate")
        head = command("rev-parse", "HEAD")
        command("tag", "-a", "v1.2.3", "-m", "candidate")
        real_output = subprocess.check_output
        protected = "true"
        def remote(argv, **kwargs):
            if argv[:2] == ["gh", "api"]:
                return protected
            return real_output(argv, **kwargs)
        with patch("publication.ROOT", repo), patch("subprocess.check_output", side_effect=remote):
            command("update-ref", "refs/remotes/origin/main", parent)
            with self.assertRaises(subprocess.CalledProcessError):
                check_ref("push","refs/tags/v1.2.3","false","pypi",head)
            command("update-ref", "refs/remotes/origin/main", head)
            with patch("publication.output") as out:
                check_ref("push","refs/tags/v1.2.3","false","testpypi",head)
                self.assertIn(("status","released"), [c.args for c in out.call_args_list])
            protected = "false"
            with self.assertRaises(ValueError):
                check_ref("push","refs/tags/v1.2.3","false","testpypi",head)
            protected = "true"
            with self.assertRaises(ValueError):
                check_ref("push","refs/tags/v1.2.3","false","https://other.example",head)

    def test_yaml_privilege_regressions_rejected(self):
        doc = yaml.load((ROOT/".github/workflows/release.yml").read_text(encoding="utf-8"),Loader=WorkflowLoader)
        for key, change in [
            ("linux", {"permissions":{"id-token":"write"}}),
            ("pypi", {"environment":"other"}),
            ("github-release", {"if":"always()"}),
            ("assemble", {"needs":["preflight"]}),
        ]:
            broken = copy.deepcopy(doc)
            broken["jobs"][key].update(change)
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate(broken)


if __name__ == "__main__":
    unittest.main()
