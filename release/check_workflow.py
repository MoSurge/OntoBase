"""Check the release workflow's triggers, artifact handoff, digest pins and least privilege."""
from pathlib import Path
import re
import sys

import yaml


class WorkflowLoader(yaml.BaseLoader):
    def construct_mapping(self, node, deep=False):
        result = super().construct_mapping(node, deep=deep)
        if len(result) != len(node.value):
            raise ValueError("Duplicate YAML mapping key")
        return result


def require(condition, cause):
    if not condition:
        raise ValueError(cause)


def validate(workflow):
    events = workflow["on"]
    require(set(events) == {"workflow_dispatch", "push"} and events["push"] == {"tags": ["v*.*.*"]}, "Unexpected release triggers")
    dry = events["workflow_dispatch"]["inputs"]["dry_run"]
    require(dry["type"] == "boolean" and dry["required"] == dry["default"] == "true", "Invalid dry-run input")
    require(workflow["permissions"] == {"contents": "read"}, "Global permissions must be read-only")
    jobs = workflow["jobs"]
    require(set(jobs) == {"preflight", "workspace", "packages", "notices", "windows", "linux", "assemble", "github-release", "testpypi", "pypi"}, "Unexpected job set")
    require(set(jobs["assemble"]["needs"]) == {"preflight", "workspace", "packages", "notices", "windows", "linux"}, "Missing validation dependency")
    action_pins = {}
    for name, job in jobs.items():
        permissions = job.get("permissions", {})
        if name in ("github-release", "pypi", "testpypi"):
            guard = "github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v') && needs.preflight.outputs.status == 'released'"
            if name != "github-release":
                guard += f" && (vars.ONTOBASE_PYPI_TARGET || 'testpypi') == '{name}'"
            require(job["if"] == guard and {"preflight", "assemble"} <= set(job["needs"]), f"{name}: incorrect release guard")
            if name == "github-release":
                require(permissions == {"contents": "write"}, "GitHub publisher permissions")
            else:
                require(permissions == {"contents": "read", "id-token": "write"} and job["environment"] == name, f"{name}: OIDC must be environment-scoped")
                require(f"== '{name}'" in job["if"], "Unbound package channel")
        else:
            require(not permissions, f"{name}: verification must inherit the read-only default")
        for step in job["steps"]:
            action = step.get("uses")
            if not action:
                continue
            require(re.fullmatch(r"[\w.-]+/[\w.-]+@[0-9a-f]{40}", action), f"Unpinned action {action}")
            slug, sha = action.split("@")
            require(action_pins.setdefault(slug, sha) == sha, f"Inconsistent pin for {slug}")
            inputs = step.get("with", {})
            if slug == "actions/checkout":
                require(inputs.get("persist-credentials") == "false", "Checkout retained credentials")
            if slug == "actions/download-artifact":
                require("artifact-ids" in inputs and not {"run-id","github-token","repository"} & inputs.keys(), "Unbound artifact download")
            if slug == "pypa/gh-action-pypi-publish":
                endpoint = {"pypi":"https://upload.pypi.org/legacy/", "testpypi":"https://test.pypi.org/legacy/"}
                require(name in endpoint and inputs == {"repository-url":endpoint[name], "packages-dir":"pending/"}, "Unexpected PyPI credentials, target or files")
    require(set(action_pins) == {"actions/checkout","actions/setup-python","actions/download-artifact","actions/upload-artifact","taiki-e/install-action","pypa/gh-action-pypi-publish"}, "Unreviewed third-party action")
    runs = "\n".join(str(s.get("run", "")) for s in jobs["linux"]["steps"])
    images = re.findall(r"quay\.io/pypa/manylinux_2_28_x86_64(?:@sha256:[0-9a-f]{64})?(?=\s)", runs)
    require(len(images) == 1 and "@sha256:" in images[0] and "--platform=linux/amd64" in runs, "Official image must be pinned for x86_64")
    for slug, sha in sorted(action_pins.items()):
        print(f"{slug}@{sha}")
    print(images[0])
    print("dispatch: artifacts only; tagged publishers: contents:write=github-release, id-token:write=testpypi/pypi")


if __name__ == "__main__":
    path = Path(sys.argv[1]) if len(sys.argv) == 2 else Path(__file__).resolve().parents[1] / ".github/workflows/release.yml"
    validate(yaml.load(path.read_text(encoding="utf-8"), Loader=WorkflowLoader))
