use crate::pack_change::Activation;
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
    PreviewChanges(crate::torrents::Bundle),
    ApplyChanges(Box<crate::https_packs::Preview>),
    PreviewGraphics(GraphicsChoice),
    ApplyGraphics(graphics::Plan),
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

impl Downloads {
    pub(super) fn from_lists(
        ma: bool,
        resources: Option<eq_install::resources::Availability>,
    ) -> Self {
        Self {
            ma,
            proxy_listed: resources.is_some_and(|r| r.proxy_listed),
            ninja_listed: resources.is_some_and(|r| r.ninja_listed),
            proxy: resources.is_some_and(|r| r.proxy),
            ninjalooter: resources.and_then(|r| r.ninjalooter),
            archive: resources.is_some_and(|r| r.archive),
        }
    }
}

pub(super) fn refresh_resources(
    control: &Control<'_>,
) -> Result<Option<eq_install::resources::Availability>> {
    eq_install::resources::refresh(control)?;
    eq_install::resources::availability()
}

#[derive(Debug)]
pub enum Outcome {
    Detected(Box<eq_install::manifest::detect::Detected>),
    Inventory(
        Box<Result<crate::torrents::Bundle>>,
        Option<Downloads>,
        Option<String>,
    ),
    Scanned(Report, usize),
    ChangesApplied(Report, usize),
    Installed(Report),
    Changes(Box<crate::https_packs::Preview>),
    Graphics(graphics::Plan),
    GraphicsApplied(Report, usize),
    Switched(Report, usize),
}

impl Outcome {
    fn report(&self) -> Option<&Report> {
        match self {
            Self::Scanned(r, _)
            | Self::ChangesApplied(r, _)
            | Self::Installed(r)
            | Self::GraphicsApplied(r, _)
            | Self::Switched(r, _) => Some(r),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct PreviewOptions {
    pub include_damaged: bool,
    pub verified: Option<Arc<repair::torrent::VerifiedFiles>>,
}

struct RunOptions<'a> {
    preview: PreviewOptions,
    approved: Option<&'a crate::torrents::Bundle>,
    activation: Activation,
}

impl Request {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Scan => "Checking installation",
            Self::PreviewChanges(_) => "Preparing changes and checking disk space",
            Self::ApplyChanges(_) => "Preparing downloads",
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
            preview,
            approved,
            activation,
        } = options;
        let switched = matches!(&self, Self::ApplyChanges(p) if p.titanium.is_some());
        let applying = matches!(&self, Self::ApplyChanges(_));
        let graphics_changed = matches!(&self, Self::ApplyGraphics(_));
        let added = match self {
            Self::PreviewGraphics(choice) => {
                let plan = match choice {
                    GraphicsChoice::Signed { profile, extras } => {
                        let Some(crate::torrents::Bundle::Signed(data)) = approved else {
                            anyhow::bail!("Reopen Files & packs before changing graphics.");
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
            Self::PreviewChanges(bundle) => {
                let staging = eq_install::config_dir()?.join("staging");
                let preview = crate::https_packs::combined_preview(
                    bundle,
                    &root,
                    &staging,
                    &selection,
                    &activation,
                    control,
                    &preview,
                )?;
                return Ok((Outcome::Changes(Box::new(preview)), None));
            }
            Self::ApplyChanges(preview) => preview.apply(&root, control, status)?,
            Self::Scan => 0,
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
        } else if applying {
            Outcome::ChangesApplied(report, added)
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
    /// Exact managed offer accepted alongside this file job. Dropped on failure or cancellation.
    pub after_repair: Option<crate::versions::Check>,
    pub scanning: bool,
    pub label: &'static str,
    pub download_bytes: Option<usize>,
    pub repairing: bool,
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

    pub fn pack_list() -> Self {
        Self::spawn("Checking for new packs", None, |control, _| {
            let inventory =
                eq_install::trust::data::refresh(control).map(crate::torrents::Bundle::signed);
            Ok((
                Outcome::Inventory(Box::new(inventory), None, None),
                Vec::new(),
                None,
            ))
        })
    }

    #[cfg(test)]
    pub fn pending_pack_check() -> (Self, mpsc::Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let job = Self::spawn("Checking for new packs", None, move |_, _| {
            let _ = rx.recv();
            anyhow::bail!("Cancelled")
        });
        (job, tx)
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
                    refresh_resources(&control)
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
                let resources = resources
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Resource list check stopped")));
                let (resources, resources_error) = match resources {
                    Ok(resources) => (resources, None),
                    Err(error) => (None, Some(format!("{error:#}"))),
                };
                let downloads = Downloads::from_lists(ma.join().unwrap_or(false), resources);
                Ok((
                    Outcome::Inventory(Box::new(inventory), Some(downloads), resources_error),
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
        preview: PreviewOptions,
        bundle: Option<crate::torrents::Bundle>,
        from_catalog: bool,
        activation: Activation,
    ) -> Self {
        let approved = bundle.as_ref().filter(|_| from_catalog);
        let scanning = matches!(request, Request::Scan);
        let repairing = matches!(request, Request::ApplyChanges(_));
        let label = if matches!(request, Request::Scan) && approved.is_some() {
            "Checking selected files"
        } else {
            request.label()
        };
        let download_bytes = match &request {
            Request::ApplyChanges(preview) => usize::try_from(preview.download_bytes()).ok(),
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
                    preview,
                    approved,
                    activation,
                },
                status,
            )?;
            let unfinished = repair::pending_with_control(&root, control)?;
            // Reading local rules, signed pack history and the torrent catalog
            // can involve several megabytes of data. Keep it off the UI thread.
            let review = expected.map(|selection| {
                let verified = outcome.report().and_then(|report| {
                    repair::torrent::VerifiedFiles::from_scan(&root, &selection, report)
                        .ok()
                        .map(Arc::new)
                });
                let mut review = crate::review::Review::load_with_sources(
                    crate::review::config_path(),
                    &root,
                    selection,
                    bundle.as_ref(),
                    control,
                );
                if let Some(report) = outcome.report() {
                    let labels = bundle
                        .as_ref()
                        .and_then(|b| eq_install::manifest::component_labels(b.manifest()).ok())
                        .unwrap_or_default();
                    review.group_files(report, &labels);
                }
                review.verified = verified;
                review
            });
            Ok((outcome, unfinished, review))
        });
        job.repairing = repairing;
        job.scanning = scanning;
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
            after_repair: None,
            download_bytes,
            repairing: false,
            scanning: false,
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
