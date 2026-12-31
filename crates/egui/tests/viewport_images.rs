//! Textures and cached values stay for as long as any viewport uses them, whichever viewport ended a pass last.

use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use egui::cache::{CacheTrait, ComputerMut, FrameCache};
use egui::load::{ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint, TexturePoll};
use egui::mutex::Mutex;
use egui::{
    ColorImage, Context, Id, RawInput, TextureId, TextureOptions, ViewportBuilder, ViewportId,
    pos2, vec2,
};

const URI: &str = "test://icon.svg";

/// Makes a square image of the width it is asked for.
struct SquareLoader;

impl ImageLoader for SquareLoader {
    fn id(&self) -> &'static str {
        "SquareLoader"
    }

    fn load(&self, _ctx: &Context, _uri: &str, size_hint: SizeHint) -> ImageLoadResult {
        let SizeHint::Width(width) = size_hint else {
            panic!("the test asks for a width");
        };
        let image = ColorImage::filled([width as usize; 2], egui::Color32::WHITE);
        Ok(ImagePoll::Ready {
            image: Arc::new(image),
        })
    }

    fn forget(&self, _uri: &str) {}

    fn forget_all(&self) {}

    fn byte_size(&self) -> usize {
        0
    }
}

fn input(viewport_id: ViewportId) -> RawInput {
    RawInput {
        viewport_id,
        screen_rect: Some(egui::Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(400.0, 300.0),
        )),
        viewports: core::iter::once((viewport_id, egui::ViewportInfo::default())).collect(),
        ..Default::default()
    }
}

/// A context that runs each immediate viewport as a window with its own passes.
fn context() -> Context {
    Context::set_immediate_viewport_renderer(|ctx, immediate| {
        let mut show = immediate.viewport_ui_cb;
        ctx.run_ui(input(immediate.ids.this), |ui| show(ui))
            .textures_delta
            .clear();
    });
    let ctx = Context::default();
    ctx.set_embed_viewports(false);
    ctx.add_image_loader(Arc::new(SquareLoader));
    ctx
}

/// Run one pass of the root viewport that shows `windows` in this order, and return what `draw` gave for each.
fn show<W: Copy, T>(
    ctx: &Context,
    windows: &[(ViewportId, W)],
    mut draw: impl FnMut(&Context, W) -> T,
) -> Vec<T> {
    let mut drawn = Vec::new();
    ctx.run_ui(input(ViewportId::ROOT), |ui| {
        for &(id, window) in windows {
            drawn.push(ui.ctx().show_viewport_immediate(
                id,
                ViewportBuilder::default(),
                |ui, _| draw(ui.ctx(), window),
            ));
        }
    })
    .textures_delta
    .clear();
    drawn
}

/// The texture of the icon at this width.
fn icon(ctx: &Context, width: u32) -> TextureId {
    match ctx.try_load_texture(URI, TextureOptions::LINEAR, SizeHint::Width(width)) {
        Ok(TexturePoll::Ready { texture }) => texture.id,
        Ok(TexturePoll::Pending { .. }) => panic!("the loader answers at once"),
        Err(err) => panic!("{err}"),
    }
}

fn num_textures(ctx: &Context) -> usize {
    ctx.tex_manager().read().num_allocated()
}

#[test]
fn an_svg_shown_at_two_sizes_in_two_windows_keeps_its_textures() {
    let ctx = context();
    let first = ViewportId::from_hash_of("first");
    let second = ViewportId::from_hash_of("second");

    // The windows open some passes apart, so their pass counts differ, and the later one is drawn first.
    for _ in 0..5 {
        show(&ctx, &[(first, 16)], icon);
    }
    let windows = [(second, 32), (first, 16)];
    let textures = show(&ctx, &windows, icon);
    for _ in 0..10 {
        assert_eq!(show(&ctx, &windows, icon), textures);
    }
}

#[test]
fn a_size_no_window_shows_is_freed() {
    let ctx = context();
    let first = ViewportId::from_hash_of("first");
    let second = ViewportId::from_hash_of("second");
    show(&ctx, &[(first, 16), (second, 32)], icon);
    let two_sizes = num_textures(&ctx);

    // A new size on each pass of one window.
    for width in 33..40 {
        show(&ctx, &[(first, 16), (second, width)], icon);
    }
    assert_eq!(num_textures(&ctx), two_sizes);

    // The second window closes: its size is freed in the pass that no longer shows it.
    show(&ctx, &[(first, 16)], icon);
    assert_eq!(num_textures(&ctx), two_sizes - 1);

    show(&ctx, &[], icon);
    assert_eq!(
        num_textures(&ctx),
        two_sizes - 1,
        "the only size stays cached"
    );
}

#[test]
#[expect(deprecated)]
fn the_deprecated_end_pass_drops_the_sizes_not_shown_since_the_last_call() {
    let ctx = context();
    let loaders = ctx.loaders();
    icon(&ctx, 16);
    icon(&ctx, 32);
    let two_sizes = num_textures(&ctx);
    loaders.end_pass(0);
    assert_eq!(num_textures(&ctx), two_sizes);
    icon(&ctx, 16);
    loaders.end_pass(1);
    assert_eq!(num_textures(&ctx), two_sizes - 1);
}

#[test]
fn a_cached_texture_is_kept_while_any_window_shows_it() {
    let ctx = context();
    let first = ViewportId::from_hash_of("first");
    let second = ViewportId::from_hash_of("second");
    let cached = |ctx: &Context, name: &str| {
        ctx.load_texture_cached(
            name,
            Id::unique(name),
            ColorImage::filled([4, 4], egui::Color32::WHITE),
            TextureOptions::LINEAR,
        )
        .id()
    };

    let windows = [(first, "a"), (second, "b")];
    let textures = show(&ctx, &windows, cached);
    let both = num_textures(&ctx);
    for _ in 0..3 {
        assert_eq!(show(&ctx, &windows, cached), textures);
    }

    // The second window closes: its texture is freed in the pass that no longer shows it.
    show(&ctx, &[(first, "a")], cached);
    assert_eq!(num_textures(&ctx), both - 1);
}

