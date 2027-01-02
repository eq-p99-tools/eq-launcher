use anyhow::{Result, anyhow};
use clap::Parser;
use eq_install::{Control, Report, Selection, State, manifest, scan, space, titanium};
use serde_json::json;
use std::{collections::BTreeMap, fs, path::PathBuf, process::ExitCode, sync::atomic::AtomicBool};

/// Inspect local files or install the qualified Titanium media into a new folder.
#[derive(Parser)]
enum Command {
    /// Preview a new installation from Internet Archive or local media.
    InstallTitanium {
        /// New, absent destination in an existing directory.
        #[arg(long)]
        target: PathBuf,
        /// Use an existing Internet Archive Titanium ZIP instead of downloading.
        #[arg(long, conflicts_with = "iso")]
        zip: Option<PathBuf>,
        /// Use local discs instead. Repeat once for each of the five ISO files.
        #[arg(long)]
        iso: Vec<PathBuf>,
        /// Override the saved download limit in decimal MB/s for this run. Zero means unlimited.
        #[arg(long, conflicts_with_all = ["zip","iso"])]
        max_download_mb_per_sec: Option<u32>,
        /// Approve the indicated source and new destination. Without this, only preview.
        #[arg(long)]
        confirm: bool,
    },
    /// Check a proposed media install on existing cache and target volumes. No downloads.
    Space {
        #[arg(long)]
        cache: PathBuf,
        #[arg(long)]
        target: PathBuf,
        /// Total size of the incoming ZIP.
        #[arg(long)]
        zip_bytes: u64,
        /// Reusable part of that ZIP already allocated in the cache.
        #[arg(long, default_value_t = 0)]
        present_bytes: u64,
        /// Repeat for each image to be extracted.
        #[arg(long, required = true)]
        iso_bytes: Vec<u64>,
        /// Repeat for the installer archives to stage in the cache.
        #[arg(long, required = true)]
        cabinet_bytes: Vec<u64>,
        /// Repeat for the files to add to the installation.
        #[arg(long, required = true)]
        output_bytes: Vec<u64>,
        #[arg(long)]
        backup_bytes: Vec<u64>,
        /// Additional temporary files on the cache volume.
        #[arg(long)]
        scratch_bytes: Vec<u64>,
        /// Model removing a launcher-owned ZIP after verifying all images.
        #[arg(long)]
        remove_zip_after_verification: bool,
    },
    /// Exit 0 for verified or customized files, 1 for issues, 2 for a failed scan.
    Scan {
        /// Versioned JSON file describing the expected contents.
        #[arg(long)]
        manifest: PathBuf,
        /// Base installation profile.
        #[arg(long)]
        profile: String,
        /// Optional component. Repeat to add multiple components.
        #[arg(long)]
        extra: Vec<String>,
        /// Existing installation directory.
        #[arg(long)]
        target: PathBuf,
        /// Emit a JSON report. Unlisted file names are omitted in both formats.
        #[arg(long)]
        json: bool,
    },
}

