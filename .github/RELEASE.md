# Build and review desktop releases

Only a new protected version tag starts the [release workflow](workflows/release.yml).
Merges run CI. The tag is public immediately and the release stays a draft.
Review the [shared release workflows](https://github.com/eq-p99-tools/release-workflows)
and pin validation, signing and drafting to the same full commit SHA.
CI and the pull request notes preview follow the shared `v1` tag. Tagged
releases generate their notes using the pinned draft workflow.

CI and tagged releases run on Windows and Linux by default. To restore
macOS, set the repository Actions variable `ENABLE_MACOS` to `true`
before running CI and tagging. That makes both Mac builds, signing and
notarization mandatory for the draft. Leave the variable unset or set it
to `false` to omit the DMG. Keep the setting unchanged throughout the run.

1. Update the workspace version and lockfile. Review the
   [release notes](../releasenotes/README.md) and [installation instructions](RELEASE_FOOTER.md).
   The shared action builds the description from the tagged revision. Verify the signed data expiry
   dates and notices. Push a new protected `vX.Y.Z` or `vX.Y.Z-rc.N` tag
   matching the version on a reviewed main commit with passing CI.
2. The workflow checks the selected revision and builds from the lockfile
   on Windows and Linux. When enabled, Apple silicon and Intel Mac builds
   go into one DMG. Every native binary must report its source commit,
   target and version. The packaging scripts check the final contents.
3. The verification job downloads these packages, computes SHA-256 and
   issues GitHub build attestations. Only the draft job has repository
   write permission. It checks the source revision, the main CI result
   and all file attestations before creating a new unpublished draft.
   It compares each hosted file digest to the same run's artifact.
4. Use the URL in the workflow summary to review the draft. Check the
   source SHA, notes and all downloads. Keep the draft unpublished until
   the maintainer independently approves publication. The workflow does
   not replace existing releases or upload hand-built files.

## Verify the downloaded files

Obtain COMMIT and TAG independently from the reviewed build. Use the
shared workflow pin at that commit for WORKFLOW_SHA. For RC1 use its
original workflow and main source ref instead.
Run this with a current GitHub CLI and GNU checksum utilities. The directory
must contain only the Windows ZIP, Linux AppImage, `SHA256SUMS`,
`SOURCE_COMMIT` and, when enabled, the universal DMG.

```bash
set -euo pipefail
test "$(cat SOURCE_COMMIT)" = "$COMMIT"
sha256sum -c SHA256SUMS
for file in eq-launcher-*; do
  gh attestation verify "$file" --repo eq-p99-tools/eq-launcher \
    --signer-workflow eq-p99-tools/release-workflows/.github/workflows/draft.yml \
    --signer-digest "$WORKFLOW_SHA" --source-ref "refs/tags/$TAG" \
    --source-digest "$COMMIT" --deny-self-hosted-runners
done
```

Tagged Mac builds require signing and notarization. Test installation and
launch on clean machines before approving publication. GitHub provenance
identifies the build and its source. Platform signatures identify the signer.

## Windows signing

Restrict the `windows-signing` environment to protected release tags
(`v*.*.*`). Bind the Azure federated identity to this repository and
environment. Grant signing access only to the intended certificate profile.
Set these environment variables in GitHub Actions for the shared signing action.

- `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`
- `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_SIGNING_PROFILE`

The isolated Windows job checks the smoke-tested executable digest before
requesting an Authenticode signature. It uses GitHub OIDC and does not check
out the repository or run the executable. A fresh packaging job checks the
signature and timestamp and confirms the ZIP contains those same signed bytes.
A signing failure stops the release. The shared draft workflow attests both
the ZIP and its extracted executable.

The ZIP contains only `eq-launcher.exe`. Before signing, the build compares
the output of `--licenses` with the collected license and dependency texts.
The release publishes `SOURCE_COMMIT` alongside the ZIP. The executable also
reports that commit with `--version`.

After verifying the ZIP as above, extract it on Windows. Compare the executable
hash with the signing job summary and check the expected publisher and timestamp
before running it.

```powershell
Get-FileHash -LiteralPath .\eq-launcher.exe -Algorithm SHA256
Get-AuthenticodeSignature -LiteralPath .\eq-launcher.exe |
  Format-List Status, SignerCertificate, TimeStamperCertificate
```

## Mac signing and notarization

Review the exact source revision, shared workflow pin and signing scripts
before pushing the release tag. Signing starts automatically. A maintainer
separately reviews the resulting draft before publication.

Configure `macos-signing` in each participating repository. Limit deployments
to protected version tags (`v*.*.*` for the launcher). Restrict tag creation
to the release owner and block updates and deletions. Keep signing material
in this environment only. Anyone who can create a matching tag can run
the signing workflow from that tag with access to the shared identity.

| Environment secret | Value |
| --- | --- |
| `MACOS_CERTIFICATE_P12_BASE64` | Single-line Base64 of the password-protected Developer ID Application identity, including its private key |
| `MACOS_CERTIFICATE_PASSWORD` | Password for the PKCS#12 file |
| `APPLE_API_KEY_P8_BASE64` | Single-line Base64 of the App Store Connect team API private key |

Set the environment variables `APPLE_TEAM_ID`, `APPLE_API_KEY_ID` and
`APPLE_API_ISSUER_ID` to the developer team ID, API key ID and issuer UUID.
Retain an encrypted backup of the identity and API key outside GitHub. Use
the [Apple certificate instructions](https://developer.apple.com/help/account/certificates/create-developer-id-certificates/)
and [team API key instructions](https://developer.apple.com/help/app-store-connect/get-started/app-store-connect-api/).

The macOS job imports the identity into a temporary keychain, signs both
architectures with hardened runtime, signs the DMG, submits it to Apple,
staples the accepted ticket and checks Gatekeeper. Missing inputs or failed
checks stop the signed run. Only the tested final DMG is attested.

## Stable data and offline startup

The workflow builds from this checkout with `EQ_LAUNCHER_DATA_DIR` unset.
A fresh installation needs HTTPS for its first verified file list. Verify
the [separate stable release](https://github.com/eq-p99-tools/eq-launcher-data/tree/main/stable/v1)
against the launcher key and minimum version (currently 10) using the
[data release checks](../tools/DATA_RELEASES.md). Check the next renewal
date before shipping.

For a separate build with an offline snapshot, record the exact data
commit and set `EQ_LAUNCHER_DATA_DIR` to the verified absolute `stable/v1/`
path at build time. The four embedded files change the binary digest.
Recheck those binaries independently, including offline first launch and
rejection of expired metadata. No torrent descriptors are embedded.

## Launcher update feed

The desktop launcher reads `launcher/launcher-index.json` and the raw
64-byte `launcher/launcher-index.sig` from the main branch of
`eq-p99-tools/eq-launcher-data`. Only a stable release with a higher
SemVer than the installed launcher can trigger an offer. Keep the
launcher signing key separate from the data, MA Client and Apple keys.
Keep private keys out of Actions, release assets and both repositories.

1. Verify the source commit, release workflow, build run and attestations
   as above. Download the complete reviewed asset set into a clean folder.
   For a Mac release, mount the verified DMG read-only on macOS, check the
   app signature and use its `Contents/MacOS/eq-launcher` as the inner
   executable. Replace `--no-macos` below with `--mac-executable "$inner"`.
   A two-platform index offers no update to Mac installations.
2. Prepare the index outside the download folder. Use a fresh increasing
   integer for every revision, even renewals. The validity window is 30 days.
   For a private trial use `--channel preview`. Never publish a preview index
   to the stable feed.

   ```sh
   python3 -I tools/launcher_index.py "$assets" --release "$version" \
     --commit "$commit" --version "$sequence" --channel stable \
     --no-macos --output launcher-index.json
   ```

3. Review all sizes, filenames, package and inner hashes and the
   full commit. Sign the exact unchanged JSON bytes offline with the
   Ed25519 identity named by `key_id`. Use the detached raw signature.
   Before rotating keys, ship the replacement public key in a trusted build.
4. For a preview rehearsal, copy the index pair next to the reviewed artifacts.
   Set `LAUNCHER_TRIAL` to that directory and run
   `cargo test --locked -p eq-install --lib rehearse_signed_upgrade -- --ignored`.
   On each included platform, this checks all package hashes and stages
   the native artifact without running it. Exercise a fresh install and
   an upgrade in a disposable profile.
5. After release approval, publish the exact reviewed draft bytes. Verify
   the published downloads again before committing the stable index and
   signature together in the data repository. A mismatched, expired or
   older index cannot authorize an update. To revert a faulty release,
   ship the fix under a higher version and sequence.
