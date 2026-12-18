//! Apple Music radio.
//!
//! Documented endpoints (Apple Music API):
//! - `GET /v1/catalog/{storefront}/stations?filter[featured]=apple-music-live-radio`
//! - `GET /v1/catalog/{storefront}/stations?filter[identity]=personal`
//! - `GET /v1/me/recent/radio-stations`
//! - `GET /v1/catalog/{storefront}/station-genres` and
//!   `GET /v1/catalog/{storefront}/station-genres/{id}/stations`
//! - `GET /v1/catalog/{storefront}/stations/{id}`
//! - `GET /v1/catalog/{storefront}/songs/{id}/station`
//! - `GET /v1/catalog/{storefront}/artists/{id}/station`
//!
//! A station's only documented relationship is `radio-show`, not songs. Track stations
//! (`playParams.format = "tracks"`) still have a feed: the web player
//! `POST`s `/v1/me/stations/next-tracks/{id}` with an empty body. Each call moves a
//! server cursor, so there is no offset. The query is `limit=10`,
//! `omit[resource]=autos`, and `include[songs]=artists,albums`
//! ([apple-music-downloader](https://github.com/zhaarey/apple-music-downloader) `GetStationNextTracks`,
//! [amcore](https://github.com/AMDL-Web/amcore-go) `StationNextTracks`,
//! [sona](https://github.com/coredev-uk/sona-go) `NextTracks`). A `GET` is 405.
//! A missing Music User Token is 403, and a live station returns `{"data":[]}`
//! (MusicTUI, probed 2026-08-25).
//!
//! Live stations (`format = "stream"`) are a FairPlay CMAF HLS broadcast.
//! `GET /v1/play/assets?kind=radioStation&keyFormat=web` returns the m3u8 plus
//! a key server at `https://linear.tv.apple.com/v1/radio/streaming-key-delivery`
//! and key URIs `skd://linear/` (the same asset also carries a Widevine
//! certificate). `lyra_player::NativePlayback` decrypts catalog songs only:
//! FairPlay keys are `skd://itunes.apple.com/…` for an adam id, and the native
//! stream/audio pipeline expects a finite, seekable track rather than a sliding
//! live HLS window. Live stations stay on the "not yet playable" hold until
//! that path exists.

use lyra_core::{RadioHome, Station, StationFormat, StationGenre, StationTracks};
use serde_json::Value;

use crate::map::{self, json_str};
use crate::{API_BASE, AppleMusic, first_data, path_id, spawn_inheriting};

const GENRE_CAP: usize = 6;
const GENRE_STATION_LIMIT: &str = "12";

impl AppleMusic {
    pub(crate) fn load_radio(&self) -> lyra_core::Result<RadioHome> {
        let sf = self.storefront()?;
        let signed_in = !self.credentials().media_user_token.is_empty();
        // Run live, personal, recent, and station-genres concurrently (1 RTT instead of 4).
        let (live_res, personal_res, recent_res, genres_res) = std::thread::scope(|s| {
            let personal_h = signed_in.then(|| {
                let sf = &sf;
                spawn_inheriting(s, move || {
                    self.get_query(
                        &format!("/v1/catalog/{sf}/stations"),
                        &[("filter[identity]", "personal")],
                    )
                })
            });
            let recent_h = signed_in.then(|| {
                spawn_inheriting(s, || {
                    self.get_query("/v1/me/recent/radio-stations", &[("limit", "10")])
                })
            });
            let genres_h = {
                let sf = &sf;
                spawn_inheriting(s, move || self.station_genres(sf))
            };
            let live_res = self.get_query(
                &format!("/v1/catalog/{sf}/stations"),
                &[("filter[featured]", "apple-music-live-radio")],
            );
            let personal_res = personal_h.map(|h| {
                h.join().unwrap_or_else(|_| {
                    Err(lyra_core::Error::Other("radio worker panicked".into()))
                })
            });
            let recent_res = recent_h.map(|h| {
                h.join().unwrap_or_else(|_| {
                    Err(lyra_core::Error::Other("radio worker panicked".into()))
                })
            });
            let genres_res = genres_h
                .join()
                .unwrap_or_else(|_| Err(lyra_core::Error::Other("radio worker panicked".into())));
            (live_res, personal_res, recent_res, genres_res)
        });

        let live = map_station_list(&live_res?);
        let personal = match personal_res {
            Some(Err(lyra_core::Error::SessionExpired)) => {
                return Err(lyra_core::Error::SessionExpired);
            }
            Some(Ok(value)) => map_station_list(&value).into_iter().next(),
            _ => None,
        };
        let recent = match recent_res {
            Some(Err(lyra_core::Error::SessionExpired)) => {
                return Err(lyra_core::Error::SessionExpired);
            }
            Some(Ok(value)) => map_station_list(&value),
            _ => Vec::new(),
        };
        let genres = match genres_res {
            Err(lyra_core::Error::SessionExpired) => return Err(lyra_core::Error::SessionExpired),
            Ok(list) => list,
            Err(_) => Vec::new(),
        };
        Ok(RadioHome {
            live,
            personal,
            recent,
            genres,
        })
    }

