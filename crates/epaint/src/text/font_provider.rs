use alloc::sync::Arc;

use crate::text::{
    FontFamily, FontInsert, FontPriority, InsertFontFamily,
    face_store::{FaceStore, FontFaceKey},
};

/// Input to a [`FontProvider`].
pub struct FallbackRequest<'a> {
    /// A grapheme cluster that no configured font can render.
    ///
    /// The returned font must have a glyph for its first character, which can be a combining mark
    /// that follows no letter.
    pub cluster: &'a str,

    /// The requested font family.
    pub family: &'a FontFamily,
}

/// A source of fonts.
///
/// Fonts come from two kinds of providers, and egui treats them the same once they are installed:
/// shaped, hinted, and kerned like any other font.
///
/// * *Configured* fonts are known up front, and form the head of every family's fallback chain.
///   [`FontDefinitions`](crate::text::FontDefinitions) is itself such a provider,
///   and is always the first one asked.
/// * *Discovered* fonts are found on demand for a grapheme cluster no configured font has,
///   e.g. among the system fonts. Each draws just the clusters it was found for:
///   the providers are asked for every other cluster too, also if a font found before has it.
///   So how a text looks does not depend on the texts that were shown before it.
///
/// A provider can do either or both. Providers are asked in order, and the first answer wins.
///
/// Install one with `egui::Context::add_font_provider` or [`Fonts::with_font_providers`](crate::text::Fonts::with_font_providers).
/// `eframe` installs a system font provider on native (behind its `system_fonts` feature).
///
/// Any `Fn(&FallbackRequest<'_>) -> Option<FontInsert>` is a discovering [`FontProvider`].
pub trait FontProvider: Send + Sync {
    /// The fonts to install for `family` up front, in priority order.
    ///
    /// Called once per family (again after the providers change).
    fn fonts_for_family(&self, family: &FontFamily) -> Vec<FontInsert> {
        let _ = family;
        Vec::new()
    }

    /// Find a font with a glyph for the first character of `request.cluster`,
    /// after every configured font of the family missed.
    ///
    /// Called once per (family, cluster), also when returning `None`:
    /// the answer is remembered, unless very many clusters came after it.
    /// It must depend on the request only, not on the requests before it.
    ///
    /// A font is installed once per [`FontInsert::name`]: use another name for other data.
    /// Its [`FontInsert::families`] and their [`FontPriority`] do not matter:
    /// the font is for this cluster in `request.family`.
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let _ = request;
        None
    }

    /// A number that stands for every answer of this provider, for code that keeps the sizes of
    /// laid out text: two providers with one number give the same fonts for the same requests,
    /// also in different runs of the program.
    ///
    /// `None` (the default) if the provider cannot tell, or not yet.
    fn fingerprint(&self) -> Option<u64> {
        None
    }
}

impl<F> FontProvider for F
where
    F: Fn(&FallbackRequest<'_>) -> Option<FontInsert> + Send + Sync,
{
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        self(request)
    }
}

/// A face a provider found for a cluster.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FoundFace {
    pub key: FontFaceKey,

    /// The place of the provider in [`FontProviders::added`].
    pub provider: usize,
}

/// The installed [`FontProvider`]s, in the order they are asked.
///
/// The first one is always the configured [`FontDefinitions`](crate::text::FontDefinitions).
#[derive(Default)]
pub(crate) struct FontProviders {
    providers: Vec<Arc<dyn FontProvider>>,

    /// Fonts discovered so far, in the order they were found.
    discovered: Vec<FontInsert>,

    /// The fingerprints of [`Self::added`] when one of them was first asked for a cluster.
    /// The answers are kept from then on, also if a provider can answer better later.
    asked_as: Option<Vec<Option<u64>>>,
}

impl FontProviders {
    pub fn new(providers: Vec<Arc<dyn FontProvider>>) -> Self {
        Self {
            providers,
            discovered: Vec::new(),
            asked_as: None,
        }
    }

    /// The [`FontProvider::fingerprint`]s of [`Self::added`] that hold for every answer kept so far.
    pub fn fingerprints(&self) -> Vec<Option<u64>> {
        self.asked_as.clone().unwrap_or_else(|| {
            let added = self.added().iter();
            added.map(|provider| provider.fingerprint()).collect()
        })
    }

    /// Fonts discovered so far, in the order they were found.
    pub fn discovered(&self) -> &[FontInsert] {
        &self.discovered
    }

    /// The providers but for the configured [`FontDefinitions`](crate::text::FontDefinitions).
    pub fn added(&self) -> &[Arc<dyn FontProvider>] {
        self.providers.get(1..).unwrap_or_default()
    }

    /// The fonts every provider wants installed for `family` up front, in priority order.
    pub fn fonts_for_family(&self, family: &FontFamily) -> Vec<FontInsert> {
        self.providers
            .iter()
            .flat_map(|provider| provider.fonts_for_family(family))
            .collect()
    }

