//! Duplicate Finder modal sheet: clean macOS Tahoe-style dialog for reviewing
//! exact and fuzzy duplicate tracks, comparing audio quality tiers, toggling
//! Keep/Remove per copy, removing/hiding duplicates, and saving deduplicated playlists.

use lyra_core::{AudioTraits, Track};
use rune::{Color, Cursor, El, ScrollSpec, col, el, row};

use crate::app::{DuplicateState, Lyra};
use crate::duplicates::{
    DuplicateEntry, DuplicateGroup, DuplicateMode, DuplicateSource, MatchKind,
};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{
    self, ChildOpt, accent_btn, flex_col, ic, icon_btn, secondary_btn, thumb, title_with_explicit,
};

/// Modal Liquid Glass sheet for reviewing and cleaning duplicate tracks.
pub fn sheet(s: &Lyra, state: &DuplicateState, win_w: f32, win_h: f32, t: Theme) -> El {
    let sheet_w = (win_w - 48.0).clamp(360.0, 680.0);
    let body_h = (win_h - 48.0 - 246.0).clamp(150.0, 340.0);
    let report = &state.report;
    let redundant = report.redundant_count();
    let kept_count = report.kept_track_indices(report.total_tracks).len();
    let is_playlist = matches!(report.source, DuplicateSource::Playlist { .. });
    let is_library = matches!(report.source, DuplicateSource::LibrarySongs);

    let tracks_word = if report.total_tracks == 1 {
        "track"
    } else {
        "tracks"
    };
    let subtitle = format!(
        "{}  ·  {} {tracks_word} scanned",
        report.source.label(),
        report.total_tracks
    );

    let header = row()
        .key("dup-header")
        .w_full()
        .gap(12.0)
        .items_start()
        .child(
            flex_col()
                .gap(2.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(kit::label("Duplicate Finder", theme::H3, t.text))
                        .child(kit::beta_badge("dup-modal-beta", t)),
                )
                .child(kit::label_trunc(subtitle, theme::SMALL, t.text2)),
        )
        .child(
            icon_btn("dup-close", &icons::CLOSE, 13.5, t.text2, "Close", t)
                .on_press(|s: &mut Lyra| s.close_duplicates()),
        );

    let restore_btn = (is_library && !s.hidden_duplicates.is_empty()).then(|| {
        let n = s.hidden_duplicates.count();
        secondary_btn(
            "dup-restore-hidden",
            None,
            &format!("Restore Hidden ({n})"),
            t,
        )
        .h(28.0)
        .px(10.0)
        .on_press(|s: &mut Lyra| s.restore_hidden_library_duplicates())
    });

    let reset_btn = (!report.groups.is_empty()).then(|| {
        let mut btn = secondary_btn("dup-reset-recommended", None, "Reset to Recommended", t)
            .h(28.0)
            .px(10.0);
        if state.busy {
            btn = btn.disabled(true).opacity(0.55);
        } else {
            btn = btn.on_press(|s: &mut Lyra| s.duplicates_select_recommended());
        }
        btn
    });

    let toolbar = row()
        .key("dup-toolbar")
        .w_full()
        .min_h(28.0)
        .flex_wrap()
        .center_y()
        .gap(8.0)
        .child(mode_segmented(report.mode, state.busy, t))
        .child(el().grow(1.0))
        .child_opt(restore_btn)
        .child_opt(reset_btn);

    let body = if report.groups.is_empty() {
        empty_body(
            report.mode,
            is_library && !s.hidden_duplicates.is_empty(),
            body_h,
            t,
        )
    } else {
        let mut groups_col = col()
            .key("dup-groups-scroll")
            .w_full()
            .min_h(body_h)
            .max_h(body_h)
            .gap(10.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_edge_fade(18.0);
        for (g, group) in report.groups.iter().enumerate() {
            groups_col = groups_col.child(group_card(s, g, group, state.busy, t));
        }
        groups_col
    };

    let status_text = if report.groups.is_empty() {
        "0 copies marked for removal".to_string()
    } else if redundant == 1 {
        "1 copy marked for removal".to_string()
    } else {
        format!("{redundant} copies marked for removal")
    };

    let undo_btn = (is_library && s.last_hidden_duplicates.is_some()).then(|| {
        secondary_btn("dup-undo-hidden", None, "Undo", t)
            .h(30.0)
            .px(12.0)
            .on_press(|s: &mut Lyra| {
                s.undo_hide_duplicates();
            })
    });

    let actions = if report.groups.is_empty() {
        row().gap(8.0).center_y().child_opt(undo_btn).child(
            accent_btn("dup-done", None, "Done", t)
                .h(30.0)
                .px(18.0)
                .on_press(|s: &mut Lyra| s.close_duplicates()),
        )
    } else {
        let save_label = if state.busy {
            "Saving…"
        } else if is_playlist {
            "Save Deduplicated Playlist"
        } else {
            "Save Clean Playlist"
        };
        let can_save = !state.busy && kept_count > 0;
        let save_btn = if is_playlist {
            if can_save {
                accent_btn("dup-create-playlist", None, save_label, t)
                    .h(30.0)
                    .px(14.0)
                    .on_press(|s: &mut Lyra| s.save_deduplicated_playlist())
            } else {
                secondary_btn("dup-create-playlist", None, save_label, t)
                    .h(30.0)
                    .px(14.0)
                    .disabled(true)
                    .opacity(0.55)
            }
        } else {
            let mut btn = secondary_btn("dup-create-playlist", None, save_label, t)
                .h(30.0)
                .px(12.0);
            if can_save {
                btn = btn.on_press(|s: &mut Lyra| s.save_deduplicated_playlist());
            } else {
                btn = btn.disabled(true).opacity(0.55);
            }
            btn
        };

        let remove_btn = is_library.then(|| {
            let remove_label = if redundant == 1 {
                "Hide 1 Duplicate".to_string()
            } else {
                format!("Hide {redundant} Duplicates")
            };
            let can_remove = !state.busy && redundant > 0;
            if can_remove {
                accent_btn("dup-remove-selected", None, &remove_label, t)
                    .h(30.0)
                    .px(14.0)
                    .on_press(|s: &mut Lyra| s.hide_selected_duplicates())
            } else {
                secondary_btn("dup-remove-selected", None, &remove_label, t)
                    .h(30.0)
                    .px(14.0)
                    .disabled(true)
                    .opacity(0.55)
            }
        });

        row()
            .gap(8.0)
            .center_y()
            .flex_wrap()
            .child_opt(undo_btn)
            .child(save_btn)
            .child_opt(remove_btn)
    };

    let status_block = col()
        .gap(2.0)
        .shrink()
        .min_w(0.0)
        .child(kit::label(status_text, theme::SMALL_STRONG, t.text2).key("dup-status"))
        .child_opt(is_library.then(|| {
            kit::label(
                "Your Apple Music library isn't changed.",
                theme::TINY,
                t.text3,
            )
            .key("dup-library-note")
        }));

    let footer = row()
        .key("dup-footer")
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(10.0)
        .child(status_block)
        .child(el().grow(1.0))
        .child(actions);

    let inner = col()
        .key("dup-sheet-inner")
        .w(sheet_w)
        .padding(20.0)
        .gap(14.0)
        .child(header)
        .child(kit::divider_subtle(t))
        .child(toolbar)
        .child(body)
        .child(kit::divider_subtle(t))
        .child(footer);

    kit::modal_sheet(
        inner,
        "dup-overlay",
        "dup-scrim",
        "dup-sheet",
        "Duplicate Finder",
        win_h,
        t,
        Lyra::close_duplicates,
    )
}

fn mode_segmented(active: DuplicateMode, disabled: bool, t: Theme) -> El {
    const OPTIONS: [(DuplicateMode, &str, &str); 2] = [
        (
            DuplicateMode::ExactAndFuzzy,
            "dup-mode-fuzzy",
            "Exact + Fuzzy",
        ),
        (DuplicateMode::ExactOnly, "dup-mode-exact", "Exact IDs only"),
    ];
    let (width, seg_h, pad) = (232.0, 28.0, 2.0);
    let each = (width - pad * 2.0) / 2.0;
    let idx = OPTIONS
        .iter()
        .position(|(mode, _, _)| *mode == active)
        .unwrap_or(0);

    let mut segs = row().key("dup-mode-segs");
    for (i, (mode, key, lbl)) in OPTIONS.into_iter().enumerate() {
        let on = i == idx;
        let mut seg = el()
            .key(key)
            .size(each, seg_h - pad * 2.0)
            .center()
            .radius(5.0)
            .hover(if on || disabled {
                Color::TRANSPARENT
            } else {
                t.hover
            })
            .role("segment")
            .label(lbl)
            .checked(on)
            .focusable(!disabled)
            .disabled(disabled)
            .child(kit::label(
                lbl,
                if on {
                    theme::SMALL_STRONG
                } else {
                    theme::SMALL
                },
                if on { t.text } else { t.text2 },
            ));
        if !disabled {
            seg = seg.on_press(move |s: &mut Lyra| s.set_duplicate_mode(mode));
        }
        segs = segs.child(seg);
    }

    el().key("dup-mode-segmented")
        .role("segmented")
        .size(width, seg_h)
        .padding(pad)
        .radius(7.0)
        .fill(t.surface_alt)
        .border(t.hair, t.sep)
        .motion(theme::SNAP)
        .child(
            el().key("dup-mode-indicator")
                .size(each, seg_h - pad * 2.0)
                .absolute(pad + idx as f32 * each, pad)
                .radius(5.0)
                .fill(t.seg_active)
                .shadow(0.5, 2.0, t.shadow_soft)
                .motion(theme::SNAP)
                .a11y_hidden(),
        )
        .child(segs)
}

fn empty_body(mode: DuplicateMode, has_hidden: bool, body_h: f32, t: Theme) -> El {
    let hint = match mode {
        DuplicateMode::ExactOnly => {
            "No identical track IDs appear more than once. Switch to Exact + Fuzzy to also find remasters and alternate editions."
        }
        DuplicateMode::ExactAndFuzzy => "Every song in this list looks unique.",
    };
    col()
        .key("dup-empty")
        .w_full()
        .min_h(body_h)
        .max_h(body_h)
        .py(20.0)
        .gap(10.0)
        .center()
        .child(
            el().size(44.0, 44.0)
                .radius(22.0)
                .fill(t.green.alpha(0.16))
                .center()
                .child(ic(&icons::CHECK, 22.0, t.green)),
        )
        .child(kit::label("No duplicates found", theme::H3, t.text))
        .child(kit::label(hint, theme::SMALL, t.text2).max_w(400.0).wrap())
        .child_opt(has_hidden.then(|| {
            secondary_btn("dup-empty-restore", None, "Restore Hidden Songs", t)
                .h(30.0)
                .px(12.0)
                .on_press(|s: &mut Lyra| s.restore_hidden_library_duplicates())
        }))
}

fn group_card(s: &Lyra, g: usize, group: &DuplicateGroup, busy: bool, t: Theme) -> El {
    let (badge_label, badge_fill, badge_ink) = match group.kind {
        MatchKind::ExactId => ("Exact match", t.accent.alpha(0.15), t.accent_text),
        MatchKind::FuzzyMetadata => ("Similar track", t.amber.alpha(0.16), t.amber),
    };
    let match_badge = el()
        .key(format!("dup-kind-{g}"))
        .h(20.0)
        .px(7.0)
        .radius(5.0)
        .center()
        .fill(badge_fill)
        .child(kit::label(badge_label, theme::TINY, badge_ink));

    let kept_in_group = group.kept_count();
    let warn_none = (kept_in_group == 0).then(|| {
        el().h(20.0)
            .px(7.0)
            .radius(5.0)
            .center()
            .fill(t.amber.alpha(0.14))
            .child(kit::label("No copy kept", theme::TINY, t.amber))
    });

    let group_header = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(match_badge)
        .child(kit::label(
            format!("{} copies", group.entries.len()),
            theme::TINY,
            t.text3,
        ))
        .child(el().grow(1.0))
        .child_opt(warn_none);

    let mut card = col()
        .key(format!("dup-group-{g}"))
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.surface_alt)
        .border(t.hair, t.sep_subtle)
        .child(group_header)
        .child(kit::divider_subtle(t));

    for (e, entry) in group.entries.iter().enumerate() {
        if e > 0 {
            card = card.child(kit::divider_subtle(t));
        }
        card = card.child(entry_row(s, g, e, entry, e == 0, busy, t));
    }
    card
}

