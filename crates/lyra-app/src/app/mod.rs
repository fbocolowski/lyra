//! Lyra's state and everything that changes it. Views (in `ui/`) only read it.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Duration;

use lyra_core::{
    Album, Artist, AudioOutputDevice, BrowseHome, DEFAULT_CROSSFADE_SECS, EqualizerSettings, Genre,
    GenreDetail, Item, LoudnessSettings, Lyrics, PlaybackPref, PlayerStatus, Playlist, QualityPref,
    RadioHome, SearchResults, SearchSuggestions, Shelf, SingAlongSettings, SpatialMode,
    StreamQuality, Track, TransitionMode,
};
use rune::{AppHandle, Latest, TextEdit, WindowHandle};
use serde::{Deserialize, Serialize};

use crate::art::{ArtCache, ArtLoader};
use crate::backend::Backend;
use crate::notify::Notifier;
use crate::progress::Progress;
use crate::queue::{Queue, Start};
use crate::sort::{LibrarySort, LibraryViewCache};
use crate::tray::TrayController;
use crate::ui::add_playlist::AddPlaylistMenu;
use crate::ui::menu::{OpenMenu, RowDrag};
use crate::ui::mini::MiniState;
use crate::ui::new_playlist::NewPlaylistEditor;

mod account;
mod autoplay;
mod catalog;
mod desktop;
pub mod downloads;
mod duplicates;
mod lyrics;
mod playback;
mod playlist_edit;
mod playlists;
mod prefs;
mod scrobble;
mod search;
mod smart_playlists;
mod sound;
mod startup;
mod station;
mod updates;

pub use account::{AccountUi, DrmUi, SettingsState};
pub use desktop::FrameLaunch;
pub use duplicates::DuplicateState;
pub use playlists::{PlaylistDrag, PlaylistMenu, apply_track_order, is_favorite_songs};
pub use prefs::{Appearance, PlaybarStyle, Saved, SidebarLogo, WindowFrame, load_saved};
pub use scrobble::{LastFmState, LastFmStatus};
pub use smart_playlists::{RulePicker, SmartPlaylistEditor, SmartRuleDraft};
pub use sound::TrackInfoSheet;
pub use updates::UpdateUi;

// ── Navigation ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LibTab {
    #[default]
    Recent,
    Artists,
    Albums,
    Songs,
    MadeForYou,
    Playlists,
    Downloaded,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Page {
    #[default]
    Home,
    /// Charts and genre categories. Sidebar label is "New".
    Browse,
    Radio,
    Search,
    Genre(String),
    Library(LibTab),
    Album(String),
    Playlist(String),
    SmartPlaylist(String),
    Artist(String),
    Settings,
}

impl Page {
    /// A stable key for page presence transitions.
    pub fn key(&self) -> String {
        match self {
            Page::Home => "home".into(),
            Page::Browse => "browse".into(),
            Page::Radio => "radio".into(),
            Page::Search => "search".into(),
            Page::Genre(id) => format!("genre-{id}"),
            Page::Library(t) => format!("library-{t:?}"),
            Page::Album(id) => format!("album-{id}"),
            Page::Playlist(id) => format!("playlist-{id}"),
            Page::SmartPlaylist(id) => format!("smart-playlist-{id}"),
            Page::Artist(id) => format!("artist-{id}"),
            Page::Settings => "settings".into(),
        }
    }
}

/// What a side drawer in the main window shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Panel {
    #[default]
    None,
    Lyrics,
    Queue,
}

#[derive(Clone, Debug, Default)]
pub enum Load<T> {
    #[default]
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    pub fn ready(&self) -> Option<&T> {
        if let Load::Ready(v) = self {
            Some(v)
        } else {
            None
        }
    }
    pub fn is_idle(&self) -> bool {
        matches!(self, Load::Idle)
    }
    fn from(r: lyra_core::Result<T>) -> Self {
        match r {
            Ok(v) => Load::Ready(v),
            Err(e) => Load::Failed(e.to_string()),
        }
    }
}

// ── State ────────────────────────────────────────────────────────────────────

/// Only the latest pending request may replace the active queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingPlay {
    Album {
        id: String,
        start: Start,
    },
    Playlist {
        id: String,
        start: Start,
    },
    /// The ID is unknown while creating a station from a song or artist.
    Station {
        id: Option<String>,
    },
}

/// A short notice, shown until `until` (a [`Lyra::clock`] time).
#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub text: String,
    pub until: f64,
}

#[derive(Default)]
pub(super) struct PageLrus {
    pub albums: VecDeque<String>,
    pub playlists: VecDeque<String>,
    pub artists: VecDeque<String>,
    pub genres: VecDeque<String>,
    pub lib_artists: VecDeque<String>,
}

impl PageLrus {
    pub fn clear(&mut self) {
        self.albums.clear();
        self.playlists.clear();
        self.artists.clear();
        self.genres.clear();
        self.lib_artists.clear();
    }
}

pub struct Lyra {
    pub be: Backend,
    pub handle: Option<AppHandle<Lyra>>,
    pub mpris: Option<lyra_mpris::Mpris>,
    /// Keeps the computer from suspending on its own while a song plays.
    pub keep_awake: crate::keep_awake::KeepAwake,
    /// Headless renders run backend calls inline so snapshots are deterministic.
    pub sync: bool,
    /// Set by inline work so `poll` reports the change.
    pub dirty: bool,
    startup: startup::Snapshots,
    pub downloads: downloads::State,
    pub media_cache_gib: u32,
    pub offline_mode: bool,
    pub clock: f64,

