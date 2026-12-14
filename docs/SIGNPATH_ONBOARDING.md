# SignPath Foundation onboarding — ZeroConverter

SignPath Foundation accepted **ZeroConverter** on 2026-12-14 and provisioned `ZeroConverter [OSS]` with a self-signed **test** certificate. This does NOT mean that the public release certificate is issued or that existing installers are signed.

## Account setup (in this exact order)

1. Open the SignPath **Welcome to SignPath** email and create/sign in to the account; **accept the ZeroConverter [OSS] organization invitation**.
2. Only after accepting that invitation, open the **CI user's notification email address needs confirmation** email and confirm the address.
3. In SignPath, add the predefined trusted build system **GitHub.com** to the organization, then link it to the ZeroConverter project. Install the official SignPath GitHub App for the public `zerofoundry/ZeroConverter` repository if the source/build policy uses it. Verify the repository selection is the public repo, not the unrelated private `BatuhanMalkoc/ZeroConverter`.
4. In the SignPath project, upload a **sample of the actual NSIS installer wrapped in a ZIP** and create/review an artifact configuration for a ZIP with one nested Windows PE installer. Only sign ZeroConverter's own code; do not blindly sign bundled third-party executables or libraries with our certificate. Use wildcard version handling for `ZeroConverter_*_x64-setup.exe`.
5. Keep the **test-signing** policy linked to the self-signed **test** certificate. No production signing until SignPath Foundation reviews this integration and imports the real certificate.

## GitHub repository settings

Under `zerofoundry/ZeroConverter` > Settings > Secrets and variables > Actions, configure:

- **Secret** `SIGNPATH_API_TOKEN`: a scoped SignPath API token with permission to submit a signing request to this project. Never commit it.
- **Variable** `SIGNPATH_ORGANIZATION_ID`: exact SignPath organization ID from the new organization.
- **Variable** `SIGNPATH_PROJECT_SLUG`: exact slug of the ZeroConverter project that you create/configure in SignPath.
- **Variable** `SIGNPATH_TEST_POLICY_SLUG`: exact slug of the self-signed test certificate's signing policy.

If SignPath does not use the project's default artifact configuration, adjust `artifact-configuration-slug` in the workflow explicitly to select the correct ZIP-root configuration (and review the configuration again before running).

## Smoke test

1. Review the GitHub pull request for `.github/workflows/signpath-test.yml`, merge it after the account, app and policy are ready (or manually run on its source branch).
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
