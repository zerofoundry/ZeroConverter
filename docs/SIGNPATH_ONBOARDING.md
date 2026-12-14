# SignPath Foundation onboarding — ZeroConverter

SignPath Foundation accepted **ZeroConverter** on 2026-12-14 and provisioned `ZeroConverter [OSS]` with a self-signed **test** certificate. This does NOT mean that the public release certificate is issued or that existing installers are signed.

## Account setup (in this exact order)

1. **Done (verified 2026-12-14):** The SignPath invitation was accepted; the user belongs to `ZeroConverter [OSS]`.
2. **Done (verified 2026-12-14):** The `CI builds` notification address was confirmed; the CI user is ACTIVE.
3. In SignPath, add the predefined trusted build system **GitHub.com** to the organization, then link it to the ZeroConverter project. Install the official SignPath GitHub App for the public `zerofoundry/ZeroConverter` repository if the source/build policy uses it. Verify the repository selection is the public repo, not the unrelated private `BatuhanMalkoc/ZeroConverter`.
4. In the SignPath project, add a new **artifact configuration** with slug **`zeroconverter-installer-v1`**, using the checked-in `.signpath/artifact-configurations/zeroconverter-installer-v1.xml`. Optionally upload the current unsigned NSIS installer **inside a ZIP** to inspect the structure. The XML matches exactly one `ZeroConverter_*_x64-setup.exe` and signs only the outer installer. Review and save it in SignPath. Do not sign bundled third-party executables with our certificate.
5. Keep the **test-signing** policy linked to the self-signed **test** certificate. No production signing until SignPath Foundation reviews this integration and imports the real certificate.

## GitHub repository settings

Under `zerofoundry/ZeroConverter` > Settings > Secrets and variables > Actions, configure:

- **Secret** `SIGNPATH_API_TOKEN`: a scoped SignPath API token with permission to submit a signing request to this project. Never commit it.
- **Variable** `SIGNPATH_ORGANIZATION_ID`: **already configured** to the verified SignPath organization ID (2026-12-14).
- **Variable** `SIGNPATH_PROJECT_SLUG`: **still needed**: copy the *Slug* field (not the display name) from the existing ZeroConverter project in SignPath.
- **Variable** `SIGNPATH_TEST_POLICY_SLUG`: **already configured** as `test-signing` (2026-12-14).

The workflow explicitly uses artifact configuration **`zeroconverter-installer-v1`**. It must exist in SignPath exactly as checked in before starting the test.

## Smoke test

1. Review the GitHub pull request for `.github/workflows/signpath-test.yml`, merge it after the GitHub App, exact project slug, artifact configuration, API token and policy are ready. `workflow_dispatch` on GitHub requires the workflow file to exist on the default branch.
2. From Actions > SignPath test signing > Run workflow, start one manual run. There is no push/PR auto-sign, and this workflow does not create a GitHub Release.
3. GitHub-hosted Windows runner builds the Rust CLI and NSIS installer from the public source. It uploads the exact unsigned installer as a GitHub Actions artifact. The official pinned SignPath action submits the GitHub artifact ID for origin verification.
4. Approve the test signing request in SignPath if the policy requires it; observe the signed test artifact returned to the workflow. Download it and independently inspect the signature. Because the test certificate is self-signed, Windows may report an untrusted chain; **do not share this test build as a public release**.
5. Send SignPath support the successful signing request details, repository/build link and artifact-configuration info. Wait for their review and the real release certificate.

## Production release integration — separate change after certificate issuance

The current `scripts/release.mjs` produces a Tauri updater signature while building the unsigned NSIS installer. Signing the NSIS installer *after* that would change its bytes and invalidate the `.sig` and update manifest. Production requires an explicit release pipeline: build exact app/CLI, sign the correct binaries before packaging where needed, produce NSIS installer, SignPath-sign the final installer, then use the Tauri updater signing key to sign **those final signed installer bytes**. Build hashes, `latest.json`, `SHA256SUMS.txt` and CLI ZIP from the final content. Verify Authenticode publisher/timestamp and the Tauri updater signature before publishing. Do not upload or publish releases from this test workflow.

Official references:
- https://docs.signpath.io/trusted-build-systems/github
- https://docs.signpath.io/artifact-configuration/
- https://github.com/SignPath/github-action-submit-signing-request
