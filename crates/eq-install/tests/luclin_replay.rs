//! Tiny synthetic equivalent of two expansion recoveries: one installation
//! has customized maps, the other needs the stock map from the donor.
use anyhow::Result;
use eq_install::{Control, Entry, Kind, State, hash_file, manifest, repair, scan};
use serde_json::json;
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

fn control() -> Control<'static> {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &CANCEL,
        progress: &|_, _| {},
    }
}

fn fixture(donor: &Path) -> Result<Vec<u8>> {
    fs::create_dir(donor.join("maps"))?;
    let mut files = Vec::new();
    for (component, path) in [
        ("classic", "sample.s3d"),
        ("shared", "models.eqg"),
        ("luclin", "moon.s3d"),
        ("luclin", "moon_sounds.eff"),
        ("luclin", "moon_chr.txt"),
        ("maps", "maps/moon.txt"),
    ] {
        let file = donor.join(path);
        fs::write(&file, path)?;
        files.push(Entry {
            path: path.into(),
            component: component.into(),
            size: path.len() as u64,
            sha256: hash_file(&file, &control())?,
            kind: if component == "maps" {
                Kind::Map
            } else {
                Kind::Required
            },
        });
    }
    Ok(serde_json::to_vec(&json!({
        "schema":2,"generation":"titanium","revision":"synthetic",
        "profiles":[{"id":"base","server":"eqemu","executable":"native",
            "components":["classic"],"optional":["luclin","maps"]}],
        "components":[{"id":"classic","type":"content"},{"id":"shared","type":"content"},{"id":"luclin","type":"content","requires":["shared"]},{"id":"maps","type":"map_pack","stock":true}],
        "files":files.iter().map(manifest::v2::File::from).collect::<Vec<_>>()
    }))?)
}

#[test]
fn replay_mixed_expansion_states_with_interruption_and_repeat_scan() -> Result<()> {
    let donor = tempfile::tempdir()?;
    let metadata = fixture(donor.path())?;
    let classic = manifest::resolve(&metadata, "base", &[])?;
    let all = manifest::resolve(&metadata, "base", &["luclin".into(), "maps".into()])?;
    let control = control();
    for customized in [true, false] {
        let scratch = tempfile::tempdir()?;
        let target = scratch.path();
        fs::write(target.join("sample.s3d"), "sample.s3d")?;
        fs::write(target.join("eqclient.ini"), "local settings")?;
        let map = target.join("maps/moon.txt");
        if customized {
            fs::create_dir(target.join("maps"))?;
            fs::write(&map, "player edits")?;
        }
        let baseline = scan::inspect(target, &classic, &control)?;
        assert_eq!(
            baseline
                .findings
                .iter()
                .filter(|f| f.state == State::Verified)
                .count(),
            1
        );
        assert!(!baseline.findings.iter().any(|f| f.state == State::Missing));

        let preview = || repair::preview(target, donor.path(), &all, &control);
        let initial = preview()?;
        let saved = usize::from(customized);
        assert_eq!(initial.additions().len(), 5 - saved);
        assert_eq!(initial.unresolved().len(), saved);
        assert_eq!(map.exists(), customized);
        let cancel = AtomicBool::new(false);
        let interrupt = Control {
            cancel: &cancel,
            progress: &|n, _| {
                if n == 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        };
        assert!(repair::apply(&initial, &interrupt).is_err());
        assert!(cancel.load(Ordering::Relaxed));
        let retry = preview()?;
        assert_eq!(retry.additions(), &initial.additions()[1..]);
        assert_eq!(repair::apply(&retry, &control)?, 4 - saved);
        let report = scan::inspect(target, &all, &control)?;
        let count = |state| report.findings.iter().filter(|f| f.state == state).count();
        assert_eq!(count(State::Verified), 6 - saved);
        assert_eq!(count(State::Customized), saved);
        let repeat = preview()?;
        assert!(repeat.additions().is_empty());
        assert_eq!(repeat.unresolved().len(), saved);
        assert_eq!(
            fs::read_to_string(&map)?,
            if customized {
                "player edits"
            } else {
                "maps/moon.txt"
            }
        );
        assert_eq!(
            fs::read_to_string(target.join("eqclient.ini"))?,
            "local settings"
        );

        // A same-size damaged archive is never silently overwritten.
        let archive = target.join("moon.s3d");
        fs::write(&archive, "MOON.S3D")?;
        let damaged = scan::inspect(target, &all, &control)?;
        assert!(
            damaged
                .findings
                .iter()
                .any(|f| f.path == "moon.s3d" && f.state == State::HashMismatch)
        );
        let plan = preview()?;
        assert!(plan.additions().is_empty());
        assert_eq!(plan.unresolved().len(), saved + 1);
        assert_eq!(fs::read_to_string(archive)?, "MOON.S3D");
    }
    assert!(
        scan::inspect(donor.path(), &all, &control)?
            .findings
            .iter()
            .all(|f| f.state == State::Verified)
    );
    Ok(())
}