    /// Ask the providers for a font with a glyph for the first char of `cluster`,
    /// and install it into `faces`.
    ///
    /// The caller caches the result, so each provider is asked once per (family, cluster).
    pub fn discover(
        &mut self,
        faces: &mut FaceStore,
        family: &FontFamily,
        cluster: &str,
    ) -> Option<FoundFace> {
        let base_char = cluster.chars().next()?;
        if base_char.is_control() {
            return None;
        }

        if self.asked_as.is_none() {
            self.asked_as = Some(self.fingerprints());
        }
        let request = FallbackRequest { cluster, family };

        // The configured definitions, which come first, find nothing on demand.
        for (provider_index, provider) in self.providers.iter().skip(1).enumerate() {
            let Some(mut insert) = provider.font_for(&request) else {
                continue;
            };
            let key = match faces.install(&insert.name, &insert.data) {
                Ok(key) => key,
                Err(err) => {
                    log::warn!(
                        "Failed to parse font {:?} from a font provider: {err}",
                        insert.name
                    );
                    continue;
                }
            };
            let has_glyph = faces
                .get_mut(key)
                .is_some_and(|face| face.glyph_id_resolution(base_char).is_some());
            if !has_glyph {
                log::warn!(
                    "Font {:?} from a font provider has no glyph for {base_char:?}",
                    insert.name
                );
                continue;
            }

            let known = self.discovered.iter_mut().find(|i| i.name == insert.name);
            let families = match &known {
                Some(known) => &known.families,
                None => &insert.families,
            };
            let missing = !families.iter().any(|f| f.family == *family);
            let this_family = missing.then(|| InsertFontFamily {
                family: family.clone(),
                priority: FontPriority::Lowest,
            });
            if let Some(known) = known {
                known.families.extend(this_family);
            } else {
                insert.families.extend(this_family);
                self.discovered.push(insert);
            }
            return Some(FoundFace {
                key,
                provider: provider_index,
            });
        }

        None
    }
}

#[cfg(feature = "default_fonts")]
#[cfg(test)]
mod tests {
    use alloc::sync::Arc;

    use epaint_default_fonts::{HACK_REGULAR, UBUNTU_LIGHT};

    use super::*;
    use crate::{
        Color32, ColorImage,
        mutex::Mutex,
        text::{
            FontData, FontDefinitions, FontId, Fonts, GlyphBitmap, GlyphRasterizer,
            GlyphRasterizerRequest, RasterizedGlyph, TextOptions, ViewportKey,
        },
    };

    /// Latin capital letter schwa: in `Ubuntu-Light`, but not in `Hack`.
    const SCHWA: char = 'Ə';

    /// In neither `Hack` nor `Ubuntu-Light`.
    const HANGUL: char = '한';

    const DISCOVERED_FONT: &str = "discovered:Ubuntu-Light";

    /// Only `Hack`, so that e.g. [`SCHWA`] is missing.
    fn hack_only() -> FontDefinitions {
        let mut definitions = FontDefinitions::empty();
        definitions.font_data.insert(
            "Hack".to_owned(),
            Arc::new(FontData::from_static(HACK_REGULAR)),
        );
        definitions
            .families
            .insert(FontFamily::Proportional, vec!["Hack".to_owned()]);
        definitions
            .families
            .insert(FontFamily::Monospace, vec!["Hack".to_owned()]);
        definitions
    }

