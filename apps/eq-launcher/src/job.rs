use crate::pack_change::{Activation, Plan};
use anyhow::Result;
use eq_install::{
    Control, Report, Selection,
    manifest::TextureChange,
    repair::{self, graphics},
    scan,
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Preparing,
    Downloading(String),
    Verifying,
    Installing(String),
    Checking,
}

pub enum Request {
    Scan,
    PreviewTorrent(crate::torrents::Bundle),
    ApplyTorrent(Box<crate::torrents::Preview>),
    PreviewPacks(crate::torrents::Bundle),
    ApplyPacks(Box<crate::https_packs::Preview>),
    PreviewGraphics(GraphicsChoice),
    ApplyGraphics(graphics::Plan),
    PreviewSwitch,
    ApplySwitch(Box<Plan>),
}

pub enum GraphicsChoice {
    Signed {
        profile: String,
        extras: Vec<String>,
    },
    Local(Vec<TextureChange>),
}

/// Which downloads the independently signed lists currently offer on this host.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Downloads {
    pub ma: bool,
    pub proxy_listed: bool,
    pub ninja_listed: bool,
    pub proxy: bool,
    pub ninjalooter: Option<u64>,
    pub archive: bool,
}

#[derive(Debug)]
pub enum Outcome {
    Detected(Box<eq_install::manifest::detect::Detected>),
    Inventory(Box<Result<crate::torrents::Bundle>>, Downloads),
    Torrent(Box<crate::torrents::Preview>),
    Scanned(Report, usize),
    PacksInstalled(Report, usize),
    Installed(Report),
    Packs(Box<crate::https_packs::Preview>),
    Graphics(graphics::Plan),
    GraphicsApplied(Report, usize),
    Switch(Box<Plan>),
    Switched(Report, usize),
}

struct RunOptions<'a> {
    include_damaged: bool,
    approved: Option<&'a crate::torrents::Bundle>,
    activation: Activation,
}

impl Request {
    pub fn label(&self) -> &'static str {
        match self {
            Self::PreviewTorrent(_) => "Checking files and free space",
            Self::ApplyTorrent(_) => "Looking for someone sharing these files",
            Self::Scan => "Checking installation",
            Self::PreviewSwitch => "Checking Titanium packs and saved originals",
            Self::ApplySwitch(_) => "Applying Titanium packs",
            Self::PreviewPacks(_) => "Checking installed packs and free space",
            Self::ApplyPacks(_) => "Preparing pack downloads",
            Self::PreviewGraphics(..) => "Checking textures, saved originals and packs",
            Self::ApplyGraphics(_) => "Switching graphics and checking installation",
        }
    }

    fn run(
        self,
        root: PathBuf,
        selection: Selection,
        control: &Control<'_>,
        options: RunOptions<'_>,
        status: &dyn Fn(Phase),
    ) -> Result<(Outcome, Option<Selection>)> {
        let RunOptions {
            include_damaged,
            approved,
            activation,
        } = options;
        let preview_switch = || -> Result<_> {
            Ok((
                Outcome::Switch(activation.preview(&root, approved, &[], control)?),
                None,
            ))
        };
        let switched = matches!(&self, Self::ApplySwitch(_))
            || matches!(&self, Self::ApplyPacks(p) if p.titanium.is_some());
        let packs = matches!(&self, Self::ApplyPacks(_));
        let graphics_changed = matches!(&self, Self::ApplyGraphics(_));
        let added = match self {
            Self::PreviewTorrent(bundle) => {
                let staging = eq_install::config_dir()?.join("staging");
                let preview =
                    bundle.preview(&root, &staging, &selection, control, include_damaged)?;
                return Ok((Outcome::Torrent(Box::new(preview)), None));
            }
            Self::ApplyTorrent(preview) => preview.apply_with_status(control, status)?,
            Self::PreviewGraphics(choice) => {
                let plan = match choice {
                    GraphicsChoice::Signed { profile, extras } => {
                        let Some(crate::torrents::Bundle::Signed(data)) = approved else {
                            anyhow::bail!("Refresh the download list before changing graphics.");
                        };
                        anyhow::ensure!(
                            eq_install::manifest::resolve(data.manifest(), &profile, &extras)?
                                == selection,
                            "The graphics selection changed. Review it again."
                        );
                        graphics::preview_signed(&root, None, data, &profile, &extras, control)?
                    }
                    GraphicsChoice::Local(files) => {
                        graphics::preview(&root, None, &files, control)?
                    }
                };
                return Ok((Outcome::Graphics(plan), None));
            }
            Self::ApplyGraphics(plan) => graphics::apply(&plan, control)?,
            Self::PreviewPacks(bundle) => {
                let staging = eq_install::config_dir()?.join("staging");
                let preview = crate::https_packs::preview(
                    bundle,
                    &root,
                    &staging,
                    &selection,
                    &activation,
                    control,
                )?;
                // Unrelated custom files do not prevent installing cached packs.
                // The switch preview validates its own sources and destinations.
                if activation.pending() && preview.plan.additions().is_empty() {
                    return preview_switch();
                }
                return Ok((Outcome::Packs(Box::new(preview)), None));
            }
            Self::ApplyPacks(preview) => preview.apply(&root, control, status)?,
            Self::Scan => 0,
            Self::ApplySwitch(plan) => plan.apply(&root, control, status)?,
            Self::PreviewSwitch => return preview_switch(),
        };
        status(Phase::Checking);
        let (report, expected) = scan::inspect_for_review_with_packs(
            &root,
            selection,
            approved.map(crate::torrents::Bundle::manifest),
            control,
        )?;
        let outcome = if switched {
            Outcome::Switched(report, added)
        } else if packs {
            Outcome::PacksInstalled(report, added)
        } else if graphics_changed {
            Outcome::GraphicsApplied(report, added)
        } else {
            Outcome::Scanned(report, added)
        };
        Ok((outcome, Some(expected)))
    }
}

