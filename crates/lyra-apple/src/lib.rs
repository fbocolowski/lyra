//! Apple Music catalog client over blocking [`ureq`].
//!
//! Talks to `amp-api.music.apple.com` with the web player's developer JWT. A media-user-token
//! is sent only when the caller has one. Tokens are never written to logs.

#![forbid(unsafe_code)]

pub mod activity;
mod album_views;
mod artist_views;
mod browse;
mod favorites;
mod library_artists;
mod library_write;
mod locale;
mod lyrics;
mod map;
mod playlists;
mod radio;
mod text;
mod token;

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lyra_core::{
    Album, Artist, BrowseHome, Catalog, Credentials, Genre, GenreDetail, Item, Lyrics, Playlist,
    SearchResults, SearchSuggestions, Shelf, StationGenre, Track,
};

pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const API_BASE: &str = "https://amp-api.music.apple.com";
/// Library "Recently Added". Documented as Get Recently Added Resources.
const RECENTLY_ADDED_PATH: &str = "/v1/me/library/recently-added";
/// Play history. Documented as Get Recently Played Resources. Not the library list.
const RECENTLY_PLAYED_PATH: &str = "/v1/me/recent/played";
/// Apple requires `types` and caps `limit` at 10 on Get Recently Played Resources.
const RECENTLY_PLAYED_TYPES: &str =
    "albums,library-albums,playlists,library-playlists,stations,artists";
const MAX_HOME_REC_PAGES: usize = 4;
/// Home ("Listen Now") recommendation query matching Apple Music's web client so the feed
/// includes the leading "Top Picks for You" (`MusicNotesHeroShelf`) group alongside
/// library-aware shelves.
const HOME_REC_QUERY: &[(&str, &str)] = &[
    ("name", "listen-now"),
    ("platform", "web"),
    ("format[resources]", "map"),
    ("timezone", "+00:00"),
    (
        "displayFilter[kind]",
        "MusicCircleCoverShelf,MusicCoverGrid,MusicCoverShelf,MusicNotesHeroShelf",
    ),
    (
        "types",
        "albums,artists,library-albums,library-playlists,music-videos,playlists,songs,stations",
    ),
    ("with", "library"),
    ("include[albums]", "artists"),
    ("include[library-playlists]", "catalog"),
    ("include[personal-recommendation]", "primary-content"),
    ("omit[resource]", "autos"),
];
const MAX_REC_CONTENTS_PAGES: usize = 2;
const MAX_REC_EXPAND_REQUESTS: usize = 12;
const MAX_RECENTLY_PLAYED_PAGES: usize = 2;
const JSON_BODY_LIMIT: u64 = 16 * 1024 * 1024;
/// Catalog album `include`. `library` is the signed-in user's copy.
/// <https://developer.apple.com/documentation/applemusicapi/album/relationships-data.dictionary>
const ALBUM_INCLUDE: &str = "tracks,artists,library";
/// Nested songs on an album. `library` is each song's own membership.
const ALBUM_SONG_INCLUDE: &str = "artists,composers,library";
/// Catalog playlist `include`.
const PLAYLIST_INCLUDE: &str = "tracks,library";
const PLAYLIST_SONG_INCLUDE: &str = "albums,artists,library";
const MAX_PAGES: usize = 40;
const MAX_ATTEMPTS: u32 = 3;
const RETRY_CAP: Duration = Duration::from_secs(30);
const MAX_REC_EXPAND_WORKERS: usize = 4;

const GENRES_TTL: Duration = Duration::from_secs(30 * 60);
const STATION_GENRES_TTL: Duration = Duration::from_secs(15 * 60);
const RECOMMENDATIONS_TTL: Duration = Duration::from_secs(2 * 60);
const ARTIST_ALBUMS_TTL: Duration = Duration::from_secs(10 * 60);
const ARTIST_ALBUMS_CAP: usize = 64;
const LYRICS_TTL: Duration = Duration::from_secs(30 * 60);
const LYRICS_CAP: usize = 32;

thread_local! {
    static RETRIES_BLOCKED: Cell<bool> = const { Cell::new(false) };
}

/// Catalog retries sleep. The UI thread must not. Workers leave this unset.
pub fn forbid_retries_on_this_thread() {
    RETRIES_BLOCKED.set(true);
}

fn retries_blocked() -> bool {
    RETRIES_BLOCKED.with(Cell::get)
}

/// Spawns a scoped worker thread that inherits the caller's retry-blocking policy.
pub(crate) fn spawn_inheriting<'scope, 'env, F, T>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    f: F,
) -> std::thread::ScopedJoinHandle<'scope, T>
where
    F: FnOnce() -> T + Send + 'scope,
    T: Send + 'scope,
{
    let blocked = retries_blocked();
    scope.spawn(move || {
        if blocked {
            forbid_retries_on_this_thread();
        }
        f()
    })
}

struct CredsState {
    creds: Credentials,
    /// Parsed `exp` claim of `creds.developer_token`, updated once on set so hot
    /// catalog requests do not base64-decode and JSON-parse the JWT on every call.
    developer_token_exp: Option<u64>,
}

impl CredsState {
    fn new(creds: Credentials) -> Self {
        let developer_token_exp = token::jwt_exp(&creds.developer_token);
        Self {
            creds,
            developer_token_exp,
        }
    }

    fn set_developer_token(&mut self, jwt: String) {
        self.developer_token_exp = token::jwt_exp(&jwt);
        self.creds.developer_token = jwt;
    }

    fn clear_session(&mut self) {
        self.creds.developer_token.clear();
        self.creds.media_user_token.clear();
        self.developer_token_exp = None;
    }
}

struct Timed<K, V> {
    key: K,
    value: V,
    at: Instant,
}

#[derive(Default)]
struct CatalogCache {
    genres: Option<Timed<(String, String), Vec<Genre>>>,
    station_genres: Option<Timed<String, Vec<StationGenre>>>,
    recommendations_epoch: u64,
    recommendations: Option<Timed<(String, String), Vec<serde_json::Value>>>,
    artist_albums: Vec<Timed<(String, String), Vec<Album>>>,
    lyrics: Vec<Timed<(String, String), Lyrics>>,
}

impl CatalogCache {
    fn invalidate_recommendations(&mut self) {
        self.recommendations_epoch = self.recommendations_epoch.wrapping_add(1);
        self.recommendations = None;
    }

    fn clear(&mut self) {
        self.genres = None;
        self.station_genres = None;
        self.invalidate_recommendations();
        self.artist_albums.clear();
        self.lyrics.clear();
    }
}

fn lru_get<K: PartialEq, V: Clone>(
    entries: &mut Vec<Timed<K, V>>,
    key: &K,
    ttl: Duration,
) -> Option<V> {
    let pos = entries.iter().position(|e| &e.key == key)?;
    if entries[pos].at.elapsed() >= ttl {
        entries.remove(pos);
        return None;
    }
    let val = entries[pos].value.clone();
    if pos + 1 < entries.len() {
        let entry = entries.remove(pos);
        entries.push(entry);
    }
    Some(val)
}

fn lru_put<K: PartialEq, V>(entries: &mut Vec<Timed<K, V>>, key: K, value: V, cap: usize) {
    if let Some(pos) = entries.iter().position(|e| e.key == key) {
        entries.remove(pos);
    } else if entries.len() >= cap {
        entries.remove(0);
    }
    entries.push(Timed {
        key,
        value,
        at: Instant::now(),
    });
}

struct Inner {
    agent: ureq::Agent,
    creds: Mutex<CredsState>,
    /// Singleflight lock so concurrent startup calls don't race `/v1/me/storefront`
    /// or `/v1/storefronts/{id}`.
    storefront_lock: Mutex<()>,
    /// Language tag for the current storefront (`l` on catalog calls).
    locale: Mutex<Option<locale::Cache>>,
    /// Bounded, short-TTL in-memory cache for repeated catalog/home lookups.
    cache: Mutex<CatalogCache>,
    #[cfg(test)]
    api_base: String,
}

/// Blocking Apple Music catalog. Clone is cheap (`Arc` inside).
#[derive(Clone)]
pub struct AppleMusic {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for AppleMusic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppleMusic")
            .field("credentials", &self.credentials())
            .finish()
    }
}

