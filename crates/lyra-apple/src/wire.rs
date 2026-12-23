//! Lenient typed JSON:API wire structs for Apple Music (`amp-api`).
//!
//! Deserializes directly from HTTP response bytes (`serde_json::from_slice`) without
//! building intermediate `serde_json::Value` trees, and also deserializes from borrowed
//! `&serde_json::Value` without cloning (for hydrated recommendations and tests).
//! Unknown or wrong-typed optional fields are ignored rather than failing the response.

use std::fmt;

use serde::de::{self, Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::text::{is_clean_ascii_display_str, normalize_display};

// ── Lenient field deserializers ──────────────────────────────────────────────

macro_rules! ignore_visit {
    (@null $d:expr) => {
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok($d) }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok($d) }
    };
    (@bool $d:expr) => { fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok($d) } };
    (@str $d:expr) => { fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok($d) } };
    (@num $d:expr) => {
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok($d) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok($d) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok($d) }
    };
    (@num_str) => {
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(Some(v.to_string())) }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(Some(v.to_string())) }
        fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok(Some(v.to_string())) }
    };
    (@seq $d:expr) => {
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($d)
        }
    };
    (@map $d:expr) => {
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok($d)
        }
    };
    ($d:expr => $( $k:tt ),+ $(,)?) => { $( ignore_visit!(@$k $d); )+ };
}

macro_rules! lenient_visit {
    ($d:expr, $ty:ty, $def:expr => [$($ign:tt),*] $($body:tt)*) => {{
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = $ty;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("json value") }
            $($body)*
            ignore_visit!($def => $($ign),*);
        }
        $d.deserialize_any(V)
    }};
}

macro_rules! wire_struct {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $( $(#[$fmeta:meta])* $fvis:vis $field:ident : $ty:ty $(= $de:literal)? ),* $(,)?
        }
    ) => {
        #[derive(Default, serde::Deserialize)]
        $(#[$meta])*
        $vis struct $name {
            $(
                $(#[$fmeta])*
                $(#[serde(deserialize_with = $de)])?
                $fvis $field: $ty,
            )*
        }
    };
}

pub(crate) fn de_trimmed<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    lenient_visit!(d, Option<String>, None => [null, bool, seq, map]
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            let t = v.trim();
            Ok((!t.is_empty()).then(|| t.to_string()))
        }
        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            let t = v.trim();
            Ok(if t.is_empty() { None } else if t.len() == v.len() { Some(v) } else { Some(t.to_string()) })
        }
        ignore_visit!(@num_str);
    )
}

pub(crate) fn de_display<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    lenient_visit!(d, Option<String>, None => [null, bool, seq, map]
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            let n = normalize_display(v);
            Ok((!n.is_empty()).then_some(n))
        }
        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            if v.is_empty() { return Ok(None); }
            if is_clean_ascii_display_str(&v) { return Ok(Some(v)); }
            let n = normalize_display(&v);
            Ok((!n.is_empty()).then_some(n))
        }
        ignore_visit!(@num_str);
    )
}

fn de_raw_str<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    lenient_visit!(d, Option<String>, None => [null, bool, num, seq, map]
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(Some(v.to_string())) }
        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(Some(v)) }
    )
}

pub(crate) fn de_str_or_empty<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(de_trimmed(d)?.unwrap_or_default())
}

pub(crate) fn de_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    lenient_visit!(d, Option<u64>, None => [null, bool, seq, map]
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(Some(v)) }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(u64::try_from(v).ok()) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(v.parse().ok()) }
    )
}

pub(crate) fn de_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    lenient_visit!(d, bool, false => [null, str, num, seq, map]
        fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok(v) }
    )
}

struct OptMap<T>(Option<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for OptMap<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self(de_opt_map(d)?))
    }
}

fn read_map_seq<'de, A: SeqAccess<'de>, T: Deserialize<'de>>(
    mut seq: A,
    cap: usize,
) -> Result<Vec<T>, A::Error> {
    let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(cap));
    while let Some(el) = seq.next_element::<OptMap<T>>()? {
        if let Some(item) = el.0 {
            out.push(item);
        }
    }
    Ok(out)
}