fn entry_row(
    s: &Lyra,
    g: usize,
    e: usize,
    entry: &DuplicateEntry,
    recommended: bool,
    busy: bool,
    t: Theme,
) -> El {
    let tr = &entry.track;
    let subtitle = match (tr.artist.trim().is_empty(), tr.album.trim().is_empty()) {
        (false, false) => format!("{}  ·  {}", tr.artist.trim(), tr.album.trim()),
        (false, true) => tr.artist.trim().to_string(),
        (true, false) => tr.album.trim().to_string(),
        (true, true) => format!("Position #{}", entry.index + 1),
    };

    let title_line = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            el().grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(title_with_explicit(
                    &tr.title,
                    theme::BODY_STRONG,
                    if entry.keep { t.text } else { t.text2 },
                    5.0,
                    tr.explicit,
                    false,
                    t,
                )),
        )
        .child_opt(recommended.then(|| {
            el().h(17.0)
                .px(5.0)
                .radius(4.0)
                .center()
                .fill(t.control)
                .child(kit::label("Best", theme::TINY, t.text2))
        }));

    let meta = flex_col()
        .gap(2.0)
        .child(title_line)
        .child(kit::label_trunc(subtitle, theme::SMALL, t.text2))
        .child(compact_quality_badges(tr, entry.index, t));

    let duration = (tr.duration_ms > 0)
        .then(|| kit::label(theme::fmt_time(tr.duration_ms), theme::NUM, t.text3));

    let (pill_label, pill_icon, pill_fill, pill_border, pill_ink) = if entry.keep {
        (
            "Keeping",
            &icons::CHECK,
            t.green.alpha(0.16),
            t.green.alpha(0.45),
            t.green,
        )
    } else {
        (
            "Removing",
            &icons::CLOSE,
            t.red.alpha(0.15),
            t.red.alpha(0.42),
            t.red,
        )
    };

    let mut toggle = row()
        .key(format!("dup-toggle-{g}-{e}"))
        .min_w(94.0)
        .h(26.0)
        .px(10.0)
        .gap(5.0)
        .center()
        .radius(13.0)
        .fill(pill_fill)
        .border(t.hair, pill_border)
        .role("button")
        .label(format!("{pill_label} {}", tr.title))
        .checked(entry.keep)
        .focusable(!busy)
        .disabled(busy)
        .cursor(if busy {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .press_scale(0.95)
        .motion(theme::SNAP)
        .child(ic(pill_icon, 11.0, pill_ink))
        .child(kit::label(pill_label, theme::SMALL_STRONG, pill_ink));

    if !busy {
        toggle = toggle.on_press(move |s: &mut Lyra| s.toggle_duplicate_keep(g, e));
    }

    row()
        .key(format!("dup-entry-{g}-{e}"))
        .w_full()
        .py(4.0)
        .gap(10.0)
        .center_y()
        .opacity(if entry.keep { 1.0 } else { 0.80 })
        .child(thumb(s, tr, 36.0, t))
        .child(meta)
        .child_opt(duration)
        .child(toggle)
}

fn compact_quality_badges(tr: &Track, index: usize, t: Theme) -> El {
    let AudioTraits {
        lossless,
        hi_res_lossless,
        atmos,
    } = tr.traits;
    let tier = if hi_res_lossless {
        Some((&icons::WAVE, "Hi-Res"))
    } else if lossless {
        Some((&icons::WAVE, "Lossless"))
    } else {
        None
    };

    let small_pill = |icon: Option<&'static rune::Icon>, label: &str, ink: Color, border: Color| {
        row()
            .h(18.0)
            .px(5.0)
            .gap(3.0)
            .center_y()
            .radius(4.0)
            .border(t.hair, border)
            .child_opt(icon.map(|i| ic(i, 9.5, ink)))
            .child(kit::label(label, theme::TINY, ink))
    };

    let mut r = row()
        .w_full()
        .flex_wrap()
        .gap(5.0)
        .pt(1.0)
        .center_y()
        .child(kit::label(
            format!("#{}", index + 1),
            theme::NUM_TINY,
            t.text3,
        ));

    if let Some((icon, lbl)) = tier {
        r = r.child(small_pill(Some(icon), lbl, t.text2, t.badge_border));
    }
    if atmos {
        r = r.child(small_pill(
            Some(&icons::DOLBY),
            "Atmos",
            t.text2,
            t.badge_border,
        ));
    }
    if tier.is_none() && !atmos {
        r = r.child(small_pill(None, "AAC", t.text3, t.sep));
    }
    if !tr.playable() {
        r = r.child(small_pill(None, "Unavailable", t.red, t.red.alpha(0.45)));
    }
    if tr.is_music_video {
        r = r.child(small_pill(None, "Video", t.text3, t.sep));
    }
    r
}

