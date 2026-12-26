# Signing Flock releases

Run the unified manual **[Release workflow](../.github/workflows/release.yml)** on a reviewed commit. It builds the web console and adapters once, signs the macOS and Windows payloads in their protected environments, verifies platform manifests, and publishes a draft release after the platform jobs complete. Keep the two signing environments restricted to reviewed release branches or tags, enable required reviewers where available and keep signing credentials out of builds from forks. A missing identity, rejected notarization or failed signature check stops the affected release job.

## Apple Developer ID

Use the GitHub environment `release-signing` for both Darwin CLI architectures and the desktop workflow. Add these environment **secrets**.

| Secret | Required value |
| --- | --- |
| `APPLE_DEVELOPER_CERTIFICATE_BASE64` | Base64 of a password-protected Developer ID Application P12 **including its private key** |
| `APPLE_DEVELOPER_CERTIFICATE_PASSWORD` | P12 export password |
| `APPLE_SIGNING_IDENTITY` | Exact name from `security find-identity -v -p codesigning`, such as `Developer ID Application: Example Co (ABCDEFGHIJ)` |
| `APPLE_TEAM_ID` | Ten-character Apple team ID from that identity |
| `APPLE_ID` | Apple account with access to the team |
| `APPLE_APP_SPECIFIC_PASSWORD` | App-specific password for notarization |

The release workflow assembles both architectures before importing any key. Each signing invocation uses a temporary keychain, signs the embedded and standalone CLIs, then signs the bundle with hardened runtime, a secure timestamp and the Apple Events entitlement for Terminal and iTerm. The app and its signed DMG get separate notarization tickets. Each must receive an `Accepted` result, pass stapler validation and pass Gatekeeper assessment. Standalone CLI and gateway binaries are submitted in temporary ZIPs. Their tickets are available online because bare executables cannot be stapled. See [Apple’s notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow).

For a local release, install the certificate in your keychain, store a profile using `xcrun notarytool store-credentials flock-notary`, then run the following from the repository root after installing the dependencies and Rust targets.

```bash
export MACOS_SIGNING_IDENTITY='Developer ID Application: Example Co (ABCDEFGHIJ)'
export APPLE_TEAM_ID=ABCDEFGHIJ
export MACOS_NOTARY_PROFILE=flock-notary
bash scripts/package-macos-app.sh --target arm64
bash scripts/package-macos-app.sh --target x86_64
```

Without an identity, local packaging produces an ad-hoc development build. An identity without a notary profile signs locally and skips notarization. Keep both kinds out of releases. The release jobs require the full configuration.

### Check privacy grants and Gatekeeper

Keep the team, the identifiers `ai.flock.desktop` and `ai.flock.cli`, and the installation path stable. macOS uses [code signing requirements](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements) to recognize a program across builds. Migration from ad-hoc signing can require a new consent. The OS and the user control privacy grants.

1. Download the DMG with a browser on a clean Mac. Verify the staple with `xcrun stapler validate <image.dmg>`. Drag the app to Applications and launch it normally with quarantine intact.
2. Open a session in Terminal or iTerm. Approve the requested Automation permission once. Record `codesign -d -r- /Applications/Flock.app` and repeat for `/Applications/Flock.app/Contents/MacOS/flock`.
3. Upgrade to another signed build from the same team, repeat both checks and reopen the session in the same terminal. Confirm the designated requirements match and the existing grant remains usable. Repeat on Intel and Apple silicon.

## Windows Authenticode

