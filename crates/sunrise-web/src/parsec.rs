//! Host-only Parsec VDD selection. Never select a screen using its size,
//! primary flag, friendly monitor name, or position in the monitor list.
use anyhow::{Context, Result, ensure};

#[cfg(all(windows, feature = "capture-windows"))]
mod device;
#[cfg(all(windows, feature = "capture-windows"))]
pub mod managed;
pub mod manager;
#[cfg(all(windows, feature = "capture-windows"))]
mod platform;
#[cfg(all(windows, feature = "capture-windows"))]
pub use platform::{Binding, check, resolve};

#[cfg(any(test, all(windows, feature = "capture-windows")))]
fn unique<T>(values: impl IntoIterator<Item = T>, what: &str) -> Result<T> {
    let mut it = values.into_iter();
    let first = it.next().with_context(|| format!("missing {what}"))?;
    ensure!(it.next().is_none(), "ambiguous {what}");
    Ok(first)
}

#[cfg(any(test, all(windows, feature = "capture-windows")))]
fn is_parsec(driver: &str) -> bool {
    ["Parsec Virtual Display Adapter", "ParsecVDA"]
        .iter()
        .any(|known| driver.trim().eq_ignore_ascii_case(known))
}

fn parsec_device(adapters: impl IntoIterator<Item = (String, String)>) -> Result<String> {
    unique(
        adapters
            .into_iter()
            .filter_map(|(device, driver)| is_parsec(&driver).then_some(device)),
        "active Parsec virtual display adapter (use one extended display)",
    )
}

// A diagnosis only. A dark scene is legitimate and must never trigger a switch
// to another display. Sample the interior of a 64 x 36 grid, ignoring alpha.
#[cfg(any(test, all(windows, feature = "capture-windows")))]
fn near_black(bgra: &[u8], width: usize, height: usize) -> Result<bool> {
    ensure!(
        width != 0
            && height != 0
            && width.checked_mul(height).and_then(|n| n.checked_mul(4)) == Some(bgra.len()),
        "invalid BGRA surface"
    );
    let mut lit = 0;
    for row in 0..36 {
        let y = (2 * row + 1) * height / 72;
        for col in 0..64 {
            let x = (2 * col + 1) * width / 128;
            let offset = (y * width + x) * 4;
            if bgra[offset..offset + 3].iter().any(|&c| c > 18) {
                lit += 1;
            }
        }
    }
    Ok(lit * 100 < 64 * 36)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(n: u32, driver: &str) -> (String, String) {
        (format!(r"\\.\DISPLAY{n}"), driver.into())
    }

    #[test]
    fn display_numbers_are_not_ordinals() {
        let gpu = adapter(1, "NVIDIA");
        let vdd = adapter(17, "Parsec Virtual Display Adapter");
        let rdp = adapter(2, "Microsoft Remote Display Adapter");
        for list in [
            vec![gpu.clone(), vdd.clone(), rdp.clone()],
            vec![vdd.clone(), rdp.clone(), gpu.clone()],
        ] {
            assert_eq!(parsec_device(list).unwrap(), vdd.0);
        }
        assert!(parsec_device([gpu, rdp, adapter(17, "Not ParsecVDA")]).is_err());
        assert!(parsec_device([vdd, adapter(9, "parsecvda")]).is_err());
    }

    #[test]
    fn reject_missing_or_cloned_paths() {
        assert!(unique(Vec::<u32>::new(), "path").is_err());
        assert!(unique([1, 2], "path").is_err());
        assert_eq!(unique([13], "path").unwrap(), 13);
    }

    #[test]
    fn probe_ignores_alpha_and_a_tiny_cursor() {
        let mut pixels = [0, 0, 0, 255].repeat(64 * 36);
        assert!(near_black(&pixels, 64, 36).unwrap());
        pixels[..4 * 12].fill(255);
        assert!(near_black(&pixels, 64, 36).unwrap());
        pixels[..4 * 32].fill(255);
        assert!(!near_black(&pixels, 64, 36).unwrap());
        assert!(near_black(&pixels, 63, 36).is_err());
        assert!(near_black(&[], 0, 0).is_err());
    }
}