    /// A provider that records its requests, and returns `Ubuntu-Light` for everything if `provide`.
    fn recording_provider(
        requests: &Arc<Mutex<Vec<(FontFamily, String)>>>,
        provide: bool,
    ) -> Arc<dyn FontProvider> {
        let requests = Arc::clone(requests);
        Arc::new(move |request: &FallbackRequest<'_>| {
            requests
                .lock()
                .push((request.family.clone(), request.cluster.to_owned()));
            provide.then(|| {
                FontInsert::new(
                    DISCOVERED_FONT,
                    FontData::from_static(UBUNTU_LIGHT),
                    vec![InsertFontFamily {
                        family: request.family.clone(),
                        priority: FontPriority::Lowest,
                    }],
                )
            })
        })
    }

    fn color_rasterizer() -> GlyphRasterizer {
        GlyphRasterizer::new("test color_rasterizer", |_: &GlyphRasterizerRequest<'_>| {
            Some(RasterizedGlyph {
                bitmap: GlyphBitmap {
                    image: ColorImage::new([1, 1], vec![Color32::RED]),
                    offset_px: emath::Vec2::ZERO,
                    is_color: true,
                },
                advance_px: 10.0,
            })
        })
    }

    fn fonts_with(provider: Arc<dyn FontProvider>, rasterizer: Option<GlyphRasterizer>) -> Fonts {
        let mut fonts =
            Fonts::new(TextOptions::default(), hack_only()).with_font_providers(vec![provider]);
        fonts.set_glyph_rasterizers(rasterizer.into_iter().collect());
        fonts
    }

    fn first_glyph(fonts: &mut Fonts, c: char) -> crate::text::Glyph {
        let galley = fonts.with_pixels_per_point(1.0).layout_no_wrap(
            c.to_string(),
            FontId::proportional(14.0),
            Color32::WHITE,
        );
        galley.rows[0].row.glyphs[0]
    }

    #[test]
    fn provider_hit_installs_the_font_once() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut fonts = fonts_with(recording_provider(&requests, true), None);
        let font_id = FontId::proportional(14.0);

        assert!(fonts.has_glyph(&font_id, SCHWA));
        assert!(fonts.has_glyph(&font_id, SCHWA));
        assert!(fonts.has_glyph(&font_id, 'a'));
        assert_eq!(
            *requests.lock(),
            vec![(FontFamily::Proportional, SCHWA.to_string())]
        );
        assert_eq!(fonts.discovered_fonts().len(), 1);

        let glyph = first_glyph(&mut fonts, SCHWA);
        assert!(!glyph.uv_rect.is_nothing());
        assert!(!glyph.is_color);
        assert_eq!(requests.lock().len(), 1);

        assert_eq!(
            fonts
                .with_pixels_per_point(1.0)
                .characters(&FontFamily::Proportional)
                .get(&SCHWA),
            Some(&vec![DISCOVERED_FONT.to_owned()])
        );
    }

    #[test]
    fn provider_miss_is_remembered_per_family() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut fonts = fonts_with(recording_provider(&requests, false), None);

        assert!(!fonts.has_glyph(&FontId::proportional(14.0), HANGUL));
        assert!(!fonts.has_glyph(&FontId::proportional(14.0), HANGUL));
        assert!(!fonts.has_glyph(&FontId::monospace(14.0), HANGUL));
        assert_eq!(
            *requests.lock(),
            vec![
                (FontFamily::Proportional, HANGUL.to_string()),
                (FontFamily::Monospace, HANGUL.to_string()),
            ]
        );
        assert!(fonts.discovered_fonts().is_empty());
    }

    #[test]
    fn provider_is_asked_for_lone_combining_marks_but_not_for_control_chars() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut fonts = fonts_with(recording_provider(&requests, true), None);
        let font_id = FontId::proportional(14.0);

        fonts.has_glyph(&font_id, '\n');
        assert!(requests.lock().is_empty());

        let mark = '\u{1AB0}'; // COMBINING DOUBLED CIRCUMFLEX ACCENT
        fonts.has_glyph(&font_id, mark);
        assert_eq!(
            *requests.lock(),
            vec![(FontFamily::Proportional, mark.to_string())]
        );
    }

    /// Another letter that is in `Ubuntu-Light`, but not in `Hack`.
    const SMALL_HOOK: char = 'Ɓ';

    /// The provider knows a big font for one letter and a small one for the other, and each font has both letters.
    #[test]
    fn font_of_a_cluster_does_not_depend_on_what_was_laid_out_before() {
        let two_fonts = |request: &FallbackRequest<'_>| {
            let (name, scale) = if request.cluster.starts_with(SCHWA) {
                ("small", 1.0)
            } else {
                ("big", 2.0)
            };
            let data = FontData::from_static(UBUNTU_LIGHT).tweak(crate::text::FontTweak {
                scale,
                ..Default::default()
            });
            Some(FontInsert::new(name, data, vec![]))
        };
        let laid_out = |texts: &[&str]| {
            let mut fonts = fonts_with(Arc::new(two_fonts), None);
            let mut sizes: Vec<_> = texts
                .iter()
                .map(|text| {
                    let galley = fonts.with_pixels_per_point(1.0).layout_no_wrap(
                        (*text).to_owned(),
                        FontId::proportional(14.0),
                        Color32::WHITE,
                    );
                    ((*text).to_owned(), galley.size())
                })
                .collect();
            sizes.sort_by(|a, b| a.0.cmp(&b.0));

            let mut view = fonts.with_pixels_per_point(1.0);
            let family = FontFamily::Proportional;
            let mut faces = Vec::new();
            for c in [SCHWA, SMALL_HOOK, 'a', HANGUL] {
                let face = view.face_of_cluster(&family, &c.to_string());
                faces.push(face.map(|face| (face.name.to_owned(), face.found_by)));
            }
            (sizes, faces)
        };

        let (sizes, faces) = laid_out(&["Ə", "Ɓ", "aƏƁ", "Ɓ\u{301}"]);
        assert_eq!(
            faces,
            [
                Some(("small".to_owned(), Some(0))),
                Some(("big".to_owned(), Some(0))),
                Some(("Hack".to_owned(), None)),
                None
            ]
        );
        let mut clusters = Vec::new();
        fonts_with(Arc::new(two_fonts), None)
            .with_pixels_per_point(1.0)
            .faces_of_text(
                &FontFamily::Proportional,
                "aƁ\u{301}한",
                |cluster, face| {
                    clusters.push((cluster.to_owned(), face.map(|face| face.name.to_owned())));
                },
            );
        assert_eq!(
            clusters,
            [
                ("a".to_owned(), Some("Hack".to_owned())),
                ("Ɓ\u{301}".to_owned(), Some("big".to_owned())),
                (HANGUL.to_string(), None)
            ]
        );
        for order in [
            ["Ɓ", "Ə", "Ɓ\u{301}", "aƏƁ"],
            ["Ɓ\u{301}", "aƏƁ", "Ə", "Ɓ"],
            ["aƏƁ", "Ɓ", "Ɓ\u{301}", "Ə"],
        ] {
            assert_eq!(
                laid_out(&order),
                (sizes.clone(), faces.clone()),
                "{order:?}"
            );
        }
    }

    /// A provider that gets its fonts late says so with its fingerprint. The misses before that stay.
    #[test]
    fn fingerprint_is_the_one_the_kept_answers_were_given_with() {
        struct Late(Mutex<Option<u64>>);
        impl FontProvider for Late {
            fn fingerprint(&self) -> Option<u64> {
                *self.0.lock()
            }
        }

        let late = Arc::new(Late(Mutex::new(None)));
        let mut fonts = fonts_with(Arc::clone(&late) as _, None);
        let font_id = FontId::proportional(14.0);
        let mut known = |ask: Option<char>| {
            if let Some(c) = ask {
                fonts.has_glyph(&font_id, c);
            }
            fonts.with_pixels_per_point(1.0).provider_fingerprints()
        };
        assert_eq!(known(Some('a')), [None]);
        *late.0.lock() = Some(1);
        assert_eq!(known(None), [Some(1)], "nothing was asked yet");
        assert_eq!(known(Some(HANGUL)), [Some(1)]);
        *late.0.lock() = Some(2);
        assert_eq!(known(None), [Some(1)]);
    }

    #[test]
    fn font_found_for_many_clusters_is_listed_once() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut fonts = fonts_with(recording_provider(&requests, true), None);

        assert!(fonts.has_glyph(&FontId::proportional(14.0), SCHWA));
        assert!(fonts.has_glyph(&FontId::proportional(14.0), SMALL_HOOK));
        assert!(fonts.has_glyph(&FontId::monospace(14.0), SCHWA));
        assert_eq!(requests.lock().len(), 3);

        let families: Vec<_> = fonts
            .discovered_fonts()
            .iter()
            .map(|insert| {
                insert
                    .families
                    .iter()
                    .map(|f| f.family.clone())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(
            families,
            [[FontFamily::Proportional, FontFamily::Monospace]]
        );
    }

    #[test]
    fn discovered_fonts_and_misses_survive_an_options_change() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut fonts = fonts_with(recording_provider(&requests, true), None);
        let font_id = FontId::proportional(14.0);

        assert!(fonts.has_glyph(&font_id, SCHWA));
        // The provider returns `Ubuntu-Light` for this too, but it has no glyph for it:
        assert!(!fonts.has_glyph(&font_id, HANGUL));
        assert_eq!(requests.lock().len(), 2);
        assert_eq!(fonts.discovered_fonts().len(), 1);

        // Change the text options; the faces and families must survive:
        let options = TextOptions {
            font_hinting: !TextOptions::default().font_hinting,
            ..Default::default()
        };
        fonts.begin_pass(options, ViewportKey::default());

        assert!(fonts.has_glyph(&font_id, SCHWA));
        assert!(!fonts.has_glyph(&font_id, HANGUL));
        assert_eq!(
            requests.lock().len(),
            2,
            "The provider should not be asked again"
        );
        assert_eq!(fonts.discovered_fonts().len(), 1);
    }

    #[test]
    fn discovered_font_beats_the_rasterizer() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut fonts = fonts_with(
            recording_provider(&requests, true),
            Some(color_rasterizer()),
        );

        let glyph = first_glyph(&mut fonts, SCHWA);
        assert!(!glyph.is_color, "Should come from the discovered font");
        assert_eq!(requests.lock().len(), 1);
    }

    #[test]
    fn rasterizer_is_used_when_the_provider_misses() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut fonts = fonts_with(
            recording_provider(&requests, false),
            Some(color_rasterizer()),
        );

        let glyph = first_glyph(&mut fonts, HANGUL);
        assert!(glyph.is_color, "Should come from the rasterizer");
        assert_eq!(requests.lock().len(), 1);
    }
}
