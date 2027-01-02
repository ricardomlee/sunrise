# Code signing policy

Sunrise publishes Windows x64 desktop builds from [ricardomlee/sunrise](https://github.com/ricardomlee/sunrise). The [first public preview](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1) is unsigned. We have applied to [SignPath Foundation](https://signpath.org/) for free code signing through [SignPath.io](https://signpath.io/). Approval and eligibility of the virtual display driver catalog are pending.

## Release checks

- [ricardomlee](https://github.com/ricardomlee) is the maintainer, committer, reviewer of external contributions and release signing approver. Production signing is disabled pending enrollment.
- Only reviewed source from this repository may enter the signing build. External contributions require maintainer review. Release maintainers must use multi-factor authentication for both GitHub and SignPath and manually approve each signing request.
- Build the host, installer and virtual display from the same revision. Restrict the product name to Sunrise and require a common product version for the two executables and the virtual display DLL. The driver's file version separately matches its INF.
- A Windows driver catalog covers the exact INF and DLL shipped. The catalog must be generated **after** the last change to those files. Verify both members against the final signed catalog before distribution. The Windows driver package and the desktop executables require separate checks.
- Verify the release ZIP against the checksum on the release page before running any scripts. The manifest inside a ZIP detects accidental changes. It cannot authenticate the publisher.

## Editions

An `unsigned-preview` ZIP contains an unsigned host, setup utility and driver for inspection or use with an existing compatible installation. A `local-test` ZIP contains a developer-signed driver for a particular lab. Neither edition supplies a trusted public driver. Never import an unknown certificate or disable platform security to make a preview install. None of the install scripts changes boot or certificate trust settings. The driver is installed only by explicit local request.

## Privacy

Sunrise shares the unlocked desktop, including notifications, with a viewer authorized by the operator. If enabled, system audio goes to that viewer and keyboard, pointer and controller events travel back. The public host uses a direct connection. Sunrise does not upload sessions or credentials to a signing service. Host configuration and trusted-device records are local. Browsers can retain playback preferences and session authorizations. Revoke lost devices on the host or from another authorized device.

When the operator requests automated TLS issuance, the certificate scripts use [Let's Encrypt](https://letsencrypt.org/privacy/) and [Cloudflare DNS](https://www.cloudflare.com/privacypolicy/). The selected hostname is sent for certificate issuance and DNS validation. These services are independent of code signing. Keep the local DNS credential and TLS private key out of release artifacts.

## Removal

Stop the host and any optional scheduled renewal task before removing the extracted application. To remove the display, first provide another working local display, then select **Sunrise Virtual Display** in Windows Device Manager, verify hardware ID `Root\SunriseVddBench`, and uninstall that device only. Preserve the previous signed driver for rollback. Review local data under `%LOCALAPPDATA%\Sunrise` and the optional administrator-input files under `%ProgramFiles%\Sunrise-DesktopInput` before deciding whether to remove them. Revoke unused DNS credentials with the provider.
