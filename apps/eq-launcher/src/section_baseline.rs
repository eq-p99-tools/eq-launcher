//! Contract captured before the section refactor. Use EQ_SECTION_MANIFEST for
//! an offline copy of titanium-packs-13. Only synthetic inventories live in git.
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt::Write};

fn hex(bytes: impl AsRef<[u8]>) -> String {
    let mut result = String::new();
    for b in bytes.as_ref() {
        write!(result, "{b:02x}").unwrap();
    }
    result
}

fn page(cat: &mut Catalog, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let clicking = !events.is_empty();
    let mut changed = false;
    let mut frame = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400., 1100.),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            changed |= cat.controls(ui).unwrap();
        },
    );
    frame.textures_delta.clear();
    assert!(!clicking || changed, "missed click on {}", cat.profile);
    frame
}

fn inspect(cat: &mut Catalog, out: &mut String) -> Result<()> {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let frame = page(cat, &ctx, vec![]);
    let mut controls = Vec::new();
    let mut visible = BTreeSet::new();
    // AccessKit emits a map in arbitrary order. Traverse its child lists.
    let update = frame.platform_output.accesskit_update.unwrap();
    let mut stack = vec![update.tree.unwrap().root];
    let nodes: std::collections::HashMap<_, _> = update.nodes.into_iter().collect();
    while let Some(id) = stack.pop() {
        let node = &nodes[&id];
        stack.extend(node.children().iter().rev());
        if node.role() == egui::accesskit::Role::TextRun {
            continue;
        }
        let Some(label) = node.label().or_else(|| node.value()) else {
            continue;
        };
        writeln!(out, "{:?} {:?} {label}", node.role(), node.toggled())?;
        if node.toggled().is_some() {
            if !(cat.titanium_choices() && matches!(label, "Stock maps" | "Original graphics")) {
                visible.insert(label.to_owned());
            }
            let b = node.bounds().unwrap();
            controls.push((
                label.to_owned(),
                egui::pos2(((b.x0 + b.x1) / 2.) as f32, ((b.y0 + b.y1) / 2.) as f32),
            ));
        }
    }
    let hidden: Vec<_> = cat
        .options
        .iter()
        .filter(|o| !visible.contains(&o.label))
        .map(|o| &o.id)
        .collect();
    writeln!(out, "hidden {hidden:?}")?;
    ensure!(!controls.is_empty());
    // Click in display order without resetting, so replacements and unrelated
    // checks are both observed. Click the stock radios again after the packs.
    let mut clicks = Sha256::new();
    for (label, pos) in controls.iter().chain(
        controls
            .iter()
            .filter(|(l, _)| matches!(l.as_str(), "Stock maps" | "Original graphics")),
    ) {
        let mut events = vec![egui::Event::PointerMoved(*pos)];
        for pressed in [true, false] {
            events.push(egui::Event::PointerButton {
                pos: *pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        page(cat, &ctx, events);
        clicks.update(format!("{label} {:?} {:?}\n", cat.extras, cat.activation()));
    }
    writeln!(out, "clicks {}", hex(clicks.finalize()))?;
    Ok(())
}

fn files(cat: &mut Catalog, doc: &manifest::Parsed, out: &mut String) -> Result<()> {
    let mut seed = 0x5e17_10a5_u64;
    let mut digest = Sha256::new();
    let mut cache = BTreeMap::new();
    let count = cat.options.len();
    // Defaults, each option in isolation (even hidden options), then 200
    // deterministic walks. Reuse identical plans for small profiles.
    for case in 0..=count + 200 {
        if case != 0 {
            if cat.titanium_choices() {
                cat.request_pack(false, None);
                cat.request_pack(true, None);
            }
            cat.extras.clear();
            if case <= count {
                cat.set_extra(case - 1, true);
            } else {
                for i in 0..count {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let item = &cat.options[i];
                    if seed & 1 == 0
                        || !cat.show_choice(item)
                        || (item.cursor && cat.client.is_none())
                    {
                        continue;
                    }
                    if cat.titanium_choices()
                        && (item.kind == Kind::Map || item.graphics && !item.overlay)
                    {
                        cat.request_pack(item.graphics, Some(item.id.clone()));
                    } else {
                        cat.set_extra(i, true);
                    }
                }
            }
        }
        let ids: Vec<_> = cat.extras.iter().cloned().collect();
        let key = (ids, cat.activation().maps);
        if !cache.contains_key(&key) {
            let mut plan = doc.resolve(&cat.profile, &key.0)?;
            cat.protect_maps(&mut plan);
            cache.insert(key.clone(), Sha256::digest(serde_json::to_vec(&plan)?));
        }
        digest.update(serde_json::to_vec(&key)?);
        digest.update(cache[&key]);
    }
    writeln!(out, "{} plans {}", count + 201, hex(digest.finalize()))?;
    Ok(())
}

#[test]
fn section_baseline() -> Result<()> {
    let live = std::env::var_os("EQ_SECTION_MANIFEST");
    let bytes = match &live {
        Some(path) => std::fs::read(path)?,
        None => include_bytes!("../../../fixtures/sections.json").to_vec(),
    };
    let out = snapshot(&bytes)?;
    if live.is_some() {
        assert_eq!(
            hex(Sha256::digest(&bytes)),
            "407f0642dc1163bc84eecde5fdd210535b277f60f8b55fcc411535f750439e64"
        );
        assert_eq!(
            hex(Sha256::digest(&out)),
            "c288c0c49b83fa584be359a30a02cbc3ec14b29a7a2f465ed537632be6b73d42"
        );
    } else {
        assert_eq!(out, include_str!("section_baseline.txt"));
    }
    Ok(())
}

fn snapshot(bytes: &[u8]) -> Result<String> {
    let doc = manifest::Parsed::parse(bytes)?;
    let root = tempfile::tempdir()?;
    let mut out = String::new();
    for profile in doc.profiles() {
        for (name, client) in [
            ("unbound", None),
            ("Titanium", Some(false)),
            ("MA", Some(true)),
        ] {
            writeln!(out, "\n{profile} / {name}")?;
            let catalog = || -> Result<Catalog> {
                let mut cat = Catalog::load(bytes.to_vec(), torrents::NAME.into())?;
                cat.switch_profile(profile.clone())?;
                if let Some(ma) = client {
                    cat.bind_client(root.path(), ma);
                    assert_eq!(cat.profile, cat.profiles[0]);
                    ensure!(cat.client.is_some(), "{:?}", cat.conflict);
                    // Binding really selects the primary profile. Exercise the
                    // otherwise unreachable combinations separately as well.
                    if cat.profile != profile {
                        let binding = cat.client.take();
                        cat.switch_profile(profile.clone())?;
                        cat.client = binding;
                    }
                }
                Ok(cat)
            };
            inspect(&mut catalog()?, &mut out)?;
            files(&mut catalog()?, &doc, &mut out)?;
        }
    }

    Ok(out)
}

#[test]
fn v2_matches_the_same_section_baseline() -> Result<()> {
    let out = snapshot(include_bytes!("../../../fixtures/sections-v2.json"))?;
    assert_eq!(out, include_str!("section_baseline.txt"));
    Ok(())
}

#[test]
fn staged_v2_matches_the_same_live_baseline() -> Result<()> {
    let Some(path) = std::env::var_os("EQ_STAGED_DATA") else {
        return Ok(());
    };
    let root = PathBuf::from(path);
    let out = snapshot(&std::fs::read(root.join("v2/manifest.json"))?)?;
    assert_eq!(
        hex(Sha256::digest(&out)),
        "c288c0c49b83fa584be359a30a02cbc3ec14b29a7a2f465ed537632be6b73d42",
        "{out}"
    );
    Ok(())
}