    pub page: Page,
    pub expanded_shelf: Option<String>,
    pub back: Vec<Page>,
    pub fwd: Vec<Page>,
    pub sidebar_open: bool,
    /// Transient overlay state when the window is narrow and the sidebar auto-collapses.
    pub sidebar_overlay: bool,
    /// `matched` id of the artwork flying into the page hero (the card that was clicked).
    pub hero_match: Option<String>,
    /// The in-app "…" menu (where the system has no pop-up menu).
    pub menu: Option<OpenMenu>,
    /// Active playlist track row drag state, when reordering a user playlist.
    pub row_drag: Option<RowDrag>,
    pub queue_drag: Option<crate::ui::menu::QueueDrag>,
    pub track_order: BTreeMap<String, Vec<String>>,

    pub home: Load<Vec<Shelf>>,
    pub browse: Load<BrowseHome>,
    pub genres: Load<Vec<Genre>>,
    pub genre_pages: HashMap<String, Load<GenreDetail>>,
    pub albums: HashMap<String, Load<Album>>,
    pub playlists: HashMap<String, Load<Playlist>>,
    pub artists: HashMap<String, Load<Artist>>,
    /// Cached `(artist_id, album_id)` resolved from `catalog.song()` for tracks whose
    /// source endpoint (e.g. library playlists/songs) omitted catalog relationships.
    track_ids: HashMap<String, (Option<String>, Option<String>)>,
    /// Bumped on every navigation so an in-flight track→artist/album lookup cannot hijack a newer page.
    nav_seq: u64,
    pub(super) lrus: PageLrus,
    pub lib_albums: Load<Vec<Album>>,
    pub lib_songs: Load<Vec<Track>>,
    pub lib_playlists: Load<Vec<Playlist>>,
    pub lib_artists: Load<Vec<Artist>>,
    pub lib_artist_detail: HashMap<String, Load<Artist>>,
    pub library_artist_id: Option<String>,
    pub made_for_you: Load<Vec<Playlist>>,
    /// What the user plays most, shown under the Made for You mixes. Empty until loaded or
    /// when Apple has none.
    pub heavy_rotation: Vec<Item>,
    pub album_filter: TextEdit,
    pub song_filter: TextEdit,
    pub artist_filter: TextEdit,
    pub playlist_filter: TextEdit,
    pub playlists_filter: TextEdit,
    pub sort_menu: Option<LibTab>,
    pub playlist_sort_open: bool,
    pub library_sort: LibrarySort,
    pub(crate) lib_view_cache: RefCell<LibraryViewCache>,
    pub(crate) playlist_order_cache: RefCell<playlists::PlaylistOrderCache>,
    pub pinned_playlists: Vec<String>,
    pub playlist_order: Vec<String>,
    pub playlist_menu: Option<PlaylistMenu>,
    pub playlist_drag: Option<PlaylistDrag>,
    /// The new-playlist sheet, when it is open.
    pub new_playlist: Option<NewPlaylistEditor>,
    /// The Add to Playlist menu, when it is open.
    pub add_playlist: Option<AddPlaylistMenu>,
    playlist_seq: u64,
    /// Playlists created this session. A library refresh keeps them if Apple has
    /// not listed the new resource yet.
    session_playlists: Vec<Playlist>,
    /// Rule-based local Smart Playlists (starter presets + user-created).
    pub smart_playlists: Vec<crate::smart_playlist::SmartPlaylist>,
    /// Open Smart Playlist rule-builder modal sheet, if any.
    pub smart_playlist_editor: Option<SmartPlaylistEditor>,
    smart_playlist_path: Option<std::path::PathBuf>,
    smart_playlist_seq: u64,
    pub recent: Load<Vec<Item>>,
    pub radio: Load<RadioHome>,
    /// Identifies requests even when the same station is opened twice.
    station_seq: u64,
    pub listening_history: bool,
    pub lastfm: LastFmState,
    play_tracker: lyra_core::play::PlayTracker,
    pub play_stats: crate::play_stats::PlayStats,
    /// Catalog track IDs known to be popular (from artist top songs and top-songs charts).
    pub(super) popular_track_ids: HashSet<String>,
    /// Normalized `(title, artist)` keys of known popular tracks for cross-edition matching.
    pub(super) popular_track_keys: HashSet<(String, String)>,
    /// Artist IDs whose popular tracks have already been loaded or requested.
    pub(super) popular_artists_fetched: HashSet<String>,
    #[cfg(feature = "real")]
    history: Option<lyra_apple::activity::History>,
    home_request: u64,
    pub autoplay: bool,
    pub recommendations: autoplay::Recommendations,
    pub recommender: crate::recommend::Recommender,
    /// Why a station did not start, shown on Radio and the playbar.
    pub station_notice: Option<String>,
    pub pending_play: Option<PendingPlay>,

    pub query: TextEdit,
    pub recent_searches: Vec<String>,
    pub suggestions: SearchSuggestions,
    pub results: Load<SearchResults>,
    pub results_for: String,
    pub suggest: Latest<(u64, String, SearchSuggestions)>,
    pub searcher: Latest<(u64, String, Result<SearchResults, String>)>,
    pub search_focused: bool,
    pub suggestions_dismissed: bool,