impl AppleMusic {
    pub fn new(creds: Credentials) -> Self {
        Self {
            inner: Arc::new(Inner {
                agent: agent(),
                creds: Mutex::new(CredsState::new(creds)),
                storefront_lock: Mutex::new(()),
                locale: Mutex::new(None),
                cache: Mutex::new(CatalogCache::default()),
                #[cfg(test)]
                api_base: API_BASE.to_string(),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_base(creds: Credentials, api_base: String, agent: ureq::Agent) -> Self {
        Self {
            inner: Arc::new(Inner {
                agent,
                creds: Mutex::new(CredsState::new(creds)),
                storefront_lock: Mutex::new(()),
                locale: Mutex::new(None),
                cache: Mutex::new(CatalogCache::default()),
                api_base,
            }),
        }
    }

    fn api_base(&self) -> &str {
        #[cfg(test)]
        {
            &self.inner.api_base
        }
        #[cfg(not(test))]
        {
            API_BASE
        }
    }

    fn is_custom_test_base(&self) -> bool {
        #[cfg(test)]
        {
            self.inner.api_base != API_BASE
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    fn absolute_url(&self, url_or_path: &str) -> String {
        let base = self.api_base();
        let trimmed = url_or_path.trim();
        if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
            #[cfg(test)]
            if base != API_BASE
                && let Some(rest) = trimmed.strip_prefix(API_BASE)
            {
                return format!("{base}{rest}");
            }
            trimmed.to_string()
        } else if trimmed.starts_with('/') {
            format!("{base}{trimmed}")
        } else {
            format!("{base}/{trimmed}")
        }
    }

    fn url_allowed(&self, url: &str) -> bool {
        #[cfg(test)]
        if self.inner.api_base != API_BASE {
            return url.starts_with(&self.inner.api_base)
                && url
                    .as_bytes()
                    .get(self.inner.api_base.len())
                    .is_none_or(|&b| matches!(b, b'/' | b'?' | b'#'));
        }
        api_host_allowed(url)
    }

    /// Scrapes music.apple.com for the web developer JWT and caches it in
    /// `~/.cache/lyra/devtoken.json` until an hour before `exp`. Works signed out.
    pub fn fetch_developer_token() -> lyra_core::Result<String> {
        token::fetch_developer_token()
    }

    pub fn set_credentials(&self, creds: Credentials) {
        *lock_creds(&self.inner.creds) = CredsState::new(creds);
        *lock_locale(&self.inner.locale) = None;
        lock_cache(&self.inner.cache).clear();
    }

    pub fn credentials(&self) -> Credentials {
        lock_creds(&self.inner.creds).creds.clone()
    }

    /// `GET /v1/me/storefront` → `"us"`. Needs a media-user-token.
    /// Also extracts and caches the storefront's language tag so the first
    /// catalog call does not need a second round-trip to `GET /v1/storefronts/{id}`.
    pub fn account_storefront(&self) -> lyra_core::Result<String> {
        self.require_user()?;
        let value = self.get_api("/v1/me/storefront")?;
        let code = map::json_str(&value["data"][0]["id"]).ok_or(lyra_core::Error::NotFound)?;
        let encoded = encode_segment(&code);
        let fallback = locale::fallback_language(&encoded);
        let tag = locale::language_from_storefront(locale::system_language_tag(), fallback, &value);
        if !tag.is_empty() {
            if !self.is_custom_test_base() {
                locale::remember_storefront_language(&encoded, &tag);
            }
            *lock_locale(&self.inner.locale) = Some(locale::Cache {
                storefront: encoded,
                tag,
            });
        }
        Ok(code)
    }

    fn require_user(&self) -> lyra_core::Result<()> {
        if lock_creds(&self.inner.creds)
            .creds
            .media_user_token
            .is_empty()
        {
            Err(lyra_core::Error::Unauthorized)
        } else {
            Ok(())
        }
    }

    /// Storefront path segment. A signed-in account with an empty storefront loads
    /// `GET /v1/me/storefront` and caches it. It does not fall back to `us`.
    pub(crate) fn storefront(&self) -> lyra_core::Result<String> {
        {
            let state = lock_creds(&self.inner.creds);
            let signed_in = !state.creds.media_user_token.is_empty();
            if !state.creds.storefront.trim().is_empty() || !signed_in {
                return locale::resolve_storefront(&state.creds.storefront, signed_in, None);
            }
        }
        let _guard = lock_unit(&self.inner.storefront_lock);
        {
            let state = lock_creds(&self.inner.creds);
            let signed_in = !state.creds.media_user_token.is_empty();
            if !state.creds.storefront.trim().is_empty() || !signed_in {
                return locale::resolve_storefront(&state.creds.storefront, signed_in, None);
            }
        }
        let code = self.account_storefront()?;
        {
            let mut state = lock_creds(&self.inner.creds);
            if state.creds.storefront.trim().is_empty() {
                state.creds.storefront = code.clone();
            }
        }
        locale::resolve_storefront(&code, true, Some(&code))
    }

    /// Catalog GET with the `l` language parameter.
    ///
    /// `l` is the storefront default, or the system locale when that tag is in
    /// the storefront's `supportedLanguageTags` (`GET /v1/storefronts/{id}`).
    pub(crate) fn get_catalog(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> lyra_core::Result<serde_json::Value> {
        let tag = self.locale_tag()?;
        let pairs = locale::catalog_pairs(&tag, query);
        self.get_query(path, &pairs)
    }

    pub(crate) fn locale_tag(&self) -> lyra_core::Result<String> {
        let storefront = self.storefront()?;
        {
            let cache = lock_locale(&self.inner.locale);
            if let Some(cache) = cache.as_ref()
                && cache.storefront == storefront
            {
                return Ok(cache.tag.clone());
            }
        }
        let _guard = lock_unit(&self.inner.storefront_lock);
        {
            let cache = lock_locale(&self.inner.locale);
            if let Some(cache) = cache.as_ref()
                && cache.storefront == storefront
            {
                return Ok(cache.tag.clone());
            }
        }
        if !self.is_custom_test_base()
            && let Some(tag) = locale::cached_storefront_language(&storefront)
        {
            *lock_locale(&self.inner.locale) = Some(locale::Cache {
                storefront,
                tag: tag.clone(),
            });
            return Ok(tag);
        }
        let tag = self.lookup_language(&storefront);
        if !self.is_custom_test_base() {
            locale::remember_storefront_language(&storefront, &tag);
        }
        *lock_locale(&self.inner.locale) = Some(locale::Cache {
            storefront,
            tag: tag.clone(),
        });
        Ok(tag)
    }

    fn lookup_language(&self, storefront: &str) -> String {
        let system = locale::system_language_tag();
        let fallback = locale::fallback_language(storefront);
        match self.get_query(&format!("/v1/storefronts/{storefront}"), &[]) {
            Ok(value) => locale::language_from_storefront(system, fallback, &value),
            Err(err) => {
                log::warn!("storefront language unavailable: {err}");
                let empty: [&str; 0] = [];
                locale::pick_language(system, fallback, &empty)
            }
        }
    }

    fn developer_token(&self) -> lyra_core::Result<String> {
        let now = token::unix_now();
        {
            let mut state = lock_creds(&self.inner.creds);
            if signed_in_exp_expired(&state, now) {
                state.clear_session();
                drop(state);
                lock_cache(&self.inner.cache).clear();
                return Err(lyra_core::Error::SessionExpired);
            }
            if stored_token_reusable(&state, now) {
                return Ok(state.creds.developer_token.clone());
            }
        }
        let jwt = token::fetch_developer_token_with(&self.inner.agent)?;
        let mut state = lock_creds(&self.inner.creds);
        let now = token::unix_now();
        if signed_in_exp_expired(&state, now) {
            state.clear_session();
            drop(state);
            lock_cache(&self.inner.cache).clear();
            return Err(lyra_core::Error::SessionExpired);
        }
        if stored_token_reusable(&state, now) {
            return Ok(state.creds.developer_token.clone());
        }
        state.set_developer_token(jwt.clone());
        Ok(jwt)
    }

    /// Drops the developer token and media-user token together, once. A later call
    /// sees an empty pair and does not report expiry again.
    fn drop_user_session(&self) {
        let mut state = lock_creds(&self.inner.creds);
        if state.creds.developer_token.is_empty() && state.creds.media_user_token.is_empty() {
            return;
        }
        state.clear_session();
        drop(state);
        lock_cache(&self.inner.cache).clear();
    }

    pub(crate) fn cached_genres(&self, sf: &str, tag: &str) -> Option<Vec<Genre>> {
        let cache = lock_cache(&self.inner.cache);
        let entry = cache.genres.as_ref()?;
        if entry.key.0 == sf && entry.key.1 == tag && entry.at.elapsed() < GENRES_TTL {
            Some(entry.value.clone())
        } else {
            None
        }
    }

    pub(crate) fn cache_genres(&self, sf: &str, tag: &str, genres: &[Genre]) {
        lock_cache(&self.inner.cache).genres = Some(Timed {
            key: (sf.to_string(), tag.to_string()),
            value: genres.to_vec(),
            at: Instant::now(),
        });
    }

    pub(crate) fn cached_station_genres(&self, sf: &str) -> Option<Vec<StationGenre>> {
        let cache = lock_cache(&self.inner.cache);
        let entry = cache.station_genres.as_ref()?;
        if entry.key == sf && entry.at.elapsed() < STATION_GENRES_TTL {
            Some(entry.value.clone())
        } else {
            None
        }
    }

    pub(crate) fn cache_station_genres(&self, sf: &str, genres: &[StationGenre]) {
        lock_cache(&self.inner.cache).station_genres = Some(Timed {
            key: sf.to_string(),
            value: genres.to_vec(),
            at: Instant::now(),
        });
    }

    fn cached_recommendations(&self, sf: &str, tag: &str) -> Option<Vec<serde_json::Value>> {
        let cache = lock_cache(&self.inner.cache);
        let entry = cache.recommendations.as_ref()?;
        if entry.key.0 == sf && entry.key.1 == tag && entry.at.elapsed() < RECOMMENDATIONS_TTL {
            Some(entry.value.clone())
        } else {
            None
        }
    }

    fn cache_recommendations(&self, epoch: u64, sf: &str, tag: &str, recs: &[serde_json::Value]) {
        let mut cache = lock_cache(&self.inner.cache);
        // A request started before a successful play report may finish after it.
        if cache.recommendations_epoch != epoch {
            return;
        }
        cache.recommendations = Some(Timed {
            key: (sf.to_string(), tag.to_string()),
            value: recs.to_vec(),
            at: Instant::now(),
        });
    }

    fn cached_artist_albums(&self, sf: &str, artist_id: &str) -> Option<Vec<Album>> {
        let mut cache = lock_cache(&self.inner.cache);
        lru_get(
            &mut cache.artist_albums,
            &(sf.to_string(), artist_id.to_string()),
            ARTIST_ALBUMS_TTL,
        )
    }

    fn cache_artist_albums(&self, sf: &str, artist_id: &str, albums: &[Album]) {
        let mut cache = lock_cache(&self.inner.cache);
        lru_put(
            &mut cache.artist_albums,
            (sf.to_string(), artist_id.to_string()),
            albums.to_vec(),
            ARTIST_ALBUMS_CAP,
        );
    }

    fn cached_lyrics(&self, sf: &str, track_id: &str) -> Option<Lyrics> {
        let mut cache = lock_cache(&self.inner.cache);
        lru_get(
            &mut cache.lyrics,
            &(sf.to_string(), track_id.to_string()),
            LYRICS_TTL,
        )
    }

    fn cache_lyrics(&self, sf: &str, track_id: &str, lyrics: &Lyrics) {
        let mut cache = lock_cache(&self.inner.cache);
        lru_put(
            &mut cache.lyrics,
            (sf.to_string(), track_id.to_string()),
            lyrics.clone(),
            LYRICS_CAP,
        );
    }

    fn get_api(&self, url_or_path: &str) -> lyra_core::Result<serde_json::Value> {
        self.fetch_json(&self.absolute_url(url_or_path), &[])
    }

    fn get_query(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> lyra_core::Result<serde_json::Value> {
        self.fetch_json(&self.absolute_url(path), query)
    }

    /// Authenticated POST helper shared by library adds, favorites, playlist writes,
    /// and station next-tracks. Retries only on pre-send resolve/connect timeouts so
    /// a stalled TCP connect cannot hang a write while never double-submitting.
    pub(crate) fn post_api(
        &self,
        url: &str,
        body: Option<&serde_json::Value>,
    ) -> lyra_core::Result<Vec<u8>> {
        let target = self.absolute_url(url);
        if !self.url_allowed(&target) {
            return Err(lyra_core::Error::Other("refused request url".into()));
        }
        let token = self.developer_token()?;
        if !header_safe(&token) {
            return Err(lyra_core::Error::Other("invalid developer token".into()));
        }
        let media_user_token = lock_creds(&self.inner.creds).creds.media_user_token.clone();
        if media_user_token.is_empty() || !header_safe(&media_user_token) {
            return Err(lyra_core::Error::Unauthorized);
        }
        let authorization = format!("Bearer {token}");
        let mut attempt = 1u32;
        let mut response = loop {
            let req = self
                .inner
                .agent
                .post(&target)
                .header("Authorization", &authorization)
                .header("Media-User-Token", &media_user_token)
                .header("Origin", "https://music.apple.com")
                .header("Referer", "https://music.apple.com/")
                .header("User-Agent", USER_AGENT)
                .header("Accept", "application/json");
            let result = match body {
                Some(json) => req.send_json(json),
                None => req.send_empty(),
            };
            match result {
                Ok(resp) => break resp,
                Err(err)
                    if !retries_blocked() && is_presend_timeout(&err) && attempt < MAX_ATTEMPTS =>
                {
                    std::thread::sleep(retry_delay(attempt, 0, None));
                    attempt += 1;
                }
                Err(err) => return Err(map_ureq(err)),
            }
        };
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after);
        let bytes = response
            .body_mut()
            .with_config()
            .limit(JSON_BODY_LIMIT)
            .read_to_vec()
            .map_err(map_ureq)?;
        if status == 401 {
            self.drop_user_session();
            return Err(lyra_core::Error::SessionExpired);
        }
        if let Some(err) = map_http_status(status, retry_after) {
            return Err(err);
        }
        Ok(bytes)
    }

    fn fetch_json(
        &self,
        url: &str,
        query: &[(&str, &str)],
    ) -> lyra_core::Result<serde_json::Value> {
        let token = self.developer_token()?;
        if !header_safe(&token) {
            return Err(lyra_core::Error::Other("invalid developer token".into()));
        }
        let media_user_token = lock_creds(&self.inner.creds).creds.media_user_token.clone();
        if !media_user_token.is_empty() && !header_safe(&media_user_token) {
            return Err(lyra_core::Error::Unauthorized);
        }
        let authorization = format!("Bearer {token}");
        let mut headers = [
            ("Authorization", authorization.as_str()),
            ("Origin", "https://music.apple.com"),
            ("Referer", "https://music.apple.com/"),
            ("User-Agent", USER_AGENT),
            ("Accept", "application/json"),
            ("Media-User-Token", media_user_token.as_str()),
        ];
        let header_slice = if media_user_token.is_empty() {
            &headers[..5]
        } else {
            &mut headers[..6]
        };
        let fetched = get_limited(
            &self.inner.agent,
            url,
            header_slice,
            query,
            JSON_BODY_LIMIT,
            |candidate| self.url_allowed(candidate),
        )?;
        if fetched.status == 401 {
            self.drop_user_session();
            return Err(lyra_core::Error::SessionExpired);
        }
        if let Some(err) = map_http_status(fetched.status, fetched.retry_after) {
            return Err(err);
        }
        serde_json::from_slice(&fetched.body)
            .map_err(|_| lyra_core::Error::Other("invalid JSON response".into()))
    }

    pub(crate) fn paged(&self, first_url: &str) -> lyra_core::Result<Vec<serde_json::Value>> {
        self.paged_max(first_url, MAX_PAGES)
    }

    fn paged_max(
        &self,
        first_url: &str,
        max_pages: usize,
    ) -> lyra_core::Result<Vec<serde_json::Value>> {
        paginate_max_with(
            first_url,
            max_pages,
            |u| self.absolute_url(u),
            |u| self.url_allowed(u),
            |url| self.get_api(url),
        )
    }

    fn collect(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> lyra_core::Result<Vec<serde_json::Value>> {
        let mut page = self.get_query(path, query)?;
        let next = next_link(&page);
        let mut items = take_data_array(&mut page);
        if let Some(next) = next {
            items.extend(self.paged(&next)?);
        }
        Ok(items)
    }

    fn collect_catalog_max(
        &self,
        path: &str,
        query: &[(&str, &str)],
        max_pages: usize,
    ) -> lyra_core::Result<Vec<serde_json::Value>> {
        let mut page = self.get_catalog(path, query)?;
        let next = next_link(&page);
        let mut items = take_data_array(&mut page);
        if max_pages > 1
            && let Some(next) = next
        {
            match self.paged_max(&next, max_pages - 1) {
                Ok(more) => items.extend(more),
                Err(lyra_core::Error::SessionExpired) => {
                    return Err(lyra_core::Error::SessionExpired);
                }
                Err(err) => {
                    log::warn!("pagination stopped early for {path}: {err}");
                }
            }
        }
        Ok(items)
    }

    fn charts_home(&self) -> lyra_core::Result<Vec<Shelf>> {
        let sf = self.storefront()?;
        let value = self.get_catalog(
            &format!("/v1/catalog/{sf}/charts"),
            &[
                ("types", "albums,playlists,songs"),
                ("limit", "20"),
                ("include[songs]", "albums,artists,library"),
            ],
        )?;
        Ok(map::map_charts(&value))
    }

    /// Loads, deduplicates, and expands `/v1/me/recommendations`, caching the result
    /// briefly so Home → Made for You reuses the exact same recommendation tree.
    ///
    /// Queries Apple's `name=listen-now` Home feed first so "Top Picks for You"
    /// (`MusicNotesHeroShelf`) is included, falling back to plain `/v1/me/recommendations`
    /// on non-auth errors or empty responses.
    fn load_recommendations(&self) -> lyra_core::Result<Vec<serde_json::Value>> {
        let epoch = lock_cache(&self.inner.cache).recommendations_epoch;
        let sf = self.storefront()?;
        let tag = self.locale_tag()?;
        if let Some(cached) = self.cached_recommendations(&sf, &tag) {
            return Ok(cached);
        }
        let mut recs = match self.collect_catalog_max(
            "/v1/me/recommendations",
            HOME_REC_QUERY,
            MAX_HOME_REC_PAGES,
        ) {
            Ok(recs) if !recs.is_empty() => recs,
            Err(lyra_core::Error::SessionExpired) => return Err(lyra_core::Error::SessionExpired),
            Ok(_) => self.collect_catalog_max(
                "/v1/me/recommendations",
                &[("limit", "10")],
                MAX_HOME_REC_PAGES,
            )?,
            Err(err) => {
                log::warn!("listen-now recommendations unavailable, falling back: {err}");
                self.collect_catalog_max(
                    "/v1/me/recommendations",
                    &[("limit", "10")],
                    MAX_HOME_REC_PAGES,
                )?
            }
        };
        map::dedupe_recommendations(&mut recs);
        self.expand_recommendations_parallel(&mut recs)?;
        if !recs.is_empty() {
            self.cache_recommendations(epoch, &sf, &tag, &recs);
        }
        Ok(recs)
    }

    fn expand_recommendations_parallel(
        &self,
        recs: &mut [serde_json::Value],
    ) -> lyra_core::Result<()> {
        if recs.len() <= 1 {
            let mut budget = MAX_REC_EXPAND_REQUESTS;
            for rec in recs {
                self.expand_recommendation_best_effort(
                    rec,
                    0,
                    MAX_REC_CONTENTS_PAGES,
                    &mut budget,
                )?;
            }
            return Ok(());
        }
        // Only spawn workers for recommendations that actually have `next` links or nested children.
        let work_items: Vec<(usize, serde_json::Value)> = recs
            .iter_mut()
            .enumerate()
            .filter(|(_, rec)| recommendation_needs_expand(rec))
            .map(|(idx, rec)| (idx, rec.take()))
            .collect();
        if work_items.is_empty() {
            return Ok(());
        }
        let workers = work_items.len().min(MAX_REC_EXPAND_WORKERS);
        let queue = Mutex::new(work_items.into_iter());
        let done: Mutex<Vec<(usize, serde_json::Value)>> = Mutex::new(Vec::new());
        let budget = AtomicUsize::new(MAX_REC_EXPAND_REQUESTS);
        let expired = AtomicBool::new(false);

        std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    spawn_inheriting(s, || {
                        while let Some((idx, mut rec)) = {
                            let mut q = queue
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            q.next()
                        } {
                            if !expired.load(Ordering::Relaxed)
                                && budget.load(Ordering::Relaxed) > 0
                                && matches!(
                                    expand_recommendation_atomic(
                                        &mut rec,
                                        0,
                                        MAX_REC_CONTENTS_PAGES,
                                        &budget,
                                        &expired,
                                        |u| self.absolute_url(u),
                                        |u| self.url_allowed(u),
                                        &|url| self.get_api(url),
                                    ),
                                    Err(lyra_core::Error::SessionExpired)
                                )
                            {
                                expired.store(true, Ordering::Relaxed);
                            }
                            done.lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push((idx, rec));
                        }
                    })
                })
                .collect();
            for handle in handles {
                let _ = handle.join();
            }
        });

        for (idx, rec) in done
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            recs[idx] = rec;
        }
        if expired.load(Ordering::Relaxed) {
            return Err(lyra_core::Error::SessionExpired);
        }
        Ok(())
    }

    fn personal_home(&self) -> lyra_core::Result<Vec<Shelf>> {
        // Apple rebuilds the recommendations feed, its Recently Played shelf
        // included, on its own schedule (`nextUpdateDate`, minutes apart).
        // `/v1/me/recent/played` is live, so a play reported a moment ago
        // shows on the next Home load. Fetch it alongside the feed.
        let (recs, recent) = std::thread::scope(|scope| {
            let recent = scope.spawn(|| self.optional_recent_played_shelf());
            let recs = self.load_recommendations();
            (recs, recent.join().unwrap_or(Ok(None)))
        });
        let mut rec_err = None;
        let (mut shelves, top_picks_id) = match recs {
            Ok(recs) => (
                map::map_recommendation_list(&recs),
                map::top_picks_recommendation_id(&recs),
            ),
            Err(lyra_core::Error::SessionExpired) => return Err(lyra_core::Error::SessionExpired),
            Err(err) => {
                log::warn!("home recommendations unavailable: {err}");
                rec_err = Some(err);
                (Vec::new(), None)
            }
        };

        merge_home_shelves_with_top_picks(&mut shelves, recent?, top_picks_id.as_deref());
        if log::log_enabled!(log::Level::Debug) {
            let titles: Vec<&str> = shelves.iter().map(|s| s.title.as_str()).collect();
            log::debug!("home shelves ({}): {:?}", shelves.len(), titles);
        }

        if shelves.is_empty() {
            if let Some(err) = rec_err {
                return Err(err);
            }
            return self.charts_home();
        }
        Ok(shelves)
    }

    fn optional_recent_played_shelf(&self) -> lyra_core::Result<Option<Shelf>> {
        match self.collect_catalog_max(
            RECENTLY_PLAYED_PATH,
            &[("types", RECENTLY_PLAYED_TYPES), ("limit", "10")],
            MAX_RECENTLY_PLAYED_PAGES,
        ) {
            Ok(raw) => {
                let mut items: Vec<Item> = raw.iter().filter_map(map::map_item).collect();
                map::dedupe_items(&mut items);
                if items.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(Shelf {
                        id: "recently-played".into(),
                        title: "Recently Played".into(),
                        items,
                    }))
                }
            }
            Err(lyra_core::Error::SessionExpired) => Err(lyra_core::Error::SessionExpired),
            Err(err) => {
                log::warn!("home shelf Recently Played unavailable: {err}");
                Ok(None)
            }
        }
    }