The Windows job in the release workflow uses [Microsoft Artifact Signing](https://learn.microsoft.com/en-us/azure/artifact-signing/how-to-signing-integrations) with a **Public Trust** certificate profile. The key stays in the service. Grant the Azure application the certificate profile signer role scoped to that profile. Configure a [GitHub OIDC federated credential](https://learn.microsoft.com/en-us/azure/developer/github/connect-from-azure-openid-connect) with issuer `https://token.actions.githubusercontent.com`, audience `api://AzureADTokenExchange` and subject `repo:CC19990113/flock:environment:windows-signing`. Adjust the owner and repository for a fork.

Set the following **variables** in the GitHub environment `windows-signing`. No client secret or PFX is needed.

| Variable | Required value |
| --- | --- |
| `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID` | IDs for the federated Azure application and subscription |
| `WINDOWS_SIGNING_ENDPOINT` | Account region endpoint, e.g. `https://eus.codesigning.azure.net` |
| `WINDOWS_SIGNING_ACCOUNT` | Artifact Signing account name |
| `WINDOWS_SIGNING_PROFILE` | Public Trust profile name |
| `WINDOWS_SIGNER_SUBJECT` | Exact full X.500 subject from the approved profile certificate, with the spelling and ordering shown by Windows |

Obtain the subject from a public certificate exported from the approved profile or a known-good signed file using `(Get-AuthenticodeSignature -LiteralPath .\known-good.exe).SignerCertificate.Subject`. A mismatch fails verification. Keep the publisher subject stable across short-lived certificate renewals.

The setup action verifies the pinned Microsoft client package digest and selects the x64 Windows SDK SignTool. Signatures use SHA-256 and RFC 3161 timestamps. Tauri invokes the signing script on the patched desktop executable, NSIS components and installers. Prerelease builds produce NSIS only. Stable builds also require MSI. The pipeline verifies the CLI resource before bundling, then verifies the exact uploaded installers, CLI and separate gateway copy.

Check a downloaded file with `Get-AuthenticodeSignature -LiteralPath .\flock.exe | Format-List Status,SignerCertificate,TimeStamperCertificate`. Expect `Valid`, the approved publisher and a timestamp. Repeat for installed executables and installers. [SmartScreen](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation) considers publisher and file reputation. Even a correctly signed new build can trigger a warning.

## Release assembly

Confirm that all three run summaries show the same commit as your checkout. Extract the following artifacts into one flat, empty directory named `release-assets`. Keep the original filenames and the inner CLI archives intact.

| Release workflow job | Artifact | Contents |
| --- | --- | --- |
| `build-macos` | `release-macos` | Two signed DMGs, two signed gateways, two signed macOS CLI archives and `SHA256SUMS-macos.txt` |
| `build-windows` | `release-windows` | Signed NSIS, CLI, gateway, Windows CLI zip, stable MSI when applicable and `SHA256SUMS-windows.txt` |
| `build-linux-cli` | `release-linux-*` | Two Linux CLI archives |

From the repository root, use Python 3.11 or newer. On Windows, use `python` in place of `python3`.

```bash
python3 scripts/release_checksums.py release-assets
python3 scripts/release_checksums.py --check release-assets
```

The first command checks the workspace, desktop Cargo and Tauri versions, verifies every file against its build manifest and writes `SHA256SUMS.txt` only after all checks succeed. Expect 12 payloads for a prerelease or 13 for a stable release. Missing files, unexpected files, ambiguous entries, empty payloads and digest mismatches stop assembly. The second command verifies the combined file without changing it. Keep all three input manifests for this check. To independently verify the payloads on macOS, run `(cd release-assets && shasum -a 256 -c SHA256SUMS.txt)`.

Publish the verified payloads with `SHA256SUMS.txt` and `SHA256SUMS-cli.txt`. Keep the two platform-specific manifests with the build records. Checksums alone cannot establish who signed a file or which commit produced an unversioned gateway. Retain the signing logs and the three run IDs.

## Trusted desktop updates

The updater accepts a newer release for the current channel, OS and architecture. Both initial download URLs must point to the same Flock release tag. The updater checks the digest before installation. If the identity changes or the current build is unsigned, install a verified release manually.

- **Windows** checks the installed desktop and NSIS publisher before quitting. The detached helper holds the installer open for reading, rechecks its digest and signatures, then stops processes from the desktop's installation directory. It checks the installed desktop and bundled CLI before running either. A CLI `apply all` error is logged and the verified desktop still relaunches. A signature failure blocks execution.
- **macOS** checks the signed DMG, the mounted and copied app and both copies of the embedded CLI against the installed team. Gatekeeper assesses the image and the staged application. The helper keeps a backup until `open` accepts the launch request. If replacement or launch fails it attempts to restore the previous installation. If restoring the backup also fails, the log records its location. A successful `open` request does not detect later application crashes.

On both platforms, check `$FLOCK_HOME/logs/update-sync.log` first. The restart message also gives the path to a per-update `flock-update-helper-*.log` in the user temporary directory (`%TEMP%` on Windows, `$TMPDIR` on macOS). It captures helper stdout and stderr and survives staging cleanup. If the desktop cannot prepare this file, it reports the error before quitting. If the primary log fails, the helper records the write error and the affected messages in this file and exits with a failure status after cleanup.

On macOS, look for `Previous installation retained at` to locate a backup after a failed rollback. A failed service restart is recorded with its exit code, including after a successful restore. The helper still tries to open the app and reports a nonzero status even if it opens.

## Iroh gateway updates

The Hub checks the optional gateway on first install and on each in-place update, including updates requested by the desktop. The GitHub download and Releases API paths both require a complete `SHA256SUMS.txt` from the selected release. The Hub expects HTTP 200, UTF-8 text up to 64 KiB and exactly one SHA-256 entry for the platform gateway. Missing, malformed or duplicate entries, interrupted transfers and digest mismatches stop installation before the running gateway is stopped or its files are replaced.

An accepted background update request only means the download started. Check `iroh_module_download_error` and `iroh_module_version` in the federation status after it finishes. The digest checks file integrity. It does not independently verify the gateway publisher.

A nonblank `FLOCK_IROH_DOWNLOAD_URL` explicitly selects a standalone binary and skips the GitHub manifest check. Only use this override for a trusted source whose contents you verify separately. Leave it unset for official releases.

## Offline checks

Run the applicable commands from the repository root. The macOS scripts use mock Apple tools and temporary application directories. The Windows tests require the Windows SDK and use a signed SDK binary as a verification fixture. PowerShell 7 also exercises both installer layouts with simulated signing and bundling.

```sh
python3 -B -m unittest scripts.tests.test_release_checksums
cargo test --offline --locked -p flock-hub --lib federation_iroh
bash scripts/tests/macos-signing.sh
bash scripts/tests/macos-update.sh
pwsh -NoProfile -File scripts/tests/windows-signing.ps1
cargo test --locked --manifest-path apps/flock-desktop/src-tauri/Cargo.toml --lib
cargo clippy --locked --manifest-path apps/flock-desktop/src-tauri/Cargo.toml --all-targets -- -D warnings
```

Only credentialed builds and installation tests on both platforms can confirm production signing, notarization, permission persistence and OS behavior.
