# Preparing a SignPath build

The [code signing policy](code-signing.md) describes the current status. Signing is pending review. The [Windows preview](../.github/workflows/desktop-preview.yml) workflow is manual. It never publishes releases, installs a driver or submits a signing request.

## Rebuild locally

Use the x64 Visual Studio Developer PowerShell, PowerShell 7.4+, the Windows 10.0.26100.0 SDK and Rust 1.95.0 with the MSVC target.

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\package-web.ps1 -UnsignedPreview -RestoreWdk
```

The package script retrieves a checksum-pinned WDK archive when missing, builds the driver locally, checks the INF, generates a catalog, builds the Rust and WASM components and verifies the ZIP after extraction. Omit `-RestoreWdk` for a cached WDK. The unsigned ZIP and SHA-256 file are in `target/packages`. Each independent build can have a different linker timestamp and debug identifier.

## Signing plan

The manual build on `main` produces unsigned artifacts. The [first preview](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1) was built locally and verified by GitHub Actions before publication. If enrollment is approved, use a GitHub-hosted runner and the [SignPath trusted GitHub integration](https://docs.signpath.io/trusted-build-systems/github) for signing. Review the source revision and approve every request individually. Do not upload a ZIP built on a personal computer as a trusted CI build.

The workflow separates the public preview from the five signing inputs. The [draft artifact configuration](../signing/desktop.xml) scopes the certificate to the two Windows executables and driver catalog. The INF and DLL remain byte-for-byte identical to the files cataloged by Inf2Cat. The DLL is covered by that catalog. If embedded DLL signing is required, sign it first and rebuild the catalog before submitting it separately. Confirm catalog support with the Foundation before enabling signing.

Before distributing a signed package, verify the publisher, timestamps and product metadata of the returned files. Verify both catalog members with the Windows SDK. Check that all unchanged package files match the same build. Regenerate both checksum manifests after signing, remove the preview marker only from a verified signed build and test installation and rollback on a clean Windows machine. The current `-VddPackage` path verifies the supplied driver but builds new unsigned host executables. Never label its output as a fully signed release.