    /// Other albums by this artist. A failure here leaves the shelf empty; the
    /// album the caller asked for is already in hand.
    fn more_by(&self, sf: &str, artist_id: &str, album_id: &str) -> Vec<lyra_core::Album> {
        let filter_albums = |albums: Vec<lyra_core::Album>| {
            albums
                .into_iter()
                .filter(|album| album.id != album_id && !album.title.is_empty())
                .take(24)
                .collect()
        };
        if let Some(cached) = self.cached_artist_albums(sf, artist_id) {
            return filter_albums(cached);
        }
        let Ok(id) = path_id(artist_id) else {
            return Vec::new();
        };
        let Ok(value) = self.get_query(
            &format!("/v1/catalog/{sf}/artists/{id}"),
            &[
                ("include", "albums"),
                ("limit[albums]", "25"),
                ("views", "full-albums"),
            ],
        ) else {
            return Vec::new();
        };
        let Ok(resource) = first_data(&value) else {
            return Vec::new();
        };
        let Some(albums) = map::map_artist_albums_only(resource) else {
            return Vec::new();
        };
        if !albums.is_empty() {
            self.cache_artist_albums(sf, artist_id, &albums);
        }
        filter_albums(albums)
    }

    fn extend_tracks(
        &self,
        value: &serde_json::Value,
        tracks: &mut Vec<Track>,
    ) -> lyra_core::Result<()> {
        let Some(next) = value
            .pointer("/relationships/tracks/next")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let pages = self.paged(next)?;
        tracks.extend(pages.iter().filter_map(map::map_track));
        Ok(())
    }

    /// Follows a recommendation's `contents.next` and `recommendations.next`, then
    /// expands nested groups within a shared request `budget`. Only `SessionExpired`
    /// aborts; other link failures keep the items already loaded.
    fn expand_recommendation_best_effort(
        &self,
        rec: &mut serde_json::Value,
        depth: u8,
        max_pages: usize,
        budget: &mut usize,
    ) -> lyra_core::Result<()> {
        expand_recommendation_with_urls(
            rec,
            depth,
            max_pages,
            budget,
            |u| self.absolute_url(u),
            |u| self.url_allowed(u),
            &mut |url| self.get_api(url),
        )
    }

    fn catalog_album(&self, id: &str) -> lyra_core::Result<Album> {
        let sf = self.storefront()?;
        let id = path_id(id)?;
        let value = self.get_catalog(
            &format!("/v1/catalog/{sf}/albums/{id}"),
            &[
                ("include", ALBUM_INCLUDE),
                // Track resources omit artist relationships unless asked. Compilations then
                // have no way to tell Owl City from the album's "Various Artists".
                // `library` is membership. `composers` fills the credit when
                // `composerName` is absent.
                ("include[songs]", ALBUM_SONG_INCLUDE),
                ("extend", "editorialNotes,extendedAssetUrls"),
                // Albums.Views: related-albums, other-versions.
                ("views", album_views::VIEWS),
            ],
        )?;
        let resource = first_data(&value)?;
        let mut album = map::map_album_resource(resource).ok_or(lyra_core::Error::NotFound)?;
        let tracks_next = resource
            .pointer("/relationships/tracks/next")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty());
        match (tracks_next, album.artist_id.as_deref()) {
            (Some(next), Some(artist_id)) => {
                let album_id = &album.id;
                let (more_tracks, more_by) = std::thread::scope(|s| {
                    let more_h = spawn_inheriting(s, || self.more_by(&sf, artist_id, album_id));
                    let tracks_res = self.paged(next);
                    let more_by = more_h.join().unwrap_or_default();
                    (tracks_res, more_by)
                });
                album
                    .tracks
                    .extend(more_tracks?.iter().filter_map(map::map_track));
                album.more_by = more_by;
            }
            (Some(next), None) => {
                let pages = self.paged(next)?;
                album.tracks.extend(pages.iter().filter_map(map::map_track));
            }
            (None, Some(artist_id)) => {
                album.more_by = self.more_by(&sf, artist_id, &album.id);
            }
            (None, None) => {}
        }
        map::inherit_album(
            &mut album.tracks,
            &album.id,
            &album.title,
            &album.artist,
            album.artist_id.as_deref(),
            album.genre.as_deref(),
            album.release_date.as_deref(),
        );
        Ok(album)
    }

    fn library_album(&self, id: &str) -> lyra_core::Result<Album> {
        self.require_user()?;
        let encoded = path_id(id)?;
        let value = self.get_query(
            &format!("/v1/me/library/albums/{encoded}"),
            &[("include", "tracks,catalog")],
        )?;
        let resource = first_data(&value)?;
        if let Some(catalog_id) = resource
            .pointer("/relationships/catalog/data/0/id")
            .and_then(map::json_str)
            && !catalog_id.starts_with("l.")
        {
            match self.catalog_album(&catalog_id) {
                Ok(mut album) => {
                    album.in_library = true;
                    if album.date_added.is_none() {
                        album.date_added = map::json_str(&resource["attributes"]["dateAdded"]);
                    }
                    return Ok(album);
                }
                Err(lyra_core::Error::SessionExpired) => {
                    return Err(lyra_core::Error::SessionExpired);
                }
                Err(err) => {
                    log::warn!("library album catalog lookup failed for {catalog_id}: {err}");
                }
            }
        }
        let mut album = map::map_album_resource(resource).ok_or(lyra_core::Error::NotFound)?;
        album.in_library = true;
        self.extend_tracks(resource, &mut album.tracks)?;
        map::inherit_album(
            &mut album.tracks,
            &album.id,
            &album.title,
            &album.artist,
            album.artist_id.as_deref(),
            album.genre.as_deref(),
            album.release_date.as_deref(),
        );
        Ok(album)
    }
}

impl Catalog for AppleMusic {
    fn home(&self) -> lyra_core::Result<Vec<Shelf>> {
        if self.credentials().media_user_token.is_empty() {
            self.charts_home()
        } else {
            self.personal_home()
        }
    }

    fn search(&self, query: &str) -> lyra_core::Result<SearchResults> {
        let sf = self.storefront()?;
        let value = self.get_catalog(
            &format!("/v1/catalog/{sf}/search"),
            &[
                ("term", query),
                ("types", "songs,albums,artists,playlists"),
                ("limit", "25"),
                ("with", "topResults"),
                // Without this, songs have a title but no album or artist id, so Now Playing
                // cannot tell two search hits apart and cannot open the album.
                ("include[songs]", "albums,artists,library"),
                ("include[albums]", "library"),
                ("include[playlists]", "library"),
            ],
        )?;
        Ok(map::map_search(&value))
    }

    fn suggestions(&self, query: &str) -> lyra_core::Result<Vec<String>> {
        Ok(browse::search_suggestions(self, query)?.terms)
    }

    fn suggest(&self, query: &str) -> lyra_core::Result<SearchSuggestions> {
        browse::search_suggestions(self, query)
    }

    fn genres(&self) -> lyra_core::Result<Vec<Genre>> {
        browse::genres(self)
    }

    fn genre(&self, id: &str) -> lyra_core::Result<GenreDetail> {
        browse::genre_detail(self, id)
    }

    fn browse(&self) -> lyra_core::Result<BrowseHome> {
        browse::browse_home(self)
    }

    fn album(&self, id: &str) -> lyra_core::Result<Album> {
        if id.starts_with("l.") {
            self.library_album(id)
        } else {
            self.catalog_album(id)
        }
    }

    fn playlist(&self, id: &str) -> lyra_core::Result<Playlist> {
        let encoded = path_id(id)?;
        let value = if id.starts_with("p.") {
            self.require_user()?;
            self.get_query(
                &format!("/v1/me/library/playlists/{encoded}"),
                &[("include", "tracks,catalog")],
            )?
        } else {
            let sf = self.storefront()?;
            self.get_catalog(
                &format!("/v1/catalog/{sf}/playlists/{encoded}"),
                &[
                    ("include", PLAYLIST_INCLUDE),
                    ("include[songs]", PLAYLIST_SONG_INCLUDE),
                ],
            )?
        };
        let resource = first_data(&value)?;
        let mut playlist =
            map::map_playlist_resource(resource, Vec::new()).ok_or(lyra_core::Error::NotFound)?;
        if id.starts_with("p.") {
            playlist.is_library = true;
        }
        self.extend_tracks(resource, &mut playlist.tracks)?;
        for track in &mut playlist.tracks {
            track.source = Some(lyra_core::PlaySource::Playlist(playlist.id.clone()));
        }
        Ok(playlist)
    }

    fn artist(&self, id: &str) -> lyra_core::Result<Artist> {
        if id.starts_with("r.") {
            return self.library_artist(id);
        }
        let sf = self.storefront()?;
        let id = path_id(id)?;
        let value = self.get_catalog(
            &format!("/v1/catalog/{sf}/artists/{id}"),
            &[
                // `views=full-albums` is a short newest-first slice and, for composers,
                // other people's recordings. The albums relationship is the discography.
                // The other view names are Artists.Views on Get a Catalog Artist.
                // `include[songs]` on the artist endpoint only allows `library` (asking for
                // `albums,artists` here returns HTTP 400); `map_artist_resource` inherits
                // `artist_id` onto `top_songs`.
                ("include", "albums"),
                ("include[songs]", "library"),
                ("limit[albums]", "100"),
                ("views", artist_views::VIEWS),
                ("extend", artist_views::EXTEND),
            ],
        )?;
        let mut resource = take_first_data(value)?;
        if let Some(next) = resource
            .pointer("/relationships/albums/next")
            .and_then(serde_json::Value::as_str)
            .filter(|next| !next.is_empty())
            .map(str::to_string)
        {
            let more = self.paged(&next)?;
            append_relationship(&mut resource, "albums", more);
        }
        let artist = map::map_artist_resource(&resource).ok_or(lyra_core::Error::NotFound)?;
        if !artist.albums.is_empty() {
            self.cache_artist_albums(&sf, &artist.id, &artist.albums);
        }
        Ok(artist)
    }