fn de_opt_map_vec<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Vec<T>>, D::Error> {
    struct V<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
        type Value = Option<Vec<T>>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            read_map_seq(seq, 128).map(Some)
        }
        ignore_visit!(None => null, bool, str, num, map);
    }
    d.deserialize_any(V(std::marker::PhantomData))
}

fn de_map_vec<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(de_opt_map_vec::<D, T>(d)?.unwrap_or_default())
}

pub(crate) fn de_vec<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    struct V<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(128));
            while let Some(el) = seq.next_element::<T>()? {
                out.push(el);
            }
            Ok(out)
        }
        ignore_visit!(Vec::new() => null, bool, str, num, map);
    }
    d.deserialize_any(V(std::marker::PhantomData))
}

pub(crate) fn de_opt_map<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    struct V<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
        type Value = Option<T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("object")
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Some)
        }
        ignore_visit!(None => null, bool, str, num, seq);
    }
    d.deserialize_any(V(std::marker::PhantomData))
}

pub(crate) fn de_opt_boxed_map<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Box<T>>, D::Error> {
    Ok(de_opt_map::<D, T>(d)?.map(Box::new))
}

pub(crate) fn de_map_or_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    d: D,
) -> Result<T, D::Error> {
    Ok(de_opt_map::<D, T>(d)?.unwrap_or_default())
}

pub(crate) fn de_str_vec<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    struct Item(Option<String>);
    impl<'de> Deserialize<'de> for Item {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            Ok(Self(de_trimmed(d)?))
        }
    }
    Ok(de_vec::<D, Item>(d)?
        .into_iter()
        .filter_map(|i| i.0)
        .collect())
}

fn de_editorial_artwork<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Vec<(String, RawArtwork)>, D::Error> {
    lenient_visit!(d, Vec<(String, RawArtwork)>, Vec::new() => [null, bool, str, num, seq]
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::with_capacity(map.size_hint().unwrap_or(0).min(16));
            while let Some((k, v)) = map.next_entry::<String, OptMap<RawArtwork>>()? {
                if let Some(art) = v.0 { out.push((k, art)); }
            }
            Ok(out)
        }
    )
}

// ── Shared JSON:API envelopes & resources ────────────────────────────────────

#[derive(serde::Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub(crate) struct ApiPage<T> {
    #[serde(default, deserialize_with = "de_map_vec")]
    pub data: Vec<T>,
    #[serde(default, deserialize_with = "de_trimmed")]
    pub next: Option<String>,
}

impl<T> Default for ApiPage<T> {
    fn default() -> Self {
        Self {
            data: Vec::new(),
            next: None,
        }
    }
}

pub(crate) struct RawRel<T> {
    pub data: Vec<T>,
    pub next: Option<String>,
}

impl<T> Default for RawRel<T> {
    fn default() -> Self {
        Self {
            data: Vec::new(),
            next: None,
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for RawRel<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(de_opt_map::<D, ApiPage<T>>(d)?
            .map(|p| Self {
                data: p.data,
                next: p.next,
            })
            .unwrap_or_default())
    }
}

#[derive(Default)]
pub(crate) struct RawPresence {
    pub non_empty: bool,
}

impl<'de> Deserialize<'de> for RawPresence {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        fn de_non_empty_seq<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
            lenient_visit!(d, bool, false => [null, bool, str, num, map]
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
                    let mut any = false;
                    while seq.next_element::<IgnoredAny>()?.is_some() { any = true; }
                    Ok(any)
                }
            )
        }
        wire_struct!(
            #[serde(default)]
            struct Inner { data: bool = "de_non_empty_seq" }
        );
        Ok(Self {
            non_empty: de_opt_map::<D, Inner>(d)?.is_some_and(|i| i.data),
        })
    }
}

