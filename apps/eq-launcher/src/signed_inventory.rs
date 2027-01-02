//! A signed inventory is refreshed before planning. An approved plan stays
//! bound to its original release and never silently follows a new one.
use super::{DEMO_NAME, GOLD, Job, Launcher, Outcome, Request, Result, TryRecvError, Ui, torrents};
use torrents::Bundle;

pub enum Pending {
    Files,
    Full {
        request: Option<Box<Request>>,
        retry: bool,
    },
}

impl Launcher {
    pub(super) fn open_files(&mut self) {
        self.files = true;
        self.scan_open = false;
        if self.scan_refresh.is_some() {
            return;
        }
        // Navigation checks only the signed pack index. Leave the current
        // selections and last scan in place unless the list actually changes.
        if self.inventory_error.is_some() {
            self.refresh_inventory(None);
        } else if matches!(self.bundle, Some(Bundle::Signed(_))) {
            self.refresh = Some(Pending::Files);
            self.job = Some(Job::pack_list());
        }
    }

    pub(super) fn checking_packs(&self) -> bool {
        matches!(self.refresh, Some(Pending::Files))
    }

    pub(super) fn needs_refresh(&self, request: &Request) -> bool {
        matches!(self.bundle, Some(Bundle::Signed(_)))
            && (matches!(request, Request::PreviewChanges(_))
                || self.catalog.name == torrents::NAME
                    && matches!(request, Request::Scan | Request::PreviewGraphics(..)))
    }

    pub(super) fn refresh_inventory(&mut self, request: Option<Request>) {
        self.loading = Default::default();
        self.session.checking_ma = false;
        self.scan_refresh = None;
        self.output = None;
        self.review = None;
        self.confirming = false;
        let inventory_retry = self.inventory_error.take().is_some();
        let resources_retry = self.resources_error.take().is_some();
        let retry = inventory_retry || resources_retry;
        self.refresh = Some(Pending::Full {
            request: request.map(Box::new),
            retry,
        });
        self.job = Some(Job::inventory());
    }

