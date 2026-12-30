use std::{env, fs, path::PathBuf};

fn main() {
    // Tests and cargo check do not need a browser bundle. Production builds
    // use scripts/build-web.ps1, which embeds both artifacts into the binary.
    println!("cargo:rerun-if-env-changed=SUNRISE_VIEWER_DIR");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for file in ["viewer.js", "viewer_bg.wasm"] {
        let bytes = env::var_os("SUNRISE_VIEWER_DIR").map(|dir| {
            let path = PathBuf::from(dir).join(file);
            println!("cargo:rerun-if-changed={}", path.display());
            fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        });
        fs::write(out.join(file), bytes.unwrap_or_default()).unwrap();
    }
}
