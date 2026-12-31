use alloc::collections::BTreeMap;

use crate::text::{
    FontFamily,
    face_store::{FaceStore, FontFaceKey},
    font_provider::{FontProviders, FoundFace},
};

/// Index of a [`Family`] in `FontsImpl`.
///
/// Cheaper to pass around and look up than a [`FontFamily`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FamilyKey(pub(crate) usize);

/// The most clusters a [`Family`] remembers the provider's answer for.
///
/// Only a bound on the memory: a cluster that was forgotten gets the same answer again.
const MAX_FOUND_CLUSTERS: usize = 1 << 16;

/// The fallback chain of one [`FontFamily`], and the caches for resolving chars against it.
///
/// This is the only place that decides which face renders a given grapheme cluster:
/// first the fonts the [`FontProviders`] install up front (the configured fonts),
/// then the font they find for this very cluster, then the `.notdef` glyph ("tofu") of the primary face.
///
/// A font found for one cluster is never used for another one because it is there already:
/// the choice depends on the cluster and the configuration only,
/// so text is laid out the same whatever was laid out before it.
#[derive(Debug)]
pub(crate) struct Family {
    name: FontFamily,

    /// The configured faces in priority order: the primary first, then the fallbacks.
    chain: Vec<FontFaceKey>,

    /// The faces the [`FontProviders`] have found for clusters, in the order they were found.
    ///
    /// Only for listing them: see [`Self::found`] for what each one draws.
    found_faces: Vec<FontFaceKey>,

    /// Cache: `char → which face in the configured chain owns this char`, `None` if none does.
    ///
    /// Location-independent (fallback choice depends only on charmap support,
    /// not on variation coordinates).
    face_cache: ahash::HashMap<char, Option<FontFaceKey>>,

    /// Cache: what the providers found for a cluster whose first char no configured face has.
    found: ahash::HashMap<Box<str>, Option<FoundFace>>,

    /// Lazily calculated: every supported char, and the names of the faces that have it.
    characters: Option<BTreeMap<char, Vec<String>>>,
}

impl Family {
    /// Install the fonts the providers want for `name` up front, in provider order.
    pub fn new(name: &FontFamily, faces: &mut FaceStore, providers: &FontProviders) -> Self {
        let mut chain: Vec<FontFaceKey> = Vec::new();
        for insert in providers.fonts_for_family(name) {
            match faces.install(&insert.name, &insert.data) {
                Ok(key) => {
                    if !chain.contains(&key) {
                        chain.push(key);
                    }
                }
                Err(err) => {
                    panic!("Error parsing {:?} TTF/OTF font file: {err}", insert.name);
                }
            }
        }
        if chain.is_empty() {
            if cfg!(feature = "default_fonts") {
                log::error!("No font provider has any font for FontFamily::{name:?}");
            } else {
                log::error!(
                    "No font provider has any font for FontFamily::{name:?}. \
                     No text will be visible. \
                     Enable the `default_fonts` feature of `epaint`/`egui` to bundle fonts, \
                     or install a `FontProvider` of your own."
                );
            }
        }

        Self {
            name: name.clone(),
            chain,
            found_faces: Vec::new(),
            face_cache: Default::default(),
            found: Default::default(),
            characters: None,
        }
    }

    #[inline]
    pub fn name(&self) -> &FontFamily {
        &self.name
    }

    /// The primary face, if any.
    #[inline]
    pub fn primary(&self) -> Option<FontFaceKey> {
        self.chain.first().copied()
    }

    /// Find which face draws `c`.
    ///
    /// Location-independent: fallback choice depends only on charmap support.
    /// Asks the [`FontProviders`] when no configured face has `c`,
    /// and falls back to the primary face (whose `.notdef` glyph we then render)
    /// when they have no font for it either.
    #[inline]
    pub fn resolve(
        &mut self,
        faces: &mut FaceStore,
        providers: &mut FontProviders,
        c: char,
    ) -> FontFaceKey {
        let mut utf8 = [0_u8; 4];
        let cluster = c.encode_utf8(&mut utf8);
        self.resolve_cluster(faces, providers, cluster)
    }