    fn lyrics(&self, track_id: &str) -> lyra_core::Result<Lyrics> {
        if lyra_core::is_library_song_id(track_id) {
            return Err(lyra_core::Error::NotFound);
        }
        let sf = self.storefront()?;
        let id = path_id(track_id)?;
        if let Some(cached) = self.cached_lyrics(&sf, &id) {
            return Ok(cached);
        }
        let parsed = fetch_lyrics(|kind| {
            self.get_catalog(
                &format!("/v1/catalog/{sf}/songs/{id}/{kind}"),
                &[("extend", "ttmlLocalizations")],
            )
        })?;
        self.cache_lyrics(&sf, &id, &parsed);
        Ok(parsed)
    }

    fn library_playlists(&self) -> lyra_core::Result<Vec<Playlist>> {
        self.require_user()?;
        let items = self.collect("/v1/me/library/playlists", &[("limit", "100")])?;
        Ok(items
            .iter()
            .filter_map(|item| map::map_playlist_resource(item, Vec::new()))
            .collect())
    }

    fn library_albums(&self) -> lyra_core::Result<Vec<Album>> {
        self.require_user()?;
        let items = self.collect(
            "/v1/me/library/albums",
            &[("limit", "100"), ("include", "catalog")],
        )?;
        Ok(items.iter().filter_map(map::map_album_resource).collect())
    }

    fn library_songs(&self, offset: usize) -> lyra_core::Result<Vec<Track>> {
        self.require_user()?;
        let offset = offset.to_string();
        // Follow `next`, same as library albums. One page is 100 songs.
        let items = self.collect(
            "/v1/me/library/songs",
            &[
                ("limit", "100"),
                ("offset", offset.as_str()),
                ("include", "catalog"),
            ],
        )?;
        Ok(map::map_collected_tracks(&items))
    }

    fn recently_played(&self) -> lyra_core::Result<Vec<Item>> {
        self.require_user()?;
        let raw = self.collect_catalog_max(
            RECENTLY_PLAYED_PATH,
            &[("types", RECENTLY_PLAYED_TYPES), ("limit", "10")],
            MAX_RECENTLY_PLAYED_PAGES,
        )?;
        let mut items: Vec<Item> = raw.iter().filter_map(map::map_item).collect();
        map::dedupe_items(&mut items);
        Ok(items)
    }

    fn recently_added(&self) -> lyra_core::Result<Vec<Item>> {
        self.require_user()?;
        let items = self.collect(
            RECENTLY_ADDED_PATH,
            &[("limit", "25"), ("include", "catalog")],
        )?;
        Ok(items.iter().filter_map(map::map_item).collect())
    }

    fn library_artists(&self) -> lyra_core::Result<Vec<Artist>> {
        self.require_user()?;
        // https://developer.apple.com/documentation/applemusicapi/get-all-library-artists
        let items = self.collect(
            "/v1/me/library/artists",
            &[("limit", "100"), ("include", "catalog")],
        )?;
        Ok(library_artists::map_artists(&items))
    }

    fn library_artist(&self, id: &str) -> lyra_core::Result<Artist> {
        self.require_user()?;
        let id = path_id(id)?;
        // Artist resource and its albums relationship are independent; fetch concurrently.
        let (artist_res, albums_res) = std::thread::scope(|s| {
            let albums_path = format!("/v1/me/library/artists/{id}/albums");
            let albums_h = spawn_inheriting(s, move || {
                self.collect(
                    &albums_path,
                    &[("limit", "100"), ("include", "catalog,tracks")],
                )
            });
            let artist_res = self.get_query(
                &format!("/v1/me/library/artists/{id}"),
                &[("include", "catalog")],
            );
            let albums_res = albums_h.join().unwrap_or_else(|_| {
                Err(lyra_core::Error::Other(
                    "library artist worker panicked".into(),
                ))
            });
            (artist_res, albums_res)
        });
        let value = artist_res?;
        let mut artist =
            library_artists::map_artist(first_data(&value)?).ok_or(lyra_core::Error::NotFound)?;
        let albums = albums_res?;
        artist.albums = albums.iter().filter_map(map::map_album_resource).collect();
        artist.top_songs = artist
            .albums
            .iter()
            .flat_map(|album| album.tracks.iter().cloned())
            .map(|mut t| {
                t.source = Some(lyra_core::PlaySource::Artist);
                t
            })
            .collect();
        Ok(artist)
    }

    fn made_for_you(&self) -> lyra_core::Result<Vec<Playlist>> {
        self.require_user()?;
        // Prime storefront + locale once before fanning out so recommendations and
        // library playlists run concurrently without racing locale resolution.
        let _ = self.locale_tag()?;
        // https://developer.apple.com/documentation/applemusicapi/get-a-recommendation
        // Replay is a library playlist. No separate Replay endpoint is documented.
        let (recs_res, library_res) = std::thread::scope(|s| {
            let library_h = spawn_inheriting(s, || self.library_playlists());
            let recs_res = self.load_recommendations();
            let library_res = library_h.join().unwrap_or_else(|_| {
                Err(lyra_core::Error::Other("playlists worker panicked".into()))
            });
            (recs_res, library_res)
        });
        let recommendations = recs_res?;
        let library = library_res?;
        Ok(library_artists::made_for_you_playlists(
            &recommendations,
            &library,
        ))
    }

    fn heavy_rotation(&self) -> lyra_core::Result<Vec<Item>> {
        self.require_user()?;
        // Apple caps this endpoint at 10; a larger limit is a 400.
        let value = self.get_catalog("/v1/me/history/heavy-rotation", &[("limit", "10")])?;
        let mut items = map::map_item_list(&value["data"]);
        map::dedupe_items(&mut items);
        Ok(items)
    }

    fn image(&self, url: &str) -> lyra_core::Result<Vec<u8>> {
        if !https_no_userinfo(url) {
            return Err(lyra_core::Error::Other("image url must be https".into()));
        }
        let fetched = get_limited(
            &self.inner.agent,
            url,
            &[("User-Agent", USER_AGENT)],
            &[],
            10 * 1024 * 1024,
            https_no_userinfo,
        )?;
        if let Some(err) = map_http_status(fetched.status, fetched.retry_after) {
            return Err(err);
        }
        Ok(fetched.body)
    }

    fn song(&self, id: &str) -> lyra_core::Result<Track> {
        let sf = self.storefront()?;
        let id = path_id(id)?;
        let value = self.get_query(
            &format!("/v1/catalog/{sf}/songs/{id}"),
            &[("include", "albums,artists,library")],
        )?;
        let resource = first_data(&value)?;
        map::map_track(resource).ok_or(lyra_core::Error::NotFound)
    }

    fn radio(&self) -> lyra_core::Result<lyra_core::RadioHome> {
        self.load_radio()
    }

    fn station(&self, id: &str) -> lyra_core::Result<lyra_core::Station> {
        self.load_station(id)
    }

    fn station_for_song(&self, id: &str) -> lyra_core::Result<lyra_core::Station> {
        self.load_song_station(id)
    }

    fn station_for_artist(&self, id: &str) -> lyra_core::Result<lyra_core::Station> {
        self.load_artist_station(id)
    }

    fn autoplay_station(&self, ids: &[String]) -> lyra_core::Result<String> {
        self.create_continuous_station(ids)
    }

    fn autoplay_tracks(
        &self,
        id: &str,
        _offset: usize,
        limit: usize,
    ) -> lyra_core::Result<lyra_core::StationTracks> {
        self.load_station_page(id, limit)
    }

    fn station_tracks(
        &self,
        id: &str,
        offset: usize,
    ) -> lyra_core::Result<lyra_core::StationTracks> {
        self.load_station_tracks(id, offset)
    }

    fn add_to_library(&self, kind: lyra_core::LibraryAdd, id: &str) -> lyra_core::Result<()> {
        self.add_catalog_to_library(kind, id)
    }

    fn create_library_playlist(
        &self,
        name: &str,
        description: Option<&str>,
        tracks: &[Track],
    ) -> lyra_core::Result<Playlist> {
        playlists::create_library_playlist(self, name, description, tracks)
    }

    fn add_playlist_tracks(&self, id: &str, tracks: &[Track]) -> lyra_core::Result<()> {
        playlists::add_playlist_tracks(self, id, tracks)
    }
}

/// Some storefronts only provide ordinary line-timed lyrics. An absent
/// syllable resource must not hide a usable transcript.
fn fetch_lyrics(
    mut get: impl FnMut(&str) -> lyra_core::Result<serde_json::Value>,
) -> lyra_core::Result<Lyrics> {
    let parse = |value: serde_json::Value| {
        let attrs = &first_data(&value)?["attributes"];
        for key in ["ttml", "ttmlLocalizations"] {
            if let Some(ttml) = attrs[key].as_str() {
                let parsed = lyrics::parse_ttml(ttml);
                if !parsed.lines.is_empty() {
                    return Ok(parsed);
                }
            }
        }
        Err(lyra_core::Error::NotFound)
    };
    match get("syllable-lyrics").and_then(parse) {
        Ok(lyrics) => Ok(lyrics),
        Err(err) if lyric_failure_blocks_fallback(&err) => Err(err),
        Err(_) => get("lyrics").and_then(parse),
    }
}

/// A rate limit or a transport failure hits both lyric URLs. An HTTP 5xx on the
/// syllable resource can still leave ordinary line lyrics usable.
fn lyric_failure_blocks_fallback(err: &lyra_core::Error) -> bool {
    match err {
        lyra_core::Error::Network(msg) => {
            let msg = msg.to_ascii_lowercase();
            msg.contains("429") || !msg.contains("http ")
        }
        _ => false,
    }
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_resolve(Some(Duration::from_secs(4)))
        .timeout_connect(Some(Duration::from_secs(4)))
        .timeout_send_request(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(12)))
        .timeout_global(Some(Duration::from_secs(25)))
        .https_only(true)
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

fn is_presend_timeout(err: &ureq::Error) -> bool {
    matches!(
        err,
        ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve)
    )
}

pub(crate) struct HttpText {
    pub status: u16,
    pub retry_after: Option<Duration>,
    pub body: Vec<u8>,
}

/// Map an HTTP status. 429 keeps `Retry-After` so callers can back off.
/// Response bodies are not included: they can echo tokens.
pub(crate) fn map_http_status(
    status: u16,
    retry_after: Option<Duration>,
) -> Option<lyra_core::Error> {
    match status {
        200..=299 => None,
        401 | 403 => Some(lyra_core::Error::Unauthorized),
        404 => Some(lyra_core::Error::NotFound),
        429 => {
            let wait = retry_after
                .map(|delay| format!("; retry after {}s", delay.as_secs().max(1)))
                .unwrap_or_default();
            Some(lyra_core::Error::Network(format!("HTTP 429{wait}")))
        }
        code => Some(lyra_core::Error::Network(format!("HTTP {code}"))),
    }
}

pub(crate) fn parse_retry_after(value: &str) -> Option<Duration> {
    parse_retry_after_at(value, unix_secs())
}

/// `Retry-After` as delta-seconds or an IMF-fix HTTP date. Capped by [`retry_delay`].
pub(crate) fn parse_retry_after_at(value: &str, now: u64) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = http_date(value)?;
    Some(Duration::from_secs(when.saturating_sub(now)))
}

/// Wait before another GET. 429 prefers `Retry-After`. 5xx and transport errors
/// use bounded exponential backoff with jitter. Never longer than 30 seconds.
pub(crate) fn retry_delay(attempt: u32, status: u16, retry_after: Option<Duration>) -> Duration {
    let wait = if status == 429 {
        retry_after.unwrap_or_else(|| backoff(attempt))
    } else {
        backoff(attempt)
    };
    wait.min(RETRY_CAP)
}

fn backoff(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(4);
    let base = Duration::from_millis(400).saturating_mul(1u32 << shift);
    let capped = base.min(RETRY_CAP);
    let half = capped / 2;
    (half + jitter(half)).min(RETRY_CAP)
}

