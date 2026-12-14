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

The first hosted attempt with the pinned v3 action was rejected by the SignPath Pipeline Connector because it could not retrieve a GitHub App token. An authenticated GitHub API check then confirmed that the App was not installed in `zerofoundry`. The maintainer subsequently installed the [official SignPath GitHub App](https://github.com/apps/signpath). On 2026-12-14, the authenticated GitHub API and installation page confirmed installation `192838936` is active, with **Only select repositories** and exactly **`zerofoundry/ZeroConverter`** selected. The generic SignPath documentation describes a no-App fallback, but that path did not succeed for the first run. Keep this installation active and its repository access intact; if token retrieval fails despite that, ask Foundation to investigate the connector.

The [public App permission record](https://api.github.com/apps/signpath), checked on 2026-12-14, requests read access to Actions, contents and metadata, plus write access to repository administration and organization administration. Selecting only `ZeroConverter` limits repository scope; it does not narrow the organization-level administration permission. The maintainer reviewed the disclosed permissions and performed the installation. Future installations or permission expansions require the maintainer's review. If that organization permission becomes unacceptable, ask Foundation for a supported alternative that preserves trusted origin verification. Do not bypass the requirement by relaxing the policy or silently downgrading the signing action.

## GitHub settings

Repository: `zerofoundry/ZeroConverter` → Settings → Secrets and variables → Actions.

| Kind | Name | Required value / status |
|---|---|---|
| Variable | `SIGNPATH_ORGANIZATION_ID` | Configured to the verified organization ID |
| Variable | `SIGNPATH_PROJECT_SLUG` | Configured: `ZeroConverter` |
| Variable | `SIGNPATH_TEST_POLICY_SLUG` | Configured: `test-signing`; the workflow rejects another policy |
| Variable | `SIGNPATH_TEST_CERTIFICATE_SHA256` | Configured to the certificate pin above |
| Secret | `SIGNPATH_API_TOKEN` | Configured in repository Actions secrets on 2026-12-14; never print or commit the value |

The token belongs in the repository's **Actions secret**, not a variable, source file, PR comment, or chat. It must have the existing CI user's permission to submit to `test-signing`. If its one-time value is unavailable, the maintainer must regenerate it in the SignPath CI user page and save the new value in GitHub. Do not change the Tauri updater key.

The artifact configuration slug is explicitly fixed to `zeroconverter-installer-v1`. The workflow validates required settings before building.

## Run the hosted test

1. Ensure the API token secret and all four repository variables are configured.
2. Use a reviewed `main` commit with successful CI. [PR #18](https://github.com/zerofoundry/ZeroConverter/pull/18) merged the workflow into `main` on 2026-12-14. GitHub requires the workflow on the default branch before `workflow_dispatch` can be used.
3. Open Actions → **SignPath test signing** → **Run workflow**, choose `main`.
4. The GitHub-hosted Windows runner builds the CLI and NSIS installer from the same public source and uploads the unsigned installer.
5. The official pinned SignPath action submits the artifact ID. SignPath verifies its origin using the project's trusted build system and origin policy.
6. The returned artifact must have the **exact expected installer filename** and the pinned test certificate. The verifier temporarily trusts only that certificate in **LocalMachine Root on the disposable GitHub-hosted Windows runner**, requires Authenticode status `Valid`, and removes the temporary trust in `finally`. It must never install this certificate into the maintainer's personal certificate store.
7. Inspect the signed-test artifact and the SignPath signing-request record. The self-signed certificate is not publicly trusted; do not distribute this artifact as a stable update.
8. After a successful run, provide the repository/workflow link, signing-request link, and artifact-configuration details to SignPath Foundation for review. Wait for its production certificate before enabling production signing.

A YAML/schema check and a successful ordinary CI run do **not** establish successful SignPath signing. That requires the hosted test above.

### First hosted attempt (2026-12-14)

[Run 49308957257](https://github.com/zerofoundry/ZeroConverter/actions/runs/49308957257) executed the reviewed merge commit [`cad7233f610fbeb2e0477601962c4fa2de526348`](https://github.com/zerofoundry/ZeroConverter/commit/cad7233f610fbeb2e0477601962c4fa2de526348).

- **Passed:** required-settings preflight, CLI release build and version match, NSIS installer build, exact unsigned-installer check, and GitHub artifact upload.
- **Blocked:** the signing submission returned HTTP 400 with `Failed to retrieve GitHub App token` and instructed that the official SignPath App be installed and not suspended.
- **Not completed:** no signing-request ID was returned; signed-installer verification and signed-artifact upload were skipped. That attempt did not establish successful signing or origin verification.

The reported GitHub App token is separate from the repository's `SIGNPATH_API_TOKEN`. This failure does not establish that the secret value is invalid or that it authenticated successfully.

The only artifact is the unsigned ZIP `zeroconverter-unsigned-installer`, ID `16763822683`, size `16,200,385` bytes. Its **ZIP SHA-256, not the enclosed EXE's hash**, is:

```text
82f9d1ca7a9814ed5709d4db3b8f714d282ee91ea7b70be28a800c1797dfb102
```

### Hosted attempt after App installation (2026-12-14)

[Run 49316850653](https://github.com/zerofoundry/ZeroConverter/actions/runs/49316850653), on source commit `abefcbdb0170b45305a70aff87a25536d293df48`, successfully built and submitted the installer. [SignPath request 2ffdaa00-1130-4623-915b-f75d2969ae38](https://app.signpath.io/Web/75cca2e6-3be7-461e-ad4a-d9785daa4d4c/SigningRequests/2ffdaa00-1130-4623-915b-f75d2969ae38) completed at 15:17:09 UTC. Its verification record identifies the public repository, `main`, the exact commit, `.github/workflows/signpath-test.yml`, and this GitHub Actions run. The App-token blocker is resolved.

The subsequent Windows Authenticode verification did not complete during the observed period. Its original `CurrentUser` Root import uses an API [documented to show an interactive Windows trust dialog](https://github.com/dotnet/runtime/issues/24160). There were no intermediate log markers, so the exact blocked native call was not established. The verifier now uses `LocalMachine` Root, adds progress markers, and has a five-minute workflow-step timeout. GitHub documents its Windows hosted VMs as administrators, and each standard job receives a fresh VM. The same hosted-only guard, certificate pin, required `Valid` status, timestamp, preservation of existing certificates, and `finally` cleanup remain. A forced job termination can interrupt `finally`; the disposable VM is the outer cleanup boundary. Never run this trust operation on a personal computer or persistent runner.

The SignPath result is real signing evidence; it does not substitute for a successful hosted verification and signed-artifact upload. Those gates must pass in a subsequent run before reporting the whole workflow successful.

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
