//! Library playlist writes (`POST /v1/me/library/playlists` and `.../tracks`).

use lyra_core::{Playlist, Track};
use serde_json::{Value, json};

use crate::wire::{ApiPage, RawResource};
use crate::{API_BASE, AppleMusic, encode_segment, map};

/// `POST /v1/me/library/playlists`. Description and tracks are omitted when empty.
pub(crate) fn create_library_playlist(
    client: &AppleMusic,
    name: &str,
    description: Option<&str>,
    tracks: &[Track],
) -> lyra_core::Result<Playlist> {
    client.require_user()?;
    let (url, body) = create_request(name, description, tracks)?;
    let posted = client.post_api(&url, Some(&body))?;
    let page: ApiPage<RawResource> = serde_json::from_slice(&posted)
        .map_err(|_| lyra_core::Error::Other("invalid JSON response".into()))?;
    playlist_from_create_response(page, tracks)
}

/// `POST /v1/me/library/playlists/{id}/tracks`. An empty track list does not call.
pub(crate) fn add_playlist_tracks(
    client: &AppleMusic,
    id: &str,
    tracks: &[Track],
) -> lyra_core::Result<()> {
    client.require_user()?;
    let Some((url, body)) = add_request(id, tracks)? else {
        return Ok(());
    };
    client.post_api(&url, Some(&body))?;
    Ok(())
}

fn create_request(
    name: &str,
    description: Option<&str>,
    tracks: &[Track],
) -> lyra_core::Result<(String, Value)> {
    let name = name.trim();
    if name.is_empty() {
        return Err(lyra_core::Error::Other("playlist name is empty".into()));
    }
    let mut attributes = json!({ "name": name });
    if let Some(desc) = description.map(str::trim).filter(|t| !t.is_empty()) {
        attributes["description"] = json!(desc);
    }
    let mut body = json!({ "attributes": attributes });
    let refs = track_refs(tracks);
    if !refs.is_empty() {
        body["relationships"] = json!({ "tracks": { "data": refs } });
    }
    Ok((format!("{API_BASE}/v1/me/library/playlists"), body))
}

/// `None` when every track id is blank: nothing to append, and no request to send.
fn add_request(id: &str, tracks: &[Track]) -> lyra_core::Result<Option<(String, Value)>> {
    let id = id.trim();
    if id.is_empty() {
        return Err(lyra_core::Error::NotFound);
    }
    let refs = track_refs(tracks);
    if refs.is_empty() {
        return Ok(None);
    }
    let url = format!(
        "{API_BASE}/v1/me/library/playlists/{}/tracks",
        encode_segment(id)
    );
    Ok(Some((url, json!({ "data": refs }))))
}

fn track_refs(tracks: &[Track]) -> Vec<Value> {
    tracks
        .iter()
        .filter_map(|track| {
            let id = track.id.trim();
            if id.is_empty() {
                return None;
            }
            let kind = match (id.starts_with("i."), track.is_music_video) {
                (true, true) => "library-music-videos",
                (true, false) => "library-songs",
                (false, true) => "music-videos",
                (false, false) => "songs",
            };
            Some(json!({ "id": id, "type": kind }))
        })
        .collect()
}

