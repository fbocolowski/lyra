//! Apple Music catalog lookup: song metadata and its enhanced-HLS master URL.

use lyra_core::{MusicalKey, SongAnalysis};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Error, Result};

const MAX_BODY_BYTES: u64 = 4 << 20;
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Song {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    /// Enhanced-HLS master playlist URL; `None` when the song is not streamable.
    pub enhanced_hls: Option<String>,
    pub audio_traits: Vec<String>,
}

impl Song {
    pub fn lossless(&self) -> bool {
        self.has_trait("lossless") || self.hi_res()
    }

    pub fn hi_res(&self) -> bool {
        self.has_trait("hi-res-lossless")
    }

    pub fn atmos(&self) -> bool {
        self.has_trait("atmos") || self.has_trait("spatial") || self.has_trait("dolby-atmos")
    }

    fn has_trait(&self, name: &str) -> bool {
        self.audio_traits.iter().any(|t| t == name)
    }
}

/// GET https://amp-api.music.apple.com/v1/catalog/{storefront}/songs/{id}?extend=extendedAssetUrls
pub fn song(
    agent: &ureq::Agent,
    developer_token: &str,
    media_user_token: &str,
    storefront: &str,
    id: &str,
) -> Result<Song> {
    let body = get_song(
        agent,
        developer_token,
        media_user_token,
        storefront,
        id,
        "extend=extendedAssetUrls",
    )?;
    parse_song(id, &body)
}

/// The beats, bars, phrases, singing, keys and loudness Apple's own AutoMix plans with. `None`
/// when Apple has not analysed the song.
pub fn analysis(
    agent: &ureq::Agent,
    developer_token: &str,
    media_user_token: &str,
    storefront: &str,
    id: &str,
) -> Result<Option<SongAnalysis>> {
    let body = get_song(
        agent,
        developer_token,
        media_user_token,
        storefront,
        id,
        "include=audio-analysis,flexml-analysis&extend=supportsSmartTransitions\
         &extend[audio-analysis]=fades,loudnessCurve",
    )?;
    parse_analysis(&body)
}

fn get_song(
    agent: &ureq::Agent,
    developer_token: &str,
    media_user_token: &str,
    storefront: &str,
    id: &str,
    query: &str,
) -> Result<Vec<u8>> {
    let storefront = storefront.to_ascii_lowercase();
    if storefront.len() != 2 || !storefront.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(Error::Catalog("invalid storefront".into()));
    }
    if id.is_empty() || id.len() > 32 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Catalog("invalid song id".into()));
    }
    if developer_token.is_empty() || !header_safe(developer_token) {
        return Err(Error::Catalog("invalid developer token".into()));
    }
    if !header_safe(media_user_token) {
        return Err(Error::Catalog("invalid media-user-token".into()));
    }
    let url = format!("https://amp-api.music.apple.com/v1/catalog/{storefront}/songs/{id}?{query}");
    crate::retry("catalog request", || {
        fetch_song(
            agent,
            &url,
            developer_token,
            media_user_token,
            id,
            &storefront,
        )
    })
}

fn fetch_song(
    agent: &ureq::Agent,
    url: &str,
    developer_token: &str,
    media_user_token: &str,
    id: &str,
    storefront: &str,
) -> Result<Vec<u8>> {
    let mut request = agent
        .get(url)
        .header("Authorization", &format!("Bearer {developer_token}"))
        .header("Origin", "https://music.apple.com")
        .header("Referer", "https://music.apple.com/")
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json");
    if !media_user_token.is_empty() {
        request = request.header("Media-User-Token", media_user_token);
    }
    // Agents built with http_status_as_error(true) report the status as an error.
    let mut response = match request.call() {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(status)) => return Err(status_error(status, id, storefront)),
        Err(e) => return Err(e.into()),
    };
    match response.status().as_u16() {
        200 => {}
        status => return Err(status_error(status, id, storefront)),
    }
    Ok(response
        .body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES)
        .read_to_vec()?)
}

fn status_error(status: u16, id: &str, storefront: &str) -> Error {
    match status {
        401 | 403 => Error::Catalog("unauthorized".into()),
        404 => Error::SongUnavailable(format!("song {id} in storefront {storefront}")),
        status => Error::Status(status),
    }
}

