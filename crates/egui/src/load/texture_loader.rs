use emath::Vec2;

use super::{
    BytesLoader as _, Context, HashMap, ImagePoll, Mutex, SizeHint, SizedTexture, TextureHandle,
    TextureLoadResult, TextureLoader, TextureOptions, TexturePoll, ViewportId, ViewportIdSet,
};
use crate::cache::ViewportUses;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PrimaryKey {
    uri: String,
    texture_options: TextureOptions,
}

/// SVG:s might have several different sizes loaded
type Bucket = HashMap<Option<SizeHint>, Entry>;

struct Entry {
    uses: ViewportUses,

    /// Size of the original SVG, if any, or the texel size of the image if not an SVG.
    source_size: Vec2,

    handle: TextureHandle,
}

/// Caches textures by URI and texture options, with one entry per size for an SVG.
///
/// At the end of a pass, evicts sizes that no viewport uses.
/// A single cached size for a given URI and set of texture options stays even if unused.
#[derive(Default)]
pub struct DefaultTextureLoader {
    cache: Mutex<HashMap<PrimaryKey, Bucket>>,
}

impl DefaultTextureLoader {
    /// Update texture uses with `end_pass` and evict sizes that no viewport uses.
    /// Keep a single cached size for a URI and set of texture options even if unused.
    fn evict(&self, mut end_pass: impl FnMut(&mut ViewportUses)) {
        self.cache.lock().retain(|_key, bucket| {
            // If there are multiple textures of the same URI (e.g. SVGs of different scales),
            // this could be because someone has an SVG in a resizable container,
            // and so we get a lot of different sizes of it.
            // This could waste VRAM, so we remove the ones that no viewport uses.
            let is_only_size = bucket.len() < 2;
            bucket.retain(|_, texture| {
                end_pass(&mut texture.uses);
                is_only_size || !texture.uses.is_empty()
            });
            !bucket.is_empty()
        });
    }
}

impl TextureLoader for DefaultTextureLoader {
    fn id(&self) -> &'static str {
        crate::generate_loader_id!(DefaultTextureLoader)
    }

    fn load(
        &self,
        ctx: &Context,
        uri: &str,
        texture_options: TextureOptions,
        size_hint: SizeHint,
    ) -> TextureLoadResult {
        let svg_size_hint = if is_svg(uri) {
            // For SVGs it's important that we render at the desired size,
            // or we might get a blurry image when we scale it up.
            // So we make the size hint a part of the cache key.
            // This might lead to a lot of extra entries for the same SVG file,
            // which is potentially wasteful of RAM, but better that than blurry images.
            Some(size_hint)
        } else {
            // For other images we just use one cache value, no matter what the size we render at.
            None
        };

        let viewport_id = ctx.viewport_id();

        let mut cache = self.cache.lock();
        let bucket = cache
            .entry(PrimaryKey {
                uri: uri.to_owned(),
                texture_options,
            })
            .or_default();

        if let Some(texture) = bucket.get_mut(&svg_size_hint) {
            texture.uses.mark(viewport_id);
            let texture = SizedTexture::new(texture.handle.id(), texture.source_size);
            Ok(TexturePoll::Ready { texture })
        } else {
            match ctx.try_load_image(uri, size_hint)? {
                ImagePoll::Pending { size } => Ok(TexturePoll::Pending { size }),
                ImagePoll::Ready { image } => {
                    let source_size = image.source_size;
                    let handle = ctx.load_texture(uri, image, texture_options);
                    let texture = SizedTexture::new(handle.id(), source_size);
                    let mut uses = ViewportUses::default();
                    uses.mark(viewport_id);
                    bucket.insert(
                        svg_size_hint,
                        Entry {
                            uses,
                            source_size,
                            handle,
                        },
                    );
                    let reduce_texture_memory = ctx.options(|o| o.reduce_texture_memory);
                    if reduce_texture_memory {
                        let loaders = ctx.loaders();
                        loaders.include.forget(uri);
                        for loader in loaders.bytes.lock().iter().rev() {
                            loader.forget(uri);
                        }
                        for loader in loaders.image.lock().iter().rev() {
                            loader.forget(uri);
                        }
                    }
                    Ok(TexturePoll::Ready { texture })
                }
            }
        }
    }

    fn forget(&self, uri: &str) {
        log::trace!("forget {uri:?}");

        self.cache.lock().retain(|key, _value| key.uri != uri);
    }

    fn forget_all(&self) {
        log::trace!("forget all");

        self.cache.lock().clear();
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

    fn byte_size(&self) -> usize {
        self.cache
            .lock()
            .values()
            .map(|bucket| {
                bucket
                    .values()
                    .map(|texture| texture.handle.byte_size())
                    .sum::<usize>()
            })
            .sum()
    }
}

fn is_svg(uri: &str) -> bool {
    super::has_extension(uri, "svg")
}
