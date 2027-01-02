use super::*;
use std::fs;

fn entry(name: &str, path: &Path, component: &str, ctl: &Control<'_>) -> Result<Entry> {
    let actual = fingerprint(path, ctl)?;
    Ok(Entry {
        path: name.to_owned(),
        kind: Kind::Required,
        component: component.to_owned(),
        size: actual.size,
        sha256: actual.sha256,
    })
}

#[test]
fn rollback_restores_first_and_keeps_concurrent_edit_to_second() -> Result<()> {
    let base = tempfile::tempdir()?;
    let target = base.path().join("target");
    let donor = base.path().join("donor");
    fs::create_dir(&target)?;
    fs::create_dir(&donor)?;
    let ctl = Control {
        cancel: &AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let mut textures = vec![];
    for name in ["first.bmp", "second.PNG"] {
        fs::write(target.join(name), b"stock")?;
        fs::write(donor.join(name), b"bright")?;
        let original = entry(name, &target.join(name), "stock", &ctl)?;
        let desired = entry(name, &donor.join(name), "bright", &ctl)?;
        textures.push(TextureChange {
            original,
            desired: desired.clone(),
            variants: vec![desired],
        });
    }
    let plan = preview(&target, Some(&donor), &textures, &ctl)?;
    assert_eq!(plan.changes().len(), 2);
    assert_eq!(plan.budgets().len(), 1);
    let edit = |done, _| {
        if done == 1 {
            assert_eq!(fs::read(target.join("first.bmp")).unwrap(), b"bright");
            fs::write(target.join("second.PNG"), b"other").unwrap();
        }
    };
    assert!(
        apply(
            &plan,
            &Control {
                cancel: ctl.cancel,
                progress: &edit
            }
        )
        .is_err()
    );
    assert_eq!(fs::read(target.join("first.bmp"))?, b"stock");
    assert_eq!(fs::read(target.join("second.PNG"))?, b"other");
    assert_eq!(
        fs::read(target.join("graphics/packs/bright/first.bmp"))?,
        b"bright"
    );
    assert_eq!(
        fs::read(target.join(".eq-launcher-graphics/original/first.bmp"))?,
        b"stock"
    );
    Ok(())
}

#[test]
fn malformed_change_records_cannot_authorize_writes() {
    for name in [
        "example.exe",
        "data.txt",
        "../x.dds",
        "maps/custom.png",
        "uifiles/skin.bmp",
        "graphics/packs/x/x.png",
    ] {
        let original = Entry {
            path: name.into(),
            kind: Kind::Required,
            component: "stock".into(),
            size: 0,
            sha256: "0".repeat(64),
        };
        assert!(
            validate(&TextureChange {
                original: original.clone(),
                desired: original,
                variants: vec![]
            })
            .is_err()
        );
    }
    let stock = Entry {
        path: "file.dds".into(),
        kind: Kind::Required,
        component: "stock".into(),
        size: 0,
        sha256: "0".repeat(64),
    };
    let mut change = TextureChange {
        original: stock.clone(),
        desired: stock.clone(),
        variants: vec![stock],
    };
    change.variants[0].component = "legacy-../bad".into();
    assert!(validate(&change).is_err());
    change.variants[0].component = "bright".into();
    change.desired.sha256 = "1".repeat(64);
    assert!(validate(&change).is_err());
}