wire_struct!(
    #[serde(default)]
    pub(crate) struct RawResource {
        pub id: Option<String> = "de_trimmed",
        #[serde(rename = "type")] pub kind: String = "de_str_or_empty",
        pub attributes: Option<RawAttrs> = "de_opt_map",
        pub relationships: Option<Box<RawRelationships>> = "de_opt_boxed_map",
        pub views: Option<Box<RawViews>> = "de_opt_boxed_map",
    }
);

wire_struct!(
    #[serde(default, rename_all = "camelCase")]
    pub(crate) struct RawAttrs {
        pub name: Option<String> = "de_display",
        pub artist_name: Option<String> = "de_display",
        pub album_name: Option<String> = "de_display",
        pub curator_name: Option<String> = "de_display",
        pub composer_name: Option<String> = "de_display",
        pub release_date: Option<String> = "de_trimmed",
        pub date_added: Option<String> = "de_trimmed",
        pub copyright: Option<String> = "de_trimmed",
        pub isrc: Option<String> = "de_trimmed",
        pub url: Option<String> = "de_trimmed",
        pub content_rating: Option<String> = "de_trimmed",
        pub origin: Option<String> = "de_display",
        pub born_or_formed: Option<String> = "de_display",
        pub parent_id: Option<String> = "de_trimmed",
        pub parent_name: Option<String> = "de_trimmed",
        pub duration_in_millis: Option<u64> = "de_u64",
        pub track_number: Option<u64> = "de_u64",
        pub disc_number: Option<u64> = "de_u64",
        pub is_single: bool = "de_bool",
        pub is_live: bool = "de_bool",
        pub is_group: bool = "de_bool",
        pub can_edit: bool = "de_bool",
        #[serde(alias = "popular")]
        pub is_popular: bool = "de_bool",
        pub genre_names: Vec<String> = "de_str_vec",
        pub audio_traits: Vec<String> = "de_str_vec",
        pub play_params: Option<RawPlayParams> = "de_opt_map",
        pub artwork: Option<RawArtwork> = "de_opt_map",
        pub editorial_artwork: Vec<(String, RawArtwork)> = "de_editorial_artwork",
        pub editorial_notes: Option<RawNotes>,
        pub description: Option<RawNotes>,
        pub artist_bio: Option<RawNotes>,
    }
);

wire_struct!(
    #[serde(default, rename_all = "camelCase")]
    pub(crate) struct RawPlayParams {
        pub id: Option<String> = "de_trimmed",
        pub catalog_id: Option<String> = "de_trimmed",
        pub reporting_id: Option<String> = "de_trimmed",
        pub kind: String = "de_str_or_empty",
        pub format: String = "de_str_or_empty",
    }
);

wire_struct!(
    #[derive(Clone)]
    #[serde(default, rename_all = "camelCase")]
    pub(crate) struct RawArtwork {
        pub url: Option<String> = "de_trimmed",
        pub width: Option<u64> = "de_u64",
        pub height: Option<u64> = "de_u64",
        pub bg_color: Option<String> = "de_trimmed",
        pub text_color1: Option<String> = "de_trimmed",
        pub text_color2: Option<String> = "de_trimmed",
    }
);

/// Handles either a bare string or an object `{standard, short, tagline, text}`.
#[derive(Default)]
pub(crate) struct RawNotes {
    pub raw: Option<String>,
    pub standard: Option<String>,
    pub short: Option<String>,
    pub tagline: Option<String>,
    pub text: Option<String>,
}

impl<'de> Deserialize<'de> for RawNotes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        wire_struct!(
            #[serde(default)]
            struct Obj {
            standard: Option<String> = "de_trimmed",
            short: Option<String> = "de_trimmed",
            tagline: Option<String> = "de_trimmed",
            text: Option<String> = "de_trimmed",
        }
        );
        lenient_visit!(d, RawNotes, RawNotes::default() => [null, bool, num, seq]
            fn visit_str<E: de::Error>(self, v: &str) -> Result<RawNotes, E> {
                let t = v.trim();
                Ok(RawNotes { raw: (!t.is_empty()).then(|| t.to_string()), ..Default::default() })
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<RawNotes, E> {
                let t = v.trim();
                let raw = if t.is_empty() { None } else if t.len() == v.len() { Some(v) } else { Some(t.to_string()) };
                Ok(RawNotes { raw, ..Default::default() })
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<RawNotes, A::Error> {
                let o = Obj::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(RawNotes { raw: None, standard: o.standard, short: o.short, tagline: o.tagline, text: o.text })
            }
        )
    }
}