fn jitter(span: Duration) -> Duration {
    let nanos = span.as_nanos();
    if nanos == 0 {
        return Duration::ZERO;
    }
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut current = STATE.load(Ordering::Relaxed);
    if current == 0 {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            ^ (std::process::id() as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
            | 1;
        let _ = STATE.compare_exchange(0, seed, Ordering::Relaxed, Ordering::Relaxed);
        current = seed;
    }
    // Lock-free xorshift64* step; no `/dev/urandom` open/read per retry.
    let mut x = current;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    STATE.store(x | 1, Ordering::Relaxed);
    let n = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
    Duration::from_nanos((n as u128 % nanos) as u64)
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn http_date(value: &str) -> Option<u64> {
    // IMF-fixdate: `Sun, 06 Nov 1994 08:49:37 GMT`
    let rest = value.split_once(',')?.1.trim();
    let mut parts = rest.split_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i32 = parts.next()?.parse().ok()?;
    let clock = parts.next()?;
    if parts.next() != Some("GMT") {
        return None;
    }
    let mut hm = clock.split(':');
    let hour: u32 = hm.next()?.parse().ok()?;
    let min: u32 = hm.next()?.parse().ok()?;
    let sec: u32 = hm.next()?.parse().ok()?;
    if hour > 23 || min > 59 || sec > 60 || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    let secs = days * 86_400 + i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec);
    u64::try_from(secs).ok()
}

/// Howard Hinnant's civil-from-days, inverted. `None` if the day is not in the month.
fn days_from_civil(year: i32, month: u32, day: u32) -> Option<i64> {
    let month_len = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let len = month_len.get(month as usize - 1).copied()?;
    let len = if month == 2 && leap { 29 } else { len };
    if day == 0 || day > len {
        return None;
    }
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

pub(crate) fn map_ureq(err: ureq::Error) -> lyra_core::Error {
    match err {
        ureq::Error::StatusCode(code) => {
            map_http_status(code, None).unwrap_or(lyra_core::Error::Network(format!("HTTP {code}")))
        }
        ureq::Error::Json(_) => lyra_core::Error::Other("invalid JSON response".into()),
        ureq::Error::BodyExceedsLimit(_) => {
            lyra_core::Error::Other("response exceeds size limit".into())
        }
        other => lyra_core::Error::Network(redact_secrets(&other.to_string())),
    }
}

/// GET with a hard redirect cap. Redirects are followed only when `allow` accepts
/// the next URL, so a `Location` cannot carry the bearer token off-host.
///
/// Idempotent GETs retry 429 (honoring `Retry-After`) and 5xx/transport errors
/// with bounded backoff, at most 3 attempts. POSTs do not use this. The UI thread
/// calls [`forbid_retries_on_this_thread`] so a retry never sleeps there.
pub(crate) fn get_limited(
    agent: &ureq::Agent,
    start_url: &str,
    headers: &[(&str, &str)],
    query: &[(&str, &str)],
    limit: u64,
    allow: impl Fn(&str) -> bool,
) -> lyra_core::Result<HttpText> {
    if retries_blocked() {
        return get_once(agent, start_url, headers, query, limit, &allow);
    }
    let mut attempt = 1u32;
    loop {
        match get_once(agent, start_url, headers, query, limit, &allow) {
            Ok(fetched) if retryable_status(fetched.status) && attempt < MAX_ATTEMPTS => {
                let wait = retry_delay(attempt, fetched.status, fetched.retry_after);
                std::thread::sleep(wait);
                attempt += 1;
            }
            Ok(fetched) => return Ok(fetched),
            Err(err) if retryable_transport(&err) && attempt < MAX_ATTEMPTS => {
                std::thread::sleep(retry_delay(attempt, 0, None));
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

fn retryable_status(status: u16) -> bool {
    status == 429 || (500..600).contains(&status)
}

fn retryable_transport(err: &lyra_core::Error) -> bool {
    match err {
        lyra_core::Error::Network(msg) => !msg.contains("HTTP "),
        _ => false,
    }
}

fn get_once(
    agent: &ureq::Agent,
    start_url: &str,
    headers: &[(&str, &str)],
    query: &[(&str, &str)],
    limit: u64,
    allow: impl Fn(&str) -> bool,
) -> lyra_core::Result<HttpText> {
    if !allow(start_url) {
        return Err(lyra_core::Error::Other("refused request url".into()));
    }
    let mut url = start_url.to_string();
    let mut send_query = true;
    for _ in 0..5 {
        let mut request = agent.get(&url);
        for (key, value) in headers {
            request = request.header(*key, *value);
        }
        if send_query {
            for (key, value) in query {
                request = request.query(*key, *value);
            }
        }
        let mut response = request.call().map_err(map_ureq)?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after);
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_string();
            let _ = response.body_mut().with_config().limit(limit).read_to_vec();
            let next = resolve_redirect(&url, &location)
                .ok_or_else(|| lyra_core::Error::Other("invalid redirect".into()))?;
            if !allow(&next) {
                return Err(lyra_core::Error::Other("refused redirect".into()));
            }
            url = next;
            send_query = false;
            continue;
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(map_ureq)?;
        return Ok(HttpText {
            status,
            retry_after,
            body,
        });
    }
    Err(lyra_core::Error::Other("too many redirects".into()))
}

fn recommendation_needs_expand(rec: &serde_json::Value) -> bool {
    let has_next = |rel: &str| {
        rec.get("relationships")
            .and_then(|r| r.get(rel))
            .and_then(|r| r.get("next"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    if has_next("contents") || has_next("recommendations") {
        return true;
    }
    let nested_recs = rec
        .pointer("/relationships/recommendations/data")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|children| children.iter().any(recommendation_needs_expand));
    if nested_recs {
        return true;
    }
    rec.pointer("/relationships/contents/data")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .filter(|item| map::is_personal_recommendation(item))
                .any(recommendation_needs_expand)
        })
}

#[cfg(test)]
fn expand_recommendation_with(
    rec: &mut serde_json::Value,
    depth: u8,
    max_pages: usize,
    budget: &mut usize,
    fetch: &mut impl FnMut(&str) -> lyra_core::Result<serde_json::Value>,
) -> lyra_core::Result<()> {
    expand_recommendation_with_urls(
        rec,
        depth,
        max_pages,
        budget,
        absolute_api,
        api_host_allowed,
        fetch,
    )
}

fn expand_recommendation_with_urls(
    rec: &mut serde_json::Value,
    depth: u8,
    max_pages: usize,
    budget: &mut usize,
    to_absolute: impl Fn(&str) -> String + Copy,
    allow: impl Fn(&str) -> bool + Copy,
    fetch: &mut impl FnMut(&str) -> lyra_core::Result<serde_json::Value>,
) -> lyra_core::Result<()> {
    if depth > 4 || *budget == 0 {
        return Ok(());
    }
    for rel in ["contents", "recommendations"] {
        if *budget == 0 {
            return Ok(());
        }
        if let Some(next) = relationship_next(rec, rel) {
            let limit = max_pages.min(*budget);
            match paginate_max_with(&next, limit, to_absolute, allow, |url| {
                *budget = budget.saturating_sub(1);
                fetch(url)
            }) {
                Ok(more) => append_relationship(rec, rel, more),
                Err(lyra_core::Error::SessionExpired) => {
                    return Err(lyra_core::Error::SessionExpired);
                }
                Err(err) => log::warn!("recommendation {rel} next unavailable: {err}"),
            }
        }
    }
    if *budget == 0 {
        return Ok(());
    }
    for pointer in [
        "/relationships/recommendations/data",
        "/relationships/contents/data",
    ] {
        let only_recs = pointer == "/relationships/contents/data";
        if let Some(nested) = rec
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_array_mut)
        {
            for child in nested {
                if *budget == 0 {
                    break;
                }
                if only_recs && !map::is_personal_recommendation(child) {
                    continue;
                }
                expand_recommendation_with_urls(
                    child,
                    depth + 1,
                    max_pages,
                    budget,
                    to_absolute,
                    allow,
                    fetch,
                )?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn expand_recommendation_atomic(
    rec: &mut serde_json::Value,
    depth: u8,
    max_pages: usize,
    budget: &AtomicUsize,
    expired: &AtomicBool,
    to_absolute: impl Fn(&str) -> String + Copy,
    allow: impl Fn(&str) -> bool + Copy,
    fetch: &impl Fn(&str) -> lyra_core::Result<serde_json::Value>,
) -> lyra_core::Result<()> {
    if depth > 4 || expired.load(Ordering::Relaxed) || budget.load(Ordering::Relaxed) == 0 {
        return Ok(());
    }
    for rel in ["contents", "recommendations"] {
        if expired.load(Ordering::Relaxed) || budget.load(Ordering::Relaxed) == 0 {
            return Ok(());
        }
        if let Some(next) = relationship_next(rec, rel) {
            let mut pages_left = max_pages;
            let mut next_opt = Some(to_absolute(&next));
            let mut more = Vec::new();
            let mut seen = HashSet::new();
            while pages_left > 0 {
                let Some(candidate) = next_opt.take() else {
                    break;
                };
                if expired.load(Ordering::Relaxed) {
                    return Err(lyra_core::Error::SessionExpired);
                }
                let Some(url) = accept_page_url_with(&candidate, &mut seen, to_absolute, allow)?
                else {
                    break;
                };
                if !claim_budget(budget) {
                    break;
                }
                pages_left -= 1;
                match fetch(&url) {
                    Ok(mut page) => {
                        next_opt = next_link(&page);
                        more.extend(take_data_array(&mut page));
                    }
                    Err(lyra_core::Error::SessionExpired) => {
                        expired.store(true, Ordering::Relaxed);
                        return Err(lyra_core::Error::SessionExpired);
                    }
                    Err(err) => {
                        log::warn!("recommendation {rel} next unavailable: {err}");
                        break;
                    }
                }
            }
            if !more.is_empty() {
                append_relationship(rec, rel, more);
            }
        }
    }
    if expired.load(Ordering::Relaxed) || budget.load(Ordering::Relaxed) == 0 {
        return Ok(());
    }
    for pointer in [
        "/relationships/recommendations/data",
        "/relationships/contents/data",
    ] {
        let only_recs = pointer == "/relationships/contents/data";
        if let Some(nested) = rec
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_array_mut)
        {
            for child in nested {
                if expired.load(Ordering::Relaxed) || budget.load(Ordering::Relaxed) == 0 {
                    break;
                }
                if only_recs && !map::is_personal_recommendation(child) {
                    continue;
                }
                expand_recommendation_atomic(
                    child,
                    depth + 1,
                    max_pages,
                    budget,
                    expired,
                    to_absolute,
                    allow,
                    fetch,
                )?;
            }
        }
    }
    Ok(())
}

fn claim_budget(budget: &AtomicUsize) -> bool {
    budget
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
        .is_ok()
}

fn relationship_next(rec: &serde_json::Value, rel: &str) -> Option<String> {
    rec.get("relationships")?
        .get(rel)?
        .get("next")?
        .as_str()
        .filter(|next| !next.is_empty())
        .map(str::to_string)
}

/// Puts Recently Played near the top unless Apple's feed has it, and takes Heavy Rotation
/// off Home: Lyra shows it with Made for You.
/// The live Recently Played list replaces the feed's copy in place, which can
/// lag by minutes. Without the live list, the feed's copy stays.
#[cfg(test)]
fn merge_home_shelves(shelves: &mut Vec<Shelf>, recent: Option<Shelf>) {
    merge_home_shelves_with_top_picks(shelves, recent, None);
}

fn merge_home_shelves_with_top_picks(
    shelves: &mut Vec<Shelf>,
    recent: Option<Shelf>,
    top_picks_id: Option<&str>,
) {
    shelves.retain(|sh| !sh.title.trim().eq_ignore_ascii_case("heavy rotation"));
    if let Some(recent_shelf) = recent {
        if let Some(existing) = shelves
            .iter_mut()
            .find(|sh| sh.title.trim().eq_ignore_ascii_case("recently played"))
        {
            existing.items = recent_shelf.items;
            return;
        }
        let pos = if shelves.first().is_some_and(|sh| {
            top_picks_id.is_some_and(|id| sh.id == id)
                || sh
                    .title
                    .trim()
                    .to_ascii_lowercase()
                    .starts_with("top picks")
        }) {
            1
        } else {
            0
        };
        shelves.insert(pos, recent_shelf);
    }
}

#[cfg(test)]
fn paginate(
    first_url: &str,
    fetch: impl FnMut(&str) -> lyra_core::Result<serde_json::Value>,
) -> lyra_core::Result<Vec<serde_json::Value>> {
    paginate_max_with(first_url, MAX_PAGES, absolute_api, api_host_allowed, fetch)
}

fn paginate_max_with(
    first_url: &str,
    max_pages: usize,
    to_absolute: impl Fn(&str) -> String,
    allow: impl Fn(&str) -> bool,
    mut fetch: impl FnMut(&str) -> lyra_core::Result<serde_json::Value>,
) -> lyra_core::Result<Vec<serde_json::Value>> {
    let mut next = Some(to_absolute(first_url));
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..max_pages {
        let Some(candidate) = next.take() else {
            return Ok(out);
        };
        let Some(url) = accept_page_url_with(&candidate, &mut seen, &to_absolute, &allow)? else {
            return Ok(out);
        };
        let mut page = fetch(&url)?;
        next = next_link(&page);
        out.extend(take_data_array(&mut page));
    }
    if next.is_some() {
        log::warn!(
            "stopped pagination after {max_pages} pages; returning the {} resources already loaded",
            out.len()
        );
    }
    Ok(out)
}

#[cfg(test)]
fn accept_page_url(url: &str, seen: &mut HashSet<String>) -> lyra_core::Result<Option<String>> {
    accept_page_url_with(url, seen, absolute_api, api_host_allowed)
}

/// `None` stops pagination without requesting (off-host `next` must not receive the token).
fn accept_page_url_with(
    url: &str,
    seen: &mut HashSet<String>,
    to_absolute: impl Fn(&str) -> String,
    allow: impl Fn(&str) -> bool,
) -> lyra_core::Result<Option<String>> {
    let absolute = to_absolute(url);
    if !allow(&absolute) {
        log::warn!("stopped pagination: next link is not on amp-api");
        return Ok(None);
    }
    let canonical = strip_fragment(&absolute);
    if !seen.insert(canonical.clone()) {
        return Err(lyra_core::Error::Other("pagination loop".into()));
    }
    Ok(Some(canonical))
}

fn next_link(page: &serde_json::Value) -> Option<String> {
    page.get("next")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn take_data_array(page: &mut serde_json::Value) -> Vec<serde_json::Value> {
    let resources = page.get_mut("resources").map(serde_json::Value::take);
    let mut items = match page.get_mut("data").map(serde_json::Value::take) {
        Some(serde_json::Value::Array(items)) => items,
        _ => Vec::new(),
    };
    if let Some(serde_json::Value::Object(map)) = resources.as_ref() {
        for item in &mut items {
            hydrate_resource(item, map, 0);
        }
    }
    items
}

/// Resolves JSON:API `{id, type}` resource stubs from a top-level `resources[type][id]` map
/// (as returned by amp-api `format[resources]=map` responses), preserving stub `meta`.
fn hydrate_resource(
    value: &mut serde_json::Value,
    resources: &serde_json::Map<String, serde_json::Value>,
    depth: u8,
) {
    if depth > 5 {
        return;
    }
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    if !obj.contains_key("attributes")
        && let (Some(id), Some(kind)) = (
            obj.get("id").and_then(serde_json::Value::as_str),
            obj.get("type").and_then(serde_json::Value::as_str),
        )
        && let Some(full) = resources
            .get(kind)
            .and_then(|bucket| bucket.get(id))
            .and_then(serde_json::Value::as_object)
    {
        let stub_meta = obj.get("meta").cloned();
        for (k, v) in full {
            if !obj.contains_key(k) {
                obj.insert(k.clone(), v.clone());
            }
        }
        if let Some(meta) = stub_meta {
            obj.entry("meta".to_string()).or_insert(meta);
        }
    }
    if let Some(rels) = obj
        .get_mut("relationships")
        .and_then(serde_json::Value::as_object_mut)
    {
        for rel in rels.values_mut() {
            if let Some(data) = rel
                .get_mut("data")
                .and_then(serde_json::Value::as_array_mut)
            {
                for child in data {
                    hydrate_resource(child, resources, depth + 1);
                }
            }
        }
    }
}

fn api_host_allowed(url: &str) -> bool {
    https_host(url).is_some_and(|host| host.eq_ignore_ascii_case("amp-api.music.apple.com"))
}

pub(crate) fn browse_host_allowed(url: &str) -> bool {
    https_host(url).is_some_and(|host| host.eq_ignore_ascii_case("music.apple.com"))
}

fn https_no_userinfo(url: &str) -> bool {
    https_host(url).is_some()
}

fn https_host(url: &str) -> Option<&str> {
    let rest = url.trim().strip_prefix("https://")?;
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
    if hostport.is_empty() || hostport.contains('@') {
        return None;
    }
    let host = match hostport.rsplit_once(':') {
        Some((host, port))
            if !host.is_empty()
                && !host.contains(':')
                && !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            host
        }
        None => hostport,
        Some(_) => return None,
    };
    Some(host)
}

fn resolve_redirect(current: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.is_empty() {
        return None;
    }
    if location.starts_with("https://") || location.starts_with("http://") {
        return Some(location.to_string());
    }
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!("https://{rest}"));
    }
    let origin = current.split(['?', '#']).next()?;
    if location.starts_with('/') {
        let mut parts = origin.splitn(4, '/');
        let scheme = parts.next()?;
        let empty = parts.next()?;
        let host = parts.next()?;
        if empty.is_empty() {
            return Some(format!("{scheme}//{host}{location}"));
        }
        return None;
    }
    let base = origin
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or(origin);
    Some(format!("{base}/{location}"))
}

fn strip_fragment(url: &str) -> String {
    url.split('#').next().unwrap_or(url).to_string()
}

fn redact_secrets(input: &str) -> String {
    let mut out = redact_jwts(input);
    for field in ["musicUserToken", "mediaUserToken", "music_user_token"] {
        out = redact_json_string_field(&out, field);
    }
    out = redact_header_value(&out, "Media-User-Token");
    out = redact_header_value(&out, "Authorization");
    out = redact_cookie(&out, "media-user-token");
    out
}

fn redact_jwts(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("eyJ") {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let len = jwt_len(tail);
        if len >= 8 {
            out.push_str("<redacted>");
            rest = &tail[len..];
        } else {
            out.push_str("eyJ");
            rest = &tail[3..];
        }
    }
    out.push_str(rest);
    out
}

fn redact_json_string_field(input: &str, field: &str) -> String {
    let needle = format!("\"{field}\"");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(&needle) {
        out.push_str(&rest[..start + needle.len()]);
        rest = &rest[start + needle.len()..];
        let trimmed = rest.trim_start();
        let skipped = rest.len() - trimmed.len();
        if let Some(value) = trimmed.strip_prefix(':') {
            let after = value.trim_start();
            let colon_skip = value.len() - after.len();
            if let Some(quoted) = after.strip_prefix('"')
                && let Some(end) = quoted.find('"')
            {
                out.push_str(&rest[..skipped]);
                out.push(':');
                out.push_str(&value[..colon_skip]);
                out.push_str("\"<redacted>\"");
                rest = &quoted[end + 1..];
                continue;
            }
        }
    }
    out.push_str(rest);
    out
}

fn redact_header_value(input: &str, header: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = find_ignore_ascii_case(rest, header) {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let after_name = &tail[header.len()..];
        let Some(colon) = after_name.find(':') else {
            out.push_str(&tail[..header.len()]);
            rest = after_name;
            continue;
        };
        let value = after_name[colon + 1..].trim_start();
        let prefix_len = tail.len() - value.len();
        out.push_str(&tail[..prefix_len]);
        if header.eq_ignore_ascii_case("authorization")
            && value.len() >= 7
            && value[..7].eq_ignore_ascii_case("bearer ")
        {
            out.push_str("Bearer <redacted>");
            rest = skip_token(&value[7..]);
        } else {
            out.push_str("<redacted>");
            rest = skip_token(value);
        }
    }
    out.push_str(rest);
    out
}

fn redact_cookie(input: &str, name: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let needle = format!("{name}=");
    while let Some(start) = find_ignore_ascii_case(rest, &needle) {
        out.push_str(&rest[..start + needle.len()]);
        let value = &rest[start + needle.len()..];
        out.push_str("<redacted>");
        rest = skip_cookie(value);
    }
    out.push_str(rest);
    out
}

fn find_ignore_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn skip_token(value: &str) -> &str {
    let end = value
        .find(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .unwrap_or(value.len());
    &value[end..]
}

fn skip_cookie(value: &str) -> &str {
    let end = value
        .find(|c: char| c.is_whitespace() || c == ';')
        .unwrap_or(value.len());
    &value[end..]
}

fn jwt_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let mut dots = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' => index += 1,
            b'.' => {
                dots += 1;
                index += 1;
                if dots > 2 {
                    break;
                }
            }
            _ => break,
        }
    }
    if dots == 2 { index } else { 0 }
}

fn signed_in_exp_expired(state: &CredsState, now: u64) -> bool {
    !state.creds.media_user_token.is_empty()
        && state
            .developer_token_exp
            .is_some_and(|exp| !token::token_fresh(exp, now))
}

fn stored_token_reusable(state: &CredsState, now: u64) -> bool {
    if state.creds.developer_token.is_empty() {
        return false;
    }
    match state.developer_token_exp {
        Some(exp) => token::token_fresh(exp, now),
        None => true,
    }
}

fn lock_creds(mutex: &Mutex<CredsState>) -> MutexGuard<'_, CredsState> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_locale(mutex: &Mutex<Option<locale::Cache>>) -> MutexGuard<'_, Option<locale::Cache>> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_cache(mutex: &Mutex<CatalogCache>) -> MutexGuard<'_, CatalogCache> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_unit(mutex: &Mutex<()>) -> MutexGuard<'_, ()> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn append_relationship(resource: &mut serde_json::Value, name: &str, more: Vec<serde_json::Value>) {
    let Some(rel) = resource
        .get_mut("relationships")
        .and_then(|rels| rels.get_mut(name))
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    let entry = rel
        .entry("data")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    if let Some(data) = entry.as_array_mut() {
        data.extend(more);
    }
}

fn first_data(value: &serde_json::Value) -> lyra_core::Result<&serde_json::Value> {
    value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .and_then(|items| items.first())
        .ok_or(lyra_core::Error::NotFound)
}

fn take_first_data(mut value: serde_json::Value) -> lyra_core::Result<serde_json::Value> {
    match value.get_mut("data").map(serde_json::Value::take) {
        Some(serde_json::Value::Array(mut items)) if !items.is_empty() => Ok(items.swap_remove(0)),
        _ => Err(lyra_core::Error::NotFound),
    }
}

#[cfg(test)]
fn absolute_api(url_or_path: &str) -> String {
    let trimmed = url_or_path.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_string()
    } else if trimmed.starts_with('/') {
        format!("{API_BASE}{trimmed}")
    } else {
        format!("{API_BASE}/{trimmed}")
    }
}

fn path_id(id: &str) -> lyra_core::Result<String> {
    if id.is_empty() {
        Err(lyra_core::Error::NotFound)
    } else {
        Ok(encode_segment(id))
    }
}

pub(crate) fn encode_segment(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => {
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
    }
    out
}

fn header_safe(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (32..127).contains(&byte))
}

#[cfg(test)]
pub(crate) fn fixture(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read fixture {name}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_reads_ask_for_the_library_relationship() {
        assert!(ALBUM_INCLUDE.split(',').any(|part| part == "library"));
        assert!(ALBUM_SONG_INCLUDE.split(',').any(|part| part == "library"));
        assert!(PLAYLIST_INCLUDE.split(',').any(|part| part == "library"));
        assert!(
            PLAYLIST_SONG_INCLUDE
                .split(',')
                .any(|part| part == "library")
        );
        assert!(
            PLAYLIST_SONG_INCLUDE
                .split(',')
                .any(|part| part == "artists")
        );
        assert!(
            PLAYLIST_SONG_INCLUDE
                .split(',')
                .any(|part| part == "albums")
        );
    }

    #[test]
    fn recently_added_is_the_library_resource_not_play_history() {
        assert_eq!(RECENTLY_ADDED_PATH, "/v1/me/library/recently-added");
        assert_eq!(RECENTLY_PLAYED_PATH, "/v1/me/recent/played");
        let signed_out = AppleMusic::new(Credentials::default());
        let err = Catalog::recently_added(&signed_out).unwrap_err();
        assert!(matches!(err, lyra_core::Error::Unauthorized));
    }

    #[test]
    fn library_song_pages_join_catalog_ids() {
        let first = "https://amp-api.music.apple.com/v1/me/library/songs?limit=100&offset=0";
        let second = "https://amp-api.music.apple.com/v1/me/library/songs?limit=100&offset=100";
        let pages = paginate(first, |url| {
            let (id, next) = if url.contains("offset=100") {
                ("9002", None)
            } else {
                ("9001", Some(second))
            };
            Ok(serde_json::json!({
                "data": [{
                    "id": format!("i.{id}"),
                    "type": "library-songs",
                    "attributes": {
                        "name": id,
                        "artistName": "A",
                        "playParams": { "catalogId": id }
                    }
                }],
                "next": next,
            }))
        })
        .unwrap();
        let tracks = map::map_collected_tracks(&pages);
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["9001", "9002"]
        );
    }

    #[test]
    fn redacts_media_user_tokens_and_bearer_values() {
        let raw = concat!(
            "Media-User-Token: mut-secret\n",
            "Authorization: Bearer bearer-secret\n",
            r#"{"musicUserToken":"json-secret","mediaUserToken":"json2","music_user_token":"json3"}"#,
            "\nCookie: media-user-token=cookie-secret; theme=dark\n",
        );
        let out = redact_secrets(raw);
        for secret in [
            "mut-secret",
            "bearer-secret",
            "json-secret",
            "json2",
            "json3",
            "cookie-secret",
        ] {
            assert!(!out.contains(secret), "{out}");
        }
        assert!(out.contains("<redacted>"));
        assert!(out.contains("theme=dark"));
    }

    #[test]
    fn expired_signed_in_developer_token_drops_the_pair_once() {
        let client = AppleMusic::new(Credentials {
            developer_token: "eyJhbGciOiJub25lIn0.eyJleHAiOjF9.e30".into(),
            media_user_token: "mut-secret".into(),
            storefront: "us".into(),
        });
        let err = client.developer_token().unwrap_err();
        assert!(matches!(err, lyra_core::Error::SessionExpired));
        assert!(!err.to_string().contains("mut-secret"));
        let creds = client.credentials();
        assert!(creds.developer_token.is_empty());
        assert!(creds.media_user_token.is_empty());
        // Already dropped: a repeat must not invent a new pair or loop.
        client.drop_user_session();
        assert!(client.credentials().media_user_token.is_empty());
    }

    #[test]
    fn client_is_clone_send_sync() {
        fn assert_bounds<T: Clone + Send + Sync>() {}
        assert_bounds::<AppleMusic>();
    }

    #[test]
    fn empty_storefront_defaults_without_logging_secrets() {
        let signed_out = AppleMusic::new(Credentials {
            developer_token: "secret-token".into(),
            media_user_token: String::new(),
            storefront: String::new(),
        });
        assert_eq!(signed_out.storefront().unwrap(), "us");
        let client = AppleMusic::new(Credentials {
            developer_token: "secret-token".into(),
            media_user_token: "secret-mut".into(),
            storefront: String::new(),
        });
        let rendered = format!("{client:?}");
        assert!(!rendered.contains("secret-token"));
        assert!(!rendered.contains("secret-mut"));
        assert!(rendered.contains("<redacted>"));
        // A signed-in account must not be reported as the US storefront until
        // GET /v1/me/storefront says so. Calling storefront() here would hit the network.
        assert!(locale::resolve_storefront("", true, None).is_err());
        assert_eq!(
            locale::resolve_storefront("", true, Some("gb")).unwrap(),
            "gb"
        );
    }

    #[test]
    fn status_mapping_keeps_retry_after_and_hides_bodies() {
        assert!(matches!(
            map_http_status(401, None),
            Some(lyra_core::Error::Unauthorized)
        ));
        assert!(matches!(
            map_http_status(403, None),
            Some(lyra_core::Error::Unauthorized)
        ));
        assert!(matches!(
            map_http_status(404, None),
            Some(lyra_core::Error::NotFound)
        ));
        let limited = map_http_status(429, Some(Duration::from_secs(30))).expect("429");
        let text = limited.to_string();
        assert!(text.contains("429"));
        assert!(text.contains("30"));
        assert!(!text.contains("eyJ"));
        assert_eq!(parse_retry_after(" 12 "), Some(Duration::from_secs(12)));
        assert_eq!(parse_retry_after("soon"), None);
        assert_eq!(
            parse_retry_after_at("Sun, 06 Nov 1994 08:49:37 GMT", 784111777),
            Some(Duration::from_secs(0))
        );
        assert_eq!(
            parse_retry_after_at("Sun, 06 Nov 1994 08:49:37 GMT", 784111767),
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            retry_delay(1, 429, Some(Duration::from_secs(120))),
            RETRY_CAP
        );
        assert!(retry_delay(1, 500, None) <= RETRY_CAP);
    }

    #[test]
    fn pagination_stops_on_a_loop_and_refuses_off_host_next() {
        let mut seen = HashSet::new();
        let first = accept_page_url("/v1/me/library/songs?offset=0", &mut seen)
            .unwrap()
            .expect("first page");
        assert!(first.starts_with("https://amp-api.music.apple.com/"));
        let err = accept_page_url(&first, &mut seen).unwrap_err();
        assert!(err.to_string().contains("pagination loop"));

        let mut seen = HashSet::new();
        let stolen =
            accept_page_url("https://evil.example/next?token=secret-token", &mut seen).unwrap();
        assert!(stolen.is_none(), "off-host next must not be requested");

        let pages = paginate("/v1/catalog/us/albums", |_| {
            Ok(serde_json::json!({
                "data": [{"id": "1"}],
                "next": format!("/v1/catalog/us/albums?cursor={}", uuid_like())
            }))
        })
        .expect("the page cap returns what was already loaded");
        assert_eq!(pages.len(), MAX_PAGES);
    }

    fn uuid_like() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(1);
        N.fetch_add(1, Ordering::Relaxed).to_string()
    }

    #[test]
    fn redirects_stay_on_the_allowed_host() {
        assert!(api_host_allowed(
            "https://amp-api.music.apple.com/v1/catalog/us/songs/1"
        ));
        assert!(!api_host_allowed("http://amp-api.music.apple.com/v1"));
        assert!(!api_host_allowed(
            "https://user:secret-token@amp-api.music.apple.com/v1"
        ));
        assert!(!api_host_allowed("https://evil.example/v1"));
        assert_eq!(
            resolve_redirect(
                "https://amp-api.music.apple.com/v1/catalog/us/songs/1",
                "/v1/catalog/us/songs/2"
            )
            .as_deref(),
            Some("https://amp-api.music.apple.com/v1/catalog/us/songs/2")
        );
        assert!(!https_no_userinfo("http://example.test/art.jpg"));
        assert!(!https_no_userinfo("https://user@example.test/art.jpg"));
        assert!(https_no_userinfo("https://example.test/art.jpg"));
    }

    #[test]
    fn merge_home_shelves_orders_recently_played_and_drops_heavy_rotation() {
        let make = |id: &str, title: &str| Shelf {
            id: id.into(),
            title: title.into(),
            items: Vec::new(),
        };
        let mut shelves = vec![
            make("top", "Top Picks for You"),
            make("rec-hr", "Heavy Rotation"),
            make("mfy", "Made for You"),
        ];
        merge_home_shelves(
            &mut shelves,
            Some(make("recently-played", "Recently Played")),
        );
        let titles: Vec<_> = shelves.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Top Picks for You", "Recently Played", "Made for You"]
        );

        // Already present in recommendations: the live list replaces the
        // feed's stale items in place, without a duplicate shelf.
        let item = |id: &str| {
            Item::Album(Album {
                id: id.into(),
                ..Default::default()
            })
        };
        let mut stale = vec![
            make("mfy", "Made for You"),
            Shelf {
                items: vec![item("old")],
                ..make("rec-rp", "Recently Played")
            },
        ];
        merge_home_shelves(
            &mut stale,
            Some(Shelf {
                items: vec![item("new"), item("old")],
                ..make("recently-played", "Recently Played")
            }),
        );
        assert_eq!(stale.len(), 2);
        assert_eq!(stale[1].title, "Recently Played");
        let ids: Vec<_> = stale[1].items.iter().map(|i| i.id()).collect();
        assert_eq!(ids, ["new", "old"]);

        // The live list failed: the feed's copy stays.
        merge_home_shelves(&mut stale, None);
        assert_eq!(stale[1].items.len(), 2);

        // Without Top Picks, Recently Played leads Home.
        let mut no_top = vec![make("mfy", "Made for You")];
        merge_home_shelves(
            &mut no_top,
            Some(make("recently-played", "Recently Played")),
        );
        assert_eq!(no_top[0].title, "Recently Played");
    }

    #[test]
    fn library_album_and_artist_ids_require_user_and_recent_types_cover_containers() {
        let signed_out = AppleMusic::new(Credentials::default());
        assert!(matches!(
            Catalog::album(&signed_out, "l.12345").unwrap_err(),
            lyra_core::Error::Unauthorized
        ));
        assert!(matches!(
            Catalog::artist(&signed_out, "r.12345").unwrap_err(),
            lyra_core::Error::Unauthorized
        ));
        for required in [
            "albums",
            "library-albums",
            "playlists",
            "library-playlists",
            "stations",
            "artists",
        ] {
            assert!(
                RECENTLY_PLAYED_TYPES.split(',').any(|t| t == required),
                "missing {required} in RECENTLY_PLAYED_TYPES"
            );
        }
        let mut rec = serde_json::json!({
            "relationships": { "contents": { "next": "/v1/me/recommendations/1/contents?offset=10" } }
        });
        append_relationship(&mut rec, "contents", vec![serde_json::json!({"id": "1"})]);
        assert_eq!(
            rec.pointer("/relationships/contents/data")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn expand_recommendation_enforces_budget_and_only_aborts_on_session_expired() {
        let mut tree = serde_json::json!({
            "id": "rec-root",
            "relationships": {
                "contents": {
                    "data": [{ "id": "a0" }],
                    "next": "/v1/me/recommendations/root/contents?offset=1"
                },
                "recommendations": {
                    "data": [
                        {
                            "id": "rec-c1",
                            "relationships": {
                                "contents": {
                                    "data": [],
                                    "next": "/v1/me/recommendations/c1/contents?offset=1"
                                }
                            }
                        },
                        {
                            "id": "rec-c2",
                            "relationships": {
                                "contents": {
                                    "data": [],
                                    "next": "/v1/me/recommendations/c2/contents?offset=1"
                                }
                            }
                        }
                    ],
                    "next": "/v1/me/recommendations/root/recs?offset=2"
                }
            }
        });
        let mut budget = 3;
        let mut calls = 0usize;
        expand_recommendation_with(&mut tree, 0, 2, &mut budget, &mut |url| {
            calls += 1;
            if url.contains("/root/contents") {
                Ok(serde_json::json!({
                    "data": [{ "id": "a1" }],
                    "next": format!("/v1/me/recommendations/root/contents?offset={}", calls + 1)
                }))
            } else {
                Err(lyra_core::Error::Network("HTTP 500".into()))
            }
        })
        .expect("non-SessionExpired error keeps already-loaded items");
        assert_eq!(calls, 3, "expansion must not exceed shared request budget");
        assert_eq!(budget, 0);
        assert_eq!(
            tree.pointer("/relationships/contents/data")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len),
            Some(3)
        );

        let mut expired_rec = serde_json::json!({
            "id": "rec-exp",
            "relationships": {
                "contents": { "next": "/v1/me/recommendations/exp/contents?offset=1" }
            }
        });
        let mut budget = 4;
        let err = expand_recommendation_with(&mut expired_rec, 0, 2, &mut budget, &mut |_| {
            Err(lyra_core::Error::SessionExpired)
        })
        .unwrap_err();
        assert!(matches!(err, lyra_core::Error::SessionExpired));
    }
}

