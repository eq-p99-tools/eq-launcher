//! Produce an offline fingerprint for the signed catalog. Never writes game files.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, env, fs, path::Path};

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let base = args
        .next()
        .context("Expected base.s3d [--compare edited.s3d] overlay-directory ...")?;
    let base = fs::read(base)?;
    let mut textures = BTreeMap::new();
    let mut compare = None;
    while let Some(arg) = args.next() {
        if arg == "--compare" {
            compare = Some(fs::read(
                args.next().context("Missing comparison archive")?,
            )?);
            continue;
        }
        for item in fs::read_dir(Path::new(&arg))? {
            let item = item?;
            ensure!(
                item.file_type()?.is_file(),
                "Expected a flat texture directory"
            );
            let name = item
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Invalid filename"))?;
            ensure!(
                textures
                    .insert(name.to_ascii_lowercase(), fs::read(item.path())?)
                    .is_none(),
                "Duplicate member {name}"
            );
        }
    }
    let output = eq_install::s3d::compose(&base, &textures)?;
    if let Some(other) = compare {
        ensure!(
            eq_install::s3d::same_contents(&output, &other)?,
            "Archive contents differ"
        );
    }
    use sha2::{Digest, Sha256};
    fn sha256(bytes: &[u8]) -> String {
        use std::fmt::Write;
        Sha256::digest(bytes)
            .iter()
            .fold(String::new(), |mut s, b| {
                write!(&mut s, "{b:02x}").unwrap();
                s
            })
    }
    println!(
        "{}",
        serde_json::json!({"base_sha256":sha256(&base), "sha256":sha256(&output),"size":output.len()})
    );
    Ok(())
}
