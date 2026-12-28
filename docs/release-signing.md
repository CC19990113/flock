# Signing Flock releases

Run the manual [Release workflow](../.github/workflows/release.yml) on a reviewed commit. It builds the web console and adapters once, then builds platform artifacts and verifies their manifests in the publish job. Restrict the two signing environments to reviewed branches or tags, require reviewers where available and keep credentials out of fork builds. In signed jobs, missing credentials, rejected notarization or a failed signature check stop the job.

## Release modes

| Workflow input | Effect |
| --- | --- |
| Defaults (`allow_unsigned=false`, `skip_macos=false`) | Sign and notarize macOS payloads with Developer ID. Sign Windows payloads with Authenticode. |
| `allow_unsigned=true` | The macOS app uses ad-hoc signing without notarization. Windows skips signing and signature verification. Check the unsigned warning in the release notes. The digest alone cannot identify the publisher. |
| `skip_macos=true` | Omit the Mac job and its six payloads from CI verification, even when unsigned builds are enabled. If supplying Mac assets separately, verify them and regenerate the complete manifests before advertising Mac downloads. |
| `draft=true` (default) | A new release starts as a draft for bilingual notes and review. With `draft=false` a new release can be published immediately. An existing tag follows the update path, which overwrites matching assets. Check the tag and existing release state first. |

`prerelease=auto` derives the release label from the version. The Windows bundle formats depend on the version itself. A prerelease version produces NSIS only, even if the release label is overridden.

## Apple Developer ID

For the signed Mac job, configure the GitHub environment `release-signing` for both Darwin CLI architectures and the desktop bundles. Add these environment **secrets**.

| Secret | Required value |
| --- | --- |
| `APPLE_DEVELOPER_CERTIFICATE_BASE64` | Base64 of a password-protected Developer ID Application P12 **including its private key** |
| `APPLE_DEVELOPER_CERTIFICATE_PASSWORD` | P12 export password |
| `APPLE_SIGNING_IDENTITY` | Exact Developer ID Application name from `security find-identity -v -p codesigning` |
| `APPLE_TEAM_ID` | Ten-character Apple team ID from that identity |
| `APPLE_ID` | Apple account with access to the team |
| `APPLE_APP_SPECIFIC_PASSWORD` | App-specific password for notarization |

The release workflow assembles both architectures before importing any key. Each signing invocation uses a temporary keychain, signs the embedded and standalone CLIs, then signs the bundle with hardened runtime, a secure timestamp and the Apple Events entitlement for Terminal and iTerm. The app and its signed DMG get separate notarization tickets. Each must receive an `Accepted` result, pass stapler validation and pass Gatekeeper assessment. Standalone CLI and gateway binaries are submitted in temporary ZIPs. Their tickets are available online because bare executables cannot be stapled. See [Apple’s notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow).

For a local release, install the certificate in your keychain, set `MACOS_SIGNING_IDENTITY` and `APPLE_TEAM_ID` to its values, and store a profile with `xcrun notarytool store-credentials flock-notary`. Install the dependencies and Rust targets, then run the following from the repository root.

```bash
export MACOS_SIGNING_IDENTITY APPLE_TEAM_ID
export MACOS_NOTARY_PROFILE=flock-notary
bash scripts/package-macos-app.sh --target arm64
bash scripts/package-macos-app.sh --target x86_64
```

Local packaging with no signing configuration defaults to ad-hoc. A signing identity without a notary profile skips notarization. Use the signed CI path for a notarized release.

### Check privacy grants and Gatekeeper

Keep the team, the identifiers `ai.flock.desktop` and `ai.flock.cli`, and the installation path stable. macOS uses [code signing requirements](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements) to recognize a program across builds. Migration from ad-hoc signing can require a new consent. The OS and the user control privacy grants.

1. Download the DMG with a browser on a clean Mac. Check its SHA-256 against the matching release manifest and run `xcrun stapler validate "$DMG"` with `DMG` set to the image path. Drag the app to Applications and launch it normally with quarantine intact.
2. Open a session in Terminal or iTerm. Approve the requested Automation permission once. Record `codesign -d -r- /Applications/Flock.app` and repeat for `/Applications/Flock.app/Contents/MacOS/flock`.
3. Upgrade to another signed build from the same team, repeat both checks and reopen the session in the same terminal. Confirm the designated requirements match and the existing grant remains usable. Repeat on Intel and Apple silicon.

#### If macOS blocks launch