#[cfg(test)]
mod lyric_fetch_tests {
    use super::*;
    #[test]
    fn prefers_syllables_and_falls_back_on_empty_resources() {
        for has_syllables in [true, false] {
            let mut calls = Vec::new();
            let got = fetch_lyrics(|kind| {
                calls.push(kind.to_string());
                if kind == "syllable-lyrics" && !has_syllables {
                    return Ok(serde_json::json!({"data":[]}));
                }
                Ok(serde_json::json!({"data":[{"attributes":{"ttml":"<p begin='0s'>Hello</p>"}}]}))
            })
            .unwrap();
            assert_eq!(got.lines[0].text, "Hello");
            assert_eq!(calls[0], "syllable-lyrics");
            assert_eq!(calls.len(), if has_syllables { 1 } else { 2 });
        }
    }

    #[test]
    fn a_syllable_server_error_still_tries_line_lyrics() {
        let mut calls = Vec::new();
        let got = fetch_lyrics(|kind| {
            calls.push(kind.to_string());
            if kind == "syllable-lyrics" {
                return Err(lyra_core::Error::Network("HTTP 500".into()));
            }
            Ok(serde_json::json!({"data":[{"attributes":{"ttml":"<p begin='0s'>Hello</p>"}}]}))
        })
        .unwrap();
        assert_eq!(got.lines[0].text, "Hello");
        assert_eq!(calls, ["syllable-lyrics", "lyrics"]);

        let mut calls = Vec::new();
        let limited = fetch_lyrics(|kind| {
            calls.push(kind.to_string());
            Err(lyra_core::Error::Network(
                "HTTP 429; retry after 30s".into(),
            ))
        });
        assert!(limited.is_err());
        assert_eq!(calls, ["syllable-lyrics"]);

        let mut calls = Vec::new();
        let offline = fetch_lyrics(|kind| {
            calls.push(kind.to_string());
            Err(lyra_core::Error::Network("connection reset".into()))
        });
        assert!(offline.is_err());
        assert_eq!(calls, ["syllable-lyrics"]);
    }
}