    pub queue: Queue,
    pub now: Option<Track>,
    pub status: PlayerStatus,
    pub quality: Option<StreamQuality>,
    pub pref: QualityPref,
    pub dolby_atmos: bool,
    pub spatial_audio: SpatialMode,
    pub progress: Progress,
    pub volume: f32,
    pub output_picker_open: bool,
    pub quality_popover_open: bool,
    pub output_devices: Load<Vec<AudioOutputDevice>>,
    pub output_device: Option<String>,
    pub output_error: Option<String>,
    pub eq_open: bool,
    pub eq_preset_menu_open: bool,
    pub equalizer: EqualizerSettings,
    pub transition_mode: TransitionMode,
    pub loudness_norm: LoudnessSettings,
    pub sing_along: SingAlongSettings,
    /// Last configured crossfade duration (retained when switching temporarily to Gapless/AutoMix).
    pub crossfade_secs: f32,
    /// Last configured album-preservation flag for Crossfade mode.
    pub crossfade_preserve_albums: bool,
    /// Song "Get Info" sheet. Holds the track, including its composer credit.
    pub info_sheet: Option<TrackInfoSheet>,
    /// Duplicate Finder modal state, when open.
    pub duplicates: Option<DuplicateState>,
    /// Hidden Library Songs duplicate identifiers persisted to `~/.local/state/lyra/hidden-duplicates.json`.
    pub hidden_duplicates: crate::duplicates::HiddenDuplicates,
    pub fullscreen: bool,
    /// Headless scene: draw every focus ring so the accent stroke can be checked on glass.
    pub focus_preview: bool,
    /// Ctrl/Cmd+L asked to reveal the playing song. Stays set until its row exists.
    pub reveal_current: bool,
    pub fs_panel: Panel,
    pub panel: Panel,
    pub lyrics: HashMap<String, Load<Lyrics>>,
    /// Least recently played lyric ids. The cap evicts from the front.
    lyric_order: VecDeque<String>,
    pub lyric_line: Option<usize>,
    /// Playback position the active line's word fill is painted at; `None` when the active
    /// line has no word timing or no lyrics are on screen (so the view isn't rebuilt for it).
    pub lyric_fill_ms: Option<f64>,
    /// Set when the active line moved and the scroller has not caught up yet.
    lyric_scroll_pending: bool,
    lyric_glide: Option<lyrics::Glide>,
    /// True after a tick that saw a hand-scroll hold, so the next quiet tick follows again.
    lyric_was_held: bool,
    /// Full-screen lyric viewport, in points, from its layout. Zero until it has been laid out.
    fs_lyric_w: f32,
    fs_lyric_h: f32,
    pub lyric_hand: crate::ui::lyrics::HandScroll,
    pub art: ArtCache,
    pub(super) art_loader: ArtLoader,
    status_in_flight: bool,
    status_wake: bool,
    last_status: f64,
    ended_handled: bool,
    play_seq: u64,
    /// Bumped when the Apple account changes. In-flight catalog calls carry the old
    /// value and their results are dropped.
    catalog_gen: u64,
    /// Session expiry is applied once. A following 401 must not sign out again.
    session_expired: bool,
    /// Consecutive `status()` failures for the current `play_seq`.
    status_failures: u8,
    /// Only retry AAC that opened before the saved lossless session was ready.
    lossless_upgrade_pending: bool,

    /// Catalog song ids marked favourite in this session. The public favorites API
    /// has no read call, so this starts empty and only tracks toggles.
    pub favorites: HashSet<String>,
    /// How many times each song's favourite mark was toggled. A failed request only
    /// reverts the mark when it is still the latest toggle.
    favorite_gen: HashMap<String, u64>,
    /// Resources added this session (`album:id`, `song:id`, …). Combined with
    /// each model's `in_library` flag, which comes from `include=library`.
    pub library_added: HashSet<String>,
    /// Bumped when a library list is refreshed so an older fetch cannot overwrite it.
    library_epoch: u64,
    /// Transient "Link copied" notice. `until` is a `clock` timestamp.
    pub toast: Option<Toast>,
    pub settings: SettingsState,
    pub reduce_motion: bool,
    pub reduce_transparency: bool,
    pub appearance: Appearance,
    pub custom_theme: Option<String>,
    pub available_themes: Vec<crate::custom_theme::CustomTheme>,
    pub accent: crate::theme::Accent,
    pub accent_hex_input: TextEdit,
    pub accent_hex_error: Option<String>,
    pub sidebar_logo: SidebarLogo,
    pub playbar_style: PlaybarStyle,
    pub saved: Saved,
    /// Earliest `clock` time to flush coalesced prefs changes (`None` when clean).
    pub(super) prefs_save_at: Option<f64>,
    /// The window's current frame, as `Saved::window`.
    pub window: Option<(i32, i32, u32, u32, bool)>,
    /// Native window handle for runtime window-level changes (always-on-top).
    pub window_handle: Option<WindowHandle>,
    /// Whether Lyra's window currently has focus (suppresses track-change notifications).
    pub window_focused: bool,
    /// Compact MiniPlayer state (square artwork or strip, always-on-top, drawer).
    pub mini: MiniState,
    /// Desktop track-change notifications toggle (off by default).
    pub notifications: bool,
    pub discord_presence: bool,
    discord: crate::discord::Presence,
    notifier: Notifier,
    last_notified_track: Option<String>,
    last_window_title: String,
    tray: Option<TrayController>,
    /// Software Update: the latest release and any install in progress.
    pub update: updates::UpdateState,
    /// Check GitHub for a newer Lyra at launch and twice a day.
    pub auto_update_check: bool,
    /// Settings choice: who draws the window frame (next launch).
    pub window_frame: WindowFrame,
    /// How the window asked for its frame when it opened (the frame can't change while open).
    pub frame_launch: FrameLaunch,
    /// Headless scenes only: draw as if Rune had drawn its own frame with this much room for its
    /// caption buttons at the trailing edge (`ui::view`).
    pub frame_preview: Option<f32>,
    /// The Breeze window button under the pointer.
    pub caption_hover: Option<crate::ui::caption::CaptionButton>,
    /// How far the page has scrolled content up under the top bar, 0 to 1 over its first
    /// points: the window buttons' backdrop follows it (`ui::caption`).
    pub scroll_shade: rune::Live<f32>,
}

