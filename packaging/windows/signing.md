# Signing a Fastwarden Windows x64 release

Signing is a **manual opt-in**. The Windows workflow, smoke tests and normal `build-installer.py` command still produce unsigned artifacts. No workflow invokes `sign-release.ps1` or publishes its output.

## Prerequisites

- Use a trusted, isolated Windows 11 x64 release account and a reviewed checkout. Stage the reviewed release binaries, licenses and browser assets in `target/packages/Fastwarden` exactly as in the **Package** step of `.github/workflows/windows-demo.yaml`. Use regular files and directories, not links or junctions. Check provenance before signing; signatures do not establish that inputs came from the intended sources. Never sign arbitrary PR artifacts or use a shared writable workspace.
- Install PowerShell 7, Python 3.11+ (`python.exe` on a trusted PATH), and the x64 SignTool from a Windows SDK in the default `Windows Kits\10\bin\<version>\x64` location. Supply the NSIS 3.13 ZIP locally; `build-installer.py` checks the pinned SHA-256 before extraction.
- Have the approved code-signing certificate provisioned in the signing account's **Current User → Personal** (`CurrentUser\My`) store. Its chain must be trusted, its code-signing usage valid, and the account authorized to sign through the provider, preferably hardware-backed. Confirm its 40-hex-digit thumbprint independently. `/sha1` selects that certificate, not the file digest. There is no automatic certificate selection, export, PFX, password or token parameter.
- Allow trust and revocation checks and access to an approved HTTPS RFC 3161 timestamp service supporting SHA-256. Use a URL without credentials, query or fragment. Both file and timestamp digests use SHA-256.

## Run from the repository root

Set the four PowerShell variables below to the **public** certificate thumbprint (no spaces), timestamp endpoint, installed four-part SDK version and local path to the pinned NSIS archive. Use a fresh workspace without `target/signed-windows`.

```powershell
pwsh -NoProfile -File .\packaging\windows\sign-release.ps1 -Sign `
    -Thumbprint $approvedThumbprint -TimestampUrl $timestampEndpoint `
    -SdkVersion $windowsSdkVersion -NsisZip $nsisArchive
```

The script signs copies of `Fastwarden.exe`, `rbw.exe` and `rbw-agent.exe` before packaging. The existing builder compares two **unsigned installer wrappers of the same signed payload**. That comparison does not imply reproducible timestamps or signatures. The script then signs `Fastwarden-Setup-Windows-x64.exe` and replaces the intermediate checksum with the SHA-256 of the **signed** installer. The NSIS-generated `Uninstall.exe` is not signed separately.

Each signing operation must succeed without warnings. `signtool verify /pa /all /tw` checks Authenticode policy and timestamps. `Get-AuthenticodeSignature` additionally requires a valid embedded signature, the selected signer and a timestamp certificate. Failure stops the run; there is no unsigned fallback. An existing output directory is never overwritten.

Only after success, use `target/signed-windows/Fastwarden/` for the portable payload and `target/signed-windows/installer/` for the installer and `.sha256` sidecar. Do not publish temporary directories, the intermediate checksum printed by the builder or the original unsigned staging tree. Before distribution, verify the final checksum and exercise the signed installer on a separate disposable Windows account as described in [the installer instructions](README.md), substituting the signed installer path.
