# SignPath Foundation onboarding — ZeroConverter

This integration is for **test-certificate onboarding**. The existing production release process and Tauri update channel remain in place. A successful test does not authorize production signing or mean that the installed application and CLI are already Authenticode-signed.

## Verified account configuration (2026-12-14)

- The `ZeroConverter [OSS]` organization invitation was accepted and the `CI builds` notification email was confirmed.
- Project slug: **`ZeroConverter`** (case-sensitive).
- Repository URL: `https://github.com/zerofoundry/ZeroConverter.git`.
- The predefined **GitHub.com** trusted build system is linked and active.
- The **`test-signing`** policy has purpose **Test signing** and uses the valid self-signed **Test certificate 2026**.
- Test signing now **requires a trusted build system and origin verification**. Allowed branch: `main`. Allowed build definition: `.github/workflows/signpath-test.yml`.
- Artifact configuration **`zeroconverter-installer-v1`** has been saved in SignPath and is **VALID**. It matches the checked-in XML at `.signpath/artifact-configurations/zeroconverter-installer-v1.xml`.
- The release certificate is **CSR PENDING** and `release-signing` is **INVALID**. Its existing policy requires trusted origin and one approval by the project maintainer. Allowed branches/build definitions are still broad defaults; restrict them to the actual production release pipeline before activation. Production signing must wait for Foundation review and certificate issuance.

The test certificate was downloaded through the authenticated SignPath UI. Its public DER certificate has SHA-256:

```text
11BED3E41D47C0070D4F0C23CE97E150FC4431CC92AADA8F337624C6814BE8D9
```

This is a certificate identity pin, not a secret. Reconfirm it against the SignPath certificate page before changing it when the test certificate is replaced.

## Scope of the onboarding test

GitHub's `upload-artifact` creates a ZIP. The XML selects exactly one `ZeroConverter_*_x64-setup.exe` inside that ZIP (the default minimum and maximum match counts are both one). The version wildcard supports subsequent versions without changing the XML.

**Only the outer NSIS installer is signed.** This test does not separately sign the installed GUI executable, bundled CLI, uninstaller, or the executable in the standalone CLI ZIP. It does not create a GitHub Release, `latest.json`, an updater `.sig`, or use the production updater private key.

The test policy restricts the build source to the public repository, `main`, and the named workflow. It does not require a manual approval, as provisioned for test signing. The future production policy and its human approval process are separate.

The official SignPath GitHub App is required when using **GitHub audit-log evaluation**. It is not a blanket prerequisite for this public-repository workflow's artifact-origin verification. Do not grant additional app permissions merely to satisfy an obsolete onboarding checklist; follow Foundation's requirements if it requests audit-log policies.

## GitHub settings

Repository: `zerofoundry/ZeroConverter` → Settings → Secrets and variables → Actions.

| Kind | Name | Required value / status |
|---|---|---|
| Variable | `SIGNPATH_ORGANIZATION_ID` | Configured to the verified organization ID |
| Variable | `SIGNPATH_PROJECT_SLUG` | Configured: `ZeroConverter` |
| Variable | `SIGNPATH_TEST_POLICY_SLUG` | Configured: `test-signing`; the workflow rejects another policy |
| Variable | `SIGNPATH_TEST_CERTIFICATE_SHA256` | Configured to the certificate pin above |
| Secret | `SIGNPATH_API_TOKEN` | **Still required:** the SignPath `CI builds` API token |

The token belongs in the repository's **Actions secret**, not a variable, source file, PR comment, or chat. It must have the existing CI user's permission to submit to `test-signing`. If its one-time value is unavailable, the maintainer must regenerate it in the SignPath CI user page and save the new value in GitHub. Do not change the Tauri updater key.

The artifact configuration slug is explicitly fixed to `zeroconverter-installer-v1`. The workflow validates required settings before building.

## First hosted test

