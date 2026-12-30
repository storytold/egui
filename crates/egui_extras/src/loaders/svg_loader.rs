use alloc::sync::Arc;
use core::mem::size_of;

use ahash::HashMap;

use egui::{
    ColorImage, ViewportId, ViewportIdSet,
    cache::ViewportUses,
    load::{BytesPoll, ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint},
    mutex::Mutex,
};

struct Entry {
    uses: ViewportUses,
    result: Result<Arc<ColorImage>, String>,
}

struct State {
    cache: HashMap<String, HashMap<SizeHint, Entry>>,
    options: resvg::usvg::Options<'static>,
}

/// Caches one entry per size of an SVG.
///
/// At the end of a pass, evicts sizes that no viewport uses.
/// If a URI has only one size cached, that size stays even if unused.
pub struct SvgLoader {
    state: Mutex<State>,
}

impl SvgLoader {
    /// The ID of this loader.
    pub const ID: &'static str = egui::generate_loader_id!(SvgLoader);

    /// Update image uses with `end_pass` and evict sizes that no viewport uses.
    /// Keep a single cached size for a URI even if unused.
    fn evict(&self, mut end_pass: impl FnMut(&mut ViewportUses)) {
        self.state.lock().cache.retain(|_key, bucket| {
            // If there are multiple images of the same URI (e.g. SVGs of different scales),
            // this could be because someone has an SVG in a resizable container,
            // and so we get a lot of different sizes of it.
            // This could waste RAM, so we remove the ones that no viewport uses.
            let is_only_size = bucket.len() < 2;
            bucket.retain(|_, entry| {
                end_pass(&mut entry.uses);
                is_only_size || !entry.uses.is_empty()
            });
            !bucket.is_empty()
        });
    }
}

fn is_supported(uri: &str) -> bool {
    egui::load::has_extension(uri, "svg")
}

impl Default for SvgLoader {
    fn default() -> Self {
        // opt is mutated when `svg_text` feature flag is enabled
        #[allow(clippy::allow_attributes, unused_mut)]
        let mut options = resvg::usvg::Options::default();

        #[cfg(feature = "svg_text")]
        options.fontdb_mut().load_system_fonts();

        Self {
            state: Mutex::new(State {
                cache: HashMap::default(),
                options,
            }),
        }
    }
}

impl ImageLoader for SvgLoader {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(&self, ctx: &egui::Context, uri: &str, size_hint: SizeHint) -> ImageLoadResult {
        if !is_supported(uri) {
            return Err(LoadError::NotSupported);
        }

        let viewport_id = ctx.viewport_id();

        let mut state = self.state.lock();
        let State { cache, options } = &mut *state;

        let bucket = cache.entry(uri.to_owned()).or_default();

        if let Some(entry) = bucket.get_mut(&size_hint) {
            entry.uses.mark(viewport_id);

            match entry.result.clone() {
                Ok(image) => Ok(ImagePoll::Ready { image }),
                Err(err) => Err(LoadError::Loading(err)),
            }
        } else {
            match ctx.try_load_bytes(uri) {
                Ok(BytesPoll::Ready { bytes, .. }) => {
                    log::trace!("Started loading {uri:?}");
                    let result = crate::image::load_svg_bytes_with_size(&bytes, size_hint, options)
                        .map(Arc::new);

                    log::trace!("Finished loading {uri:?}");
                    let mut uses = ViewportUses::default();
                    uses.mark(viewport_id);
                    bucket.insert(
                        size_hint,
                        Entry {
                            uses,
                            result: result.clone(),
                        },
                    );
                    match result {
                        Ok(image) => Ok(ImagePoll::Ready { image }),
                        Err(err) => Err(LoadError::Loading(err)),
                    }
                }
                Ok(BytesPoll::Pending { size }) => Ok(ImagePoll::Pending { size }),
                Err(err) => Err(err),
            }
        }
    }

    fn forget(&self, uri: &str) {
        self.state.lock().cache.retain(|key, _| key != uri);
    }

    fn forget_all(&self) {
        self.state.lock().cache.clear();
    }

    fn byte_size(&self) -> usize {
        self.state
            .lock()
            .cache
            .values()
            .flat_map(|bucket| bucket.values())
            .map(|entry| match &entry.result {
                Ok(image) => image.pixels.len() * size_of::<egui::Color32>(),
                Err(err) => err.len(),
            })
            .sum()
    }

    fn end_pass(&self, _pass_index: u64) {
        self.evict(ViewportUses::end_all_passes);
    }

    fn end_viewport_pass(
        &self,
        viewport_id: ViewportId,
        _pass_index: u64,
        live_viewports: &ViewportIdSet,
    ) {
        self.evict(|uses| uses.end_pass(viewport_id, live_viewports));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_support() {
        // inverse of same test in `image_loader.rs`
        assert!(!is_supported("https://test.png"));
        assert!(!is_supported("test.jpeg"));
        assert!(!is_supported("http://test.gif"));
        assert!(!is_supported("test.webp"));
        assert!(!is_supported("file://test"));
        assert!(is_supported("test.svg"));
    }
}