fn playlist_from_create_response(
    page: ApiPage<RawResource>,
    tracks: &[Track],
) -> lyra_core::Result<Playlist> {
    let resource = page
        .data
        .into_iter()
        .next()
        .ok_or(lyra_core::Error::NotFound)?;
    let mut playlist =
        map::into_playlist(resource, Vec::new()).ok_or(lyra_core::Error::NotFound)?;
    if playlist.id.trim().is_empty() {
        return Err(lyra_core::Error::NotFound);
    }
    playlist.is_library = true;
    if playlist.tracks.is_empty() {
        playlist.tracks = tracks
            .iter()
            .filter(|track| !track.id.trim().is_empty())
            .cloned()
            .collect();
    }
    Ok(playlist)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::Credentials;

    fn track(id: &str, video: bool) -> Track {
        Track {
            id: id.into(),
            title: "Halo".into(),
            is_music_video: video,
            ..Track::default()
        }
    }

    fn fixture_text(url: &str, body: &Value) -> String {
        format!(
            "POST {url}\n{}",
            serde_json::to_string(body).unwrap_or_default()
        )
    }

    #[test]
    fn create_request_matches_the_fixture_and_carries_no_token() {
        let (url, body) = create_request(
            "Harbour Lights",
            Some("Night drives"),
            &[
                track("907242702", false),
                track("i.4Xk", false),
                track("  ", false),
                track("159468287", true),
            ],
        )
        .unwrap();
        let text = fixture_text(&url, &body);
        assert_eq!(
            text,
            include_str!("../tests/fixtures/create_playlist_request.txt").trim_end()
        );
        assert!(
            !text.contains("Bearer")
                && !text.contains("Media-User-Token")
                && !text.to_lowercase().contains("token")
        );
        let (_, bare) = create_request("  Only Name  ", Some("   "), &[]).unwrap();
        assert_eq!(bare, json!({ "attributes": { "name": "Only Name" } }));
        assert!(create_request("   ", None, &[]).is_err());
    }

    #[test]
    fn add_request_matches_the_fixture_and_encodes_the_id() {
        let (url, body) = add_request(
            "p.RB1AAkGsv74Zkl",
            &[track("907242702", false), track("i.4Xk", false)],
        )
        .unwrap()
        .unwrap();
        let text = fixture_text(&url, &body);
        assert_eq!(
            text,
            include_str!("../tests/fixtures/add_playlist_tracks_request.txt").trim_end()
        );
        assert!(!text.contains("Bearer"));
        let (encoded, _) = add_request("p.a/b", &[track("1", false)]).unwrap().unwrap();
        assert!(encoded.ends_with("/playlists/p.a%2Fb/tracks"));
        assert_eq!(encoded.matches("playlists/").count(), 1);
        assert!(add_request("  ", &[track("1", false)]).is_err());
        assert!(add_request("p.1", &[track("  ", false)]).unwrap().is_none());
    }

    #[test]
    fn create_response_keeps_the_sent_tracks_and_can_edit() {
        let page: ApiPage<RawResource> = serde_json::from_str(include_str!(
            "../tests/fixtures/create_playlist_response.json"
        ))
        .unwrap();
        let playlist = playlist_from_create_response(page, &[track("907242702", false)]).unwrap();
        assert_eq!(playlist.id, "p.RB1AAkGsv74Zkl");
        assert_eq!(playlist.title, "Harbour Lights");
        assert_eq!(playlist.description.as_deref(), Some("Night drives"));
        assert!(playlist.is_library);
        assert!(playlist.can_edit);
        assert_eq!(playlist.date_added.as_deref(), Some("2021-09-30T13:28:29Z"));
        assert_eq!(playlist.tracks.len(), 1);
        assert_eq!(playlist.tracks[0].id, "907242702");
        assert!(matches!(
            playlist_from_create_response(ApiPage::default(), &[]),
            Err(lyra_core::Error::NotFound)
        ));
    }

    #[test]
    fn writes_do_not_call_the_network_when_signed_out_or_unnamed() {
        let signed_out = AppleMusic::new(Credentials::default());
        assert!(matches!(
            create_library_playlist(&signed_out, "Harbour", None, &[]),
            Err(lyra_core::Error::Unauthorized)
        ));
        assert!(matches!(
            add_playlist_tracks(&signed_out, "p.1", &[track("1", false)]),
            Err(lyra_core::Error::Unauthorized)
        ));

        let signed_in = AppleMusic::new(Credentials {
            developer_token: "dev-token".into(),
            media_user_token: "user-token".into(),
            storefront: "us".into(),
        });
        let missing = create_library_playlist(&signed_in, "  ", None, &[]).unwrap_err();
        assert!(missing.to_string().contains("name"));
        assert!(!missing.to_string().contains("user-token"));
        add_playlist_tracks(&signed_in, "p.1", &[]).unwrap();
    }

    #[test]
    fn playlist_post_refuses_an_off_host_url() {
        let client = AppleMusic::new(Credentials {
            developer_token: "dev-token".into(),
            media_user_token: "user-token".into(),
            storefront: "us".into(),
        });
        let err = client
            .post_api(
                "https://evil.example/v1/me/library/playlists?token=secret",
                Some(&json!({})),
            )
            .unwrap_err();
        assert!(err.to_string().contains("refused"));
        assert!(!err.to_string().contains("secret"));
        assert!(!err.to_string().contains("user-token"));
    }
}