    fn inventory_result(
        job: &Job,
    ) -> Option<(
        Result<Bundle>,
        Option<crate::job::Downloads>,
        Option<String>,
    )> {
        Some(match job.result.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Ok(Ok((Outcome::Inventory(bundle, downloads, resources), _, _))) => {
                (*bundle, downloads, resources)
            }
            Ok(Err(e)) => (Err(e), Default::default(), None),
            _ => (
                Err(anyhow::anyhow!("File list check stopped")),
                Default::default(),
                None,
            ),
        })
    }

    pub(super) fn poll_scan_refresh(&mut self) {
        let Some(job) = &self.scan_refresh else {
            return;
        };
        if self
            .versions
            .as_ref()
            .is_some_and(crate::versions::Check::updating)
        {
            return;
        }
        let Some((result, downloads, resources_error)) = Self::inventory_result(job) else {
            return;
        };
        self.scan_refresh = None;
        if self.closing {
            return;
        }
        self.finish_scan_refresh(result, downloads, resources_error);
    }

    fn finish_scan_refresh(
        &mut self,
        result: Result<Bundle>,
        downloads: Option<crate::job::Downloads>,
        resources_error: Option<String>,
    ) {
        if let Some(downloads) = downloads {
            // A full scan refresh supersedes any slower startup responses.
            self.loading = Default::default();
            self.session.checking_ma = false;
            if downloads.ma != self.session.downloads.ma
                && self.versions.is_some()
                && let Some(root) = self.target.clone()
            {
                self.versions = Some(crate::versions::Check::start(
                    root.clone(),
                    self.session.manual_client(&root),
                    downloads,
                ));
            }
            self.session.set_downloads(downloads);
            self.resources_error = resources_error;
        }
        // An existing scan may finish first. Never allow a late result for
        // superseded data to replace the prompt to review the new selection.
        let stale = !result.as_ref().is_ok_and(|bundle| {
            self.catalog.name != torrents::NAME || self.catalog.bytes == bundle.manifest()
        });
        if stale {
            if self.job.is_some() && self.install.is_none() {
                self.files = true;
            }
            self.job = None;
            self.scan_open = false;
            self.versions = None;
        }
        self.finish_inventory(Pending::Files, result, None, None);
    }

    pub(super) fn poll_inventory(&mut self) {
        let Some((result, downloads, resources_error)) =
            Self::inventory_result(self.job.as_ref().unwrap())
        else {
            return;
        };
        self.job = None;
        let pending = self.refresh.take().unwrap();
        if self.closing {
            return;
        }
        self.finish_inventory(pending, result, downloads, resources_error);
    }

    pub(super) fn finish_inventory(
        &mut self,
        pending: Pending,
        result: Result<Bundle>,
        downloads: Option<crate::job::Downloads>,
        resources_error: Option<String>,
    ) {
        let resources_checked = matches!(pending, Pending::Full { .. });
        let request = match pending {
            Pending::Files => None,
            Pending::Full { request, retry } => {
                self.session.set_downloads(downloads.unwrap_or_default());
                if request.is_none() {
                    self.session.start_auto_update();
                }
                if retry && let Some(sharing) = &mut self.sharing {
                    sharing.refresh();
                }
                request.map(|request| *request)
            }
        };
        if resources_checked {
            self.resources_error = resources_error;
        }
        if let Err(e) = result.and_then(|bundle| self.use_inventory(bundle, request)) {
            self.review_return = None;
            self.output = None;
            self.review = None;
            if let Some(sharing) = &mut self.sharing {
                sharing.stop();
            }
            // A verified offline fallback is a successful refresh. On a hard
            // failure a previously loaded DLL pin must no longer be offered.
            self.session.client_section = Default::default();
            self.session.tool_section = Default::default();
            self.update_p99(None);
            self.bundle = None;
            if matches!(self.catalog.name.as_str(), torrents::NAME | DEMO_NAME) {
                self.catalog = super::Catalog::unavailable();
            }
            self.inventory_error = Some(format!("{e:#}"));
        }
    }

    fn update_p99(&mut self, release: Option<eq_install::manifest::P99Release>) {
        if let Some(wizard) = &mut self.install {
            wizard.set_availability(self.session.downloads.archive, release.clone());
        }
        self.p99_release = release;
    }

    fn use_inventory(&mut self, bundle: Bundle, request: Option<Request>) -> Result<()> {
        // The worker has already authenticated the release and reverified
        // the cached files. Keep the latest offline/online status either way.
        if request.is_none()
            && let (Some(Bundle::Signed(old)), Bundle::Signed(new)) = (&self.bundle, &bundle)
            && old.version() == new.version()
            && old.manifest() == new.manifest()
        {
            self.bundle = Some(bundle);
            return Ok(());
        }
        let next = bundle.inventory()?;
        let release = bundle.p99_release()?;
        self.accept_inventory(bundle, next, release, request)
    }

    pub(super) fn accept_inventory(
        &mut self,
        bundle: Bundle,
        mut next: crate::Catalog,
        release: Option<eq_install::manifest::P99Release>,
        request: Option<Request>,
    ) -> Result<()> {
        self.session.client_section = next.layout.clients();
        self.session.tool_section = next.layout.tools();
        let packs = self.catalog.name == torrents::NAME;
        let changed = packs && next.bytes != self.catalog.bytes;
        let first = self.bundle.is_none();
        let revised = match (&self.bundle, &bundle) {
            (Some(Bundle::Signed(old)), Bundle::Signed(new)) => old.version() != new.version(),
            _ => true,
        };
        if changed
            || first
                && (self.catalog.name == DEMO_NAME || self.catalog.profiles.is_empty())
                && self.error.is_none()
        {
            if changed && next.profiles.contains(&self.catalog.profile) {
                next.switch_profile(self.catalog.profile.clone())?;
                next.extras.clear();
                for i in 0..next.options.len() {
                    if self.catalog.extras.contains(&next.options[i].id) {
                        next.set_extra(i, true);
                    }
                }
                next.conflict = next.selection().err().map(|e| e.to_string());
            }
            self.catalog.remember_clicks();
            next.remembered = std::mem::take(&mut self.catalog.remembered);
            let offered: std::collections::BTreeSet<_> =
                next.options.iter().map(|c| &c.id).collect();
            for clicks in next.remembered.values_mut() {
                clicks.retain(|id, _| offered.contains(id));
            }
            self.catalog = next;
            self.include_damaged = false;
        }
        self.update_p99(release);
        self.bundle = Some(bundle.clone());
        if first {
            self.bind_sharing(self.pending_sharing_setup);
        } else if revised && let Some(sharing) = &mut self.sharing {
            sharing.set_bundle(bundle.clone());
        }
        if changed {
            self.review_return = None;
            self.output = None;
            self.review = None;
            // An idle startup refresh must not navigate away from Home or Play.
            if self.files || request.is_some() {
                self.files = true;
                self.error = Some(
                    "Zones and packs changed. Review the new selection before continuing.".into(),
                );
            }
        } else if let Some(request) = request {
            self.start_checked(match request {
                Request::PreviewChanges(_) => Request::PreviewChanges(bundle),
                other => other,
            });
        }
        Ok(())
    }

    pub(super) fn inventory_status(&self, ui: &mut Ui) {
        if self.inventory_error.is_none()
            && self.scan_refresh.is_none()
            && let Some(bundle) = &self.bundle
            && let Some(detail) = bundle.warning()
        {
            let label = bundle.revision_label().unwrap_or_default();
            crate::view::field(ui, "File list", |ui| {
                ui.colored_label(GOLD, "Using the last verified copy")
                    .on_hover_text(format!("{label}\n{detail}"));
            });
        }
    }
}