    pub(crate) fn load_station(&self, id: &str) -> lyra_core::Result<Station> {
        let sf = self.storefront()?;
        let id = path_id(id)?;
        let value = self.get_api(&format!("/v1/catalog/{sf}/stations/{id}"))?;
        first_station(&value)
    }

    pub(crate) fn load_song_station(&self, id: &str) -> lyra_core::Result<Station> {
        self.relationship_station("songs", id)
    }

    pub(crate) fn load_artist_station(&self, id: &str) -> lyra_core::Result<Station> {
        self.relationship_station("artists", id)
    }

    /// MusicKit web creates AutoPlay separately from the catalog song's
    /// radio station. Keep the returned station id for subsequent pages.
    pub(crate) fn create_continuous_station(&self, ids: &[String]) -> lyra_core::Result<String> {
        let data: Vec<_> = ids
            .iter()
            .filter(|id| !id.trim().is_empty())
            .map(|id| {
                let kind = if id.starts_with("i.") {
                    "library-songs"
                } else {
                    "songs"
                };
                serde_json::json!({"id": id, "type": kind})
            })
            .collect();
        if data.is_empty() {
            return Err(lyra_core::Error::NotFound);
        }
        let body = self.post_api(
            "/v1/me/stations/continuous",
            Some(&serde_json::json!({"data": data})),
        )?;
        let response: Value = serde_json::from_slice(&body)
            .map_err(|_| lyra_core::Error::Other("invalid AutoPlay response".into()))?;
        let station = &response["results"]["station"];
        json_str(&station[0]["id"])
            .or_else(|| json_str(&station["data"][0]["id"]))
            .or_else(|| json_str(&station["id"]))
            .ok_or(lyra_core::Error::NotFound)
    }

    /// Next page of a track station. `offset` is ignored: each POST advances the server cursor.
    pub(crate) fn load_station_tracks(
        &self,
        id: &str,
        _offset: usize,
    ) -> lyra_core::Result<StationTracks> {
        self.load_station_page(id, 10)
    }

    pub(crate) fn load_station_page(
        &self,
        id: &str,
        limit: usize,
    ) -> lyra_core::Result<StationTracks> {
        let url = next_tracks_url(id, limit)?;
        if self.credentials().media_user_token.is_empty() {
            return Err(tracks_unavailable());
        }
        match self.post_next_tracks(&url) {
            Ok(value) => {
                let mut page = map_next_tracks(&value);
                for track in &mut page.tracks {
                    track.source = Some(lyra_core::PlaySource::Station(id.into()));
                }
                Ok(page)
            }
            Err(lyra_core::Error::Unauthorized) => Err(tracks_unavailable()),
            Err(err) => Err(err),
        }
    }

    fn post_next_tracks(&self, url: &str) -> lyra_core::Result<Value> {
        let body = self.post_api(url, None)?;
        serde_json::from_slice(&body)
            .map_err(|_| lyra_core::Error::Other("invalid JSON response".into()))
    }

    fn relationship_station(&self, kind: &str, id: &str) -> lyra_core::Result<Station> {
        let sf = self.storefront()?;
        let id = path_id(id)?;
        let value = self.get_api(&format!("/v1/catalog/{sf}/{kind}/{id}/station"))?;
        first_station(&value)
    }

