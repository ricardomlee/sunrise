//! These read-only commands are used before a packaged host starts.
use std::process::Command;

fn output(flag: &str) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_sunrise-web"))
        .arg(flag)
        .output()
        .unwrap();
    assert!(result.status.success(), "{flag} failed");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn launcher_version_and_grants_match_the_distribution() {
    let edition = if cfg!(feature = "desktop-release") {
        "desktop"
    } else {
        "development"
    };
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        output("--version").trim_end(),
        format!("Sunrise {version} ({edition})")
    );
    let help = output("--help");
    for flag in [
        "--tailscale",
        "--ipv6-desktop",
        "--allow-input",
        "--admin-input",
        "--gamepad",
        "--audio",
        "--desktop-worker",
        "--desktop-input-worker",
        "--password-file",
        "--set-admin-password",
        "--pair-device",
        "--cancel-pairing",
        "--trusted-devices",
        "--revoke-device",
        "--wake-vdd",
        "--version",
        "--help",
        "SUNRISE_DOMAIN",
    ] {
        assert!(help.contains(flag), "missing {flag} from launcher help");
    }
    assert!(!help.contains("--bench-"));
}
