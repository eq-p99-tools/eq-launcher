//! Offline compatibility check for the publisher. Never starts BitTorrent.
use anyhow::{Context, Result, ensure};
use eq_torrent::layers::Release;
use std::{fs, io::Read, path::PathBuf};

fn read(path: PathBuf) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(&path)?;
    ensure!(
        meta.is_file() && !meta.is_symlink(),
        "Expected regular metadata"
    );
    let mut data = Vec::new();
    fs::File::open(path)?
        .take((16 << 20) + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= 16 << 20, "Oversized metadata");
    Ok(data)
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1).peekable();
    let public = args.next_if(|arg| arg == "--public").is_some();
    let root = PathBuf::from(args.next().context("Expected a local release directory")?);
    let pin = args
        .next()
        .context("Expected an independent catalog SHA-256 pin")?;
    ensure!(args.next().is_none(), "Unexpected arguments");
    let release = Release::published(
        &read(root.join("manifest.json"))?,
        &read(root.join("catalog.json"))?,
        pin.to_str().context("Invalid pin")?,
    )?;
    let read_layer =
        |layer: &eq_install::repair::torrent::catalog::Layer| read(root.join(layer.torrent()));
    let count = if public {
        release.verify_public_files(read_layer)?
    } else {
        release.verify_files(read_layer)?
    };
    println!("Verified {count} individual files in the torrent metadata.");
    Ok(())
}
