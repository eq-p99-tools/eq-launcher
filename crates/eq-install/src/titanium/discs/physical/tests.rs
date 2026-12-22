use super::super::spanned::{SHA256, STREAM, TEXT, control, header, volume as split};
use super::*;
use cabriolet::installshield::LINK_PREV;

fn verified(root: &Path, name: &str, bytes: &[u8]) -> Result<Cabinet> {
    fs::write(root.join(name.to_uppercase()), bytes)?;
    let pin = hex(&Sha256::digest(bytes));
    media(root, &[(name, bytes.len() as u32)], &[&pin], &control())?
        .pop()
        .context("missing cabinet")
}

#[test]
fn disc_swap_keeps_only_split_record_and_resolves_later_links() -> Result<()> {
    for cut in [1, 10] {
        let disc = tempfile::tempdir()?;
        let payload = tempfile::tempdir()?;
        let mut out = Output {
            root: Root::open(payload.path())?,
            written: 0,
            entries: vec![],
        };
        let header = parse_header_data(&header(), None)?;
        let file = &header.files[0];
        let link = InstallShieldFile {
            index: 42,
            link_flags: LINK_PREV,
            link_previous: 1,
            volume: 6,
            ..file.clone()
        };
        let records = records(BTreeMap::from([
            ("sample.dat".into(), file),
            ("maps/copy.txt".into(), &link),
        ]))?;
        assert_eq!(records.len(), 1);
        let first = verified(disc.path(), "data2.cab", &split(true, &STREAM[..cut]))?;
        let carry = volume(first, records.into_iter(), None, &mut out, &control())?;
        assert_eq!(carry.as_ref().unwrap().1, &STREAM[..cut]);
        assert_eq!(out.written, 0);
        assert!(payload.path().read_dir()?.next().is_none());
        // On Windows the exclusive read handle would prevent eject/delete.
        disc.close()?;
        let other = tempfile::tempdir()?;
        let second = verified(other.path(), "data3.cab", &split(false, &STREAM[cut..]))?;
        assert!(volume(second, std::iter::empty(), carry, &mut out, &control())?.is_none());
        assert_eq!(out.written, 2 * TEXT.len() as u64);
        assert_eq!(out.entries.len(), 2);
        assert_eq!(out.entries[0].kind, Kind::Map);
        for entry in &out.entries {
            assert_eq!(entry.sha256, SHA256);
            assert_eq!(fs::read(payload.path().join(&entry.path))?, TEXT);
        }
    }
    Ok(())
}

#[test]
fn first_disc_counts_cabinets_together_and_reports_second_pass_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("header"), b"hdr")?;
    fs::write(dir.path().join("data"), b"body")?;
    let events = std::cell::RefCell::new(Vec::new());
    let observer = Control {
        progress: &|done, total| events.borrow_mut().push((done, total)),
        ..control()
    };
    let mut disc = media(
        dir.path(),
        &[("header", 3), ("data", 4)],
        &[
            &hex(&Sha256::digest(b"hdr")),
            &hex(&Sha256::digest(b"body")),
        ],
        &observer,
    )?;
    assert_eq!(*events.borrow(), [(3, 7), (7, 7)]);
    events.borrow_mut().clear();
    let mut bytes = vec![];
    disc[1].append(&mut bytes, 0, 1, &observer)?;
    disc[1].append(&mut bytes, 1, 3, &observer)?;
    assert_eq!(*events.borrow(), [(1, 4), (4, 4)]);
    Ok(())
}

#[test]
fn retry_wrong_disc_and_pin_without_losing_progress() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pin = hex(&Sha256::digest(b"good"));
    let mut attempts = 0;
    let result = request(
        4,
        1234,
        &mut |disc, reason, bytes| {
            assert_eq!((disc, bytes), (4, 1234));
            attempts += 1;
            match attempts {
                1 => assert!(reason.is_none()),
                2 => {
                    assert!(reason.unwrap().contains("missing"));
                    fs::write(dir.path().join("data5.cab"), b"fake")?;
                }
                3 => {
                    assert!(reason.unwrap().contains("checksum"));
                    fs::write(dir.path().join("data5.cab"), b"good")?;
                }
                _ => panic!("unexpected retry"),
            }
            Ok(dir.path().to_owned())
        },
        &control(),
        |p| media(p, &[("data5.cab", 4)], &[&pin], &control()),
    )?;
    assert_eq!(attempts, 3);
    assert_eq!(result.len(), 1);
    Ok(())
}

#[test]
fn wrong_continuation_or_bad_decoded_hash_never_writes_output() -> Result<()> {
    for wrong_id in [true, false] {
        let dir = tempfile::tempdir()?;
        let payload = tempfile::tempdir()?;
        let mut out = Output {
            root: Root::open(payload.path())?,
            written: 0,
            entries: vec![],
        };
        let header = parse_header_data(&header(), None)?;
        let record = Record {
            file: header.files[0].clone(),
            paths: vec!["out.dat".into()],
        };
        let mut bytes = split(false, &STREAM[10..]);
        if wrong_id {
            bytes[28] = 2;
        } else {
            *bytes.last_mut().unwrap() ^= 1;
        }
        let second = verified(dir.path(), "data3.cab", &bytes)?;
        let carry = Some((record, STREAM[..10].to_vec()));
        assert!(volume(second, std::iter::empty(), carry, &mut out, &control()).is_err());
        assert!(out.entries.is_empty() && payload.path().read_dir()?.next().is_none());
    }
    Ok(())
}

#[test]
fn second_pass_checks_block_digests_and_bounds() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cab = verified(dir.path(), "data3.cab", &vec![1; BLOCK + 1])?;
    let mut buf = vec![];
    assert!(cab.append(&mut buf, u64::MAX, 1, &control()).is_err());
    cab.append(&mut buf, BLOCK as u64 - 1, 1, &control())?;
    cab.hashes[1][0] ^= 1;
    assert!(cab.append(&mut buf, BLOCK as u64, 1, &control()).is_err());
    assert_eq!(buf, [1]);
    Ok(())
}

#[test]
fn cancellation_during_verification_never_reprompts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("data1.hdr");
    fs::write(&path, b"header")?;
    let cancel = AtomicBool::new(false);
    let control = Control {
        cancel: &cancel,
        progress: &|_, _| cancel.store(true, Ordering::Relaxed),
    };
    let mut prompts = 0;
    let result = request(
        1,
        0,
        &mut |_, _, _| {
            prompts += 1;
            Ok(dir.path().to_owned())
        },
        &control,
        |p| media(p, &[("data1.hdr", 6)], &["wrong"], &control),
    );
    assert!(result.is_err() && cancel.load(Ordering::Relaxed));
    assert_eq!(prompts, 1);
    Ok(())
}
