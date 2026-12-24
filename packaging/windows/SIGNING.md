# Signing the Windows agent (Authenticode)

The Release workflow signs `mb-agent.exe` (before it goes into the MSI) and
`magpiebox-agent.msi` (last) when the repository has a code-signing
certificate. Without one, both are built unsigned, which Windows shows as an
"unknown publisher" warning. The integrity of agent installs from a hub does
not depend on it: the hub serves them over its pinned TLS channel, and the
release tarball that carries them is signed (see `docs/guide/install.md`).

## Add a certificate

1. Get a code-signing certificate as a `.pfx` file (private key included).
   The options known at the time of writing (check current terms and prices):
   - **SignPath Foundation**: free code signing for open-source projects, on
     application. It signs in its own service, so the workflow would call it
     instead of using a `.pfx`.
   - **Azure Trusted Signing**: a monthly fee, identity validation required.
   - **An OV code-signing certificate** from a public CA. These are now issued
     on hardware tokens or in cloud HSMs, so a plain `.pfx` may not be offered.
2. Store it as repository secrets:
   ```sh
   base64 -w0 signing.pfx | gh secret set WINDOWS_SIGNING_PFX
   gh secret set WINDOWS_SIGNING_PASSWORD   # the .pfx password
   ```
3. The next Release run signs both files and timestamps them
   (`timestamp.digicert.com`), so they stay valid after the certificate
   expires.

## Check a signed file

On Linux: `osslsigncode verify -in magpiebox-agent.msi`. On Windows:
`Get-AuthenticodeSignature magpiebox-agent.msi` must say `Valid`.

Tested 2026-11-14 with a test CA on Windows: both files `Valid`, a changed
MSI `HashMismatch`.
