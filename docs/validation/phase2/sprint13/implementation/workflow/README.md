# Local release workflow review

The workflow was checked at product commit `1952a6ef282af802f2958d77f31407019adf0301`. The [local transcript](workflow.txt) contains actionlint, the structural YAML/permissions check and nine offline contract tests. The [admission transcript](dispatch.txt) exercises a feature branch with both values of the boolean input. The read-only run selected `release-candidate` and exited 0; the explicit false input exited 1 as required. The tag controls used a temporary local Git repository and a mock branch-protection response.

| Boundary | Evidence |
| --- | --- |
| Third-party code | All six distinct Action pins resolve to commit objects in their official repositories. The x86_64 manylinux image manifest and config match their SHA-256 digests. [Action commit objects](action-commits.json) · [OCI manifest](image.json) |
| Verification permissions | The workflow defaults to `contents: read`. Manual runs never enter a publishing job. Successful stable tags must match Cargo, Python and the dated CHANGELOG entry; the tag must peel to the tested commit in protected main. [Workflow and negative controls](workflow.txt) |
| Publication permissions | Only the GitHub publisher requests `contents: write`. The two independent index jobs request `id-token: write` in their named environments. They recheck the remote tag after environment admission, compare published digests, and stage only missing wheels. [Release workflow](../../../../../../.github/workflows/release.yml) |
| Tested bytes | Assembly receives immutable artifact IDs from the same run, recomputes file hashes and compares its inventory with the tested per-platform receipts. A nine-file digest binds publisher input to the assembled inventory. The substitution, missing/extra file and conflicting-digest controls are recorded in the local transcript. |
| Notices | The lock reconciliation verifies 421 registry archives and 209 bundled notice texts. All external package identities and checksums and the reviewed license policy are compared with the approved baseline. [Notices](notices.txt) · [SBOM reconciliation](sbom.txt) |

The maintainer approval for the first default-branch entry, the hosted feature-branch dry run, Environment configuration and account-side Trusted Publisher binding are separate deployment steps. This review only exercised local checks. [ADR-021](../../../../../adr/ADR-021-Release-Automation-and-SDK-Packaging.md)