    /// Like [`Self::resolve`] for the first char of `cluster`,
    /// but lets the [`FontProviders`] see the whole grapheme cluster.
    #[inline]
    pub fn resolve_cluster(
        &mut self,
        faces: &mut FaceStore,
        providers: &mut FontProviders,
        cluster: &str,
    ) -> FontFaceKey {
        self.find_cluster(faces, providers, cluster)
            .map_or_else(|| self.notdef_face(), |(font_key, _)| font_key)
    }

    /// The face that has the first char of `cluster`,
    /// and the index of the provider that found it, or `None` for a configured face.
    ///
    /// Returns `None` if no font has the char, so we will render the `.notdef` glyph ("tofu").
    #[inline]
    pub fn find_cluster(
        &mut self,
        faces: &mut FaceStore,
        providers: &mut FontProviders,
        cluster: &str,
    ) -> Option<(FontFaceKey, Option<usize>)> {
        let base_char = cluster.chars().next()?;
        let configured = match self.face_cache.get(&base_char) {
            Some(cached) => *cached,
            None => self.find_configured(faces, base_char),
        };
        if let Some(font_key) = configured {
            return Some((font_key, None));
        }
        let found = match self.found.get(cluster) {
            Some(cached) => *cached,
            None => self.discover(faces, providers, cluster),
        };
        found.map(|FoundFace { key, provider }| (key, Some(provider)))
    }

    #[cold]
    fn find_configured(&mut self, faces: &mut FaceStore, c: char) -> Option<FontFaceKey> {
        let font_key = Self::find_face_for_char_in(&self.chain, c, faces);
        self.face_cache.insert(c, font_key);
        font_key
    }

    /// The face whose `.notdef` glyph ("tofu") we render for chars no face has.
    #[inline]
    fn notdef_face(&self) -> FontFaceKey {
        self.primary().unwrap_or(FontFaceKey::INVALID)
    }

    /// Ask the providers for a font for `cluster`, and remember the answer.
    #[cold]
    fn discover(
        &mut self,
        faces: &mut FaceStore,
        providers: &mut FontProviders,
        cluster: &str,
    ) -> Option<FoundFace> {
        let found = providers.discover(faces, &self.name, cluster);
        if let Some(FoundFace { key, .. }) = found {
            if !self.chain.contains(&key) && !self.found_faces.contains(&key) {
                self.found_faces.push(key);
                self.characters = None;
            }
        } else {
            log::debug!(
                "No font for {cluster:?} in {:?}: rendering the tofu glyph instead",
                self.name
            );
        }
        if self.found.len() >= MAX_FOUND_CLUSTERS {
            self.found.clear();
        }
        self.found.insert(cluster.into(), found);
        found
    }

    /// The first of `chain` whose charmap supports `c`.
    ///
    /// Does not touch [`Self::face_cache`].
    fn find_face_for_char_in(
        chain: &[FontFaceKey],
        c: char,
        faces: &mut FaceStore,
    ) -> Option<FontFaceKey> {
        chain.iter().copied().find(|&key| {
            faces
                .get_mut(key)
                .is_some_and(|face| face.glyph_id_resolution(c).is_some())
        })
    }

    /// The configured faces in priority order, then those found so far.
    fn all_faces(&self) -> impl Iterator<Item = &FontFaceKey> {
        core::iter::chain(&self.chain, &self.found_faces)
    }

    /// The names of the configured faces in priority order, then of those found so far.
    pub fn face_names(&self, faces: &FaceStore) -> Vec<String> {
        self.all_faces()
            .filter_map(|key| faces.get(*key))
            .map(|face| face.name().to_owned())
            .collect()
    }

    /// All supported characters, and in which faces they are available.
    pub fn characters(&mut self, faces: &FaceStore) -> &BTreeMap<char, Vec<String>> {
        if self.characters.is_none() {
            let mut characters: BTreeMap<char, Vec<String>> = Default::default();
            for key in self.all_faces() {
                let Some(face) = faces.get(*key) else {
                    continue;
                };
                for chr in face.characters() {
                    characters
                        .entry(chr)
                        .or_default()
                        .push(face.name().to_owned());
                }
            }
            self.characters = Some(characters);
        }
        self.characters.get_or_insert_default()
    }
}