wire_struct!(
    #[serde(default)]
    pub(crate) struct RawNameAttrs { pub name: Option<String> = "de_display" }
);
wire_struct!(
    #[serde(default)]
    pub(crate) struct RawRef {
    pub id: Option<String> = "de_trimmed",
    pub attributes: RawNameAttrs = "de_map_or_default",
}
);

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct RawRelationships {
    pub tracks: RawRel<RawResource>,
    pub albums: RawRel<RawResource>,
    pub artists: RawRel<RawRef>,
    pub composers: RawRel<RawRef>,
    pub curator: RawRel<RawRef>,
    pub curators: RawRel<RawRef>,
    pub library: RawPresence,
    pub catalog: RawRel<RawResource>,
    pub stations: RawRel<RawResource>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub(crate) struct RawViews {
    pub related_albums: RawRel<RawResource>,
    pub other_versions: RawRel<RawResource>,
    pub top_songs: RawRel<RawResource>,
    pub featured_albums: RawRel<RawResource>,
    pub full_albums: RawRel<RawResource>,
    pub latest_release: RawRel<RawResource>,
    pub singles: RawRel<RawResource>,
    pub compilation_albums: RawRel<RawResource>,
    pub appears_on_albums: RawRel<RawResource>,
    pub featured_playlists: RawRel<RawResource>,
    pub similar_artists: RawRel<RawResource>,
    pub top_music_videos: RawRel<RawResource>,
    pub featured_music_videos: RawRel<RawResource>,
}

// ── Endpoint-specific typed envelopes ────────────────────────────────────────

/// Accepts either `{ "data": [...] }` or a bare `[...]`.
#[derive(Default)]
pub(crate) struct RawSection {
    pub data: Vec<RawResource>,
}

impl<'de> Deserialize<'de> for RawSection {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        lenient_visit!(d, RawSection, RawSection::default() => [null, bool, str, num]
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<RawSection, A::Error> {
                Ok(RawSection { data: read_map_seq(seq, 64)? })
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<RawSection, A::Error> {
                Ok(RawSection { data: ApiPage::<RawResource>::deserialize(de::value::MapAccessDeserializer::new(map))?.data })
            }
        )
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct RawSearchSections {
    // `with=serverBubbles` names each section after one of its items.
    #[serde(alias = "top")]
    pub top_results: RawSection,
    #[serde(alias = "song")]
    pub songs: RawSection,
    #[serde(alias = "album")]
    pub albums: RawSection,
    #[serde(alias = "artist")]
    pub artists: RawSection,
    #[serde(alias = "playlist")]
    pub playlists: RawSection,
    #[serde(alias = "station")]
    pub stations: RawSection,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct RawSearchEnvelope {
    #[serde(deserialize_with = "de_opt_map")]
    pub results: Option<RawSearchSections>,
    pub top_results: RawSection,
    pub songs: RawSection,
    pub albums: RawSection,
    pub artists: RawSection,
    pub playlists: RawSection,
    pub stations: RawSection,
}

wire_struct!(
    #[serde(default)]
    pub(crate) struct RawChart {
        pub name: Option<String> = "de_display",
        pub chart: Option<String> = "de_trimmed",
        pub data: Vec<RawResource> = "de_map_vec",
    }
);

pub(crate) struct RawChartsEnvelope {
    pub results: Vec<(String, Vec<RawChart>)>,
}

impl<'de> Deserialize<'de> for RawChartsEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct OneOrMany(Vec<RawChart>);
        impl<'de> Deserialize<'de> for OneOrMany {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                lenient_visit!(d, OneOrMany, OneOrMany(Vec::new()) => [null, bool, str, num]
                    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OneOrMany, A::Error> {
                        read_map_seq(seq, 16).map(OneOrMany)
                    }
                    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OneOrMany, A::Error> {
                        Ok(OneOrMany(vec![RawChart::deserialize(de::value::MapAccessDeserializer::new(map))?]))
                    }
                )
            }
        }
        struct ResultsVec(Vec<(String, Vec<RawChart>)>);
        impl<'de> Deserialize<'de> for ResultsVec {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                lenient_visit!(d, ResultsVec, ResultsVec(Vec::new()) => [null, bool, str, num, seq]
                    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ResultsVec, A::Error> {
                        let mut out = Vec::new();
                        while let Some((k, v)) = map.next_entry::<String, OneOrMany>()? { out.push((k, v.0)); }
                        Ok(ResultsVec(out))
                    }
                )
            }
        }
        #[derive(Default, serde::Deserialize)]
        #[serde(default)]
        struct Outer {
            results: Option<ResultsVec>,
        }
        Ok(Self {
            results: Outer::deserialize(d)?
                .results
                .map(|r| r.0)
                .unwrap_or_default(),
        })
    }
}