#[test]
fn a_shared_cached_texture_survives_while_one_window_sleeps() {
    let ctx = context();
    let first = ViewportId::from_hash_of("first");
    let second = ViewportId::from_hash_of("second");
    let textures = show(&ctx, &[(first, ()), (second, ())], |ctx, ()| {
        ctx.load_texture_cached(
            "shared",
            Id::unique("shared"),
            ColorImage::filled([4, 4], egui::Color32::WHITE),
            TextureOptions::LINEAR,
        )
        .id()
    });
    let texture = textures[0];
    assert_eq!(
        textures,
        [texture, texture],
        "both windows use the same texture"
    );

    let manager = ctx.tex_manager();
    // Run only the second window so the first stays open without a pass.
    for _ in 0..3 {
        ctx.run_ui(input(second), |_| ())
            .drop_without_applying_deltas();
        assert!(
            manager.read().meta(texture).is_some(),
            "the first window still uses the texture"
        );
    }
    ctx.run_ui(input(first), |_| ())
        .drop_without_applying_deltas();
    assert!(
        manager.read().meta(texture).is_none(),
        "both windows stopped using the texture"
    );
}

#[test]
fn a_texture_cached_between_passes_is_evicted_by_root_passes() {
    let ctx = Context::default();
    ctx.set_embed_viewports(false);
    let child = ViewportId::from_hash_of("child");
    let run_root = || {
        let output = ctx.run_ui(input(ViewportId::ROOT), |ui| {
            ui.ctx()
                .show_viewport_deferred(child, ViewportBuilder::default(), |_, _| ());
        });
        assert!(output.viewport_output.contains_key(&child));
        output
    };

    run_root().drop_without_applying_deltas();
    ctx.run_ui(input(child), |_| ())
        .drop_without_applying_deltas();

    let texture = ctx
        .load_texture_cached(
            "between passes",
            Id::unique("between passes"),
            ColorImage::filled([4, 4], egui::Color32::WHITE),
            TextureOptions::LINEAR,
        )
        .id();

    let manager = ctx.tex_manager();
    run_root().drop_without_applying_deltas();
    assert!(manager.read().meta(texture).is_some());
    let output = run_root();
    assert!(output.textures_delta.free.contains(&texture));
    output.drop_without_applying_deltas();
    assert!(manager.read().meta(texture).is_none());
}

#[test]
fn default_pass_hooks_notify_loaders_and_caches_for_each_viewport() {
    struct PassLoader(Arc<Mutex<Vec<u64>>>);

    impl ImageLoader for PassLoader {
        fn id(&self) -> &'static str {
            "PassLoader"
        }

        fn load(&self, _ctx: &Context, _uri: &str, _size_hint: SizeHint) -> ImageLoadResult {
            Err(LoadError::NotSupported)
        }

        fn forget(&self, _uri: &str) {}

        fn forget_all(&self) {}

        fn end_pass(&self, pass_index: u64) {
            self.0.lock().push(pass_index);
        }

        fn byte_size(&self) -> usize {
            0
        }
    }

    #[derive(Default)]
    struct PassCache(Arc<AtomicUsize>);

    impl CacheTrait for PassCache {
        fn update(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn len(&self) -> usize {
            1
        }
    }

    let ctx = Context::default();
    ctx.set_embed_viewports(false);
    let loader_passes = Arc::new(Mutex::new(Vec::new()));
    ctx.add_image_loader(Arc::new(PassLoader(Arc::clone(&loader_passes))));
    let cache_updates = ctx.memory_mut(|mem| Arc::clone(&mem.caches.cache::<PassCache>().0));
    let root = ViewportId::ROOT;
    let child = ViewportId::from_hash_of("child");
    let expected_passes = [0, 1, 0, 1];

    for (index, id) in [root, root, child, child].into_iter().enumerate() {
        ctx.run_ui(input(id), |ui| {
            if id == root {
                ui.ctx()
                    .show_viewport_deferred(child, ViewportBuilder::default(), |_, _| ());
            }
        })
        .drop_without_applying_deltas();
        assert_eq!(
            loader_passes.lock().as_slice(),
            &expected_passes[..=index],
            "the loader gets the viewport's pass index once per pass"
        );
        assert_eq!(
            cache_updates.load(Ordering::Relaxed),
            index + 1,
            "the cache is updated once per pass"
        );
    }
}

#[test]
fn a_cached_result_is_computed_once_for_all_windows() {
    #[derive(Default)]
    struct Counter {
        computed: usize,
    }

    impl ComputerMut<&str, usize> for Counter {
        fn compute(&mut self, _key: &str) -> usize {
            self.computed += 1;
            self.computed
        }
    }

    let ctx = context();
    let first = ViewportId::from_hash_of("first");
    let second = ViewportId::from_hash_of("second");
    let windows = [(first, Some("a")), (second, Some("b"))];
    let get = |ctx: &Context, key: Option<&str>| {
        key.map(|key| {
            ctx.memory_mut(|mem| *mem.caches.cache::<FrameCache<usize, Counter>>().get(key))
        })
    };
    for _ in 0..3 {
        assert_eq!(show(&ctx, &windows, get), [Some(1), Some(2)]);
    }

    assert_eq!(
        show(&ctx, &[(first, Some("a")), (second, None)], get),
        [Some(1), None]
    );
    assert_eq!(show(&ctx, &windows, get), [Some(1), Some(3)]);
}