// Only expose paths from the manifest. User files can contain character or
// account names even when expressed relative to the installation directory.
fn render(selected: &Selection, report: &Report, machine: bool) -> (String, bool) {
    let mut entries = selected
        .files
        .iter()
        .filter(|e| !scan::local_setting(&e.path))
        .map(|e| (e.path.as_str(), e))
        .collect::<BTreeMap<_, _>>();
    let mut excluded = 0;
    let mut unexpected = 0;
    let mut unreadable = 0;
    let mut attention = false;
    let mut files = Vec::new();
    let mut lines = Vec::new();
    for f in &report.findings {
        let Some(entry) = entries.remove(f.path.as_str()) else {
            match f.state {
                State::Excluded => excluded += 1,
                State::Unexpected => unexpected += 1,
                _ => unreadable += 1,
            }
            continue;
        };
        attention |= !matches!(f.state, State::Verified | State::Customized);
        if machine {
            let mut file = json!({
                "component": entry.component,
                "kind": entry.kind,
                "path": entry.path,
                "state": f.state,
            });
            if let Some(actual) = &f.actual {
                file["actual"] = json!(actual);
                file["expected"] = json!({"size": entry.size, "sha256": entry.sha256});
            }
            files.push(file);
        } else {
            lines.push(format!(
                "{:?}\t{}\t{:?}\t{}",
                f.state, entry.component, entry.kind, entry.path
            ));
        }
    }
    attention |= unreadable > 0 || !entries.is_empty();
    let text = if machine {
        json!({
            "schema": 1,
            "revision": report.revision,
            "generation": selected.generation,
            "needs_attention": attention,
            "files": files,
            "coverage": {
                "excluded": excluded,
                "unexpected": unexpected,
                "unreadable_unlisted": unreadable,
                "unreported": entries.len()
            },
        })
        .to_string()
    } else {
        format!(
            "{} / revision {}\nState\tComponent\tKind\tFile\n{}\nOutside selection: {} excluded, {} unexpected, {} unreadable\nSelected files without results: {}\n{}",
            selected.generation,
            report.revision,
            lines.join("\n"),
            excluded,
            unexpected,
            unreadable,
            entries.len(),
            if attention {
                "Needs attention"
            } else {
                "Selected files verified or customized"
            }
        )
    };
    (text, attention)
}

fn run(command: Command) -> Result<(String, bool)> {
    if let Command::InstallTitanium {
        target,
        zip,
        iso,
        max_download_mb_per_sec,
        confirm,
    } = command
    {
        let source = match zip {
            Some(path) => titanium::Source::Zip(path),
            None if !iso.is_empty() => titanium::Source::Isos(iso),
            None => titanium::Source::Archive,
        };
        let settings = match max_download_mb_per_sec {
            Some(rate) => eq_install::transfers::Settings {
                max_download_mb_per_sec: rate,
                ..Default::default()
            },
            None if matches!(source, titanium::Source::Archive) => {
                eq_install::transfers::load(&eq_install::transfer_settings_path()?)?
            }
            None => Default::default(),
        };
        let plan = titanium::preview_with_settings(&target, source, settings)?;
        let info = match plan.source() {
            titanium::Source::Archive => {
                let speed = match settings.max_download_mb_per_sec {
                    0 => "Unlimited".to_owned(),
                    limit => format!("{limit} MB/s"),
                };
                format!(
                    "{} ({} bytes)\nDownload limit  {speed}",
                    "Internet Archive",
                    titanium::ZIP_SIZE
                )
            }
            titanium::Source::Zip(path) => format!("Local ZIP {}", path.display()),
            titanium::Source::Isos(_) => "Five local ISO images".to_owned(),
            titanium::Source::Cds(_) => {
                anyhow::bail!("Use the graphical launcher for physical CDs")
            }
        };
        let summary = format!(
            "Source  {info}\nNew installation  {}\n{} game files including executables and a local inventory. No programs will run.\nPeak space required {} bytes, available {} bytes.",
            plan.destination().display(),
            titanium::FILE_COUNT,
            plan.budget().required,
            plan.budget().available
        );
        if !confirm {
            return Ok((
                format!("{summary}\nPreview only. Repeat with --confirm to install."),
                false,
            ));
        }
        eprintln!("{summary}");
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        ctrlc::set_handler(move || flag.store(true, std::sync::atomic::Ordering::Relaxed))?;
        let last = std::cell::Cell::new(0);
        titanium::install(
            plan,
            &Control {
                cancel: &cancel,
                progress: &|done, total| {
                    let pct = (done as u64 * 100).checked_div(total as u64).unwrap_or(0);
                    if pct / 10 != last.get() / 10 {
                        eprintln!("{pct}%");
                        last.set(pct);
                    }
                },
            },
            &|stage| {
                last.set(0);
                eprintln!("{stage}");
            },
        )?;
        return Ok((
            format!(
                "Installed and verified {} game files. Local inventory  {}",
                titanium::FILE_COUNT,
                target.join(titanium::INVENTORY).display()
            ),
            false,
        ));
    }
    let Command::Scan {
        manifest,
        profile,
        extra,
        target,
        json,
    } = command
    else {
        return space_report(command);
    };
    let data = fs::read(manifest).map_err(|_| anyhow!("cannot read manifest"))?;
    let mut selected = manifest::resolve(&data, &profile, &extra)
        .map_err(|_| anyhow!("invalid manifest, profile or component selection"))?;
    if profile == "titanium" && extra.is_empty() {
        eq_install::resources::apply_p99_scope(&mut selected);
    }
    let (report, selected) = scan::inspect_for_review(
        &target,
        selected,
        &Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        },
    )
    .map_err(|_| anyhow!("scan failed, check directory access and links"))?;
    Ok(render(&selected, &report, json))
}