impl Lyra {
    pub fn new(be: Backend, saved: Saved) -> Self {
        // Catalog retries sleep. This constructor runs on the UI thread.
        #[cfg(feature = "real")]
        lyra_apple::forbid_retries_on_this_thread();
        let startup = startup::Snapshots::new(!be.mock);
        let mut loaded = startup.load_all();
        let mut hidden_duplicates = if be.mock || rune::is_headless() {
            crate::duplicates::HiddenDuplicates::in_memory()
        } else {
            crate::duplicates::HiddenDuplicates::load_default()
        };
        if let Load::Ready(songs) = &mut loaded.songs
            && !hidden_duplicates.is_empty()
        {
            let current = std::mem::take(songs);
            *songs = hidden_duplicates.filter_and_stash(current);
        }
        let recommender = if be.mock || rune::is_headless() {
            crate::recommend::Recommender::in_memory()
        } else {
            crate::recommend::Recommender::load_default()
        };
        let play_stats = if be.mock || rune::is_headless() {
            crate::play_stats::PlayStats::in_memory()
        } else {
            crate::play_stats::PlayStats::load_default()
        };
        let (smart_playlists, smart_playlist_path) = if be.mock || rune::is_headless() {
            (crate::smart_playlist::default_smart_playlists(), None)
        } else {
            (
                crate::smart_playlist::load_default(),
                crate::smart_playlist::default_path(),
            )
        };
        let transition_mode = saved.transition_mode.normalized();
        let loudness_norm = saved.loudness_norm.normalized();
        let sing_along = saved.sing_along.normalized();
        let (crossfade_secs, crossfade_preserve_albums) = match transition_mode {
            TransitionMode::Crossfade {
                secs,
                preserve_albums,
            } => (secs, preserve_albums),
            _ => (DEFAULT_CROSSFADE_SECS, true),
        };
        let available_themes = crate::custom_theme::load_all_themes();
        let accent_hex_initial = match saved.accent {
            crate::theme::Accent::Custom(rgb) => crate::theme::format_accent_hex(rgb),
            _ => String::new(),
        };
        Lyra {
            home: loaded.home,
            lib_albums: loaded.albums,
            lib_songs: loaded.songs,
            lib_playlists: loaded.playlists,
            lib_artists: loaded.artists,
            made_for_you: loaded.made_for_you,
            heavy_rotation: loaded.heavy_rotation,
            recent: loaded.recent,
            startup,
            listening_history: saved.listening_history,
            lastfm: LastFmState::new(saved.scrobble_enabled),
            play_tracker: Default::default(),
            play_stats,
            popular_track_ids: HashSet::new(),
            popular_track_keys: HashSet::new(),
            popular_artists_fetched: HashSet::new(),
            #[cfg(feature = "real")]
            history: be.history(),
            home_request: 0,
            be,
            handle: None,
            mpris: None,
            keep_awake: Default::default(),
            sync: false,
            dirty: false,
            downloads: downloads::State::default(),
            media_cache_gib: saved.media_cache_gib,
            offline_mode: saved.offline_mode,
            clock: 0.0,
            page: saved.page.clone(),
            expanded_shelf: None,
            back: Vec::new(),
            fwd: Vec::new(),
            sidebar_open: saved.sidebar_open,
            sidebar_overlay: false,
            hero_match: None,
            menu: None,
            row_drag: None,
            queue_drag: None,
            track_order: saved.track_order.clone(),
            browse: Load::Idle,
            genres: Load::Idle,
            genre_pages: HashMap::new(),
            albums: HashMap::new(),
            playlists: HashMap::new(),
            artists: HashMap::new(),
            track_ids: HashMap::new(),
            nav_seq: 0,
            lrus: PageLrus::default(),
            lib_artist_detail: HashMap::new(),
            library_artist_id: None,
            album_filter: TextEdit::new(""),
            song_filter: TextEdit::new(""),
            artist_filter: TextEdit::new(""),
            playlist_filter: TextEdit::new(""),
            playlists_filter: TextEdit::new(""),
            sort_menu: None,
            playlist_sort_open: false,
            library_sort: saved.library_sort,
            lib_view_cache: RefCell::new(LibraryViewCache::default()),
            playlist_order_cache: RefCell::new(playlists::PlaylistOrderCache::default()),
            pinned_playlists: saved.pinned_playlists.clone(),
            playlist_order: saved.playlist_order.clone(),
            playlist_menu: None,
            playlist_drag: None,
            new_playlist: None,
            add_playlist: None,
            playlist_seq: 0,
            session_playlists: Vec::new(),
            smart_playlists,
            smart_playlist_editor: None,
            smart_playlist_path,
            smart_playlist_seq: 0,
            radio: Load::Idle,
            station_seq: 0,
            autoplay: saved.autoplay,
            recommendations: Default::default(),
            recommender,
            station_notice: None,
            pending_play: None,
            query: TextEdit::new(""),
            recent_searches: saved.recent_searches.clone(),
            suggestions: SearchSuggestions::default(),
            results: Load::Idle,
            results_for: String::new(),
            suggest: Latest::default().debounce(Duration::from_millis(90)),
            searcher: Latest::default().debounce(Duration::from_millis(260)),
            search_focused: false,
            suggestions_dismissed: false,
            queue: Queue::default(),
            now: None,
            status: PlayerStatus::default(),
            quality: None,
            pref: saved.quality,
            dolby_atmos: saved.dolby_atmos,
            spatial_audio: saved.spatial_audio,
            progress: Progress::default(),
            volume: saved.volume.clamp(0.0, 1.0),
            output_picker_open: false,
            quality_popover_open: false,
            output_devices: Load::Idle,
            output_device: saved.output_device.clone(),
            output_error: None,
            eq_open: false,
            eq_preset_menu_open: false,
            equalizer: saved.equalizer.clone(),
            transition_mode,
            loudness_norm,
            sing_along,
            crossfade_secs,
            crossfade_preserve_albums,
            info_sheet: None,
            duplicates: None,
            hidden_duplicates,
            fullscreen: false,
            focus_preview: false,
            reveal_current: false,
            fs_panel: Panel::Lyrics,
            panel: Panel::None,
            lyrics: HashMap::new(),
            lyric_order: VecDeque::new(),
            lyric_line: None,
            lyric_fill_ms: None,
            lyric_scroll_pending: false,
            lyric_glide: None,
            lyric_was_held: false,
            fs_lyric_w: 0.0,
            fs_lyric_h: 0.0,
            lyric_hand: crate::ui::lyrics::HandScroll::new(),
            art: ArtCache::default(),
            art_loader: ArtLoader::new(saved.offline_mode),
            status_in_flight: false,
            status_wake: false,
            last_status: -1.0,
            ended_handled: false,
            play_seq: 0,
            catalog_gen: 0,
            session_expired: false,
            status_failures: 0,
            lossless_upgrade_pending: false,
            favorites: HashSet::new(),
            favorite_gen: HashMap::new(),
            library_added: HashSet::new(),
            library_epoch: 0,
            toast: None,
            settings: SettingsState::default(),
            reduce_motion: saved.reduce_motion,
            reduce_transparency: saved.reduce_transparency,
            appearance: saved.appearance,
            custom_theme: saved.custom_theme.clone(),
            available_themes,
            accent: saved.accent,
            accent_hex_input: TextEdit::new(&accent_hex_initial),
            accent_hex_error: None,
            sidebar_logo: saved.sidebar_logo,
            playbar_style: saved.playbar_style,
            window: saved.window,
            mini: MiniState {
                active: saved.miniplayer,
                style: saved.miniplayer_style,
                on_top: saved.miniplayer_on_top,
                panel: Panel::None,
                controls_pinned: false,
            },
            notifications: saved.notifications,
            discord_presence: saved.discord_presence,
            discord: Default::default(),
            auto_update_check: saved.check_updates,
            window_frame: saved.window_frame,
            frame_launch: FrameLaunch::detect(saved.window_frame),
            frame_preview: None,
            caption_hover: None,
            scroll_shade: rune::Live::new(0.0),
            saved,
            prefs_save_at: None,
            window_handle: None,
            window_focused: true,
            notifier: Notifier::default(),
            last_notified_track: None,
            last_window_title: "Lyra".into(),
            tray: None,
            update: updates::UpdateState::default(),
        }
    }