Confirm [which copy is running](operations-runbook.md#spotlight-and-launchd). Inspect the app before changing anything.

```sh
xattr -lr /Applications/Flock.app
codesign --verify --deep --strict --verbose=2 /Applications/Flock.app
codesign -dv --verbose=4 /Applications/Flock.app
spctl --assess --type execute --verbose=4 /Applications/Flock.app
```

For a signed release, stop on any failed check or unexpected identity. Obtain a verified copy and repeat acceptance with quarantine intact. Never clear attributes to silence a malware warning, integrity failure or publisher mismatch.

Only for a trusted local or ad-hoc build whose origin and digest you have independently verified, consider the [per-app exception in System Settings](operations-runbook.md#gatekeeper-on-macos) first. As a last resort for a quarantine block on that exact build, `xattr -cr /Applications/Flock.app` recursively removes **all** extended attributes from the bundle, including quarantine. This removes a protection and can discard unrelated metadata. Repeat the checks above. Clearing attributes cannot grant Developer ID or notarization. The [in-app updater](#trusted-desktop-updates) checks the digest and signing state independently.

## Windows Authenticode

The signed Windows job uses [Microsoft Artifact Signing](https://learn.microsoft.com/en-us/azure/artifact-signing/how-to-signing-integrations) with a **Public Trust** certificate profile. The key stays in the service. Grant the Azure application the certificate profile signer role scoped to that profile. Configure a [GitHub OIDC federated credential](https://learn.microsoft.com/en-us/azure/developer/github/connect-from-azure-openid-connect) with issuer `https://token.actions.githubusercontent.com`, audience `api://AzureADTokenExchange` and subject `repo:CC19990113/flock:environment:windows-signing`. Adjust the owner and repository for a fork.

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

Use artifacts from one workflow run and verify its commit against your checkout. For a local recheck, extract the combined `flock-release-<tag>` artifact into an empty `release-assets` directory and run the `--check` command below. For manual assembly, flatten the following platform artifacts into that directory, keeping filenames and CLI archives intact. The table shows the default signed build.

| Release workflow job | Artifact | Contents |
| --- | --- | --- |
| `build-macos` | `release-macos` | Two signed DMGs, two signed gateways, two signed macOS CLI archives and `SHA256SUMS-macos.txt` |
| `build-windows` | `release-windows` | Signed NSIS, CLI, gateway, Windows CLI zip, stable MSI when applicable and `SHA256SUMS-windows.txt` |
| `build-linux-cli` | `release-linux-*` | Two Linux CLI archives |

The publish job creates `SHA256SUMS-cli.txt` **after** merging the platform artifacts. When assembling them manually, reproduce the workflow's `CLI_FILES` selection and hash those five archives in the release directory before running the verifier. With `skip_macos=true` use only the two Linux archives and the Windows zip, omit the Mac manifest and add `--skip-macos` to both commands.

From the repository root, use Python 3.11 or newer. On Windows, use `python` in place of `python3`.

```bash
python3 scripts/release_checksums.py release-assets
python3 scripts/release_checksums.py --check release-assets
```

The first command checks the workspace, desktop Cargo and Tauri versions and verifies every payload against its input manifest before writing `SHA256SUMS.txt`. Expect 12 payloads for a prerelease version or 13 for a stable version (6 or 7 when skipping macOS). Missing, unexpected, ambiguous, empty or mismatched files stop assembly. The second command verifies the combined manifest without rewriting it. Keep all input manifests for this check. On macOS, also run `(cd release-assets && shasum -a 256 -c SHA256SUMS.txt)`.

The workflow uploads the contents of `release-assets`, including the combined, CLI and applicable platform manifests. Retain the run ID, commit and signing logs. Checksums alone cannot establish who signed a file or which commit produced an unversioned gateway.

## Trusted desktop updates

Desktop checks the release channel, newer version, OS, architecture and same-tag asset and `SHA256SUMS.txt` URLs. Installation requires a matching digest. Review the [channel and startup sync decisions](operations-runbook.md#desktop-update-decisions) separately from the platform checks below.

- **Windows** uses `Valid`, `NotSigned` and `Invalid`. A valid installed Desktop requires the same valid publisher on the NSIS installer and installed Desktop and CLI. An explicitly unsigned installation accepts valid or explicitly unsigned files. Invalid signatures always block the update. The helper holds the installer open for reading, repeats verification and targets processes in the installation directory. A failed CLI `apply all` can still be followed by relaunch.
- **macOS in `v0.4.0-beta.6`** checks the running app, any existing destination, and the mounted and staged copies. Each app and its embedded CLI must have valid, matching signing identities. The mounted and staged executables must have identical SHA-256 digests.
  - A Developer ID update must match every installed team at the running and destination paths. An ad-hoc installation can upgrade to Developer ID. Gatekeeper assesses the signed DMG and both candidate copies.
  - An ad-hoc update requires a verified ad-hoc installation and an absent or ad-hoc destination. Only an explicit unsigned-DMG diagnostic permits this path. Both the new app and CLI must verify as ad-hoc. A damaged signature, unknown identity, team change or downgrade from Developer ID stops installation.
- **Destination** follows the running app bundle when its parent is writable. A read-only launch from a mounted DMG or App Translocation can fall back to `/Applications/Flock.app`. If neither directory is writable, Desktop opens the verified DMG for manual installation (`opened_installer`). Finish copying and verify the installed version before relaunching.
- **Replacement** stages on the target volume and renames the previous bundle to `previous.app`. Before replacement the helper rechecks the destination, staged signatures and both executable digests. For ad-hoc updates it removes only `com.apple.quarantine` from the verified staged copy without following symlinks. It verifies the installed copy again before running it. The helper restarts the service, attempts `flock apply all` (which can change adapter configuration) and asks `open` to launch the new app. Placement or launch failure triggers an attempted rollback. A successful launch request cannot detect a later crash. Look for `Previous installation retained at` if recovery fails. Service restart failure is logged and sets a failure exit status. An apply failure is logged and launch still proceeds.
- **Startup** checks `last-synced-version` and `stash.json` once Desktop is online. When synchronization is needed it may restart the daemon, apply all integrations and run doctor. The version marker advances on successful apply. Check the doctor result separately.

Start with `<flock_home>/logs/update-sync.log`. The [data directory table](operations-runbook.md#data-and-log-locations) explains how to resolve the root. Find `flock-update-helper-*.log` by timestamp and Desktop PID in the system temporary directory (`%TEMP%` or `$TMPDIR`). The restart message omits its path. The file captures helper stdout and stderr and survives staging cleanup. Early failures may precede its creation. Failure to prepare it stops Desktop before exit. If the primary log fails, the helper reports the write failure there and exits unsuccessfully after cleanup.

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
