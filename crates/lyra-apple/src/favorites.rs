//! Signed-in catalog favorites.
//!
//! Documented add call (prefer this over legacy `/v1/me/ratings`):
//! `POST /v1/me/favorites?ids[songs]={id}` → 202 Accepted, empty body.
//! <https://developer.apple.com/documentation/applemusicapi/add-resource-to-favorites>
//!
//! The published Apple Music API index has no favorites read or remove endpoint,
//! so favorite state cannot be queried here and `favorite: false` is rejected
//! instead of falling back to ratings. The query key is the resource-typed `ids`
//! form used by the sibling library add (`ids[albums]=…`) and by
//! `ids[songs]` on the multi-resource catalog fetch. This client sends that path
//! to `amp-api.music.apple.com`, the host the rest of the crate already allows.

use crate::{API_BASE, AppleMusic, encode_segment};

/// Request that [`AppleMusic::set_favorite_song`] sends. Built without I/O so tests
/// can pin the fixture and never touch a library or a token.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FavoriteSongRequest {
    method: &'static str,
    url: String,
}

impl FavoriteSongRequest {
    #[cfg(test)]
    fn fixture_line(&self) -> String {
        format!("{} {}", self.method, self.url)
    }
}

impl AppleMusic {
    /// Adds a catalog song to the signed-in user's favorites.
    ///
    /// `favorite: true` posts `ids[songs]` to `/v1/me/favorites` and treats HTTP 202
    /// (any 2xx) with an empty body as success. `favorite: false` returns an error:
    /// Apple documents no unfavorite call on this resource. There is also no
    /// documented favorites read, so a favorite-id query is not provided.
    pub fn set_favorite_song(&self, catalog_id: &str, favorite: bool) -> lyra_core::Result<()> {
        let request = favorite_song_request(catalog_id)?;
        self.require_user()?;
        if !favorite {
            return Err(lyra_core::Error::Other(
                "unfavorite is not in the public Apple Music favorites API".into(),
            ));
        }
        self.post_favorite(&request)
    }
}

fn favorite_song_request(catalog_id: &str) -> lyra_core::Result<FavoriteSongRequest> {
    let id = catalog_id.trim();
    if id.is_empty() || lyra_core::is_library_song_id(id) {
        return Err(lyra_core::Error::NotFound);
    }
    let encoded = encode_segment(id);
    Ok(FavoriteSongRequest {
        method: "POST",
        url: format!("{API_BASE}/v1/me/favorites?ids[songs]={encoded}"),
    })
}

impl AppleMusic {
    fn post_favorite(&self, request: &FavoriteSongRequest) -> lyra_core::Result<()> {
        if request.method != "POST" {
            return Err(lyra_core::Error::Other("refused favorites request".into()));
        }
        let _body = self.post_api(&request.url, None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppleMusic;
    use lyra_core::{Catalog, Credentials};

    const FAVORITE_SONG_FIXTURE: &str =
        "POST https://amp-api.music.apple.com/v1/me/favorites?ids[songs]=907242702";

    #[test]
    fn favorite_song_request_matches_fixture() {
        let request = favorite_song_request("907242702").unwrap();
        assert_eq!(request.fixture_line(), FAVORITE_SONG_FIXTURE);
        assert_eq!(request.method, "POST");
        assert!(
            request
                .url
                .starts_with(&crate::absolute_api("/v1/me/favorites"))
        );
        assert!(request.url.contains("ids[songs]=907242702"));
        assert!(!request.url.contains("/v1/me/ratings"));
        assert!(!request.fixture_line().contains("Bearer"));
        assert!(!request.fixture_line().contains("Media-User-Token"));
    }

    #[test]
    fn favorite_song_request_encodes_the_id_and_rejects_empty() {
        let request = favorite_song_request("  1&ids[albums]=2  ").unwrap();
        assert_eq!(
            request.fixture_line(),
            "POST https://amp-api.music.apple.com/v1/me/favorites?ids[songs]=1%26ids%5Balbums%5D%3D2"
        );
        assert_eq!(request.url.matches("ids[songs]=").count(), 1);
        assert!(favorite_song_request("").is_err());
        assert!(favorite_song_request("   ").is_err());
    }

    #[test]
    fn set_favorite_does_not_call_the_network_when_signed_out_or_unfavoriting() {
        let signed_out = AppleMusic::new(Credentials::default());
        let err = signed_out.set_favorite_song("907242702", true).unwrap_err();
        assert!(matches!(err, lyra_core::Error::Unauthorized));

        let signed_in = AppleMusic::new(Credentials {
            developer_token: "dev-token".into(),
            media_user_token: "user-token".into(),
            storefront: "us".into(),
        });
        let err = signed_in.set_favorite_song("907242702", false).unwrap_err();
        assert!(
            err.to_string().contains("unfavorite"),
            "unexpected error: {err}"
        );
        let missing = signed_in.set_favorite_song("  ", true).unwrap_err();
        assert!(matches!(missing, lyra_core::Error::NotFound));
    }

    #[test]
    fn catalog_lyrics_and_favorites_reject_an_upload_before_requests() {
        let client = AppleMusic::new(Credentials::default());
        assert!(matches!(
            client.lyrics("i.Uploaded"),
            Err(lyra_core::Error::NotFound)
        ));
        assert!(matches!(
            client.set_favorite_song("i.Uploaded", true),
            Err(lyra_core::Error::NotFound)
        ));
        assert!(matches!(
            favorite_song_request(" i.Uploaded "),
            Err(lyra_core::Error::NotFound)
        ));
    }

    #[test]
    fn favorites_post_refuses_an_off_host_url() {
        let client = AppleMusic::new(Credentials {
            developer_token: "dev-token".into(),
            media_user_token: "user-token".into(),
            storefront: "us".into(),
        });
        let stolen = FavoriteSongRequest {
            method: "POST",
            url: "https://evil.example/v1/me/favorites?ids[songs]=1&token=secret".into(),
        };
        let err = client.post_favorite(&stolen).unwrap_err();
        assert!(err.to_string().contains("refused"));
        assert!(!err.to_string().contains("secret"));
    }
}