    /// Current streaming preference combining stereo quality, Dolby Atmos, and Spatial Audio.
    pub fn playback_pref(&self) -> PlaybackPref {
        PlaybackPref::with_spatial(self.pref, self.dolby_atmos, self.spatial_audio)
    }

    // ── Appearance & custom themes ───────────────────────────────────────────

    /// Active custom theme palette if one is selected and still present in [`Self::available_themes`].
    pub fn active_custom_theme(&self) -> Option<&crate::custom_theme::CustomTheme> {
        let id = self.custom_theme.as_deref()?;
        self.available_themes.iter().find(|t| t.id == id)
    }

    /// Resolves the active [`crate::theme::Theme`] for the window, honoring any selected custom
    /// palette and falling back cleanly to [`crate::theme::Theme::resolve`] if removed from disk.
    pub fn active_theme(&self, dark: bool, scale: f32) -> crate::theme::Theme {
        if let Some(palette) = self.active_custom_theme() {
            crate::theme::Theme::resolve_custom(palette, scale, self.accent)
        } else {
            crate::theme::Theme::resolve(dark, scale, self.accent)
        }
    }

    /// Switches between the floating Liquid Glass capsule and docked Apple Music macOS playbar.
    pub fn set_playbar_style(&mut self, style: PlaybarStyle) {
        if self.playbar_style == style {
            return;
        }
        self.playbar_style = style;
        self.save_soon();
    }

    /// Switches to standard System / Light / Dark appearance and clears any active custom theme.
    pub fn select_appearance(&mut self, appearance: Appearance, tx: &mut rune::Tx) {
        self.appearance = appearance;
        self.custom_theme = None;
        tx.set_color_scheme(appearance.to_color_scheme());
        tx.color_motion(crate::theme::SNAP);
        self.save_soon();
    }

    /// Selects a built-in or user custom theme (`None` returns to standard appearance).
    pub fn select_custom_theme(&mut self, id: Option<String>, tx: &mut rune::Tx) {
        let chosen = id.filter(|target| self.available_themes.iter().any(|t| t.id == *target));
        let scheme = match chosen
            .as_deref()
            .and_then(|target| self.available_themes.iter().find(|t| t.id == target))
        {
            Some(palette) if palette.dark => rune::ColorScheme::Dark,
            Some(_) => rune::ColorScheme::Light,
            None => self.appearance.to_color_scheme(),
        };
        self.custom_theme = chosen;
        tx.set_color_scheme(scheme);
        tx.color_motion(crate::theme::SNAP);
        self.save_soon();
    }

    /// Selects one of the preset accent dots.
    pub fn select_preset_accent(&mut self, color: crate::theme::Accent, tx: &mut rune::Tx) {
        self.accent = color;
        self.accent_hex_error = None;
        tx.color_motion(crate::theme::SNAP);
        self.save_soon();
    }

