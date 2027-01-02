# Windows builds and preview releases

The [Windows preview workflow](../../.github/workflows/desktop-preview.yml) runs Rust tests with desktop features and builds the Windows x64 package on separate Windows runners. It never installs the driver or submits a signing request. Signing is pending review. See the [code signing policy](../code-signing.md).

## Get a build or publish a preview

| Trigger | Result |
| --- | --- |
| Changes to the workspace, driver, PowerShell scripts, packaged docs or workflow on `main` | Run tests and build unsigned artifacts. |
| [Run workflow](https://github.com/ricardomlee/sunrise/actions/workflows/desktop-preview.yml) | Run the same checks on demand, even on a tag. No publication. |
| Push a new tag of the form `vX.Y.Z-preview.N` | After both jobs pass, publish the ZIP and its checksum as a GitHub prerelease. |

Download **desktop-preview** from the Actions run and extract the artifact to get the ZIP and its SHA-256 file. **sunrise-signing-input** contains the five files for signing review. A successful run verifies the build and package contents. Windows 10 compatibility, driver installation and GPU streaming still require separate hardware tests.

For a public preview, tag the reviewed commit on `main`. Use the version reported by the packaged host and a new positive preview number. The publishing job checks the tag, source commit and ZIP checksum again before creating the prerelease. Only this job has write access. It does not replace existing releases or mark a preview as latest. Stable tags do not trigger publication.

## Rebuild locally

Use the x64 Visual Studio Developer PowerShell, PowerShell 7.4+, the Windows 10.0.26100.0 SDK and Rust 1.95.0 with the MSVC target.

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\package-web.ps1 -UnsignedPreview -RestoreWdk
```

The package script retrieves a checksum-pinned WDK archive when missing, builds the driver locally, checks the INF, generates a catalog, builds the Rust and WASM components and verifies the ZIP after extraction. Omit `-RestoreWdk` for a cached WDK. The unsigned ZIP and SHA-256 file are in `target/packages`. Each independent build can have a different linker timestamp and debug identifier.

## Signing plan

The [first preview](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1) was built locally and verified by GitHub Actions before publication. If enrollment is approved, use a GitHub-hosted runner and the [SignPath trusted GitHub integration](https://docs.signpath.io/trusted-build-systems/github) for signing. Review the source revision and approve every request individually. Do not upload a ZIP built on a personal computer as a trusted CI build.

The workflow separates the public preview from the five signing inputs. The [draft artifact configuration](../../signing/desktop.xml) scopes the certificate to the two Windows executables and driver catalog. The INF and DLL remain byte-for-byte identical to the files cataloged by Inf2Cat. The DLL is covered by that catalog. If embedded DLL signing is required, sign it first and rebuild the catalog before submitting it separately. Confirm catalog support with the Foundation before enabling signing.

Before distributing a signed package, verify the publisher, timestamps and product metadata of the returned files. Verify both catalog members with the Windows SDK. Check that all unchanged package files match the same build. Regenerate both checksum manifests after signing, remove the preview marker only from a verified signed build and test installation and rollback on a clean Windows machine. The current `-VddPackage` path verifies the supplied driver but builds new unsigned host executables. Never label its output as a fully signed release.