fn parse_song(id: &str, body: &[u8]) -> Result<Song> {
    let json: Value =
        serde_json::from_slice(body).map_err(|_| Error::Catalog("invalid JSON response".into()))?;
    let Some(data) = json.get("data").and_then(|d| d.get(0)) else {
        return Err(Error::SongUnavailable(format!(
            "song {id} not in catalog response"
        )));
    };
    let attrs = data
        .get("attributes")
        .filter(|a| a.is_object())
        .ok_or_else(|| Error::Catalog("song without attributes".into()))?;
    if !attrs["playParams"].is_object() {
        return Err(Error::SongUnavailable(id.to_string()));
    }
    let text = |key| {
        attrs
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Ok(Song {
        id: data
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_owned(),
        name: text("name"),
        artist: text("artistName"),
        album: text("albumName"),
        duration_ms: attrs
            .get("durationInMillis")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        enhanced_hls: attrs
            .pointer("/extendedAssetUrls/enhancedHls")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
            .map(str::to_owned),
        audio_traits: attrs
            .get("audioTraits")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// Apple scores every beat for structure. From here up, a beat starts a phrase or a section.
const PHRASE_SCORE: f64 = 600.0;
/// A song with fewer beats than this has no pulse to work with.
const MIN_BEATS: usize = 8;

fn parse_analysis(body: &[u8]) -> Result<Option<SongAnalysis>> {
    let json: Value =
        serde_json::from_slice(body).map_err(|_| Error::Catalog("invalid JSON response".into()))?;
    let Some(song) = json.pointer("/data/0") else {
        return Ok(None);
    };
    let related = |name: &str| song.pointer(&format!("/relationships/{name}/data/0/attributes"));
    let Some(audio) = related("audio-analysis") else {
        return Ok(None);
    };
    let secs = |v: &Value| v.as_f64().map(|ms| ms / 1000.0);
    let numbers = |v: Option<&Value>| -> Vec<f64> {
        let list = v.and_then(Value::as_array);
        list.map(|l| l.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default()
    };
    let times = |at: &str| -> Vec<f64> {
        let ms = numbers(audio.pointer(at));
        ms.into_iter().map(|ms| ms / 1000.0).collect()
    };
    let span = |v: &Value| {
        let from = secs(&v["startInMilliseconds"])?;
        let to = secs(&v["endInMilliseconds"])?;
        (to > from).then_some((from, to))
    };
    let key = |at: &str| {
        let key = audio.pointer(at)?;
        MusicalKey::parse(key["tonic"].as_str()?, key["mode"].as_str()?)
    };

    let beats = times("/beats/beatsInMilliseconds");
    let bars = times("/beats/barsInMilliseconds");
    let events = related("flexml-analysis").map(|flex| {
        let at = numbers(flex.pointer("/videoEvents/timeInSeconds"));
        let score = numbers(flex.pointer("/videoEvents/score"));
        at.into_iter().zip(score)
    });
    // Marks are rounded differently from beats, so take the bar each one means.
    let phrases = events
        .into_iter()
        .flatten()
        .filter(|&(_, score)| score >= PHRASE_SCORE)
        .filter_map(|(at, _)| bars.iter().copied().find(|bar| (bar - at).abs() < 0.12))
        .collect();
    let has_pulse = beats.len() >= MIN_BEATS && beats.is_sorted() && bars.is_sorted();
    Ok(Some(SongAnalysis {
        mixable: song
            .pointer("/attributes/supportsSmartTransitions")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        duration: song
            .pointer("/attributes/durationInMillis")
            .and_then(secs)
            .unwrap_or(0.0),
        beats: if has_pulse { beats } else { Vec::new() },
        bars: if has_pulse { bars } else { Vec::new() },
        phrases: if has_pulse { phrases } else { Vec::new() },
        vocals: audio["vocalActivity"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| {
                matches!(
                    v["strength"].as_str(),
                    Some("medium" | "high" | "very-high")
                )
            })
            .filter_map(span)
            .collect(),
        loudness: numbers(audio.pointer("/loudnessCurve/value"))
            .into_iter()
            .map(|db| db as f32)
            .collect(),
        fade_out: audio.pointer("/fades/fadeOut").and_then(span),
        key_start: key("/key/beginning"),
        key_end: key("/key/ending"),
    }))
}

/// Visible ASCII only, so a token can never break or inject a header.
pub(crate) fn header_safe(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_graphic())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SONG: &str = r#"{"data":[{"id":"1440833098","type":"songs","attributes":{
        "playParams":{"id":"1440833098","kind":"song"},"name":"Song","artistName":"Artist","albumName":"Album","durationInMillis":245123,
        "audioTraits":["atmos","lossless","hi-res-lossless","lossy-stereo","spatial"],
        "extendedAssetUrls":{"plus":"https://x/p.m3u8","enhancedHls":"https://aod.itunes.apple.com/P/m.m3u8"}}}]}"#;

    #[test]
    fn maps_catalog_json() {
        let s = parse_song("1", SONG.as_bytes()).unwrap();
        assert_eq!(
            s,
            Song {
                id: "1440833098".into(),
                name: "Song".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                duration_ms: 245123,
                enhanced_hls: Some("https://aod.itunes.apple.com/P/m.m3u8".into()),
                audio_traits: [
                    "atmos",
                    "lossless",
                    "hi-res-lossless",
                    "lossy-stereo",
                    "spatial"
                ]
                .map(String::from)
                .into(),
            }
        );
        assert!(s.lossless() && s.hi_res());
    }

    #[test]
    fn maps_the_analysis_automix_plans_with() {
        let beats: Vec<u32> = (0..12).map(|i| 100 + i * 500).collect();
        let body = serde_json::json!({"data": [{"attributes": {
            "durationInMillis": 201_570, "supportsSmartTransitions": true
        }, "relationships": {
            "audio-analysis": {"data": [{"attributes": {
                "beats": {"beatsInMilliseconds": beats, "barsInMilliseconds": [100, 2100, 4100]},
                "fades": {"fadeOut": {"startInMilliseconds": 194_240, "endInMilliseconds": 201_280}},
                "key": {"beginning": {"tonic": "F", "mode": "minor"}, "ending": {"tonic": "C", "mode": "minor"}},
                "loudnessCurve": {"value": [-18.5, -12, -11.1]},
                "vocalActivity": [
                    {"startInMilliseconds": 0, "endInMilliseconds": 900, "strength": "very-low"},
                    {"startInMilliseconds": 2000, "endInMilliseconds": 3000, "strength": "very-high"}
                ]
            }}]},
            "flexml-analysis": {"data": [{"attributes": {
                "videoEvents": {"timeInSeconds": [0.1, 0.6, 4.08], "score": [875, 200, 650]}
            }}]}
        }}]});
        let a = parse_analysis(body.to_string().as_bytes())
            .unwrap()
            .unwrap();
        assert!(a.mixable);
        assert_eq!(a.duration, 201.57);
        assert_eq!((a.beats.len(), a.beats[1]), (12, 0.6));
        assert_eq!(a.bars, [0.1, 2.1, 4.1]);
        assert_eq!(a.phrases, [0.1, 4.1]);
        assert_eq!(a.vocals, [(2.0, 3.0)]);
        assert_eq!(a.fade_out, Some((194.24, 201.28)));
        assert_eq!(a.loudness.len(), 3);
        assert_eq!(a.key_end, MusicalKey::parse("C", "minor"));

        let refused =
            br#"{"data":[{"attributes":{"supportsSmartTransitions":false},"relationships":
            {"audio-analysis":{"data":[{"attributes":{}}]}}}]}"#;
        assert!(!parse_analysis(refused).unwrap().unwrap().mixable);
        for missing in [&br#"{"data":[]}"#[..], br#"{"data":[{"attributes":{}}]}"#] {
            assert_eq!(parse_analysis(missing).unwrap(), None);
        }
    }

    #[test]
    fn traits_decide_lossless_and_hi_res() {
        let with = |traits: &[&str]| Song {
            id: String::new(),
            name: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            enhanced_hls: None,
            audio_traits: traits.iter().map(|t| t.to_string()).collect(),
        };
        assert!(with(&["lossless"]).lossless() && !with(&["lossless"]).hi_res());
        assert!(with(&["hi-res-lossless"]).lossless() && with(&["hi-res-lossless"]).hi_res());
        assert!(!with(&["lossy-stereo", "atmos"]).lossless());
        assert!(with(&["lossy-stereo", "atmos"]).atmos());
        assert!(with(&["spatial"]).atmos());
        assert!(with(&["dolby-atmos"]).atmos());
        assert!(!with(&["lossless"]).atmos());
        assert!(!with(&[]).lossless());
    }

    #[test]
    fn sparse_and_missing_fields() {
        let s = parse_song(
            "42",
            br#"{"data":[{"attributes":{"name":"Only","playParams":{"id":"42","kind":"song"}}}]}"#,
        )
        .unwrap();
        assert_eq!(
            (s.id.as_str(), s.name.as_str(), s.duration_ms),
            ("42", "Only", 0)
        );
        assert!(s.enhanced_hls.is_none() && s.audio_traits.is_empty() && !s.lossless());
        let empty_url = r#"{"data":[{"attributes":{"playParams":{"id":"1","kind":"song"},"extendedAssetUrls":{"enhancedHls":""}}}]}"#;
        assert!(
            parse_song("1", empty_url.as_bytes())
                .unwrap()
                .enhanced_hls
                .is_none()
        );
    }

    #[test]
    fn bad_responses_are_errors() {
        assert!(matches!(
            status_error(404, "1", "us"),
            Error::SongUnavailable(_)
        ));
        for body in [
            &br#"{"data":[{"attributes":{"name":"Removed"}}]}"#[..],
            br#"{"data":[]}"#,
            br#"{}"#,
        ] {
            assert!(matches!(
                parse_song("1", body),
                Err(Error::SongUnavailable(_))
            ));
        }
        for body in [&br#"{"data":[{"id":"1"}]}"#[..], b"not json"] {
            assert!(matches!(parse_song("1", body), Err(Error::Catalog(_))));
        }
    }

    #[test]
    fn validates_input_before_any_request() {
        let agent = crate::agent();
        for (dev, mut_tok, sf, id) in [
            ("t", "", "usa", "1"),
            ("t", "", "u1", "1"),
            ("t", "", "", "1"),
            ("t", "", "us", ""),
            ("t", "", "us", "12a"),
            ("t", "", "us", "1/../2"),
            ("t", "", "us", "1?x=1"),
            ("", "", "us", "1"),
            ("t\r\nX: y", "", "us", "1"),
            ("t", "m\n", "us", "1"),
        ] {
            assert!(matches!(
                song(&agent, dev, mut_tok, sf, id),
                Err(Error::Catalog(_))
            ));
        }
    }
}