    /// Parses [`Self::accent_hex_input`] and applies it as `Accent::Custom(rgb)`.
    pub fn apply_custom_accent_hex(&mut self, tx: &mut rune::Tx) {
        match crate::theme::parse_accent_hex(&self.accent_hex_input.text) {
            Some(rgb) => {
                self.accent = crate::theme::Accent::custom(rgb);
                self.accent_hex_input = TextEdit::new(crate::theme::format_accent_hex(rgb));
                self.accent_hex_error = None;
                tx.color_motion(crate::theme::SNAP);
                self.save_soon();
            }
            None => {
                self.accent_hex_error =
                    Some("Enter a valid hex color like #3B82F6 or #F0A.".into());
            }
        }
    }

    /// Reloads built-in palettes and user JSON themes from `~/.config/lyra/themes/`.
    pub fn reload_custom_themes(&mut self) {
        let dir = crate::custom_theme::themes_dir();
        let user_count = self.reload_custom_themes_from(dir.as_deref());
        let msg = match user_count {
            0 => "Themes reloaded (no user JSON files found).".into(),
            1 => "Reloaded 1 user theme.".into(),
            n => format!("Reloaded {n} user themes."),
        };
        self.show_toast(msg);
    }

    /// Reloads built-in palettes and user JSON themes from `dir`, returning the user theme count.
    pub fn reload_custom_themes_from(&mut self, dir: Option<&std::path::Path>) -> usize {
        self.available_themes = crate::custom_theme::load_all_themes_in(dir);
        if let Some(id) = self.custom_theme.as_deref()
            && !self.available_themes.iter().any(|t| t.id == id)
        {
            self.custom_theme = None;
            self.save_soon();
        }
        self.available_themes.iter().filter(|t| !t.builtin).count()
    }

    /// Creates a starter JSON theme in `~/.config/lyra/themes/`, reloads themes, and shows a toast.
    pub fn create_sample_theme(&mut self) {
        let Some(dir) = crate::custom_theme::themes_dir() else {
            self.show_toast("Could not locate config directory.");
            return;
        };
        self.create_sample_theme_in(&dir);
    }

    /// Creates a starter JSON theme inside `dir` and reloads [`Self::available_themes`].
    pub fn create_sample_theme_in(&mut self, dir: &std::path::Path) {
        match crate::custom_theme::write_sample_theme(dir) {
            Ok(path) => {
                self.reload_custom_themes_from(Some(dir));
                self.show_toast(format!("Created theme template: {}", path.display()));
            }
            Err(e) => {
                log::warn!("themes: failed to write sample theme: {e}");
                self.show_toast(format!("Could not create theme template: {e}"));
            }
        }
    }

    // ── Background work ─────────────────────────────────────────────────────

    /// Runs `work` against the backend on a `rune::task` worker and applies its answer on the
    /// UI thread (`AppHandle::update_if`); `apply` returns whether the view changed. Headless
    /// renders run it inline.
    fn handle_panic(&mut self, name: &'static str, payload: Box<dyn std::any::Any + Send>) -> bool {
        let msg = panic_message(name, &payload);
        log::error!("{msg}");
        self.fail_inflight(&msg);
        true
    }