#[cfg(test)]
mod tests {
    use lyra_core::{AudioTraits, Availability, Playlist, Track};
    use rune::{Env, Runtime};

    use crate::app::{LibTab, Load, Lyra, Page, Saved};
    use crate::backend::Backend;
    use crate::duplicates::DuplicateMode;

    fn track(id: &str, title: &str, artist: &str, duration_ms: u64, hi_res: bool) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: "Midnight Arcade".into(),
            duration_ms,
            availability: Availability::Available,
            traits: AudioTraits {
                lossless: hi_res,
                hi_res_lossless: hi_res,
                atmos: false,
            },
            ..Track::default()
        }
    }

    #[test]
    fn duplicate_finder_renders_groups_toggles_switches_mode_and_removes() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.playlists.insert(
            "pl-dups".into(),
            Load::Ready(Playlist {
                id: "pl-dups".into(),
                title: "Late Night".into(),
                is_library: true,
                can_edit: true,
                tracks: vec![
                    track("100", "Signal", "Neon Tides", 200_000, false),
                    track("100", "Signal", "Neon Tides", 200_000, false),
                    track("200", "Halo (2023 Remaster)", "The Beatles", 190_000, true),
                    track("201", "Halo [Deluxe]", "Beatles", 192_000, false),
                    track("300", "Drift", "Sable", 210_000, true),
                ],
                ..Playlist::default()
            }),
        );
        app.open_playlist_duplicates("pl-dups");

        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);

        // Both exact and fuzzy groups render in ExactAndFuzzy mode; only exact group is
        // auto-selected for removal by default (fuzzy group stays unchecked until reviewed).
        assert!(rt.find("dup-sheet").is_some());
        assert!(rt.find("dup-group-0").is_some());
        assert!(rt.find("dup-group-1").is_some());
        assert!(rt.find("dup-empty").is_none());
        assert_eq!(
            rt.state
                .duplicates
                .as_ref()
                .unwrap()
                .report
                .redundant_count(),
            1
        );

        // Toggle Keep/Remove on group 0 entry 1 (flipping Remove -> Keep reduces redundant to 0).
        rt.click("dup-toggle-0-1");
        rt.frame(0.05);
        assert_eq!(
            rt.state
                .duplicates
                .as_ref()
                .unwrap()
                .report
                .redundant_count(),
            0
        );

        // Reset to Recommended marks the lower-ranked copy in both groups for removal.
        rt.click("dup-reset-recommended");
        rt.frame(0.05);
        assert_eq!(
            rt.state
                .duplicates
                .as_ref()
                .unwrap()
                .report
                .redundant_count(),
            2
        );

        // Switch to ExactOnly: only the exact-ID group remains.
        rt.click("dup-mode-exact");
        rt.frame(0.05);
        assert_eq!(
            rt.state.duplicates.as_ref().unwrap().report.mode,
            DuplicateMode::ExactOnly
        );
        assert!(rt.find("dup-group-0").is_some());
        assert!(rt.find("dup-group-1").is_none());

        // Switch back to ExactAndFuzzy: both groups return.
        rt.click("dup-mode-fuzzy");
        rt.frame(0.05);
        assert!(rt.find("dup-group-0").is_some());
        assert!(rt.find("dup-group-1").is_some());

        // Playlists offer persistent Save Deduplicated Playlist instead of misleading in-memory removal.
        assert!(rt.find("dup-remove-selected").is_none());
        assert!(rt.find("dup-create-playlist").is_some());

        // Close modal via close button.
        rt.click("dup-close");
        rt.frame(0.05);
        assert!(rt.state.duplicates.is_none());
    }

    #[test]
    fn clean_playlist_shows_no_duplicates_found_state() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.playlists.insert(
            "pl-clean".into(),
            Load::Ready(Playlist {
                id: "pl-clean".into(),
                title: "Clean Mix".into(),
                is_library: true,
                tracks: vec![
                    track("1", "Alpha", "Artist A", 180_000, true),
                    track("2", "Beta", "Artist B", 200_000, false),
                ],
                ..Playlist::default()
            }),
        );
        app.open_playlist_duplicates("pl-clean");

        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);

        assert!(rt.find("dup-sheet").is_some());
        assert!(rt.find("dup-empty").is_some());
        assert!(rt.find("dup-group-0").is_none());
        assert!(rt.find("dup-done").is_some());

        rt.click("dup-done");
        rt.frame(0.05);
        assert!(rt.state.duplicates.is_none());
    }

    #[test]
    fn library_songs_toolbar_button_opens_duplicate_finder() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.lib_songs = Load::Ready(vec![
            track("10", "Signal", "Neon Tides", 200_000, true),
            track("11", "Signal [Deluxe]", "Neon Tides", 201_000, false),
        ]);
        app.page = Page::Library(LibTab::Songs);

        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        assert!(rt.find("btn-find-library-duplicates").is_some());

        rt.click("btn-find-library-duplicates");
        rt.frame(0.05);
        assert!(rt.find("dup-sheet").is_some());
        assert!(rt.find("dup-group-0").is_some());

        // Review and mark the fuzzy duplicate, then hide it and verify Restore Hidden works.
        rt.click("dup-toggle-0-1");
        rt.frame(0.05);
        rt.click("dup-remove-selected");
        rt.frame(0.05);
        assert_eq!(rt.state.lib_songs.ready().unwrap().len(), 1);
        assert!(rt.find("dup-restore-hidden").is_some());

        rt.click("dup-restore-hidden");
        rt.frame(0.05);
        assert_eq!(rt.state.lib_songs.ready().unwrap().len(), 2);
        assert!(rt.find("dup-group-0").is_some());
    }

    #[test]
    fn save_deduplicated_playlist_button_creates_and_navigates_to_clean_playlist() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.playlists.insert(
            "pl-save".into(),
            Load::Ready(Playlist {
                id: "pl-save".into(),
                title: "Weekend".into(),
                is_library: true,
                can_edit: true,
                tracks: vec![
                    track("10", "Signal", "Neon Tides", 200_000, false),
                    track("11", "Signal (2023 Remaster)", "Neon Tides", 201_000, true),
                    track("20", "Echoes", "Kairo", 220_000, true),
                ],
                ..Playlist::default()
            }),
        );
        app.open_playlist_duplicates("pl-save");

        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        assert!(rt.find("dup-create-playlist").is_some());

        // Mark the lower-quality fuzzy copy ("10") for removal, then save deduplicated copy.
        rt.click("dup-toggle-0-1");
        rt.frame(0.05);
        rt.click("dup-create-playlist");
        rt.frame(0.05);
        assert!(rt.state.duplicates.is_none());
        let Page::Playlist(created_id) = rt.state.page.clone() else {
            panic!("expected new playlist page, got {:?}", rt.state.page);
        };
        let created = rt.state.playlists[&created_id].ready().unwrap();
        assert_eq!(created.title, "Weekend (Deduplicated)");
        let ids: Vec<&str> = created.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["11", "20"]);
    }

    #[test]
    fn duplicate_toolbar_stays_vertically_stable_when_mode_has_zero_duplicates() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.playlists.insert(
            "pl-fuzzy-only".into(),
            Load::Ready(Playlist {
                id: "pl-fuzzy-only".into(),
                title: "Remasters".into(),
                is_library: true,
                can_edit: true,
                tracks: vec![
                    track("200", "Halo (2023 Remaster)", "The Beatles", 190_000, true),
                    track("201", "Halo [Deluxe]", "Beatles", 192_000, false),
                    track("300", "Drift", "Sable", 210_000, true),
                ],
                ..Playlist::default()
            }),
        );
        app.open_playlist_duplicates("pl-fuzzy-only");

        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        assert!(rt.find("dup-group-0").is_some());
        let y_with_groups = rt.presented("dup-toolbar").expect("dup-toolbar").0[1];

        rt.click("dup-mode-exact");
        rt.frame(0.1);
        assert!(rt.find("dup-empty").is_some());
        let y_empty = rt.presented("dup-toolbar").expect("dup-toolbar empty").0[1];

        assert!(
            (y_with_groups - y_empty).abs() < 0.5,
            "dup-toolbar y must remain stable when switching to 0 duplicates: before={y_with_groups}, after={y_empty}"
        );
    }

    #[test]
    fn duplicate_finder_shows_beta_badge_honest_pills_inline_undo_and_fits_560x520() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.lib_songs = Load::Ready(vec![
            track("10", "Signal", "Neon Tides", 200_000, true),
            track("10", "Signal", "Neon Tides", 200_000, true),
            track("20", "Drift", "Sable", 210_000, true),
        ]);
        app.open_library_duplicates();

        let mut rt = Runtime::new(app, crate::ui::view, (560.0, 520.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        assert!(rt.find("dup-modal-beta").is_some());
        assert!(rt.find("dup-library-note").is_some());
        let elems = rt.elements();
        assert!(elems.iter().any(|e| e.text.as_deref() == Some("Keeping")));
        assert!(elems.iter().any(|e| e.text.as_deref() == Some("Removing")));
        assert!(!elems.iter().any(|e| e.text.as_deref() == Some("Keep")));
        assert!(!elems.iter().any(|e| e.text.as_deref() == Some("Remove")));

        // Sheet and footer stay completely inside 560x520 viewport.
        let sheet = rt.presented("dup-sheet").expect("dup-sheet").0;
        let footer = rt.presented("dup-footer").expect("dup-footer").0;
        assert!(
            sheet[1] >= 0.0 && sheet[1] + sheet[3] <= 520.0,
            "dup-sheet clipped at 560x520: {sheet:?}"
        );
        assert!(
            footer[1] >= 0.0 && footer[1] + footer[3] <= 520.0,
            "dup-footer clipped at 560x520: {footer:?}"
        );

        // Hide duplicate -> inline Undo appears and restores it cleanly.
        rt.click("dup-remove-selected");
        rt.frame(0.1);
        assert_eq!(rt.state.lib_songs.ready().unwrap().len(), 2);
        assert!(rt.find("dup-undo-hidden").is_some());

        rt.click("dup-undo-hidden");
        rt.frame(0.1);
        assert_eq!(rt.state.lib_songs.ready().unwrap().len(), 3);
        assert!(rt.find("dup-undo-hidden").is_none());
    }
}
