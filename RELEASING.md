# Releasing `subrun`

Releases are tag-driven (`vX.Y.Z`) and built reproducibly on GitHub Actions by [`.github/workflows/release.yml`](.github/workflows/release.yml).

## Cutting a Release

1. Update `version` in `Cargo.toml`, `extensions/subrun-lm-bridge/package.json`, and `CHANGELOG.md` via a pull request merged to `main`.
2. Ensure `make check` and CI on `main` are green.
3. Create and push an annotated SemVer tag (never move or reuse a published tag; cut the next patch if a release needs fixing):

   ```sh
   git tag -a v1.0.1 -m "subrun v1.0.1"
   git push origin v1.0.1
   ```

4. The `release` workflow compiles release archives for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu`, generates `checksums.txt` and an SPDX SBOM (`subrun-sbom.spdx.json`), attaches Sigstore-backed GitHub Artifact Attestations (`actions/attest-build-provenance`), and publishes the GitHub Release.

## Verifying a Release

Download the archive (`subrun-<target>.tar.gz`) and `checksums.txt` from the GitHub Release page, then verify both integrity and provenance:

```sh
# 1. Verify SHA-256 checksum
shasum -a 256 -c checksums.txt --ignore-missing

# 2. Verify Sigstore-backed SLSA build provenance attestation via GitHub CLI
gh attestation verify subrun-<target>.tar.gz --repo josh-quinn/subrun
```
