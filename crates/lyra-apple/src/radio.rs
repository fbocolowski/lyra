//! Apple Music radio and track-format station feeds.

use lyra_core::{RadioHome, Station, StationFormat, StationGenre, StationTracks};
use serde_json::Value;

use crate::map::{self, json_str};
use crate::wire::{ApiPage, RawResource};
use crate::{API_BASE, AppleMusic, path_id, spawn_inheriting};

const GENRE_CAP: usize = 6;
const GENRE_STATION_LIMIT: &str = "12";
const NEXT_TRACKS_QUERY: &str = "omit[resource]=autos&include[songs]=artists,albums";
const TRACKS_UNAVAILABLE: &str = "station tracks are not available";

impl AppleMusic {
    pub(crate) fn load_radio(&self) -> lyra_core::Result<RadioHome> {
        let sf = self.storefront()?;
        let signed_in = self.is_signed_in();
        let (live_res, personal_res, recent_res, genres_res) = std::thread::scope(|s| {
            let personal_h = signed_in.then(|| {
                let sf = &sf;
                spawn_inheriting(s, move || {
                    self.get_query_typed::<ApiPage<RawResource>>(
                        &format!("/v1/catalog/{sf}/stations"),
                        &[("filter[identity]", "personal")],
                    )
                })
            });
            let recent_h = signed_in.then(|| {
                spawn_inheriting(s, || {
                    self.get_query_typed::<ApiPage<RawResource>>(
                        "/v1/me/recent/radio-stations",
                        &[("limit", "10")],
                    )
                })
            });
            let genres_h = {
                let sf = &sf;
                spawn_inheriting(s, move || self.station_genres(sf))
            };
            let live_res = self.get_query_typed::<ApiPage<RawResource>>(
                &format!("/v1/catalog/{sf}/stations"),
                &[("filter[featured]", "apple-music-live-radio")],
            );
            fn join_err<T>(_: Box<dyn std::any::Any + Send>) -> lyra_core::Result<T> {
                Err(lyra_core::Error::Other("radio worker panicked".into()))
            }
            (
                live_res,
                personal_h.map(|h| h.join().unwrap_or_else(join_err)),
                recent_h.map(|h| h.join().unwrap_or_else(join_err)),
                genres_h.join().unwrap_or_else(join_err),
            )
        });

        let live = into_station_list(live_res?);
        let personal = match personal_res {
            Some(Err(lyra_core::Error::SessionExpired)) => {
                return Err(lyra_core::Error::SessionExpired);
            }
            Some(Ok(page)) => into_station_list(page).into_iter().next(),
            _ => None,
        };
        let recent = match recent_res {
            Some(Err(lyra_core::Error::SessionExpired)) => {
                return Err(lyra_core::Error::SessionExpired);
            }
            Some(Ok(page)) => into_station_list(page),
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
        let page: ApiPage<RawResource> =
            self.get_api_typed(&format!("/v1/catalog/{sf}/stations/{id}"))?;
        first_station(page)
    }

    pub(crate) fn load_song_station(&self, id: &str) -> lyra_core::Result<Station> {
        self.relationship_station("songs", id)
    }

    pub(crate) fn load_artist_station(&self, id: &str) -> lyra_core::Result<Station> {
        self.relationship_station("artists", id)
    }

    /// MusicKit web creates AutoPlay separately from the catalog song's radio station.
    pub(crate) fn create_continuous_station(
        &self,
        ids: &[String],
        container: Option<&lyra_core::AutoplayContainer>,
    ) -> lyra_core::Result<String> {
        let data = continuous_seeds(ids, container);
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
        if !self.is_signed_in() {
            return Err(tracks_unavailable());
        }
        match self.post_api(&url, None) {
            Ok(body) => {
                let parsed: ApiPage<RawResource> = serde_json::from_slice(&body)
                    .map_err(|_| lyra_core::Error::Other("invalid JSON response".into()))?;
                let mut page = into_next_tracks(parsed);
                for track in &mut page.tracks {
                    track.source = Some(lyra_core::PlaySource::Station(id.into()));
                }
                Ok(page)
            }
            Err(lyra_core::Error::Unauthorized) => Err(tracks_unavailable()),
            Err(err) => Err(err),
        }
    }

    fn relationship_station(&self, kind: &str, id: &str) -> lyra_core::Result<Station> {
        let sf = self.storefront()?;
        let id = path_id(id)?;
        let page: ApiPage<RawResource> =
            self.get_api_typed(&format!("/v1/catalog/{sf}/{kind}/{id}/station"))?;
        first_station(page)
    }

    fn station_genres(&self, sf: &str) -> lyra_core::Result<Vec<StationGenre>> {
        if let Some(cached) = self.cached_station_genres(sf) {
            return Ok(cached);
        }
        let page: ApiPage<RawResource> = self.get_query_typed(
            &format!("/v1/catalog/{sf}/station-genres"),
            &[("include", "stations"), ("limit", "8")],
        )?;
        let mut genres = into_genres(page);
        let missing: Vec<(usize, String)> = genres
            .iter()
            .enumerate()
            .take(GENRE_CAP)
            .filter(|(_, g)| g.stations.is_empty())
            .filter_map(|(idx, g)| path_id(&g.id).ok().map(|id| (idx, id)))
            .collect();
        if !missing.is_empty() {
            let fetched: Vec<(usize, lyra_core::Result<ApiPage<RawResource>>)> =
                std::thread::scope(|s| {
                    let handles: Vec<_> = missing
                        .iter()
                        .map(|(idx, id)| {
                            let idx = *idx;
                            let path = format!("/v1/catalog/{sf}/station-genres/{id}/stations");
                            spawn_inheriting(s, move || {
                                (
                                    idx,
                                    self.get_query_typed(&path, &[("limit", GENRE_STATION_LIMIT)]),
                                )
                            })
                        })
                        .collect();
                    handles.into_iter().filter_map(|h| h.join().ok()).collect()
                });
            for (idx, res) in fetched {
                match res {
                    Ok(page) => genres[idx].stations = into_station_list(page),
                    Err(lyra_core::Error::SessionExpired) => {
                        return Err(lyra_core::Error::SessionExpired);
                    }
                    Err(_) => {}
                }
            }
        }
        genres.retain(|g| !g.name.is_empty());
        if !genres.is_empty() {
            self.cache_station_genres(sf, &genres);
        }
        Ok(genres)
    }
}

fn tracks_unavailable() -> lyra_core::Error {
    lyra_core::Error::Other(TRACKS_UNAVAILABLE.into())
}

/// The seed songs, each with the album or playlist they were played from, as MusicKit sends them.
fn continuous_seeds(
    ids: &[String],
    container: Option<&lyra_core::AutoplayContainer>,
) -> Vec<Value> {
    let meta = container.map(|from| {
        let mut fields = serde_json::json!({"id": from.id});
        if let Some(kind) = from.kind {
            fields["type"] = kind.into();
        }
        serde_json::json!({"container": fields})
    });
    ids.iter()
        .filter(|id| !id.trim().is_empty())
        .map(|id| {
            let kind = if id.starts_with("i.") {
                "library-songs"
            } else {
                "songs"
            };
            let mut seed = serde_json::json!({"id": id, "type": kind});
            if let Some(meta) = &meta {
                seed["meta"] = meta.clone();
            }
            seed
        })
        .collect()
}

fn next_tracks_url(id: &str, limit: usize) -> lyra_core::Result<String> {
    let id = path_id(id)?;
    let limit = limit.clamp(1, 10);
    Ok(format!(
        "{API_BASE}/v1/me/stations/next-tracks/{id}?limit={limit}&{NEXT_TRACKS_QUERY}"
    ))
}

fn into_next_tracks(page: ApiPage<RawResource>) -> StationTracks {
    let tracks: Vec<lyra_core::Track> = page
        .data
        .into_iter()
        .filter(|item| {
            item.kind.is_empty() || matches!(item.kind.as_str(), "songs" | "library-songs")
        })
        .filter_map(map::into_track)
        .collect();
    StationTracks {
        has_more: !tracks.is_empty(),
        tracks,
    }
}

fn into_station_list(page: ApiPage<RawResource>) -> Vec<Station> {
    page.data.into_iter().filter_map(into_station).collect()
}

fn first_station(page: ApiPage<RawResource>) -> lyra_core::Result<Station> {
    page.data
        .into_iter()
        .next()
        .and_then(into_station)
        .ok_or(lyra_core::Error::NotFound)
}

pub(crate) fn into_station(res: RawResource) -> Option<Station> {
    if !res.kind.is_empty() && res.kind != "stations" {
        return None;
    }
    let id = res.id?;
    let mut attrs = res.attributes?;
    let name = attrs.name.take()?;
    let is_live = attrs.is_live;
    let format = if is_live {
        StationFormat::Stream
    } else {
        match attrs.play_params.as_ref().map(|p| p.format.as_str()) {
            Some("stream") => StationFormat::Stream,
            _ => StationFormat::Tracks,
        }
    };
    let notes = attrs.editorial_notes.take();
    let tagline = notes
        .as_ref()
        .and_then(|n| n.tagline.as_ref().or(n.short.as_ref()).cloned());
    let editorial_notes = notes
        .and_then(|n| n.standard.or(n.short))
        .map(|text| crate::text::strip_html(&text))
        .filter(|text| !text.is_empty());
    Some(Station {
        id,
        name,
        tagline,
        editorial_notes,
        artwork: attrs.artwork.take().and_then(map::into_artwork),
        is_live,
        format,
        url: attrs.url.take(),
    })
}

fn into_genres(page: ApiPage<RawResource>) -> Vec<StationGenre> {
    page.data
        .into_iter()
        .filter_map(|item| {
            if !item.kind.is_empty()
                && item.kind != "station-genres"
                && item.kind != "stationGenres"
            {
                return None;
            }
            let id = item.id?;
            let name = item.attributes.and_then(|a| a.name).unwrap_or_default();
            let stations = item
                .relationships
                .map(|r| {
                    r.stations
                        .data
                        .into_iter()
                        .filter_map(into_station)
                        .collect()
                })
                .unwrap_or_default();
            Some(StationGenre { id, name, stations })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::{Catalog, Credentials};

    fn fixture(name: &str) -> ApiPage<RawResource> {
        let path = format!("{}/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("{path}: {err}"))
    }

    #[test]
    fn parses_live_personal_recent_and_genres() {
        let live = into_station_list(fixture("stations-live.json"));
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

        let personal = into_station_list(fixture("station-personal.json"));
        assert_eq!(personal.len(), 1);
        assert_eq!(personal[0].name, "My Station");
        assert!(!personal[0].is_stream());
        assert_eq!(personal[0].format, StationFormat::Tracks);

        let recent = into_station_list(fixture("recent-radio.json"));
        assert_eq!(recent[0].id, "ra.1498157166");
        assert!(recent[0].is_live);

        let genres = into_genres(fixture("station-genres.json"));
        assert_eq!(genres.len(), 1);
        assert_eq!(genres[0].name, "Pop");
        assert_eq!(genres[0].stations.len(), 2);
        assert_eq!(genres[0].stations[0].name, "Pop Station");
        assert!(!genres[0].stations[0].is_stream());

        let created = into_station_list(fixture("song-station.json"));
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
    fn autoplay_seeds_name_the_album_or_playlist_they_came_from() {
        let ids = ["1".to_string(), " ".into(), "i.Upload".into()];
        let from = |id: &str, kind| lyra_core::AutoplayContainer {
            id: id.into(),
            kind,
        };
        let playlist = serde_json::json!({"container": {"id": "p.1", "type": "library-playlists"}});
        assert_eq!(
            continuous_seeds(&ids, Some(&from("p.1", Some("library-playlists")))),
            [
                serde_json::json!({"id": "1", "type": "songs", "meta": playlist}),
                serde_json::json!({"id": "i.Upload", "type": "library-songs", "meta": playlist}),
            ]
        );
        assert_eq!(
            continuous_seeds(&ids[..1], Some(&from("1", None))),
            [serde_json::json!({"id": "1", "type": "songs", "meta": {"container": {"id": "1"}}})]
        );
        assert_eq!(
            continuous_seeds(&ids[..1], None),
            [serde_json::json!({"id": "1", "type": "songs"})]
        );
    }

    #[test]
    fn next_tracks_feed_pages_forward_until_empty() {
        let first = into_next_tracks(fixture("station-next-tracks.json"));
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

        let next = into_next_tracks(fixture("station-next-tracks-next.json"));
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
                .all(|track| track.id != next.tracks[0].id)
        );

        let done = into_next_tracks(fixture("station-next-tracks-empty.json"));
        assert!(done.tracks.is_empty());
        assert!(!done.has_more);
    }

    #[test]
    fn station_tracks_needs_a_user_and_does_not_fetch_when_signed_out() {
        let api = AppleMusic::new(Credentials::default());
        assert_eq!(
            api.load_station_tracks("ra.1", 40).unwrap_err().to_string(),
            "station tracks are not available"
        );
        assert!(matches!(
            Catalog::station_tracks(&api, "", 0).unwrap_err(),
            lyra_core::Error::NotFound
        ));
    }
}
