//! Optional first-use data for offline launcher builds. Keep this allowlist
//! independent of the index. Runtime verification decides what can be used.
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=EQ_LAUNCHER_DATA_DIR");
    println!("cargo::rustc-check-cfg=cfg(eq_data_bootstrap)");
    let Some(root) = env::var_os("EQ_LAUNCHER_DATA_DIR") else {
        return;
    };
    let root = PathBuf::from(root);
    assert!(
        root.is_absolute() && !root.to_string_lossy().contains(['\r', '\n']),
        "EQ_LAUNCHER_DATA_DIR must be the absolute path to eq-launcher-data/stable/v1"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for (name, max) in [
        ("index.json", 4096),
        ("index.sig", 64),
        ("manifest.json", 16 << 20),
        ("catalog.json", 16 << 20),
    ] {
        let path = root.join(name);
        println!("cargo::rerun-if-changed={}", path.display());
        let metadata = fs::symlink_metadata(&path)
            .unwrap_or_else(|e| panic!("Cannot open {}: {e}", path.display()));
        assert!(
            metadata.is_file() && (1..=max).contains(&metadata.len()),
            "Expected a bounded regular file at {}",
            path.display()
        );
        fs::copy(&path, out.join(name)).unwrap_or_else(|e| panic!("Cannot copy {name}: {e}"));
    }
    println!("cargo::rustc-cfg=eq_data_bootstrap");
}