#[cfg(test)]
mod compatibility;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_inventory_shows_one_verification_warning_and_retry() -> Result<()> {
        use eframe::egui;

        let mut app = Launcher::new()?;
        let ctx = egui::Context::default();
        crate::theme(&ctx);
        let labels = |app: &mut Launcher, diagnostic: &str| {
            app.inventory_error = Some(diagnostic.into());
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    crate::DEFAULT_SIZE,
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            out.textures_delta.clear();
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for diagnostic in ["Request failed. No cached file list.", "Invalid signature"] {
            let visible = labels(&mut app, diagnostic);
            assert_eq!(
                visible
                    .iter()
                    .filter(|s| s.starts_with("Couldn’t verify"))
                    .count(),
                1
            );
            assert!(visible.iter().any(|s| s == "Retry file list"));
            assert!(!visible.iter().any(|s| s.contains(diagnostic)));
            assert_eq!(app.inventory_error.as_deref(), Some(diagnostic));
        }
        Ok(())
    }

    #[test]
    fn background_pack_change_supersedes_an_in_flight_scan() -> Result<()> {
        let mut app = Launcher::new()?;
        app.use_inventory(Bundle::test_only(), None)?;
        app.catalog.bytes.push(b' ');
        let (job, _hold) = Job::pending_pack_check();
        app.job = Some(job);
        app.include_damaged = true;
        app.finish_scan_refresh(Ok(Bundle::test_only()), None, None);
        assert!(app.job.is_none() && !app.include_damaged && !app.scan_open);
        assert!(app.files && app.error.as_deref().unwrap().contains("Review"));
        Ok(())
    }

    #[test]
    fn changed_release_requires_fresh_review_and_resets_replacement_consent() -> Result<()> {
        let mut app = Launcher::new()?;
        app.use_inventory(Bundle::test_only(), None)?;
        app.catalog.bytes.push(b' ');
        app.include_damaged = true;
        app.use_inventory(Bundle::test_only(), Some(Request::Scan))?;
        assert!(app.files && app.job.is_none() && app.output.is_none());
        assert!(!app.include_damaged);
        assert!(app.error.as_deref().unwrap().contains("Review"));
        Ok(())
    }

    #[test]
    fn identical_refresh_preserves_choices_and_local_installation_ownership() -> Result<()> {
        let mut app = Launcher::new()?;
        app.use_inventory(Bundle::test_only(), None)?;
        app.catalog.set_extra(0, true);
        let choices = app.catalog.extras.clone();
        app.use_inventory(Bundle::test_only(), None)?;
        assert_eq!(app.catalog.extras, choices);
        app.catalog.name = eq_install::titanium::INVENTORY.into();
        app.catalog.bytes.push(b' ');
        app.use_inventory(Bundle::test_only(), None)?;
        assert_eq!(app.catalog.name, eq_install::titanium::INVENTORY);
        assert_eq!(app.catalog.bytes.last(), Some(&b' '));
        Ok(())
    }
}