    fn station_genres(&self, sf: &str) -> lyra_core::Result<Vec<StationGenre>> {
        if let Some(cached) = self.cached_station_genres(sf) {
            return Ok(cached);
        }
        let value = self.get_query(
            &format!("/v1/catalog/{sf}/station-genres"),
            &[("include", "stations"), ("limit", "8")],
        )?;
        let mut genres = map_genres(&value);
        let missing: Vec<(usize, String)> = genres
            .iter()
            .enumerate()
            .take(GENRE_CAP)
            .filter(|(_, genre)| genre.stations.is_empty())
            .filter_map(|(idx, genre)| path_id(&genre.id).ok().map(|id| (idx, id)))
            .collect();
        if !missing.is_empty() {
            let fetched: Vec<(usize, lyra_core::Result<Value>)> = std::thread::scope(|s| {
                let handles: Vec<_> = missing
                    .iter()
                    .map(|(idx, id)| {
                        let idx = *idx;
                        let path = format!("/v1/catalog/{sf}/station-genres/{id}/stations");
                        spawn_inheriting(s, move || {
                            (
                                idx,
                                self.get_query(&path, &[("limit", GENRE_STATION_LIMIT)]),
                            )
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for (idx, res) in fetched {
                match res {
                    Ok(page) => genres[idx].stations = map_station_list(&page),
                    Err(lyra_core::Error::SessionExpired) => {
                        return Err(lyra_core::Error::SessionExpired);
                    }
                    Err(_) => {}
                }
            }
        }
        genres.retain(|genre| !genre.name.is_empty());
        if !genres.is_empty() {
            self.cache_station_genres(sf, &genres);
        }
        Ok(genres)
    }
}

/// `limit=10` is the page size used by amcore and apple-music-downloader.
/// `include[songs]` supplies the album and artist ids `map_track` reads.
const NEXT_TRACKS_QUERY: &str = "omit[resource]=autos&include[songs]=artists,albums";

const TRACKS_UNAVAILABLE: &str = "station tracks are not available";

fn tracks_unavailable() -> lyra_core::Error {
    lyra_core::Error::Other(TRACKS_UNAVAILABLE.into())
}

fn next_tracks_url(id: &str, limit: usize) -> lyra_core::Result<String> {
    let id = path_id(id)?;
    let limit = limit.clamp(1, 10);
    Ok(format!(
        "{API_BASE}/v1/me/stations/next-tracks/{id}?limit={limit}&{NEXT_TRACKS_QUERY}"
    ))
}

/// Songs from a next-tracks page. A non-empty page can be followed by another
/// POST; an empty page is the end of the feed. There is no `next` link.
pub(crate) fn map_next_tracks(value: &Value) -> StationTracks {
    let tracks: Vec<lyra_core::Track> = value
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| is_song(item))
        .filter_map(map::map_track)
        .collect();
    StationTracks {
        has_more: !tracks.is_empty(),
        tracks,
    }
}

fn is_song(value: &Value) -> bool {
    matches!(
        value.get("type").and_then(Value::as_str).unwrap_or("songs"),
        "songs" | "library-songs"
    )
}

pub(crate) fn map_station_list(value: &Value) -> Vec<Station> {
    let items = value
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    items.iter().filter_map(map_station).collect()
}

fn first_station(value: &Value) -> lyra_core::Result<Station> {
    map_station(first_data(value)?).ok_or(lyra_core::Error::NotFound)
}

pub(crate) fn map_station(value: &Value) -> Option<Station> {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    if !kind.is_empty() && kind != "stations" {
        return None;
    }
    let id = json_str(&value["id"])?;
    let attrs = &value["attributes"];
    let name = json_str(&attrs["name"])?;
    let is_live = attrs
        .get("isLive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let format = match attrs.pointer("/playParams/format").and_then(Value::as_str) {
        Some("stream") => StationFormat::Stream,
        Some("tracks") => StationFormat::Tracks,
        _ if is_live => StationFormat::Stream,
        _ => StationFormat::Tracks,
    };
    let format = if is_live {
        StationFormat::Stream
    } else {
        format
    };
    let notes = attrs.get("editorialNotes");
    Some(Station {
        id,
        name,
        tagline: notes
            .and_then(|notes| json_str(&notes["tagline"]).or_else(|| json_str(&notes["short"]))),
        editorial_notes: notes.and_then(|notes| {
            json_str(&notes["standard"])
                .or_else(|| json_str(&notes["short"]))
                .map(|text| crate::text::strip_html(&text))
                .filter(|text| !text.is_empty())
        }),
        artwork: attrs.get("artwork").and_then(map::map_artwork),
        is_live,
        format,
        url: json_str(&attrs["url"]),
    })
}

pub(crate) fn map_genres(value: &Value) -> Vec<StationGenre> {
    let Some(items) = value.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            if !kind.is_empty() && kind != "station-genres" && kind != "stationGenres" {
                return None;
            }
            let id = json_str(&item["id"])?;
            let name = json_str(&item["attributes"]["name"]).unwrap_or_default();
            let stations = item
                .pointer("/relationships/stations/data")
                .map(map_station_list_value)
                .unwrap_or_default();
            Some(StationGenre { id, name, stations })
        })
        .collect()
}

fn map_station_list_value(value: &Value) -> Vec<Station> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(map_station).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::{Catalog, Credentials};

    fn fixture(name: &str) -> Value {
        let path = format!("{}/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("{path}: {err}"))
    }

    #[test]
    fn parses_live_personal_recent_and_genres() {
        let live = map_station_list(&fixture("stations-live.json"));
        assert_eq!(live.len(), 2);
        assert_eq!(live[0].name, "Apple Music Country");
        assert!(live[0].is_stream());
        assert_eq!(live[0].format, StationFormat::Stream);
        assert_eq!(
            live[0].tagline.as_deref(),
            Some("Where it sounds like home.")
        );
        assert!(
            live[0]
                .artwork
                .as_ref()
                .is_some_and(|art| art.width == 4320)
        );

        let personal = map_station_list(&fixture("station-personal.json"));
        assert_eq!(personal.len(), 1);
        assert_eq!(personal[0].name, "My Station");
        assert!(!personal[0].is_stream());
        assert_eq!(personal[0].format, StationFormat::Tracks);

        let recent = map_station_list(&fixture("recent-radio.json"));
        assert_eq!(recent[0].id, "ra.1498157166");
        assert!(recent[0].is_live);

        let genres = map_genres(&fixture("station-genres.json"));
        assert_eq!(genres.len(), 1);
        assert_eq!(genres[0].name, "Pop");
        assert_eq!(genres[0].stations.len(), 2);
        assert_eq!(genres[0].stations[0].name, "Pop Station");
        assert!(!genres[0].stations[0].is_stream());

        let created = map_station_list(&fixture("song-station.json"));
        assert_eq!(created[0].id, "ra.123");
        assert_eq!(created[0].format, StationFormat::Tracks);
    }

    #[test]
    fn next_tracks_request_posts_with_no_offset() {
        let url = next_tracks_url("ra.u-abc", 10).unwrap();
        assert_eq!(
            url,
            "https://amp-api.music.apple.com/v1/me/stations/next-tracks/ra.u-abc?limit=10&omit[resource]=autos&include[songs]=artists,albums"
        );
        assert!(!url.contains("offset"));
        assert!(!url.contains("Bearer"));
        assert!(!url.contains("Media-User-Token"));
        let encoded = next_tracks_url("ra/a b", 1).unwrap();
        assert!(encoded.contains("/next-tracks/ra%2Fa%20b?limit=1&"));
        assert!(next_tracks_url("", 10).is_err());
    }

    #[test]
    fn next_tracks_feed_pages_forward_until_empty() {
        let first = map_next_tracks(&fixture("station-next-tracks.json"));
        assert_eq!(first.tracks.len(), 2);
        assert!(first.tracks.iter().all(|track| track.playable()));
        assert!(first.has_more);
        assert_eq!(first.tracks[0].id, "697195462");
        assert_eq!(first.tracks[0].title, "One More Time");
        assert_eq!(first.tracks[0].artist, "Daft Punk");
        assert_eq!(first.tracks[0].album, "Discovery");
        assert_eq!(first.tracks[0].album_id.as_deref(), Some("697194953"));
        assert_eq!(first.tracks[0].artist_id.as_deref(), Some("5468295"));
        assert_eq!(first.tracks[0].duration_ms, 320357);
        assert_eq!(first.tracks[1].id, "617154367");
        assert_eq!(first.tracks[1].title, "Get Lucky");

        let next = map_next_tracks(&fixture("station-next-tracks-next.json"));
        assert_eq!(next.tracks.len(), 1);
        assert!(next.tracks[0].playable());
        assert!(next.has_more);
        assert_eq!(next.tracks[0].id, "1440857781");
        assert_eq!(next.tracks[0].title, "Digital Love");
        assert_ne!(next.tracks[0].id, "i.next");
        assert!(
            first
                .tracks
                .iter()
                .all(|track| track.id != next.tracks[0].id),
            "a refill page is the following batch, not a repeat of the first"
        );

        let done = map_next_tracks(&fixture("station-next-tracks-empty.json"));
        assert!(done.tracks.is_empty());
        assert!(!done.has_more, "an empty page stops the refill");
    }

    #[test]
    fn station_tracks_needs_a_user_and_does_not_fetch_when_signed_out() {
        let api = AppleMusic::new(Credentials::default());
        let err = api.load_station_tracks("ra.1", 40).unwrap_err();
        assert_eq!(err.to_string(), "station tracks are not available");
        let missing = Catalog::station_tracks(&api, "", 0).unwrap_err();
        assert!(matches!(missing, lyra_core::Error::NotFound));
    }
}