fn space_report(command: Command) -> Result<(String, bool)> {
    let Command::Space {
        cache,
        target,
        zip_bytes,
        present_bytes,
        iso_bytes,
        cabinet_bytes,
        output_bytes,
        backup_bytes,
        scratch_bytes,
        remove_zip_after_verification,
    } = command
    else {
        unreachable!()
    };
    let allocations = |dir: &std::path::Path, sizes: Vec<u64>| {
        sizes
            .into_iter()
            .map(|bytes| space::Allocation {
                directory: dir.into(),
                bytes,
                present: 0,
            })
            .collect()
    };
    let plan = space::Plan {
        zip: vec![space::Allocation {
            directory: cache.clone(),
            bytes: zip_bytes,
            present: present_bytes,
        }],
        isos: allocations(&cache, iso_bytes),
        cabinets: allocations(&cache, cabinet_bytes),
        additions: allocations(&target, output_bytes),
        backups: allocations(&target, backup_bytes),
        scratch: allocations(&cache, scratch_bytes),
        remove_zip_after_verification,
    };
    let budgets = space::check(&plan)?;
    let mut lines = vec!["Peak additional space per volume (bytes)".to_owned()];
    for volume in budgets {
        lines.push(format!(
            "{}  {:?}  required {}  available {}",
            volume.directory.display(),
            volume.stage,
            volume.required,
            volume.available
        ));
    }
    Ok((lines.join("\n"), false))
}