wire_struct!(
    #[serde(default, rename_all = "camelCase")]
    pub(crate) struct RawStorefrontAttrs {
    pub default_language_tag: Option<String> = "de_trimmed",
    pub supported_language_tags: Vec<String> = "de_str_vec",
}
);
wire_struct!(
    #[serde(default)]
    pub(crate) struct RawStorefront {
    pub id: Option<String> = "de_trimmed",
    pub attributes: RawStorefrontAttrs = "de_map_or_default",
}
);
wire_struct!(
    #[serde(default, rename_all = "camelCase")]
    pub(crate) struct RawLyricsAttrs {
    pub ttml: Option<String> = "de_raw_str",
    pub ttml_localizations: Option<String> = "de_raw_str",
}
);
wire_struct!(
    #[serde(default)]
    pub(crate) struct RawLyricsItem {
    pub attributes: RawLyricsAttrs = "de_map_or_default",
}
);

#[derive(Default)]
pub(crate) struct RawSuggestionContent {
    pub items: Vec<RawResource>,
}

impl<'de> Deserialize<'de> for RawSuggestionContent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        wire_struct!(
            #[serde(default)]
            struct MapContent {
            data: Option<Vec<RawResource>> = "de_opt_map_vec",
            id: Option<String> = "de_trimmed",
            #[serde(rename = "type")] kind: String = "de_str_or_empty",
            attributes: Option<RawAttrs> = "de_opt_map",
            relationships: Option<Box<RawRelationships>> = "de_opt_boxed_map",
            views: Option<Box<RawViews>> = "de_opt_boxed_map",
        }
        );
        lenient_visit!(d, RawSuggestionContent, RawSuggestionContent::default() => [null, bool, str, num]
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Ok(RawSuggestionContent { items: read_map_seq(seq, 32)? })
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let m = MapContent::deserialize(de::value::MapAccessDeserializer::new(map))?;
                let items = if let Some(d) = m.data {
                    d
                } else if m.id.is_some() || !m.kind.is_empty() || m.attributes.is_some() {
                    vec![RawResource { id: m.id, kind: m.kind, attributes: m.attributes, relationships: m.relationships, views: m.views }]
                } else {
                    Vec::new()
                };
                Ok(RawSuggestionContent { items })
            }
        )
    }
}

#[derive(Default)]
pub(crate) struct RawSuggestion {
    pub kind: String,
    pub term: Option<String>,
    pub content: Option<RawSuggestionContent>,
}