1. Add the missing API token secret.
2. Review PR #18 and wait for the checks on its current commit to pass. Merge the reviewed workflow into `main`; GitHub requires it on the default branch before `workflow_dispatch` can be used.
3. Open Actions → **SignPath test signing** → **Run workflow**, choose `main`.
4. The GitHub-hosted Windows runner builds the CLI and NSIS installer from the same public source and uploads the unsigned installer.
5. The official pinned SignPath action submits the artifact ID. SignPath verifies its origin using the project's trusted build system and origin policy.
6. The returned artifact must have the **exact expected installer filename** and the pinned test certificate. The verifier temporarily trusts only that certificate **on the disposable GitHub-hosted Windows runner**, requires Authenticode status `Valid`, and removes the temporary trust in `finally`. It must never install this certificate into the maintainer's personal certificate store.
7. Inspect the signed-test artifact and the SignPath signing-request record. The self-signed certificate is not publicly trusted; do not distribute this artifact as a stable update.
8. After a successful run, provide the repository/workflow link, signing-request link, and artifact-configuration details to SignPath Foundation for review. Wait for its production certificate before enabling production signing.

A YAML/schema check and a successful ordinary CI run do **not** establish successful SignPath signing. That requires the hosted test above.

## Preserve automatic updates during production migration

Two independent signatures are involved:

- **Windows Authenticode:** the publisher certificate provided through SignPath.
- **Tauri updater signature:** the existing minisign/Ed25519 key already trusted by installed clients.

Keep the existing Tauri updater private/public key pair, endpoint
`https://github.com/zerofoundry/ZeroConverter/releases/latest/download/latest.json`,
and app identifier `com.zerofoundry.zeroconverter`. Do not rotate the updater key merely because Windows signing is added.

The first production-signed release must have a **new, higher version**. Do not replace an already-published version's installer with different bytes.

The production pipeline is a separate implementation, still pending:

1. Build and finalize the project's own GUI and CLI binaries, sign their intended payloads, and package the installer. Do not sign third-party code under the project's identity.
2. Account for Tauri's bundle-type binary patching if signing the main executable before a later bundling step. The locked CLI supports `--no-binary-patching`; any packaging step after signing must preserve those binary bytes. Verify the resulting installed executables and uninstaller as part of the chosen production scope.
3. Authenticode-sign the final NSIS installer through the production SignPath policy and verify its publisher, trusted chain, timestamp, and integrity.
4. Generate the Tauri updater signature for **that final Authenticode-signed installer**, using the existing updater key and `tauri signer sign --app-version <version>`. Preserve the version-bound trusted comment.
5. Generate `latest.json`, the detached `.sig`, and `SHA256SUMS.txt` from the final artifacts. Package the standalone CLI ZIP from its final intended content.
6. Upload the complete asset set to a draft release. Validate manifest/version/signature/checksum agreement and exercise an old-to-new installation/update before publishing the new stable version.

The current `scripts/release.mjs` obtains the updater signature during its unsigned-installer build. **Do not append SignPath signing to it and reuse the earlier `.sig` or checksums.** Signing changes the bytes, so those values would no longer match.

### Current update-channel evidence

The public `v0.2.5` manifest, installer, detached signature, and checksum list were checked on 2026-12-14. The manifest and detached signature agree; the installer and trusted version comment verify with the repository's embedded public key; modified installer bytes are rejected. The updater public key and endpoint in `v0.2.4` and `v0.2.5` are the same as the current source.

Published installer SHA-256:

```text
c240bb7c8dc9a922ccfa8968104f2324b48d6a346353875dfce9dde8329f5a13
```

This verifies the current package's integrity and key continuity. It is not a completed old-to-new installed-app upgrade test.

## Official references

- [SignPath GitHub integration](https://docs.signpath.io/trusted-build-systems/github)
- [SignPath artifact syntax and match counts](https://docs.signpath.io/artifact-configuration/syntax)
- [SignPath GitHub Action](https://github.com/SignPath/github-action-submit-signing-request)
- [Tauri updater signatures](https://v2.tauri.app/plugin/updater/)
- [Tauri 2.12 signing and bundling options](https://v2.tauri.app/release/@tauri-apps/cli/v2.12.0/)
- [GitHub manual workflow prerequisites](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)