fn main() -> ExitCode {
    match run(Command::parse()) {
        Ok((text, attention)) => {
            println!("{text}");
            ExitCode::from(u8::from(attention))
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_install::{Entry, Finding, Kind};

    #[test]
    fn supports_repeated_extras_and_redacts_failed_reads() {
        let d = tempfile::tempdir().unwrap();
        let missing = d.path().join("private.json");
        let command = Command::try_parse_from([
            "eq-install-cli",
            "scan",
            "--target",
            ".",
            "--profile",
            "classic",
            "--extra",
            "first",
            "--extra",
            "second",
            "--json",
            "--manifest",
            missing.to_str().unwrap(),
        ])
        .unwrap();
        let Command::Scan {
            ref extra, json, ..
        } = command
        else {
            panic!("expected scan")
        };
        assert_eq!(extra, &["first", "second"]);
        assert!(json);
        assert_eq!(
            run(command).unwrap_err().to_string(),
            "cannot read manifest"
        );
    }

    #[test]
    fn preflight_is_read_only_and_refuses_impossible_requests() {
        let dir = tempfile::tempdir().unwrap();
        let check = |size| {
            run(Command::Space {
                cache: dir.path().into(),
                target: dir.path().into(),
                zip_bytes: 100,
                present_bytes: 10,
                iso_bytes: vec![100, 200],
                cabinet_bytes: vec![50],
                output_bytes: vec![size],
                backup_bytes: vec![100],
                scratch_bytes: vec![22],
                remove_zip_after_verification: true,
            })
        };
        let (report, attention) = check(500).unwrap();
        assert!(!attention);
        assert_eq!(report.lines().count(), 2);
        assert!(check(u64::MAX).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn mutable_settings_do_not_count_as_missing_or_unreported() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("eqhost.txt"), b"personal route")?;
        let selection = Selection {
            server_component: None,
            revision: "test".into(),
            generation: "titanium".into(),
            excluded: vec![],
            files: ["eqhost.txt", "eqclient.ini"]
                .into_iter()
                .map(|name| Entry {
                    path: name.into(),
                    component: "titanium".into(),
                    size: 1,
                    sha256: "a".repeat(64),
                    kind: Kind::Required,
                })
                .collect(),
        };
        let report = scan::inspect(
            dir.path(),
            &selection,
            &Control {
                cancel: &AtomicBool::new(false),
                progress: &|_, _| {},
            },
        )?;
        let (machine, issue) = render(&selection, &report, true);
        assert!(!issue && !machine.contains("eqhost") && !machine.contains("eqclient"));
        let data: serde_json::Value = serde_json::from_str(&machine)?;
        assert_eq!(data["coverage"]["excluded"], 1);
        assert_eq!(data["coverage"]["unreported"], 0);
        assert!(!render(&selection, &report, false).1);
        Ok(())
    }

    #[test]
    fn both_formats_cover_damage_without_exposing_private_paths() {
        let selection = Selection {
            server_component: None,
            revision: "r2".into(),
            generation: "fixture".into(),
            excluded: vec![],
            files: vec![Entry {
                path: "zone".into(),
                size: 3,
                sha256: "a".repeat(64),
                component: "classic".into(),
                kind: Kind::Required,
            }],
        };
        let mut report = Report {
            revision: selection.revision.clone(),
            findings: vec![
                Finding {
                    path: "zone".into(),
                    actual: Some(eq_install::Fingerprint {
                        size: 3,
                        sha256: "b".repeat(64),
                    }),
                    state: State::HashMismatch,
                },
                Finding {
                    path: "logs/private.log".into(),
                    actual: None,
                    state: State::Unexpected,
                },
                Finding {
                    path: "private.ini".into(),
                    actual: None,
                    state: State::Excluded,
                },
            ],
        };
        let (human, issue) = render(&selection, &report, false);
        assert!(issue && human.contains("HashMismatch") && !human.contains("private"));
        let (machine, issue) = render(&selection, &report, true);
        assert!(issue && !machine.contains("private"));
        let data: serde_json::Value = serde_json::from_str(&machine).unwrap();
        assert_eq!(data["schema"], 1);
        assert_eq!(data["revision"], "r2");
        assert_eq!(data["files"][0]["state"], "hash_mismatch");
        assert_eq!(data["files"][0]["component"], "classic");
        assert_eq!(
            data["files"][0]["actual"],
            json!({"size": 3, "sha256": "b".repeat(64)})
        );
        assert_eq!(
            data["files"][0]["expected"],
            json!({"size": 3, "sha256": "a".repeat(64)})
        );
        assert!(!human.contains(&"b".repeat(64)));
        assert_eq!(data["coverage"]["unexpected"], 1);
        assert_eq!(data["coverage"]["excluded"], 1);
        report.findings[0].state = State::Verified;
        report.findings[0].actual = None;
        let (verified, issue) = render(&selection, &report, true);
        assert!(!issue);
        let verified: serde_json::Value = serde_json::from_str(&verified).unwrap();
        assert!(verified["files"][0].get("actual").is_none());
        assert!(verified["files"][0].get("expected").is_none());
        report.findings[2].state = State::Unreadable;
        let (machine, issue) = render(&selection, &report, true);
        assert!(issue && !machine.contains("private"));
    }
}
