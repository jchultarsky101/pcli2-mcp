# CI and release guide

## Local checks

Run from the repository root with stable Rust, actionlint, cargo-audit and cargo-deny installed.

```sh
cargo fmt --all --check
rustfmt --edition 2024 --check tests/fixtures/mock.rs
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo audit
cargo deny check licenses bans sources
actionlint
cargo test --locked --test cli_contract -- --ignored
```

The last command needs a real PCLI2 binary on PATH or in `PCLI2_BIN`. It walks command help and compares public command paths, local flags and format choices with the MCP tool table. It never logs in. CLI documentation generators are excluded. The wrapper handles thumbnail output and passes the client secret through the child environment.

CI tests Linux, Windows, Apple Silicon and Intel macOS. The compatibility jobs check PCLI2 2.8.0 and the latest stable release. The scheduled run also catches advisory and CLI changes between commits. Dependabot checks Cargo and GitHub Actions weekly.

## Live checks

Use a dedicated Physna identity limited to reading the designated test area. In GitHub, create the `physna-read-only` environment, restrict deployments to `main` and configure its secrets `PCLI2_CLIENT_ID` and `PCLI2_CLIENT_SECRET`. Set environment variables `PHYSNA_TEST_TENANT` and `PHYSNA_TEST_FOLDER` to the tenant short name and absolute non-root test folder. Run **Actions → Live Physna check** on main. The runner creates a temporary shared-environment configuration. No live credentials are used by CI, release builds or PRs.

Locally, select the shared environment and test tenant in PCLI2, export the two test scope variables and run the following commands.

```sh
cargo build --release --locked
python3 .github/scripts/live.py
```

The script checks the active scope, starts a temporary authenticated read-only server on loopback, compares three reads with PCLI2 and stops the server. Set `MCP_TEST_PORT` if port 49763 is in use.

## Releases

1. Update Cargo.toml, Cargo.lock and CHANGELOG.md together. Merge the preparation PR into `develop` after all required checks pass. Open the release PR from `develop` to `main` and wait for CI before merging.
2. In **Actions → Release**, select main, leave the tag blank and keep **Publish** off. Inspect the verified-release artifact. A dry run also runs on main and codex branches when release packaging inputs change.
3. Push the matching annotated `vX.Y.Z` tag on a commit reachable from main. The workflow checks version agreement, runs CI against that commit and builds all four target archives. It verifies contents, individual and combined checksums, the manifest and the SPDX SBOM before the publication job can run.
4. Verify a downloaded archive with `gh attestation verify FILE --repo jchultarsky101/pcli2-mcp`. From a directory containing the four archives, source tarball and sha256.sum, run `shasum -a 256 -c sha256.sum`.

After publication, the Release workflow dispatches **Docs** on `main` so Oranda can include the new GitHub release in the changelog. Dry runs skip this step. Check the separate **Docs** run and verify the [live changelog](https://jchultarsky101.github.io/pcli2-mcp/changelog/). If the release is already published and only the site needs a retry, run **Docs** manually on `main`. Do not republish the tag.

The **Retry without runner** workflow restarts CI and Release runs, up to three times, when every unsuccessful job was cancelled before GitHub assigned it a machine. For other transient failures, rerun failed jobs. For a runner or workflow fix, merge the fix to main, then dispatch **Release** from main with the existing tag. First dry-run that tag. Select **Publish** only to finish an unpublished release. The workflow uses the tag's code and packaging scripts and the current workflow's runner selection. Recovery requires a tag containing the CI scripts and contract tests. Existing published releases are never overwritten. If an upload left a GitHub draft, inspect it before retrying. For a source fix, use a new version.

The custom release workflow uses cargo-dist for packaging. Keep the pinned cargo-dist version in `.github/scripts/package.py` aligned with dist-workspace.toml. Update the target set in the verifier when changing platforms. Pin GitHub Actions by full commit, and update the Oranda version and SHA-256 together.