    pub fn spawn<T: Send + 'static>(
        &mut self,
        name: &'static str,
        work: impl FnOnce(&Backend) -> T + Send + 'static,
        apply: impl FnOnce(&mut Lyra, T) -> bool + Send + 'static,
    ) {
        let be = self.be.clone();
        install_panic_capture();
        if self.sync {
            let changed = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&be)))
            {
                Ok(out) => apply(self, out),
                Err(payload) => self.handle_panic(name, payload),
            };
            self.dirty |= changed;
            return;
        }
        let Some(handle) = self.handle.clone() else {
            return;
        };
        if let Err(e) = rune::task::spawn(name, move || {
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&be)));
            handle.update_if(move |s, _| match out {
                Ok(value) => apply(s, value),
                Err(payload) => s.handle_panic(name, payload),
            });
        }) {
            log::warn!("could not start {name}: {e}");
            self.fail_inflight(&format!("Could not start {name}: {e}"));
        }
    }

    /// A panicked worker never returns, so the apply callback cannot run. Mark every
    /// slot it might have left `Loading` as `Failed` so the page can be retried.
    fn fail_inflight(&mut self, msg: &str) {
        fail_slot(&mut self.home, msg);
        fail_slot(&mut self.browse, msg);
        fail_slot(&mut self.genres, msg);
        fail_slot(&mut self.radio, msg);
        fail_slot(&mut self.recent, msg);
        fail_slot(&mut self.lib_albums, msg);
        fail_slot(&mut self.lib_songs, msg);
        fail_slot(&mut self.lib_playlists, msg);
        fail_slot(&mut self.lib_artists, msg);
        fail_slot(&mut self.made_for_you, msg);
        fail_slot(&mut self.results, msg);
        fail_slot(&mut self.settings.lossless, msg);
        self.settings.lossless_request = None;
        if self.settings.installing {
            self.settings.installing = false;
            self.settings.drm = DrmUi::Failed(msg.to_string());
        }
        self.lastfm.busy = false;
        self.lastfm.flushing = false;
        if let Some(d) = &mut self.duplicates {
            d.busy = false;
        }
        fail_map(&mut self.albums, msg);
        fail_map(&mut self.playlists, msg);
        fail_map(&mut self.artists, msg);
        fail_map(&mut self.lyrics, msg);
    }

    pub fn show_toast(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            until: self.clock + 2.2,
        });
    }

    /// First data: stored credentials (or a signed-out developer token), then Home.
    /// Catalog loads run after credentials are applied so signed-out charts use the
    /// developer token instead of racing it.
    pub fn boot(&mut self) {
        #[cfg(feature = "real")]
        if let (Some(native), Some(handle)) = (&self.be.native, self.handle.clone()) {
            native.set_end_waker(move || {
                handle.update_if(|s, tx| {
                    // A late wake from a retired track is harmless: fetch the
                    // current status under the usual sequence and seek guards.
                    s.status_wake = true;
                    s.last_status = -1.0;
                    tx.wake_after(Duration::ZERO);
                    false
                });
            });
        }
        // Lossless status initializes the playback backend and checks FairPlay runtime
        // availability off the UI thread. Headless real renders only need the catalog.
        if !self.sync || self.be.mock {
            self.refresh_lossless();
            self.restore_audio_prefs();
        }
        self.prefetch_startup_art();
        self.boot_downloads();
        self.restore_account();
        self.boot_scrobble();
        self.boot_updates();
        self.persist_play_stats();
    }

    // ── Navigation ──────────────────────────────────────────────────────────

    /// Opens `page`. Pages show only outside Now Playing, so this always leaves full screen,
    /// even when `page` is already the current one.
    pub fn go(&mut self, page: Page) {
        self.nav_seq = self.nav_seq.wrapping_add(1);
        self.fullscreen = false;
        if page == self.page {
            if page == Page::Home {
                self.load_home();
            }
            return;
        }
        self.note_search_in_use();
        self.reveal_current = false;
        self.expanded_shelf = None;
        let prev = std::mem::replace(&mut self.page, page.clone());
        self.reset_page_transient(&prev, &page);
        push_history(&mut self.back, prev);
        self.fwd.clear();
        self.ensure_page(&page);
        self.save_soon();
    }

    fn reset_page_transient(&mut self, leaving: &Page, entering: &Page) {
        self.sort_menu = None;
        self.playlist_sort_open = false;
        self.quality_popover_open = false;
        if *entering != Page::Search {
            self.search_focused = false;
            self.suggestions_dismissed = true;
        }
        if leaving != entering {
            self.cancel_stale_art();
            if matches!(leaving, Page::Playlist(_)) || matches!(entering, Page::Playlist(_)) {
                self.playlist_filter = TextEdit::new("");
            }
        }
    }

    /// Navigate with the clicked artwork flying into the destination's hero.
    pub fn go_from(&mut self, page: Page, matched: String) {
        self.hero_match = Some(matched);
        self.go(page);
    }

    pub fn go_back(&mut self) {
        if let Some(p) = self.back.pop() {
            self.nav_seq = self.nav_seq.wrapping_add(1);
            let cur = std::mem::replace(&mut self.page, p.clone());
            self.reset_page_transient(&cur, &p);
            self.fwd.push(cur);
            self.hero_match = None;
            self.ensure_page(&p);
        }
    }

    pub fn go_forward(&mut self) {
        if let Some(p) = self.fwd.pop() {
            self.nav_seq = self.nav_seq.wrapping_add(1);
            let cur = std::mem::replace(&mut self.page, p.clone());
            self.reset_page_transient(&cur, &p);
            push_history(&mut self.back, cur);
            self.hero_match = None;
            self.ensure_page(&p);
        }
    }

    pub fn can_open_track_artist(&self, track: &Track) -> bool {
        track.artist_id.is_some()
            || self
                .track_ids
                .get(&track.id)
                .is_some_and(|(artist_id, _)| artist_id.is_some())
            || (!track.artist.trim().is_empty() && is_catalog_song_id(&track.id))
    }

    pub fn can_open_track_album(&self, track: &Track) -> bool {
        track.album_id.is_some()
            || self
                .track_ids
                .get(&track.id)
                .is_some_and(|(_, album_id)| album_id.is_some())
            || (!track.album.trim().is_empty() && is_catalog_song_id(&track.id))
    }

    /// Navigates to the track's artist page, resolving the catalog artist id on demand
    /// when the track came from a library endpoint that omits it.
    pub fn open_track_artist(&mut self, track: &Track) {
        self.open_track_page(track, true);
    }

    /// Navigates to the track's album page, resolving the catalog album id on demand
    /// when the track came from a library endpoint that omits it.
    pub fn open_track_album(&mut self, track: &Track) {
        self.open_track_page(track, false);
    }

    fn open_track_page(&mut self, track: &Track, want_artist: bool) {
        let known = if want_artist {
            track.artist_id.clone().or_else(|| {
                self.track_ids
                    .get(&track.id)
                    .and_then(|(artist_id, _)| artist_id.clone())
            })
        } else {
            track.album_id.clone().or_else(|| {
                self.track_ids
                    .get(&track.id)
                    .and_then(|(_, album_id)| album_id.clone())
            })
        };
        if let Some(id) = known {
            self.go(if want_artist {
                Page::Artist(id)
            } else {
                Page::Album(id)
            });
            return;
        }
        if !is_catalog_song_id(&track.id) {
            return;
        }
        self.nav_seq = self.nav_seq.wrapping_add(1);
        let seq = self.nav_seq;
        let epoch = self.catalog_gen;
        let id = track.id.clone();
        self.spawn(
            "track page",
            move |be| (id.clone(), be.catalog.song(&id)),
            move |s, (id, res)| {
                if epoch != s.catalog_gen {
                    return false;
                }
                match res {
                    Ok(full) => {
                        s.remember_track_ids(&id, &full);
                        if seq != s.nav_seq {
                            return true;
                        }
                        let target = if want_artist {
                            full.artist_id
                        } else {
                            full.album_id
                        };
                        if let Some(target_id) = target {
                            s.go(if want_artist {
                                Page::Artist(target_id)
                            } else {
                                Page::Album(target_id)
                            });
                        } else {
                            s.show_toast(if want_artist {
                                "Artist page unavailable."
                            } else {
                                "Album page unavailable."
                            });
                        }
                    }
                    Err(err) => {
                        s.note_session_error(&err);
                        if seq == s.nav_seq {
                            s.show_toast(if want_artist {
                                "Could not open artist page."
                            } else {
                                "Could not open album page."
                            });
                        }
                    }
                }
                true
            },
        );
    }

    pub(super) fn apply_cached_track_ids(&self, track: &mut Track) {
        if let Some((artist_id, album_id)) = self.track_ids.get(&track.id) {
            if track.artist_id.is_none() {
                track.artist_id = artist_id.clone();
            }
            if track.album_id.is_none() {
                track.album_id = album_id.clone();
            }
        }
    }

    pub(super) fn remember_track_ids(&mut self, id: &str, full: &Track) {
        if full.artist_id.is_some() || full.album_id.is_some() {
            if self.track_ids.len() >= 512 && !self.track_ids.contains_key(id) {
                self.track_ids.clear();
            }
            self.track_ids.insert(
                id.to_string(),
                (full.artist_id.clone(), full.album_id.clone()),
            );
        }
        if let Some(now) = &mut self.now
            && now.id == id
        {
            if now.artist_id.is_none() {
                now.artist_id = full.artist_id.clone();
            }
            if now.album_id.is_none() {
                now.album_id = full.album_id.clone();
            }
            if now.composer.is_none() {
                now.composer = full.composer.clone();
            }
            if now.genre.is_none() {
                now.genre = full.genre.clone();
            }
            if now.release_date.is_none() {
                now.release_date = full.release_date.clone();
            }
            if now.isrc.is_none() {
                now.isrc = full.isrc.clone();
            }
            if now.track_number.is_none() {
                now.track_number = full.track_number;
            }
            if now.disc_number.is_none() {
                now.disc_number = full.disc_number;
            }
        }
        if let Some(sheet) = &mut self.info_sheet
            && sheet.track.id == id
        {
            if sheet.track.artist_id.is_none() {
                sheet.track.artist_id = full.artist_id.clone();
            }
            if sheet.track.album_id.is_none() {
                sheet.track.album_id = full.album_id.clone();
            }
        }
    }

    pub fn open_item(&mut self, item: &Item, matched: String) {
        match item {
            Item::Album(a) => self.go_from(Page::Album(a.id.clone()), matched),
            Item::Playlist(p) => self.go_from(Page::Playlist(p.id.clone()), matched),
            Item::Artist(a) => self.go_from(Page::Artist(a.id.clone()), matched),
            Item::Station(st) => self.open_station(st.clone()),
            Item::Track(t) => {
                let t = t.clone();
                self.play_tracks(vec![t], Start::Track(0));
            }
        }
    }
}