#[cfg(test)]
mod network_and_cache_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;

    struct FakeAmp {
        base: String,
        port: u16,
        paths: Arc<Mutex<Vec<(String, String)>>>,
        stop: Arc<AtomicBool>,
        join: Option<thread::JoinHandle<()>>,
    }

    impl FakeAmp {
        fn start(
            handler: impl Fn(&str, &str, usize) -> Option<(u16, String)> + Send + Sync + 'static,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let paths = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let counter = Arc::new(AtomicUsize::new(0));
            let handler = Arc::new(handler);
            let paths_bg = Arc::clone(&paths);
            let stop_bg = Arc::clone(&stop);
            let join = thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    let Ok((stream, _)) = listener.accept() else {
                        break;
                    };
                    if stop_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    let handler = Arc::clone(&handler);
                    let paths = Arc::clone(&paths_bg);
                    let counter = Arc::clone(&counter);
                    thread::spawn(move || {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let Some((method, target)) = read_req(&stream) else {
                            return;
                        };
                        let seq = counter.fetch_add(1, Ordering::SeqCst);
                        paths.lock().unwrap().push((method.clone(), target.clone()));
                        if let Some((status, body)) = handler(&method, &target, seq) {
                            write_resp(&stream, status, &body);
                        }
                        // If handler returns None, drop/hang simulation is handled inside handler.
                    });
                }
            });
            Self {
                base: format!("http://127.0.0.1:{port}"),
                port,
                paths,
                stop,
                join: Some(join),
            }
        }

        fn count_matching(&self, needle: &str) -> usize {
            self.paths
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, p)| p.contains(needle))
                .count()
        }

        fn total_requests(&self) -> usize {
            self.paths.lock().unwrap().len()
        }

        fn clear_requests(&self) {
            self.paths.lock().unwrap().clear();
        }
    }

    impl Drop for FakeAmp {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn read_req(mut stream: &TcpStream) -> Option<(String, String)> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end;
        loop {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf[..header_end]);
        let mut lines = head.lines();
        let first = lines.next()?;
        let mut parts = first.split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();
        let mut content_len = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':')
                && k.eq_ignore_ascii_case("content-length")
            {
                content_len = v.trim().parse().unwrap_or(0);
            }
        }
        let mut have = buf.len() - header_end;
        while have < content_len {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            have += n;
        }
        Some((method, target))
    }

    fn write_resp(mut stream: &TcpStream, status: u16, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    }

    fn test_agent(recv_timeout: Duration) -> ureq::Agent {
        ureq::Agent::config_builder()
            .timeout_resolve(Some(Duration::from_secs(2)))
            .timeout_connect(Some(Duration::from_secs(2)))
            .timeout_recv_response(Some(recv_timeout))
            .timeout_global(Some(Duration::from_secs(5)))
            .https_only(false)
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into()
    }

    fn test_client(base: &str, storefront: &str) -> AppleMusic {
        AppleMusic::with_test_base(
            Credentials {
                developer_token: "eyJhbGciOiJFUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJBTVBXZWJQbGF5IiwiZXhwIjoxOTk5OTk5OTk5fQ.sig".into(),
                media_user_token: "mut-test".into(),
                storefront: storefront.into(),
            },
            base.to_string(),
            test_agent(Duration::from_secs(2)),
        )
    }

    #[test]
    fn account_storefront_caches_language_and_skips_second_storefront_request() {
        let sf_json = fixture("storefront.json");
        let genres_json = fixture("genres.json");
        let server = FakeAmp::start(move |_, path, _| {
            if path.starts_with("/v1/me/storefront") {
                Some((200, sf_json.clone()))
            } else if path.contains("/genres") {
                Some((200, genres_json.clone()))
            } else {
                Some((404, "{}".into()))
            }
        });
        let client = test_client(&server.base, "");
        let genres = client.genres().unwrap();
        assert_eq!(genres.len(), 3);
        assert_eq!(server.count_matching("/v1/me/storefront"), 1);
        assert_eq!(
            server.count_matching("/v1/storefronts/"),
            0,
            "language must come from /v1/me/storefront without a second lookup"
        );
        assert_eq!(server.count_matching("/v1/catalog/in/genres"), 1);
        // Second genres() call hits cache: 0 additional requests.
        let genres2 = client.genres().unwrap();
        assert_eq!(genres2, genres);
        assert_eq!(server.total_requests(), 2);
    }

    #[test]
    fn browse_runs_in_parallel_and_genre_detail_reuses_cached_genre() {
        let sf_json = fixture("storefront.json");
        let genres_json = fixture("genres.json");
        let charts_json = fixture("charts_genre.json");
        let server = FakeAmp::start(move |_, path, _| {
            if path.starts_with("/v1/storefronts/") {
                return Some((200, sf_json.clone()));
            }
            thread::sleep(Duration::from_millis(45));
            if path.contains("/charts") {
                Some((200, charts_json.clone()))
            } else if path.contains("/genres") {
                Some((200, genres_json.clone()))
            } else {
                Some((404, "{}".into()))
            }
        });
        let client = test_client(&server.base, "us");
        // Prime locale once so we measure Browse itself.
        let _ = client.locale_tag().unwrap();
        server.clear_requests();

        let t0 = Instant::now();
        let home = client.browse().unwrap();
        let browse_ms = t0.elapsed().as_millis();
        assert_eq!(home.genres.len(), 3);
        assert!(!home.charts.is_empty());
        assert_eq!(server.total_requests(), 2);
        // Sequential would be >= 90ms; parallel finishes around 45-75ms.
        assert!(browse_ms < 88, "browse was not parallel: {browse_ms}ms");

        server.clear_requests();
        let pop = client.genre("14").unwrap();
        assert_eq!(pop.genre.name, "Pop");
        assert_eq!(
            server.count_matching("/genres/14"),
            0,
            "warm genres cache should skip GET /genres/14"
        );
        assert_eq!(server.count_matching("/charts"), 1);
        assert_eq!(server.total_requests(), 1);
    }

    #[test]
    fn catalog_requests_keep_song_play_params() {
        // The fixture server returns all attributes even for sparse fieldsets.
        let server = FakeAmp::start(|_, path, _| {
            let name = match path.split('?').next()? {
                "/v1/storefronts/us" => "storefront.json",
                "/v1/catalog/us/artists/5468295" => "artist_views.json",
                "/v1/catalog/us/albums/697194953" => "album_views.json",
                "/v1/catalog/us/search" => "search.json",
                "/v1/catalog/us/charts" => "charts_genre.json",
                _ => return Some((404, "{}".into())),
            };
            Some((200, fixture(name)))
        });
        let client = test_client(&server.base, "us");
        assert!(client.artist("5468295").unwrap().top_songs[0].playable());
        assert!(client.album("697194953").unwrap().tracks[0].playable());
        assert!(client.search("Discovery").unwrap().songs[0].playable());
        client.charts_home().unwrap();

        for (_, path) in server.paths.lock().unwrap().iter() {
            let Some((_, query)) = path.split_once('?') else {
                continue;
            };
            for field in query.split('&') {
                if let Some(fields) = field
                    .strip_prefix("fields[songs]=")
                    .or_else(|| field.strip_prefix("fields%5Bsongs%5D="))
                {
                    assert!(
                        fields
                            .replace("%2C", ",")
                            .split(',')
                            .any(|f| f == "playParams"),
                        "{path}"
                    );
                }
            }
        }
    }

    #[test]
    fn artist_populates_more_by_cache_for_subsequent_album_opens() {
        let sf_json = fixture("storefront.json");
        let artist_json = fixture("artist_views.json");
        let album_json = fixture("album_views.json");
        let server = FakeAmp::start(move |_, path, _| {
            if path.starts_with("/v1/storefronts/") {
                Some((200, sf_json.clone()))
            } else if path.contains("/artists/5468295") {
                Some((200, artist_json.clone()))
            } else if path.contains("/albums/697194953") {
                Some((200, album_json.clone()))
            } else {
                Some((404, "{}".into()))
            }
        });
        let client = test_client(&server.base, "us");
        let _ = client.locale_tag().unwrap();
        server.clear_requests();

        let artist = client.artist("5468295").unwrap();
        assert_eq!(artist.id, "5468295");
        assert_eq!(server.count_matching("/artists/5468295"), 1);

        server.clear_requests();
        let album = client.album("697194953").unwrap();
        assert_eq!(album.title, "Discovery");
        assert_eq!(
            server.count_matching("/artists/5468295"),
            0,
            "more_by must reuse artist albums cached from artist()"
        );
        assert_eq!(server.total_requests(), 1);
    }

    #[test]
    fn home_and_made_for_you_share_recommendations_cache() {
        let sf_json = fixture("storefront.json");
        let recs_json = fixture("recommendations_made_for_you.json");
        let playlists_json = serde_json::json!({
            "data": [{
                "id": "p.replay",
                "type": "library-playlists",
                "attributes": { "name": "Replay 2025", "canEdit": false }
            }]
        })
        .to_string();
        let empty = r#"{"data":[]}"#.to_string();
        let server = FakeAmp::start(move |_, path, _| {
            if path.starts_with("/v1/storefronts/") {
                Some((200, sf_json.clone()))
            } else if path.starts_with("/v1/me/recommendations") {
                Some((200, recs_json.clone()))
            } else if path.starts_with("/v1/me/library/playlists") {
                Some((200, playlists_json.clone()))
            } else {
                Some((200, empty.clone()))
            }
        });
        let client = test_client(&server.base, "us");
        let shelves = client.home().unwrap();
        assert!(!shelves.is_empty());
        assert_eq!(server.count_matching("/v1/me/recommendations"), 1);

        server.clear_requests();
        let mixes = client.made_for_you().unwrap();
        assert!(mixes.iter().any(|p| p.title == "Favourites Mix"));
        assert!(mixes.iter().any(|p| p.title == "Replay 2025"));
        assert_eq!(
            server.count_matching("/v1/me/recommendations"),
            0,
            "made_for_you should reuse recommendations cached by home()"
        );
        assert_eq!(server.count_matching("/v1/me/library/playlists"), 1);
    }

    #[test]
    fn radio_runs_requests_in_parallel_and_caches_station_genres() {
        let live_json = r#"{"data":[{"id":"ra.live","type":"stations","attributes":{"name":"AM1","isLive":true,"playParams":{"format":"stream"}}}]}"#.to_string();
        let personal_json = r#"{"data":[{"id":"ra.p","type":"stations","attributes":{"name":"My Station","isLive":false,"playParams":{"format":"tracks"}}}]}"#.to_string();
        let recent_json = r#"{"data":[]}"#.to_string();
        let genres_json = r#"{"data":[{"id":"sg.1","type":"station-genres","attributes":{"name":"Pop"}},{"id":"sg.2","type":"station-genres","attributes":{"name":"Rock"}}]}"#.to_string();
        let genre_stations_json = r#"{"data":[{"id":"ra.g","type":"stations","attributes":{"name":"Genre Radio","isLive":false,"playParams":{"format":"tracks"}}}]}"#.to_string();
        let server = FakeAmp::start(move |_, path, _| {
            thread::sleep(Duration::from_millis(35));
            if path.contains("apple-music-live-radio") {
                Some((200, live_json.clone()))
            } else if path.contains("personal") {
                Some((200, personal_json.clone()))
            } else if path.contains("/recent/radio-stations") {
                Some((200, recent_json.clone()))
            } else if path.contains("/station-genres/") {
                Some((200, genre_stations_json.clone()))
            } else if path.contains("/station-genres") {
                Some((200, genres_json.clone()))
            } else {
                Some((404, "{}".into()))
            }
        });
        let client = test_client(&server.base, "us");
        let t0 = Instant::now();
        let radio = client.radio().unwrap();
        let elapsed_ms = t0.elapsed().as_millis();
        assert_eq!(radio.live.len(), 1);
        assert!(radio.personal.is_some());
        assert_eq!(radio.genres.len(), 2);
        assert_eq!(radio.genres[0].stations.len(), 1);
        assert_eq!(radio.genres[1].stations.len(), 1);
        assert_eq!(server.total_requests(), 6);
        // 6 sequential requests @ 35ms = >=210ms; parallel 2 waves = ~70-130ms.
        assert!(elapsed_ms < 190, "radio was not parallel: {elapsed_ms}ms");

        // Second radio() hits cached station_genres: only 3 requests (live, personal, recent).
        server.clear_requests();
        let radio2 = client.radio().unwrap();
        assert_eq!(radio2.genres.len(), 2);
        assert_eq!(server.total_requests(), 3);
        assert_eq!(server.count_matching("station-genres"), 0);
    }

    #[test]
    fn post_endpoints_drop_session_on_401() {
        let server = FakeAmp::start(|_, _, _| Some((401, "{}".into())));

        let client = test_client(&server.base, "us");
        let err = client
            .add_to_library(lyra_core::LibraryAdd::Song, "123")
            .unwrap_err();
        assert!(matches!(err, lyra_core::Error::SessionExpired));
        assert!(client.credentials().media_user_token.is_empty());

        let client = test_client(&server.base, "us");
        let err = client
            .create_library_playlist("Test", None, &[])
            .unwrap_err();
        assert!(matches!(err, lyra_core::Error::SessionExpired));
        assert!(client.credentials().media_user_token.is_empty());

        let client = test_client(&server.base, "us");
        let err = client.station_tracks("ra.1", 0).unwrap_err();
        assert!(matches!(err, lyra_core::Error::SessionExpired));
        assert!(client.credentials().media_user_token.is_empty());

        let client = test_client(&server.base, "us");
        let err = client.set_favorite_song("123", true).unwrap_err();
        assert!(matches!(err, lyra_core::Error::SessionExpired));
        assert!(client.credentials().media_user_token.is_empty());
    }

    #[test]
    fn stalled_response_times_out_and_retries_successfully() {
        let genres_json = fixture("genres.json");
        let sf_json = fixture("storefront.json");
        let genre_hits = Arc::new(AtomicUsize::new(0));
        let genre_hits_bg = Arc::clone(&genre_hits);
        let server = FakeAmp::start(move |_, path, _| {
            if path.starts_with("/v1/storefronts/") {
                return Some((200, sf_json.clone()));
            }
            let n = genre_hits_bg.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // Simulate a stalled connection that never replies within recv timeout.
                thread::sleep(Duration::from_millis(600));
                return None;
            }
            Some((200, genres_json.clone()))
        });
        let client = AppleMusic::with_test_base(
            Credentials {
                developer_token: "eyJhbGciOiJFUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJBTVBXZWJQbGF5IiwiZXhwIjoxOTk5OTk5OTk5fQ.sig".into(),
                media_user_token: "mut-test".into(),
                storefront: "us".into(),
            },
            server.base.clone(),
            test_agent(Duration::from_millis(200)),
        );
        let genres = client.genres().unwrap();
        assert_eq!(genres.len(), 3);
        assert_eq!(
            genre_hits.load(Ordering::SeqCst),
            2,
            "stalled first attempt must time out and retry"
        );
    }

    #[test]
    fn home_requests_listen_now_hydrates_resources_and_keeps_top_picks_first() {
        let sf_json = fixture("storefront.json");
        let listen_now_json = serde_json::json!({
            "data": [
                { "id": "rec-top", "type": "personal-recommendation" },
                { "id": "rec-mfy", "type": "personal-recommendation" }
            ],
            "resources": {
                "personal-recommendation": {
                    "rec-top": {
                        "id": "rec-top",
                        "type": "personal-recommendation",
                        "attributes": {
                            "title": { "stringForDisplay": "Ausgewählt für dich" },
                            "display": { "kind": "MusicNotesHeroShelf" }
                        },
                        "relationships": {
                            "contents": {
                                "data": [
                                    { "id": "100", "type": "albums" },
                                    { "id": "pl.mix", "type": "playlists" }
                                ]
                            }
                        }
                    },
                    "rec-mfy": {
                        "id": "rec-mfy",
                        "type": "personal-recommendation",
                        "attributes": {
                            "title": { "stringForDisplay": "Made for You" }
                        },
                        "relationships": {
                            "contents": {
                                "data": [{ "id": "pl.mix", "type": "playlists" }]
                            }
                        }
                    }
                },
                "albums": {
                    "100": {
                        "id": "100",
                        "type": "albums",
                        "attributes": { "name": "Discovery", "artistName": "Daft Punk" }
                    }
                },
                "playlists": {
                    "pl.mix": {
                        "id": "pl.mix",
                        "type": "playlists",
                        "attributes": { "name": "Favorites Mix", "curatorName": "Apple Music" }
                    }
                }
            }
        })
        .to_string();
        let recent_json = serde_json::json!({
            "data": [{
                "id": "200",
                "type": "albums",
                "attributes": { "name": "Cross", "artistName": "Justice" }
            }]
        })
        .to_string();
        let seen_listen_now = Arc::new(AtomicBool::new(false));
        let seen_listen_now_bg = Arc::clone(&seen_listen_now);
        let server = FakeAmp::start(move |_, path, _| {
            if path.starts_with("/v1/storefronts/") {
                Some((200, sf_json.clone()))
            } else if path.starts_with("/v1/me/recommendations") {
                if path.contains("name=listen-now") && path.contains("MusicNotesHeroShelf") {
                    seen_listen_now_bg.store(true, Ordering::SeqCst);
                }
                Some((200, listen_now_json.clone()))
            } else if path.starts_with("/v1/me/recent/played") {
                Some((200, recent_json.clone()))
            } else {
                Some((200, r#"{"data":[]}"#.into()))
            }
        });
        let client = test_client(&server.base, "us");
        let shelves = client.home().unwrap();
        assert!(
            seen_listen_now.load(Ordering::SeqCst),
            "home() must query /v1/me/recommendations with name=listen-now and MusicNotesHeroShelf"
        );
        let titles: Vec<_> = shelves.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Ausgewählt für dich", "Recently Played", "Made for You"],
            "localized MusicNotesHeroShelf must stay ahead of Recently Played"
        );
        assert_eq!(shelves[0].items.len(), 2);
    }

    #[test]
    fn home_falls_back_to_plain_recommendations_when_listen_now_fails() {
        let sf_json = fixture("storefront.json");
        let plain_json = fixture("recommendations_made_for_you.json");
        let server = FakeAmp::start(move |_, path, _| {
            if path.starts_with("/v1/storefronts/") {
                Some((200, sf_json.clone()))
            } else if path.starts_with("/v1/me/recommendations") {
                if path.contains("name=listen-now") {
                    Some((400, "{}".into()))
                } else {
                    Some((200, plain_json.clone()))
                }
            } else {
                Some((200, r#"{"data":[]}"#.into()))
            }
        });
        let client = test_client(&server.base, "us");
        let shelves = client.home().unwrap();
        assert!(shelves.iter().any(|s| s.title == "Made for You"));
        assert_eq!(server.count_matching("/v1/me/recommendations"), 2);

        // 401 must expire the session immediately without falling back.
        let expired_server = FakeAmp::start(|_, path, _| {
            if path.starts_with("/v1/me/recommendations") {
                Some((401, "{}".into()))
            } else {
                Some((200, r#"{"data":[]}"#.into()))
            }
        });
        let expired_client = test_client(&expired_server.base, "us");
        let err = expired_client.home().unwrap_err();
        assert!(matches!(err, lyra_core::Error::SessionExpired));
        assert_eq!(expired_server.count_matching("/v1/me/recommendations"), 1);
    }
}