impl<'de> Deserialize<'de> for RawSuggestion {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        wire_struct!(
            #[serde(default, rename_all = "camelCase")]
            struct Obj {
            kind: String = "de_str_or_empty",
            search_term: Option<String> = "de_trimmed",
            display_term: Option<String> = "de_trimmed",
            term: Option<String> = "de_trimmed",
            content: Option<RawSuggestionContent>,
        }
        );
        lenient_visit!(d, RawSuggestion, RawSuggestion::default() => [null, bool, num, seq]
            fn visit_str<E: de::Error>(self, v: &str) -> Result<RawSuggestion, E> {
                let t = v.trim();
                Ok(RawSuggestion { term: (!t.is_empty()).then(|| t.to_string()), ..Default::default() })
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<RawSuggestion, A::Error> {
                let o = Obj::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(RawSuggestion { kind: o.kind, term: o.search_term.or(o.display_term).or(o.term), content: o.content })
            }
        )
    }
}

wire_struct!(
    #[serde(default)]
    pub(crate) struct RawSuggestionsResults {
    pub suggestions: Vec<RawSuggestion> = "de_vec",
}
);
wire_struct!(
    #[serde(default)]
    pub(crate) struct RawSuggestionsEnvelope {
    pub results: Option<RawSuggestionsResults> = "de_opt_map",
    pub suggestions: Vec<RawSuggestion> = "de_vec",
}
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences_skip_null_and_non_object_placeholders() {
        let page: ApiPage<RawResource> = serde_json::from_str(
            r#"{"data":[null,42,"bad",true,[],{"id":"1","type":"songs","relationships":{"artists":{"data":[null,{"id":"a1","attributes":{"name":"Artist"}}]}}}]}"#,
        )
        .expect("page should skip non-objects");
        assert_eq!(page.data.len(), 1);
        assert_eq!(page.data[0].id.as_deref(), Some("1"));
        let artists = &page.data[0].relationships.as_ref().unwrap().artists.data;
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].id.as_deref(), Some("a1"));

        let section: RawSection =
            serde_json::from_str(r#"[null,"skip",{"id":"2","type":"albums"}]"#)
                .expect("bare section should skip non-objects");
        assert_eq!(section.data.len(), 1);
        assert_eq!(section.data[0].id.as_deref(), Some("2"));

        let charts: RawChartsEnvelope = serde_json::from_str(
            r#"{"results":{"songs":[null,1,{"name":"Top","data":[null,{"id":"3","type":"songs"}]}]}}"#,
        )
        .expect("charts should skip non-objects");
        assert_eq!(charts.results[0].1.len(), 1);
        assert_eq!(charts.results[0].1[0].data.len(), 1);
        assert_eq!(charts.results[0].1[0].data[0].id.as_deref(), Some("3"));

        let sugg: RawSuggestionsEnvelope = serde_json::from_str(
            r#"{"results":{"suggestions":[null,"jazz",{"kind":"topResults","content":[null,{"id":"4","type":"artists"}]},{"kind":"topResults","content":{"data":[null,{"id":"5","type":"albums"}]}}]}}"#,
        )
        .expect("suggestions should keep bare terms and skip non-objects");
        let list = &sugg.results.unwrap().suggestions;
        assert_eq!(list[1].term.as_deref(), Some("jazz"));
        assert_eq!(
            list[2].content.as_ref().unwrap().items[0].id.as_deref(),
            Some("4")
        );
        assert_eq!(
            list[3].content.as_ref().unwrap().items[0].id.as_deref(),
            Some("5")
        );

        let sf: ApiPage<RawStorefront> =
            serde_json::from_str(r#"{"data":[null,{"id":"us"}]}"#).unwrap();
        assert_eq!(sf.data.len(), 1);
        assert_eq!(sf.data[0].id.as_deref(), Some("us"));

        let lyrics: ApiPage<RawLyricsItem> =
            serde_json::from_str(r#"{"data":[null,{"attributes":{"ttml":"<tt/>"}}]}"#).unwrap();
        assert_eq!(lyrics.data.len(), 1);
        assert_eq!(lyrics.data[0].attributes.ttml.as_deref(), Some("<tt/>"));
    }
}
