//! Headless snapshot scenes (`lyra --scene <name> --snap ...`).

use crate::app::{Appearance, DrmUi, LibTab, Load, Lyra, Page, Panel, SidebarLogo, SmartRuleDraft};
use crate::queue::Start;
use crate::smart_playlist::RuleField;
use crate::sort::SongSort;
use crate::ui::mini::MiniStyle;

// ── Scenes (headless snapshots) ──────────────────────────────────────────────

type Scene = (&'static str, fn(&mut Lyra));

pub static SCENES: &[Scene] = &[
    ("home", |s| s.boot()),
    ("home-playing", |s| play72(s, None)),
    ("radio", |s| on_page(s, Page::Radio)),
    ("radio-playing", |s| {
        on_page(s, Page::Radio);
        s.play_station("ra.pop");
        s.seek_ms(48_000.0);
    }),
    ("radio-live", |s| {
        on_page(s, Page::Radio);
        s.play_station("ra.am1");
    }),
    ("now-playing-station", |s| {
        s.boot();
        s.play_station("ra.pop");
        s.seek_ms(48_000.0);
        s.fullscreen = true;
    }),
    ("search", |s| {
        s.boot();
        s.recent_searches = vec!["Daft Punk".into(), "Neon".into(), "Lo-fi beats".into()];
        s.go(Page::Search);
    }),
    ("search-results", search_res),
    ("album", |s| play72(s, Some(album0()))),
    ("album-unavailable", |s| on_page(s, album0())),
    ("playlist", |s| on_page(s, Page::Playlist("pl-1".into()))),
    ("artist", |s| on_page(s, Page::Artist("artist-2".into()))),
    ("song-info", |s| {
        on_page(s, album0());
        if let Some(tr) = s
            .albums
            .get("album-0")
            .and_then(Load::ready)
            .and_then(|a| a.tracks.first().cloned())
        {
            s.open_track_info(tr);
        }
    }),
    ("library-recent", |s| lib(s, LibTab::Recent)),
    ("library-albums", |s| lib(s, LibTab::Albums)),
    ("library-songs", |s| {
        on_playing(s, 30_000.0, Some(Page::Library(LibTab::Songs)))
    }),
    ("library-artists", |s| lib(s, LibTab::Artists)),
    ("library-songs-sorted", |s| {
        s.boot();
        s.library_sort.songs = SongSort::Artist;
        s.go(Page::Library(LibTab::Songs));
    }),
    ("library-made-for-you", |s| lib(s, LibTab::MadeForYou)),
    ("library-playlists", |s| lib(s, LibTab::Playlists)),
    ("now-playing", np13),
    ("now-playing-break", |s| now_playing(s, 8_500.0, None)),
    ("now-playing-queue", |s| {
        now_playing(s, 8_500.0, Some(Panel::Queue))
    }),
    ("queue-drawer", q_drawer),
    ("lyrics-drawer", ly_drawer),
    // Lyra's own frame on KDE Plasma: Breeze buttons over the top bar and over the full-height
    // inspector's header.
    ("caption-kde", |s| {
        kde_frame(s);
        playing(s, 72_000.0);
        s.go(album0());
    }),
    ("caption-kde-queue", |s| {
        kde_frame(s);
        playing(s, 72_000.0);
        s.panel = Panel::Queue;
    }),
    // GNOME's default layout, Rune's round close button alone. Rune draws it only in a real
    // window, so the scene shows the room Lyra leaves for it.
    ("caption-gnome-lyrics", |s| {
        s.boot();
        s.frame_preview = Some(GNOME_CLOSE);
        playing(s, 13_000.0);
        s.panel = Panel::Lyrics;
    }),
    ("first-run", |s| first_run(s, 24_100_000, None)),
    ("first-run-failed", |s| {
        first_run(
            s,
            41_800_000,
            Some(
                "Some files could not be downloaded or verified. Check your connection and try again.",
            ),
        );
    }),
    ("settings", settings_playing),
    ("settings-signed-in", |s| {
        play72(s, None);
        s.settings.account = crate::app::AccountUi::SignedIn {
            storefront: "us".into(),
        };
        s.go(Page::Settings);
    }),
    ("settings-update", |s| {
        s.boot();
        s.update.install = crate::update::Install::AppImage("/tmp/Lyra.AppImage".into());
        s.update.ui = crate::app::UpdateUi::Available(crate::update::Release::preview("0.3.0"));
        s.go(Page::Settings);
    }),
    ("settings-code", |s| {
        on_page(s, Page::Settings);
        s.settings.drm = DrmUi::NeedsCode;
        s.settings.code_step = true;
    }),
    ("sidebar-collapsed", |s| {
        play72(s, None);
        s.sidebar_open = false;
    }),
    ("reduced-motion", |s| {
        s.boot();
        s.reduce_motion = true;
        playing(s, 72_000.0);
    }),
    // Whatever album leads Home on the current backend (use with `--real` for live charts).
    ("album-first", first_album_scene),
    ("album-first-light", |s| light(s, first_album_scene)),
    ("home-light", |s| {
        s.appearance = Appearance::Light;
        s.boot();
        if s.be.mock {
            playing(s, 72_000.0);
        }
    }),
    ("album-light", |s| light(s, |s| play72(s, Some(album0())))),
    ("now-playing-light", |s| light(s, np13)),
    ("search-results-light", |s| light(s, search_res)),
    ("settings-light", |s| light(s, settings_playing)),
    ("playlist-light", |s| light(s, |s| on_page(s, pl1()))),
    ("queue-drawer-light", |s| light(s, q_drawer)),
    ("lyrics-drawer-light", |s| light(s, ly_drawer)),
    ("reduced-transparency", |s| {
        s.boot();
        s.reduce_transparency = true;
        playing(s, 72_000.0);
        s.go(album0());
    }),
    ("library-albums-light", |s| light(s, lib_albums_playing)),
    ("playlist-long", |s| {
        play72(s, Some(Page::Playlist("pl-1".into())));
        if let Some(Load::Ready(p)) = s.playlists.get_mut("pl-1") {
            p.title = "Late Night Ambient & Analog Synthesisers — Extended Studio Sessions Vol. IV"
                .into();
            p.curator = "Lyra Curated Editorial & Spatial Audio Mixes".into();
            if let Some(tr) = p.tracks.first_mut() {
                tr.title =
                    "Midnight Broadcast Across the Harbour (Extended Analog Tape Dub Version)"
                        .into();
                tr.album = "Transmissions from the Northern Observatory (Deluxe Edition)".into();
            }
        }
    }),
    ("sidebar-overlay", |s| {
        play72(s, None);
        s.sidebar_overlay = true;
    }),
    ("output-popover", output_scene),
    ("output-popover-light", |s| light(s, output_scene)),
    ("quality-popover", quality_scene),
    ("quality-popover-light", |s| light(s, quality_scene)),
    ("home-playing-macos", home_macos_scene),
    ("home-light-macos", |s| light(s, home_macos_scene)),
    ("equalizer", eq_scene),
    ("equalizer-light", |s| light(s, eq_scene)),
    ("get-info", get_info_scene),
    ("get-info-light", |s| light(s, get_info_scene)),
    ("album-in-library", |s| {
        on_page(s, album0());
        if let Some(Load::Ready(album)) = s.albums.get_mut("album-0") {
            album.in_library = true;
            for track in &mut album.tracks {
                track.in_library = true;
            }
        }
    }),
    ("album-share-menu", |s| {
        on_page(s, Page::Album("album-1".into()));
        s.menu = Some(crate::ui::menu::OpenMenu {
            target: crate::ui::menu::MenuTarget::Album("album-1".into()),
            anchor: "hero-more-album-1".into(),
        });
    }),
    ("link-copied", |s| {
        on_page(s, Page::Album("album-1".into()));
        s.show_toast("Link copied");
        if let Some(toast) = &mut s.toast {
            // Long enough that a headless settle does not expire it, and small
            // enough for `Duration::from_secs_f64`.
            toast.until = s.clock + 86_400.0;
        }
    }),
    ("miniplayer-square", |s| {
        mini_sq(s, 72_000.0, false, false, Panel::None)
    }),
    ("miniplayer-square-controls", |s| {
        mini_sq(s, 72_000.0, true, true, Panel::None)
    }),
    ("miniplayer-square-lyrics", |s| {
        mini_sq(s, 13_000.0, true, false, Panel::Lyrics)
    }),
    ("miniplayer-square-queue", |s| {
        mini_sq(s, 72_000.0, true, false, Panel::Queue)
    }),
    ("miniplayer-strip", |s| mini_st(s, false)),
    ("miniplayer-strip-controls", |s| mini_st(s, true)),
    ("playbar-hour", |s| {
        s.boot();
        s.load_album("album-0");
        if let Some(Load::Ready(a)) = s.albums.get_mut("album-0")
            && let Some(tr) = a.tracks.get_mut(1)
        {
            tr.duration_ms = 3_723_000;
        }
        s.play_album("album-0", Start::Track(1));
        s.seek_ms(3_678_000.0);
    }),
    ("focus-rings", |s| {
        play72(s, None);
        s.focus_preview = true;
    }),
    ("new-playlist", |s| {
        s.boot();
        s.open_new_playlist(Vec::new());
        if let Some(editor) = &mut s.new_playlist {
            editor.name = rune::TextEdit::new("Harbour Lights");
            editor.description = rune::TextEdit::new("Night drives along the water.");
        }
    }),
    ("add-to-playlist", |s| {
        s.boot();
        s.toggle_playlist_pin("pl-1");
        s.go(album0());
        let tracks = s
            .albums
            .get("album-0")
            .and_then(Load::ready)
            .map(|a| a.tracks.clone())
            .unwrap_or_default();
        s.add_playlist = Some(crate::ui::add_playlist::AddPlaylistMenu {
            anchor: "hero-more-album-0".into(),
            tracks,
        });
    }),
    ("browse", |s| on_page(s, Page::Browse)),
    ("genre", |s| on_page(s, Page::Genre("14".into()))),
    ("search-suggestions", |s| search_ne(s, true)),
    // README images (`scripts/readme-shots.sh`), with Lyra's logo in the sidebar.
    ("readme-home", |s| {
        s.sidebar_logo = SidebarLogo::Lyra;
        drawer(s, 17_700.0, None, Panel::Lyrics);
    }),
    ("readme-home-light", |s| {
        s.sidebar_logo = SidebarLogo::Lyra;
        light(s, |s| drawer(s, 17_700.0, None, Panel::Lyrics));
    }),
    ("readme-now-playing", |s| {
        now_playing(s, 17_700.0, Some(Panel::Lyrics));
        s.toggle_sing_along();
    }),
    ("readme-quality", |s| {
        s.sidebar_logo = SidebarLogo::Lyra;
        quality_scene(s);
    }),
    ("readme-equalizer", |s| {
        s.sidebar_logo = SidebarLogo::Lyra;
        play72(s, Some(album0()));
        s.select_equalizer_preset(lyra_core::EqualizerPreset::Electronic);
        s.open_equalizer();
    }),
    ("readme-artist", |s| {
        s.sidebar_logo = SidebarLogo::Lyra;
        play72(s, Some(Page::Artist("artist-2".into())));
        s.toggle_artist_top_songs("artist-2");
    }),
    ("readme-smart-playlist", smart_playlist_scene),
    ("readme-theme-nord", |s| themed(s, "nord")),
    ("readme-theme-mocha", |s| themed(s, "catppuccin-mocha")),
    ("readme-theme-latte", |s| themed(s, "catppuccin-latte")),
    ("readme-theme-rose-pine", |s| themed(s, "rose-pine")),
    ("readme-theme-gruvbox", |s| themed(s, "gruvbox-dark")),
    ("readme-theme-solarized", |s| themed(s, "solarized-dark")),
];

fn album0() -> Page {
    Page::Album("album-0".into())
}

fn pl1() -> Page {
    Page::Playlist("pl-1".into())
}

fn lib(s: &mut Lyra, tab: LibTab) {
    on_page(s, Page::Library(tab));
}

fn mini_sq(s: &mut Lyra, at_ms: f64, pinned: bool, on_top: bool, panel: Panel) {
    mini(s, at_ms, MiniStyle::Square, pinned, on_top, panel);
}

fn mini_st(s: &mut Lyra, pinned: bool) {
    mini(s, 72_000.0, MiniStyle::Strip, pinned, false, Panel::None);
}

fn np13(s: &mut Lyra) {
    now_playing(s, 13_000.0, None);
}

fn search_res(s: &mut Lyra) {
    search_ne(s, false);
}

fn settings_playing(s: &mut Lyra) {
    play72(s, Some(Page::Settings));
}

fn lib_albums_playing(s: &mut Lyra) {
    play72(s, Some(Page::Library(LibTab::Albums)));
}

fn q_drawer(s: &mut Lyra) {
    drawer(s, 72_000.0, None, Panel::Queue);
}

fn ly_drawer(s: &mut Lyra) {
    drawer(s, 13_000.0, Some(album0()), Panel::Lyrics);
}

fn on_page(s: &mut Lyra, page: Page) {
    s.boot();
    s.go(page);
}

fn play72(s: &mut Lyra, page: Option<Page>) {
    on_playing(s, 72_000.0, page);
}

fn on_playing(s: &mut Lyra, at_ms: f64, page: Option<Page>) {
    s.boot();
    playing(s, at_ms);
    if let Some(p) = page {
        s.go(p);
    }
}

fn first_run(s: &mut Lyra, done: u64, err: Option<&str>) {
    s.boot();
    s.settings.runtime_missing = true;
    s.settings.installing = err.is_none();
    let p = crate::setup::Shared::default();
    p.total
        .store(65_300_000, std::sync::atomic::Ordering::Release);
    p.done.store(done, std::sync::atomic::Ordering::Release);
    s.settings.install = Some(p);
    if let Some(msg) = err {
        s.settings.drm = DrmUi::Failed(msg.into());
    }
}

fn light(s: &mut Lyra, f: fn(&mut Lyra)) {
    s.appearance = Appearance::Light;
    f(s);
}

fn now_playing(s: &mut Lyra, at_ms: f64, panel: Option<Panel>) {
    on_playing(s, at_ms, None);
    s.fullscreen = true;
    if let Some(p) = panel {
        s.fs_panel = p;
    }
}

fn drawer(s: &mut Lyra, at_ms: f64, page: Option<Page>, panel: Panel) {
    on_playing(s, at_ms, page);
    s.panel = panel;
}

fn search_ne(s: &mut Lyra, clear_results: bool) {
    on_page(s, Page::Search);
    s.query = rune::TextEdit::new("Ne");
    s.on_query_changed();
    if clear_results {
        s.results = Load::Idle;
    }
    s.results_for.clear();
}

fn mini(s: &mut Lyra, at_ms: f64, style: MiniStyle, pinned: bool, on_top: bool, panel: Panel) {
    on_playing(s, at_ms, None);
    s.mini.active = true;
    s.mini.style = style;
    s.mini.controls_pinned = pinned;
    s.mini.on_top = on_top;
    s.mini.panel = panel;
}

fn first_album_scene(s: &mut Lyra) {
    s.boot();
    if let Some(id) = first_album(s) {
        s.go(Page::Album(id));
    }
}

fn output_scene(s: &mut Lyra) {
    play72(s, Some(album0()));
    s.toggle_output_picker();
}

fn quality_scene(s: &mut Lyra) {
    play72(s, Some(album0()));
    s.toggle_quality_popover();
}

fn home_macos_scene(s: &mut Lyra) {
    play72(s, None);
    s.set_playbar_style(crate::app::PlaybarStyle::MacOs);
}

fn eq_scene(s: &mut Lyra) {
    play72(s, Some(Page::Settings));
    s.select_equalizer_preset(lyra_core::EqualizerPreset::Electronic);
    s.open_equalizer();
}

fn get_info_scene(s: &mut Lyra) {
    play72(s, Some(album0()));
    if let Some(tr) = s.now.clone() {
        s.open_track_info(tr);
    }
}

/// Home in a color theme, with the accent the theme suggests.
fn themed(s: &mut Lyra, id: &str) {
    s.sidebar_logo = SidebarLogo::Lyra;
    s.custom_theme = Some(id.into());
    if let Some(rgb) = s.active_custom_theme().and_then(|p| p.default_accent) {
        s.accent = crate::theme::Accent::custom(rgb);
    }
    play72(s, None);
}

fn smart_playlist_scene(s: &mut Lyra) {
    s.sidebar_logo = SidebarLogo::Lyra;
    // The preview counts matches in Library Songs, which only this page keeps loaded here.
    play72(s, Some(Page::Library(LibTab::Songs)));
    s.open_new_smart_playlist_editor();
    if let Some(ed) = &mut s.smart_playlist_editor {
        let rule = |field, value: &str| {
            let mut rule = SmartRuleDraft::new(field);
            rule.value = rune::TextEdit::new(value);
            rule
        };
        ed.name = rune::TextEdit::new("Late Night Electronic");
        ed.description = rune::TextEdit::new("New lossless favorites for after dark.");
        ed.rules = vec![
            rule(RuleField::Genre, "Electronic"),
            rule(RuleField::ReleaseYear, "2023"),
            rule(RuleField::Lossless, ""),
        ];
        ed.limit_enabled = true;
        ed.limit_max = rune::TextEdit::new("50");
    }
}

/// Room Rune's frame takes for GNOME's default `appmenu:close` layout: one 34-point round button
/// 7 points from the edge.
const GNOME_CLOSE: f32 = 41.0;

fn kde_frame(s: &mut Lyra) {
    s.boot();
    s.frame_launch.kde = true;
    s.frame_preview = Some(0.0);
}

/// The first album on Home (headless runs resolve it inline).
fn first_album(s: &Lyra) -> Option<String> {
    let Load::Ready(shelves) = &s.home else {
        return None;
    };
    shelves
        .iter()
        .flat_map(|sh| sh.items.iter())
        .find_map(|it| match it {
            lyra_core::Item::Album(a) => Some(a.id.clone()),
            _ => None,
        })
}

/// Plays the first album at `at_ms` (headless runs these inline).
fn playing(s: &mut Lyra, at_ms: f64) {
    s.load_album("album-0");
    s.play_album("album-0", Start::Track(1));
    s.seek_ms(at_ms);
}