const HISTORY_CAP: usize = 64;

/// True when `id` is a catalog adamId (all ASCII digits) that `catalog.song()` can
/// resolve for missing `artist_id` / `album_id` relationships.
pub(crate) fn is_catalog_song_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

fn push_history(stack: &mut Vec<Page>, page: Page) {
    stack.push(page);
    if stack.len() > HISTORY_CAP {
        stack.drain(..stack.len() - HISTORY_CAP);
    }
}

thread_local! {
    static LAST_PANIC: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn fail_slot<T>(slot: &mut Load<T>, msg: &str) {
    if matches!(slot, Load::Loading) {
        *slot = Load::Failed(msg.to_string());
    }
}

fn fail_map<T>(map: &mut HashMap<String, Load<T>>, msg: &str) {
    for slot in map.values_mut() {
        fail_slot(slot, msg);
    }
}

fn panic_message(name: &str, payload: &(dyn std::any::Any + Send)) -> String {
    let captured = LAST_PANIC.with(|slot| slot.borrow_mut().take());
    let detail = captured
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|msg| (*msg).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
        })
        .unwrap_or_else(|| "background task panicked".into());
    let detail = redact_panic(&detail);
    format!("{name} failed: {detail}")
}

fn install_panic_capture() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let msg = info
                .payload_as_str()
                .map(str::to_string)
                .unwrap_or_else(|| info.to_string());
            LAST_PANIC.with(|slot| *slot.borrow_mut() = Some(msg));
            prev(info);
        }));
    });
}

fn redact_panic(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("eyJ") {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
            .unwrap_or(tail.len());
        if end >= 8 && tail[..end].matches('.').count() == 2 {
            out.push_str("<redacted>");
            rest = &tail[end..];
        } else {
            out.push_str("eyJ");
            rest = &tail[3..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panicked_load_becomes_failed_and_can_retry() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.home = Load::Loading;
        app.spawn(
            "home",
            |_| panic!("boom eyJhbGciOiJub25lIn0.eyJleHAiOjF9.e30"),
            |_: &mut Lyra, _: ()| {
                panic!("apply must not run after a panic");
            },
        );
        match &app.home {
            Load::Failed(msg) => {
                assert!(msg.contains("boom"), "{msg}");
                assert!(!msg.contains("eyJ"), "{msg}");
            }
            other => panic!("slot stuck: {other:?}"),
        }
        app.retry_load();
        assert!(matches!(app.home, Load::Ready(_)));
    }

    #[test]
    fn go_always_leaves_fullscreen() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.fullscreen = true;
        app.go(Page::Album("album-0".into()));
        assert!(!app.fullscreen);
        assert_eq!(app.page, Page::Album("album-0".into()));

        // Asking for the page already behind Now Playing still leaves it, without a new
        // history entry.
        let back = app.back.len();
        app.fullscreen = true;
        app.go(Page::Album("album-0".into()));
        assert!(!app.fullscreen);
        assert_eq!(app.back.len(), back);
    }
}
