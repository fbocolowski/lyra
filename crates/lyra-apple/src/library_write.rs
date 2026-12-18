//! Add a catalog resource to the signed-in library (`POST /v1/me/library`).

use lyra_core::LibraryAdd;

use crate::{API_BASE, AppleMusic, encode_segment};

impl AppleMusic {
    /// Adds one catalog resource. HTTP 202 (any 2xx) with an empty body is success.
    pub(crate) fn add_catalog_to_library(
        &self,
        kind: LibraryAdd,
        catalog_id: &str,
    ) -> lyra_core::Result<()> {
        self.require_user()?;
        let url = library_add_url(kind, catalog_id)?;
        self.post_api(&url, None)?;
        Ok(())
    }
}

fn query_key(kind: LibraryAdd) -> &'static str {
    match kind {
        LibraryAdd::Song => "ids[songs]",
        LibraryAdd::Album => "ids[albums]",
        LibraryAdd::Playlist => "ids[playlists]",
        LibraryAdd::MusicVideo => "ids[music-videos]",
    }
}

fn library_add_url(kind: LibraryAdd, catalog_id: &str) -> lyra_core::Result<String> {
    let id = catalog_id.trim();
    if id.is_empty() {
        return Err(lyra_core::Error::NotFound);
    }
    Ok(format!(
        "{API_BASE}/v1/me/library?{}={}",
        query_key(kind),
        encode_segment(id)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::{Credentials, LibraryAdd};

    #[test]
    fn library_add_requests_match_the_documented_query() {
        for (kind, id, fixture) in [
            (
                LibraryAdd::Song,
                "907242702",
                "POST https://amp-api.music.apple.com/v1/me/library?ids[songs]=907242702",
            ),
            (
                LibraryAdd::Album,
                "1440935467",
                "POST https://amp-api.music.apple.com/v1/me/library?ids[albums]=1440935467",
            ),
            (
                LibraryAdd::Playlist,
                "pl.f4d106fed2bd41149aaacabb233eb5eb",
                "POST https://amp-api.music.apple.com/v1/me/library?ids[playlists]=pl.f4d106fed2bd41149aaacabb233eb5eb",
            ),
            (
                LibraryAdd::MusicVideo,
                "1444870426",
                "POST https://amp-api.music.apple.com/v1/me/library?ids[music-videos]=1444870426",
            ),
        ] {
            let url = library_add_url(kind, id).unwrap();
            assert_eq!(format!("POST {url}"), fixture);
            assert!(url.starts_with(&crate::absolute_api("/v1/me/library")));
            assert!(
                !url.contains("Bearer")
                    && !url.contains("Media-User-Token")
                    && !url.contains("/v1/me/ratings")
            );
        }
    }

    #[test]
    fn library_add_encodes_the_id_and_rejects_empty() {
        let url = library_add_url(LibraryAdd::Song, "  1&ids[albums]=2  ").unwrap();
        assert_eq!(
            format!("POST {url}"),
            "POST https://amp-api.music.apple.com/v1/me/library?ids[songs]=1%26ids%5Balbums%5D%3D2"
        );
        assert_eq!(url.matches("ids[songs]=").count(), 1);
        assert!(library_add_url(LibraryAdd::Album, "").is_err());
        assert!(library_add_url(LibraryAdd::Playlist, "   ").is_err());
    }

    #[test]
    fn add_does_not_call_the_network_when_signed_out_or_the_id_is_blank() {
        let signed_out = AppleMusic::new(Credentials::default());
        assert!(matches!(
            signed_out.add_catalog_to_library(LibraryAdd::Song, "907242702"),
            Err(lyra_core::Error::Unauthorized)
        ));

        let signed_in = AppleMusic::new(Credentials {
            developer_token: "dev-token".into(),
            media_user_token: "user-token".into(),
            storefront: "us".into(),
        });
        assert!(matches!(
            signed_in.add_catalog_to_library(LibraryAdd::Album, "  "),
            Err(lyra_core::Error::NotFound)
        ));
    }

    #[test]
    fn library_post_refuses_an_off_host_url() {
        let client = AppleMusic::new(Credentials {
            developer_token: "dev-token".into(),
            media_user_token: "user-token".into(),
            storefront: "us".into(),
        });
        let err = client
            .post_api(
                "https://evil.example/v1/me/library?ids[songs]=1&token=secret",
                None,
            )
            .unwrap_err();
        assert!(err.to_string().contains("refused"));
        assert!(!err.to_string().contains("secret"));
    }
}
