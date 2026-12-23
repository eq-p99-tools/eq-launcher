//! Load thumbnails off the UI thread once per signed catalog.
mod decode;
use crate::torrents::Bundle;
use eframe::egui;
use eq_install::{Control, manifest, pack_download, transfers};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

type Thumbnail = (String, egui::ColorImage);

#[derive(Default)]
pub(super) struct Previews {
    version: Option<u64>,
    cancel: Arc<AtomicBool>,
    receiver: Option<mpsc::Receiver<Thumbnail>>,
    visible: Vec<String>,
}

fn key(id: &str) -> egui::Id {
    egui::Id::new(("cursor-preview", id))
}

pub(super) fn texture(ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
    ctx.data_mut(|d| d.get_temp(key(id)))
}

impl Drop for Previews {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Previews {
    pub(super) fn poll(&mut self, ctx: &egui::Context, bundle: Option<&Bundle>) {
        let release = match bundle {
            Some(Bundle::Signed(release)) => Some(release),
            _ => None,
        };
        let version = release.map(|r| r.version());
        if version != self.version {
            self.cancel.store(true, Ordering::Relaxed);
            self.receiver = None;
            for id in self.visible.drain(..) {
                ctx.data_mut(|d| d.remove::<egui::TextureHandle>(key(&id)));
            }
            self.version = version;
            if let Some(release) = release {
                let (tx, rx) = mpsc::channel();
                self.receiver = Some(rx);
                self.cancel = Arc::default();
                crate::startup::warm_descriptors(&self.cancel, Bundle::Signed(release.clone()));
                let cancel = self.cancel.clone();
                let release = release.clone();
                let ctx = ctx.clone();
                // Any failure leaves the normal text choice available.
                let _ = std::thread::Builder::new()
                    .name("cursor previews".into())
                    .spawn(move || -> anyhow::Result<()> {
                        let control = Control {
                            cancel: &cancel,
                            progress: &|_, _| {},
                        };
                        release.recheck(&control)?;
                        let settings = transfers::load(&eq_install::transfer_settings_path()?)?;
                        let mut sources = manifest::cursor_sources(release.manifest())?;
                        // One slow publisher shouldn't hide already cached previews.
                        sources
                            .sort_by_cached_key(|(entry, _)| !pack_download::cursor_cached(entry));
                        for (entry, url) in sources {
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            let Ok(bytes) =
                                pack_download::cache_cursor(&url, &entry, settings, &control)
                            else {
                                continue;
                            };
                            if let Some(image) = decode::decode(&bytes) {
                                if tx.send((entry.component, image)).is_err() {
                                    break;
                                }
                                ctx.request_repaint();
                            }
                        }
                        Ok(())
                    });
            }
        }
        if let Some(rx) = &self.receiver {
            for (id, image) in rx.try_iter() {
                let handle = ctx.load_texture(&id, image, egui::TextureOptions::NEAREST);
                ctx.data_mut(|d| d.insert_temp(key(&id), handle));
                self.visible.push(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_catalog_discards_pending_results_and_images() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let mut previews = Previews::default();
        previews.receiver.replace(rx);
        let image = egui::ColorImage::filled([1, 1], egui::Color32::BLUE);
        tx.send(("first".into(), image.clone())).unwrap();
        previews.poll(&ctx, None);
        assert!(texture(&ctx, "first").is_some());
        previews.version = Some(1);
        tx.send(("late".into(), image)).unwrap();
        previews.poll(&ctx, None);
        assert!(texture(&ctx, "first").is_none() && texture(&ctx, "late").is_none());
        assert!(previews.cancel.load(Ordering::Relaxed));
    }
}
