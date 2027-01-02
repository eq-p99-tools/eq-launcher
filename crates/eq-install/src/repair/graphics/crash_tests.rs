use super::*;
use std::{fs, process::Command};

const FILES: [&str; 2] = ["a.s3d", "b.dds"];
const RECORD: &str = ".eq-launcher-graphics/switch.json";

fn control() -> Control<'static> {
    static STOP: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &STOP,
        progress: &|_, _| {},
    }
}

fn changes(stock: bool) -> Result<Vec<TextureChange>> {
    FILES
        .into_iter()
        .map(|path| {
            let entry = |component: &str, hash: &str| Entry {
                path: path.into(),
                kind: Kind::Required,
                component: component.into(),
                size: 3,
                sha256: hash.into(),
            };
            let original = entry(
                "classic",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            );
            let variant = entry(
                "legacy-light",
                "cb8379ac2098aa165029e3938a51da0bcecfc008fd6795f401178647f96c5b34",
            );
            Ok(TextureChange {
                desired: if stock {
                    original.clone()
                } else {
                    variant.clone()
                },
                original,
                variants: vec![variant],
            })
        })
        .collect()
}

fn interrupted(stop: usize) -> Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    fs::create_dir_all(root.path().join("graphics/packs/light"))?;
    for name in FILES {
        fs::write(root.path().join(name), b"abc")?;
        fs::write(root.path().join("graphics/packs/light").join(name), b"def")?;
    }
    let status = Command::new(std::env::current_exe()?)
        .arg("--exact")
        .arg("repair::graphics::crash_tests::exit_during_publication")
        .env("EQ_GRAPHICS_FIXTURE", root.path())
        .env("EQ_GRAPHICS_STOP", stop.to_string())
        .status()?;
    assert_eq!(status.code(), Some(74));
    assert_eq!(crate::repair::pending(root.path())?, FILES);
    assert!(launch_guard(root.path()).is_err());
    Ok(root)
}

#[test]
fn exit_during_publication() -> Result<()> {
    let Some(dir) = std::env::var_os("EQ_GRAPHICS_FIXTURE") else {
        return Ok(());
    };
    let stop = std::env::var("EQ_GRAPHICS_STOP")?.parse::<usize>()?;
    let plan = preview(Path::new(&dir), None, &changes(false)?, &control())?;
    apply(
        &plan,
        &Control {
            cancel: control().cancel,
            progress: &|index, _| {
                if index == stop {
                    std::process::exit(74)
                }
            },
        },
    )?;
    panic!("expected hard exit")
}

#[test]
fn interrupted_switch_can_finish_or_restore_without_a_donor() -> Result<()> {
    for (stop, stock, count) in [(1, false, 1), (1, true, 1), (2, false, 0)] {
        let dir = interrupted(stop)?;
        let root = dir.path();
        let before = fs::read(root.join(RECORD))?;
        assert!(preview(root, None, &[], &control()).is_err());
        let plan = preview(root, None, &changes(stock)?, &control())?;
        assert!(!plan.changes().is_empty() && !plan.budgets().is_empty());
        assert_eq!(fs::read(root.join(RECORD))?, before);
        assert_eq!(apply(&plan, &control())?, count);
        assert!(pending(root)?.is_empty());
        assert!(launch_guard(root)?.is_some());
        for name in FILES {
            assert_eq!(
                fs::read(root.join(name))?,
                if stock { b"abc" } else { b"def" }
            );
            assert_eq!(
                fs::read(root.join(CACHE).join("original").join(name))?,
                b"abc"
            );
        }
    }
    Ok(())
}

#[test]
fn recovery_cannot_authorize_edits_or_modified_records() -> Result<()> {
    let tmp = interrupted(1)?;
    let root = tmp.path();
    let record = root.join(RECORD);
    let bytes = fs::read(&record)?;
    let plan = preview(root, None, &changes(false)?, &control())?;
    fs::write(root.join(FILES[0]), b"xyz")?;
    assert!(apply(&plan, &control()).is_err());
    assert!(preview(root, None, &changes(true)?, &control()).is_err());
    assert_eq!(fs::read(root.join(FILES[0]))?, b"xyz");
    assert_eq!(fs::read(root.join(FILES[1]))?, b"abc");
    assert_eq!(fs::read(&record)?, bytes);
    fs::write(root.join(FILES[0]), b"def")?;
    for change in ["../other.s3d", "untrusted.s3d"] {
        let forged = String::from_utf8(bytes.clone())?.replace(FILES[0], change);
        fs::write(&record, forged.as_bytes())?;
        assert!(preview(root, None, &changes(true)?, &control()).is_err());
        assert!(apply(&plan, &control()).is_err());
        assert_eq!(fs::read(&record)?, forged.as_bytes());
        assert!(launch_guard(root).is_err());
    }
    Ok(())
}