type Completion = (Outcome, Vec<String>, Option<crate::review::Review>);

pub struct Job {
    pub scanning: bool,
    pub label: &'static str,
    pub download_bytes: Option<usize>,
    pub repairing: bool,
    pub installing_packs: bool,
    phase: Arc<std::sync::Mutex<Phase>>,
    cancel: Arc<AtomicBool>,
    progress: Arc<std::sync::Mutex<(usize, usize)>>,
    pub result: mpsc::Receiver<Result<Completion>>,
}

impl Job {
    pub fn phase(&self) -> Phase {
        self.phase.lock().unwrap().clone()
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn detect(
        bundle: crate::torrents::Bundle,
        root: PathBuf,
        profile: String,
        ma: bool,
    ) -> Self {
        let mut job = Self::spawn("Looking for installed packs", None, move |control, _| {
            bundle.recheck(control)?;
            let found = eq_install::manifest::detect::packs(
                &root,
                bundle.manifest(),
                &profile,
                ma,
                control,
            )?;
            Ok((Outcome::Detected(Box::new(found)), Vec::new(), None))
        });
        job.scanning = true;
        job
    }

    pub fn inventory() -> Self {
        Self::spawn("Checking signed file lists", None, |control, _| {
            // A failed list cannot enable its downloads or disable unrelated
            // sources. Each worker verifies its own cache when offline.
            let cancel = control.cancel;
            thread::scope(|scope| {
                let resources = scope.spawn(|| {
                    let control = Control {
                        cancel,
                        progress: &|_, _| {},
                    };
                    eq_install::resources::refresh(&control)
                        .and_then(|()| eq_install::resources::availability())
                        .ok()
                        .flatten()
                });
                let ma = scope.spawn(|| {
                    let control = Control {
                        cancel,
                        progress: &|_, _| {},
                    };
                    eq_install::ma_update::refresh_availability(&control).unwrap_or(false)
                });
                let inventory =
                    eq_install::trust::data::refresh(control).map(crate::torrents::Bundle::signed);
                let resources = resources.join().ok().flatten();
                let downloads = Downloads {
                    ma: ma.join().unwrap_or(false),
                    proxy_listed: resources.is_some_and(|r| r.proxy_listed),
                    ninja_listed: resources.is_some_and(|r| r.ninja_listed),
                    proxy: resources.is_some_and(|r| r.proxy),
                    ninjalooter: resources.and_then(|r| r.ninjalooter),
                    archive: resources.is_some_and(|r| r.archive),
                };
                Ok((
                    Outcome::Inventory(Box::new(inventory), downloads),
                    Vec::new(),
                    None,
                ))
            })
        })
    }

    pub fn start(
        request: Request,
        root: PathBuf,
        selection: Selection,
        include_damaged: bool,
        bundle: Option<crate::torrents::Bundle>,
        from_catalog: bool,
        activation: Activation,
    ) -> Self {
        let approved = bundle.as_ref().filter(|_| from_catalog);
        let scanning = matches!(request, Request::Scan);
        let repairing = matches!(request, Request::ApplyTorrent(_));
        let installing_packs = matches!(request, Request::ApplyPacks(_) | Request::ApplySwitch(_));
        let label = if matches!(request, Request::Scan) && approved.is_some() {
            "Checking selected files"
        } else {
            request.label()
        };
        let download_bytes = match &request {
            Request::ApplyPacks(preview) => usize::try_from(preview.download_bytes()).ok(),
            Request::ApplyTorrent(preview) => usize::try_from(preview.plan.bytes()).ok(),
            _ => None,
        };
        let mut job = Self::spawn(label, download_bytes, move |control, status| {
            let approved = bundle.as_ref().filter(|_| from_catalog);
            if let Some(bundle) = approved {
                bundle.recheck(control)?;
            }
            let (outcome, expected) = request.run(
                root.clone(),
                selection,
                control,
                RunOptions {
                    include_damaged,
                    approved,
                    activation,
                },
                status,
            )?;
            let unfinished = repair::pending_with_control(&root, control)?;
            // Reading local rules, signed pack history and the torrent catalog
            // can involve several megabytes of data. Keep it off the UI thread.
            let review = expected.map(|selection| {
                let mut review =
                    crate::review::Review::load(crate::review::config_path(), &root, selection);
                review.limit_repairs(bundle.as_ref(), control);
                review
            });
            Ok((outcome, unfinished, review))
        });
        job.repairing = repairing;
        job.scanning = scanning;
        job.installing_packs = installing_packs;
        job
    }

    fn spawn(
        label: &'static str,
        download_bytes: Option<usize>,
        task: impl FnOnce(&Control<'_>, &dyn Fn(Phase)) -> Result<Completion> + Send + 'static,
    ) -> Self {
        let (tx, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(std::sync::Mutex::new((0, 0)));
        let phase = Arc::new(std::sync::Mutex::new(Phase::default()));
        let current = phase.clone();
        let state = progress.clone();
        let flag = cancel.clone();
        thread::spawn(move || {
            let control = Control {
                cancel: &flag,
                progress: &|n, total| {
                    *state.lock().unwrap() = (n, total);
                },
            };
            let _ = tx.send(task(&control, &|next| *current.lock().unwrap() = next));
        });
        Self {
            label,
            download_bytes,
            repairing: false,
            scanning: false,
            installing_packs: false,
            phase,
            cancel,
            progress,
            result,
        }
    }

    pub fn progress(&self) -> (usize, usize) {
        *self.progress.lock().unwrap()
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}
