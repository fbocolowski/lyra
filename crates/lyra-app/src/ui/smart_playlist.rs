//! Smart Playlists UI: dynamic playlist page and rule-builder modal sheet.

use std::f32::consts::PI;
use std::sync::Arc;

use lyra_core::{AudioTraits, Track};
use rune::{
    Color, Cursor, El, GrowthSpec, ScrollSpec, Tx, VirtualFill, col, el, row, text, text_input,
};

use crate::app::{Load, Lyra, RulePicker, SmartPlaylistEditor, SmartRuleDraft};
use crate::icons;
use crate::queue::Start;
use crate::smart_playlist::{MatchMode, RuleField, SmartPlaylist, SmartSort};
use crate::theme::{self, Theme, fmt_total};

use super::kit::{self, ChildOpt, accent_btn, ic, icon_btn, secondary_btn};
use super::pages;

// ── Smart Playlist Page ──────────────────────────────────────────────────────

/// Main content page for `Page::SmartPlaylist(id)`.
pub fn page(s: &Lyra, id: &str, w: f32, t: Theme) -> El {
    let Some(sp) = s.smart_playlist(id) else {
        return kit::empty_state(
            "sp-missing",
            &icons::SLIDERS,
            "Smart playlist not found",
            "This smart playlist may have been deleted.",
            t,
        )
        .child_opt(s.last_deleted_smart_playlist.is_some().then(|| {
            el().pt(6.0).child(
                secondary_btn("sp-missing-undo", None, "Restore Deleted Smart Playlist", t)
                    .on_press(|s: &mut Lyra| {
                        s.undo_delete_smart_playlist();
                    }),
            )
        }));
    };

    let evaluated = s.evaluate_smart_playlist(sp);
    let ready = s.lib_songs.ready().is_some();
    let total_ms: u64 = evaluated.iter().map(|tr| tr.duration_ms).sum();
    let traits = summarize_traits(&evaluated);

    let hero = smart_hero(
        sp,
        evaluated.len(),
        total_ms,
        traits,
        ready,
        s.export_busy,
        w,
        t,
    );

    let body = match &s.lib_songs {
        Load::Failed(msg) => pages::failed("sp-failed", msg, t),
        Load::Idle | Load::Loading => pages::loading("sp-loading", t),
        Load::Ready(_) if evaluated.is_empty() => {
            let edit_id = sp.id.clone();
            kit::empty_state(
                "sp-empty",
                &icons::SLIDERS,
                "No library songs match these rules",
                "Try loosening your rules or switching from All rules to Any rule.",
                t,
            )
            .child(el().pt(6.0).child(
                accent_btn("sp-empty-edit", Some(&icons::SLIDERS), "Edit Rules", t).on_press(
                    move |s: &mut Lyra, tx: &mut Tx| {
                        s.open_edit_smart_playlist_editor(&edit_id);
                        tx.focus("sp-name-input", true);
                    },
                ),
            ))
        }
        Load::Ready(_) => track_list(s, sp, evaluated, w, t),
    };

    col()
        .key(format!("smart-playlist-page-{}", sp.id))
        .w_full()
        .gap(0.0)
        .child(hero)
        .child(body)
}

#[allow(clippy::too_many_arguments)]
fn smart_hero(
    sp: &SmartPlaylist,
    count: usize,
    total_ms: u64,
    traits: AudioTraits,
    ready: bool,
    export_busy: bool,
    w: f32,
    t: Theme,
) -> El {
    let stacked = w < 620.0;
    let side = if stacked { 120.0 } else { 156.0 };

    let emblem = el()
        .key("sp-hero-art")
        .size(side, side)
        .radius(12.0)
        .clip_rounded(12.0)
        .linear_gradient(
            PI * 0.75,
            [
                (0.0, t.accent.alpha(if t.dark { 0.88 } else { 0.92 })),
                (1.0, t.accent.alpha(if t.dark { 0.42 } else { 0.62 })),
            ],
        )
        .border(t.hair, Color::WHITE.alpha(0.18))
        .shadow(4.0, 18.0, t.shadow_soft)
        .center()
        .child(ic(&icons::SLIDERS, side * 0.38, Color::WHITE.alpha(0.95)));

    let summary_edit_id = sp.id.clone();
    let summary_pill = row()
        .key("sp-summary")
        .min_h(26.0)
        .px(10.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(8.0)
        .continuous_corners()
        .fill(t.control)
        .border(t.hair, t.sep_subtle)
        .hover(t.hover)
        .press(t.press)
        .motion(theme::SNAP)
        .role("button")
        .label(format!("Rules: {} (click to edit)", sp.summary()))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut Lyra, tx: &mut Tx| {
            s.open_edit_smart_playlist_editor(&summary_edit_id);
            tx.focus("sp-name-input", true);
        })
        .child(ic(&icons::SLIDERS, 11.5, t.accent_text))
        .child(
            text(sp.rules_summary())
                .font(theme::SMALL)
                .color(t.text2)
                .shrink()
                .wrap(),
        );

    let limit_fill = t.control.alpha(t.control.a * 0.65);
    let limit_chip = sp.limit_summary().map(|lim| {
        row()
            .key("sp-limit-chip")
            .min_h(26.0)
            .px(9.0)
            .py(4.0)
            .center_y()
            .radius(8.0)
            .continuous_corners()
            .fill(limit_fill)
            .border(t.hair, t.sep_subtle)
            .child(text(lim).font(theme::SMALL).color(t.text2))
    });

    let summary_row = row()
        .key("sp-summary-row")
        .w_full()
        .flex_wrap()
        .gap(6.0)
        .center_y()
        .child(summary_pill)
        .child_opt(limit_chip);

    let meta_text = if !ready {
        "Loading library songs…".to_string()
    } else {
        let noun = if count == 1 { "song" } else { "songs" };
        if count == 0 {
            "0 songs".to_string()
        } else {
            format!("{count} {noun}, {}", fmt_total(total_ms))
        }
    };

    let meta_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(text(meta_text).font(theme::SMALL_STRONG).color(t.text2))
        .child_opt(
            (traits.lossless || traits.hi_res_lossless || traits.atmos)
                .then(|| kit::trait_badges("sp-hero-badges", traits, t)),
        );

    let play_id = sp.id.clone();
    let shuf_id = sp.id.clone();
    let edit_id = sp.id.clone();
    let export_id = sp.id.clone();
    let delete_id = sp.id.clone();
    let has_tracks = count > 0;

    let play_btn = if has_tracks {
        accent_btn("sp-play", Some(&icons::PLAY), "Play", t)
            .on_press(move |s: &mut Lyra| s.play_smart_playlist(&play_id, Start::Play))
    } else {
        secondary_btn("sp-play", Some(&icons::PLAY), "Play", t)
            .disabled(true)
            .focusable(false)
            .opacity(0.5)
    };
    let shuffle_btn = if has_tracks {
        accent_btn("sp-shuffle", Some(&icons::SHUFFLE), "Shuffle", t)
            .on_press(move |s: &mut Lyra| s.play_smart_playlist(&shuf_id, Start::Shuffle))
    } else {
        secondary_btn("sp-shuffle", Some(&icons::SHUFFLE), "Shuffle", t)
            .disabled(true)
            .focusable(false)
            .opacity(0.5)
    };
    let edit_btn = secondary_btn("sp-edit", Some(&icons::SLIDERS), "Edit Rules", t).on_press(
        move |s: &mut Lyra, tx: &mut Tx| {
            s.open_edit_smart_playlist_editor(&edit_id);
            tx.focus("sp-name-input", true);
        },
    );
    let export_label = if export_busy {
        "Saving…"
    } else {
        "Save as Playlist"
    };
    let export_btn = if has_tracks && !export_busy {
        secondary_btn("sp-export", Some(&icons::PLAYLIST), export_label, t)
            .on_press(move |s: &mut Lyra| s.export_smart_playlist_to_apple(&export_id))
    } else {
        secondary_btn("sp-export", Some(&icons::PLAYLIST), export_label, t)
            .disabled(true)
            .focusable(false)
            .opacity(0.5)
    };
    let delete_btn = secondary_btn("sp-delete", Some(&icons::CLOSE), "Delete", t)
        .on_press(move |s: &mut Lyra| s.delete_smart_playlist(&delete_id));

    let actions = row()
        .key("sp-actions")
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .child(play_btn)
        .child(shuffle_btn)
        .child(edit_btn)
        .child(export_btn)
        .child(delete_btn);

    let info = col()
        .key("sp-hero-info")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    text("SMART PLAYLIST")
                        .font(theme::TINY)
                        .color(t.accent_text),
                )
                .child(kit::beta_badge("sp-hero-beta", t)),
        )
        .child(
            text(&sp.name)
                .font(theme::ALBUM_TITLE)
                .color(t.text)
                .w_full()
                .wrap()
                .max_lines(2),
        )
        .child_opt((!sp.description.trim().is_empty()).then(|| {
            text(&sp.description)
                .font(theme::BODY)
                .color(t.text2)
                .w_full()
                .max_w(640.0)
                .wrap()
                .max_lines(2)
        }))
        .child(summary_row)
        .child(meta_row)
        .child(el().pt(4.0).child(actions));

    (if stacked { col() } else { row() })
        .key("sp-hero")
        .w_full()
        .pb(22.0)
        .gap(if stacked { 16.0 } else { 24.0 })
        .items_start()
        .child(emblem)
        .child(info)
}

fn track_list(s: &Lyra, sp: &SmartPlaylist, tracks: Vec<Track>, w: f32, t: Theme) -> El {
    let album_w = pages::album_col_width(w);
    let count = tracks.len();
    let total_ms: u64 = tracks.iter().map(|tr| tr.duration_ms).sum();
    let version = (
        sp.clone(),
        count,
        album_w.map(f32::to_bits),
        tracks.first().map(|tr| tr.id.clone()),
        tracks.last().map(|tr| tr.id.clone()),
        s.now.as_ref().map(|tr| tr.id.clone()),
        s.is_playing(),
        s.favorites.len(),
    );
    let tracks_arc = Arc::new(tracks);
    let key_tracks = Arc::clone(&tracks_arc);
    let row_tracks = Arc::clone(&tracks_arc);
    let play_id = sp.id.clone();

    let head = row()
        .key("sp-tl-head")
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .motion(rune::Spring::NONE)
        .border_sides([0.0, 0.0, t.hair, 0.0], t.sep)
        .child(
            el().w(28.0)
                .center()
                .child(text("#").font(theme::SMALL).color(t.text3)),
        )
        .child(text("Song").font(theme::SMALL).color(t.text3).grow(1.0))
        .child_opt(album_w.map(|aw| {
            text("Album")
                .key("sp-tl-head-album")
                .font(theme::SMALL)
                .color(t.text3)
                .w(aw)
        }))
        .child(el().w(64.0))
        .child(
            row()
                .key("sp-tl-head-time")
                .w(44.0)
                .justify_end()
                .child(text("Time").font(theme::SMALL).color(t.text3)),
        );

    let rows = col()
        .key("sp-tracks")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            48.0,
            move |_s: &Lyra, i, emit| match key_tracks.get(i) {
                Some(tr) => kit::emit_indexed_key("sp-row-", &tr.id, i, emit),
                None => kit::emit_indexed_key("sp-missing-", "", i, emit),
            },
            move |s: &Lyra, i| {
                let Some(tr) = row_tracks.get(i) else {
                    return el();
                };
                let pid = play_id.clone();
                pages::song_row(
                    s,
                    tr,
                    i,
                    true,
                    album_w,
                    true,
                    None,
                    t,
                    move |s: &mut Lyra| {
                        s.play_smart_playlist(&pid, Start::Track(i));
                    },
                )
            },
        )
        .virtual_rows_version(version)
        .virtual_overscan(1.0, 0.5)
        .virtual_fill(VirtualFill::Lazy);

    let noun = if count == 1 { "song" } else { "songs" };
    let footer = col().key("sp-footer").w_full().pt(20.0).child(kit::label(
        format!("{count} {noun}, {}", fmt_total(total_ms)),
        theme::SMALL,
        t.text3,
    ));

    col()
        .key("sp-tracklist")
        .w_full()
        .gap(0.0)
        .child(head)
        .child(rows)
        .child(footer)
}

fn summarize_traits(tracks: &[Track]) -> AudioTraits {
    let mut lossless = !tracks.is_empty();
    let mut hi_res = lossless;
    let mut atmos = lossless;
    for tr in tracks {
        lossless &= tr.traits.lossless;
        hi_res &= tr.traits.hi_res_lossless;
        atmos &= tr.traits.atmos;
    }
    AudioTraits {
        lossless,
        hi_res_lossless: hi_res,
        atmos,
    }
}

// ── Rule-Builder Modal Sheet ─────────────────────────────────────────────────

fn dismiss_editor_or_picker(s: &mut Lyra) {
    if let Some(ed) = &mut s.smart_playlist_editor
        && ed.open_picker.is_some()
    {
        ed.open_picker = None;
    } else {
        s.close_smart_playlist_editor();
    }
}

/// Modal sheet for creating or editing a Smart Playlist's rules and limits.
pub fn editor_sheet(s: &Lyra, ed: &SmartPlaylistEditor, win_w: f32, win_h: f32, t: Theme) -> El {
    let sheet_w = (win_w - 48.0).clamp(360.0, 620.0);
    let body_max_h = (win_h - 48.0 - 134.0).clamp(150.0, 560.0);
    let title = if ed.editing_id.is_some() {
        "Edit Smart Playlist"
    } else {
        "New Smart Playlist"
    };

    let preview_sp = ed.to_smart_playlist("preview".into());
    let matched_count = s.evaluate_smart_playlist(&preview_sp).len();
    let preview_text = if s.lib_songs.ready().is_none() {
        "Loading library songs…".to_string()
    } else {
        let noun = if matched_count == 1 { "song" } else { "songs" };
        format!("Matches {matched_count} {noun} in your library")
    };

    let field_fill = if t.dark {
        Color::WHITE.alpha(0.06)
    } else {
        Color::BLACK.alpha(0.04)
    };

    let name_input = row()
        .key("sp-name-box")
        .w_full()
        .h(36.0)
        .px(12.0)
        .center_y()
        .radius(9.0)
        .fill(field_fill)
        .border(t.hair, t.sep_subtle)
        .child(
            text_input(&ed.name, theme::BODY)
                .key("sp-name-input")
                .label("Smart Playlist Name")
                .grow(1.0)
                .shrink()
                .single_line()
                .placeholder("Smart Playlist Name", t.text3)
                .color(t.text)
                .on_edit(|s: &mut Lyra| {
                    &mut s
                        .smart_playlist_editor
                        .as_mut()
                        .expect("smart playlist editor")
                        .name
                })
                .on_submit(|s: &mut Lyra, _: &mut Tx| s.save_smart_playlist_editor()),
        );

    let desc_input = row()
        .key("sp-desc-box")
        .w_full()
        .h(32.0)
        .px(12.0)
        .center_y()
        .radius(9.0)
        .fill(field_fill)
        .border(t.hair, t.sep_subtle)
        .child(
            text_input(&ed.description, theme::SMALL)
                .key("sp-desc-input")
                .label("Description")
                .grow(1.0)
                .shrink()
                .single_line()
                .placeholder("Description (optional)", t.text3)
                .color(t.text)
                .on_edit(|s: &mut Lyra| {
                    &mut s
                        .smart_playlist_editor
                        .as_mut()
                        .expect("smart playlist editor")
                        .description
                }),
        );

    let match_row = row()
        .key("sp-match-row")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(kit::label("Match", theme::SMALL_STRONG, t.text2))
        .child(segmented_choice(
            "sp-match-all",
            MatchMode::All.label(),
            ed.match_mode == MatchMode::All,
            t,
            |s: &mut Lyra| s.smart_editor_set_match_mode(MatchMode::All),
        ))
        .child(segmented_choice(
            "sp-match-any",
            MatchMode::Any.label(),
            ed.match_mode == MatchMode::Any,
            t,
            |s: &mut Lyra| s.smart_editor_set_match_mode(MatchMode::Any),
        ))
        .child(el().grow(1.0))
        .child(
            row()
                .key("sp-add-rule")
                .h(28.0)
                .px(10.0)
                .gap(5.0)
                .center_y()
                .radius(7.0)
                .fill(t.control)
                .border(t.hair, t.sep)
                .hover(t.hover)
                .press(t.press)
                .role("button")
                .label("Add Rule")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut Lyra| s.smart_editor_add_rule())
                .child(ic(&icons::PLUS, 12.0, t.accent_text))
                .child(kit::label("Add Rule", theme::SMALL_STRONG, t.accent_text)),
        );

    let mut rules_list = col().key("sp-rules-list").w_full().gap(8.0);
    if ed.rules.is_empty() {
        rules_list = rules_list.child(
            el().key("sp-no-rules")
                .w_full()
                .px(12.0)
                .py(12.0)
                .radius(8.0)
                .fill(t.surface_alt)
                .border(t.hair, t.sep_subtle)
                .child(kit::label(
                    "No rules — matches every song in your library.",
                    theme::SMALL,
                    t.text2,
                )),
        );
    } else {
        for (idx, rule) in ed.rules.iter().enumerate() {
            rules_list = rules_list.child(rule_row(idx, rule, ed.open_picker, field_fill, t));
        }
    }

    let limit_block = limit_section(ed, field_fill, t);

    let preview_bar = row()
        .key("sp-preview-count")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(t.surface_alt)
        .border(t.hair, t.sep_subtle)
        .child(ic(&icons::NOTE, 13.0, t.accent_text))
        .child(kit::label(preview_text, theme::SMALL_STRONG, t.text));

    let error_banner = ed
        .validation_error
        .as_deref()
        .or(ed.error.as_deref())
        .map(|err| {
            row()
                .key("sp-editor-error")
                .w_full()
                .px(12.0)
                .py(7.0)
                .radius(8.0)
                .role("alert")
                .fill(t.red.alpha(if t.dark { 0.18 } else { 0.10 }))
                .border(t.hair, t.red.alpha(0.45))
                .child(kit::label_wrap(err, theme::SMALL, t.red))
        });

    let blank = ed.name.text.trim().is_empty();
    let save_btn = if blank {
        secondary_btn("sp-save", None, "Save Smart Playlist", t)
            .h(32.0)
            .opacity(0.65)
            .on_press(|s: &mut Lyra| s.save_smart_playlist_editor())
    } else {
        accent_btn("sp-save", None, "Save Smart Playlist", t)
            .h(32.0)
            .on_press(|s: &mut Lyra| s.save_smart_playlist_editor())
    };

    let header = row()
        .key("sp-editor-header")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(kit::label(title, theme::H3, t.text))
                .child(kit::beta_badge("sp-editor-beta", t)),
        )
        .child(
            icon_btn("sp-editor-close", &icons::CLOSE, 13.5, t.text2, "Close", t)
                .on_press(|s: &mut Lyra| s.close_smart_playlist_editor()),
        );

    let footer = row()
        .key("sp-editor-actions")
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(
            secondary_btn("sp-cancel", None, "Cancel", t)
                .h(32.0)
                .on_press(|s: &mut Lyra| s.close_smart_playlist_editor()),
        )
        .child(save_btn);

    let scroll_body = col()
        .key("sp-rules-scroll")
        .w_full()
        .max_h(body_max_h)
        .gap(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(14.0)
        .child(name_input)
        .child(desc_input)
        .child(kit::divider_subtle(t))
        .child(match_row)
        .child(rules_list)
        .child(kit::divider_subtle(t))
        .child(limit_block)
        .child(preview_bar);

    let inner = col()
        .key("sp-editor-body")
        .w(sheet_w)
        .px(20.0)
        .py(18.0)
        .gap(12.0)
        .child(header)
        .child(scroll_body)
        .child_opt(error_banner)
        .child(footer);

    kit::modal_sheet(
        inner,
        "sp-editor-layer",
        "sp-editor-scrim",
        "sp-editor-card",
        title,
        win_h,
        t,
        dismiss_editor_or_picker,
    )
}

fn rule_row(
    idx: usize,
    rule: &SmartRuleDraft,
    open_picker: Option<RulePicker>,
    field_fill: Color,
    t: Theme,
) -> El {
    let field_open = open_picker == Some(RulePicker::Field(idx));
    let op_open = open_picker == Some(RulePicker::Op(idx));

    let field_btn = picker_pill(
        &format!("sp-rule-{idx}-field"),
        rule.field.label(),
        field_open,
        t,
        move |s: &mut Lyra| s.smart_editor_toggle_picker(RulePicker::Field(idx)),
    );

    let op_btn = picker_pill(
        &format!("sp-rule-{idx}-op"),
        rule.op.label(),
        op_open,
        t,
        move |s: &mut Lyra| s.smart_editor_toggle_picker(RulePicker::Op(idx)),
    );

    let value_el = rule.op.needs_value().then(|| {
        row()
            .key(format!("sp-rule-{idx}-value-box"))
            .grow(1.0)
            .shrink()
            .min_w(100.0)
            .h(30.0)
            .px(10.0)
            .center_y()
            .radius(7.0)
            .fill(field_fill)
            .border(t.hair, t.sep_subtle)
            .child(
                text_input(&rule.value, theme::SMALL)
                    .key(format!("sp-rule-{idx}-value"))
                    .label(format!("Value for rule {}", idx + 1))
                    .grow(1.0)
                    .shrink()
                    .single_line()
                    .placeholder(rule.field.value_placeholder(), t.text3)
                    .color(t.text)
                    .on_edit(move |s: &mut Lyra| {
                        &mut s
                            .smart_playlist_editor
                            .as_mut()
                            .expect("smart playlist editor")
                            .rules[idx]
                            .value
                    }),
            )
    });

    let remove_btn = icon_btn(
        &format!("sp-rule-{idx}-remove"),
        &icons::CLOSE,
        11.0,
        t.text2,
        "Remove rule",
        t,
    )
    .on_press(move |s: &mut Lyra| s.smart_editor_remove_rule(idx));

    let main_line = row()
        .key(format!("sp-rule-{idx}"))
        .w_full()
        .gap(6.0)
        .center_y()
        .child(field_btn)
        .child(op_btn)
        .child_opt(value_el)
        .child_opt((!rule.op.needs_value()).then(|| el().grow(1.0)))
        .child(remove_btn);

    let field_tray = field_open.then(|| {
        let mut tray = row()
            .key(format!("sp-rule-{idx}-field-tray"))
            .w_full()
            .flex_wrap()
            .gap(5.0)
            .px(8.0)
            .py(8.0)
            .radius(8.0)
            .fill(t.surface_alt)
            .border(t.hair, t.sep_subtle);
        for f in RuleField::ALL {
            let active = rule.field == f;
            tray = tray.child(chip_btn(
                &format!("sp-pick-field-{idx}-{}", f.id()),
                f.label(),
                active,
                t,
                move |s: &mut Lyra| s.smart_editor_set_field(idx, f),
            ));
        }
        tray
    });

    let op_tray = op_open.then(|| {
        let mut tray = row()
            .key(format!("sp-rule-{idx}-op-tray"))
            .w_full()
            .flex_wrap()
            .gap(5.0)
            .px(8.0)
            .py(8.0)
            .radius(8.0)
            .fill(t.surface_alt)
            .border(t.hair, t.sep_subtle);
        for &op in rule.field.valid_ops() {
            let active = rule.op == op;
            tray = tray.child(chip_btn(
                &format!("sp-pick-op-{idx}-{}", op.id()),
                op.label(),
                active,
                t,
                move |s: &mut Lyra| s.smart_editor_set_op(idx, op),
            ));
        }
        tray
    });

    col()
        .key(format!("sp-rule-wrap-{idx}"))
        .w_full()
        .gap(6.0)
        .child(main_line)
        .child_opt(field_tray)
        .child_opt(op_tray)
}

fn limit_section(ed: &SmartPlaylistEditor, field_fill: Color, t: Theme) -> El {
    let sort_open = ed.open_picker == Some(RulePicker::Sort);
    let toggle = row()
        .key("sp-limit-toggle")
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(7.0)
        .fill(if ed.limit_enabled {
            t.accent.alpha(if t.dark { 0.24 } else { 0.14 })
        } else {
            t.control
        })
        .border(
            t.hair,
            if ed.limit_enabled {
                t.accent.alpha(0.6)
            } else {
                t.sep
            },
        )
        .hover(t.hover)
        .press(t.press)
        .role("checkbox")
        .label("Limit songs")
        .checked(ed.limit_enabled)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut Lyra| s.smart_editor_toggle_limit())
        .child_opt(
            ed.limit_enabled
                .then(|| ic(&icons::CHECK, 11.5, t.accent_text)),
        )
        .child(kit::label(
            "Limit to",
            theme::SMALL_STRONG,
            if ed.limit_enabled {
                t.accent_text
            } else {
                t.text2
            },
        ));

    let mut top = row()
        .key("sp-limit-row")
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .child(toggle);

    if ed.limit_enabled {
        let max_input = row()
            .key("sp-limit-max-box")
            .w(68.0)
            .h(28.0)
            .px(8.0)
            .center_y()
            .radius(7.0)
            .fill(field_fill)
            .border(t.hair, t.sep_subtle)
            .child(
                text_input(&ed.limit_max, theme::NUM)
                    .key("sp-limit-max")
                    .label("Maximum songs")
                    .grow(1.0)
                    .shrink()
                    .single_line()
                    .placeholder("100", t.text3)
                    .color(t.text)
                    .on_edit(|s: &mut Lyra| {
                        &mut s
                            .smart_playlist_editor
                            .as_mut()
                            .expect("smart playlist editor")
                            .limit_max
                    }),
            );
        let sort_btn = picker_pill(
            "sp-limit-sort",
            ed.limit_sort.label(),
            sort_open,
            t,
            |s: &mut Lyra| s.smart_editor_toggle_picker(RulePicker::Sort),
        );
        let sort_now = ed.limit_sort;
        let desc_now = ed.limit_desc;
        let dir_label = if desc_now { "Desc ↓" } else { "Asc ↑" };
        let dir_btn = chip_btn("sp-limit-dir", dir_label, false, t, move |s: &mut Lyra| {
            s.smart_editor_set_sort(sort_now, !desc_now);
        });

        top = top
            .child(max_input)
            .child(kit::label("songs sorted by", theme::SMALL, t.text2))
            .child(sort_btn)
            .child(dir_btn);
    }

    let sort_tray = (ed.limit_enabled && sort_open).then(|| {
        let mut tray = row()
            .key("sp-limit-sort-tray")
            .w_full()
            .flex_wrap()
            .gap(5.0)
            .px(8.0)
            .py(8.0)
            .radius(8.0)
            .fill(t.surface_alt)
            .border(t.hair, t.sep_subtle);
        let desc_now = ed.limit_desc;
        for sort in SmartSort::ALL {
            let active = ed.limit_sort == sort;
            tray = tray.child(chip_btn(
                &format!("sp-pick-sort-{}", sort.id()),
                sort.label(),
                active,
                t,
                move |s: &mut Lyra| s.smart_editor_set_sort(sort, desc_now),
            ));
        }
        tray
    });

    col()
        .key("sp-limit-section")
        .w_full()
        .gap(6.0)
        .child(top)
        .child_opt(sort_tray)
}

fn segmented_choice(
    key: &str,
    label: &str,
    active: bool,
    t: Theme,
    on_press: impl Fn(&mut Lyra) + 'static,
) -> El {
    row()
        .key(key)
        .h(28.0)
        .px(10.0)
        .center_y()
        .radius(7.0)
        .fill(if active { t.accent } else { t.control })
        .border(t.hair, if active { t.accent } else { t.sep })
        .hover(if active { t.accent } else { t.hover })
        .press(t.press)
        .role("radio")
        .label(label)
        .checked(active)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(kit::label(
            label,
            theme::SMALL_STRONG,
            if active { Color::WHITE } else { t.text },
        ))
}

fn picker_pill(
    key: &str,
    label: &str,
    open: bool,
    t: Theme,
    on_press: impl Fn(&mut Lyra) + 'static,
) -> El {
    row()
        .key(key)
        .h(30.0)
        .px(10.0)
        .gap(5.0)
        .center_y()
        .radius(7.0)
        .fill(if open { t.glass.sel } else { t.control })
        .border(t.hair, if open { t.accent.alpha(0.65) } else { t.sep })
        .hover(t.hover)
        .press(t.press)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(kit::label(label, theme::SMALL, t.text))
        .child(ic(&icons::CHEVRON_DOWN, 10.5, t.text3))
}

fn chip_btn(
    key: &str,
    label: &str,
    active: bool,
    t: Theme,
    on_press: impl Fn(&mut Lyra) + 'static,
) -> El {
    row()
        .key(key)
        .h(26.0)
        .px(9.0)
        .center_y()
        .radius(6.0)
        .fill(if active { t.accent } else { t.control })
        .border(t.hair, if active { t.accent } else { t.sep })
        .hover(if active { t.accent } else { t.hover })
        .press(t.press)
        .role("button")
        .label(label)
        .checked(active)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(kit::label(
            label,
            theme::SMALL,
            if active { Color::WHITE } else { t.text },
        ))
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime, TextEdit};

    use crate::app::{Page, Saved};
    use crate::backend::Backend;
    use crate::ui::view;

    fn mock_runtime() -> Runtime<crate::app::Lyra> {
        let mut app = crate::app::Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        let mut rt = Runtime::new(app, view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.3);
        rt
    }

    #[test]
    fn sidebar_shows_starter_smart_playlists_and_clicking_opens_matching_tracks() {
        let mut rt = mock_runtime();

        // Sidebar lists all four starter presets inside the unified Playlists section.
        assert!(rt.find("sec-pl").is_some());
        assert!(rt.find("sec-smart-pl").is_none());
        assert!(rt.find("new-smart-playlist").is_some());
        assert!(rt.find("smart-pl-smart-recent-30").is_some());
        assert!(rt.find("smart-pl-smart-lossless").is_some());
        assert!(rt.find("smart-pl-smart-atmos").is_some());
        assert!(rt.find("smart-pl-smart-favorites").is_some());

        // Clicking Dolby Atmos navigates to Page::SmartPlaylist("smart-atmos") and loads songs.
        rt.click("smart-pl-smart-atmos");
        rt.frame(0.3);
        assert_eq!(rt.state.page, Page::SmartPlaylist("smart-atmos".into()));
        assert!(rt.state.lib_songs.ready().is_some());
        assert!(rt.find("sp-hero").is_some());
        assert!(rt.find("sp-summary").is_some());
        assert!(rt.find("sp-tracks").is_some());
        assert!(rt.find("sp-play").is_some());
        assert!(rt.find("sp-shuffle").is_some());
        assert!(rt.find("sp-edit").is_some());
        assert!(rt.find("sp-export").is_some());
        assert!(rt.find("sp-delete").is_some());

        // Play starts a matching Dolby Atmos track.
        rt.click("sp-play");
        rt.frame(0.1);
        let now = rt.state.now.as_ref().expect("playback should start");
        assert!(now.traits.atmos);

        // Save as Playlist exports to Apple Music library playlists.
        let before = rt.state.lib_playlists.ready().unwrap().len();
        rt.click("sp-export");
        rt.frame(0.2);
        assert_eq!(rt.state.lib_playlists.ready().unwrap().len(), before + 1);
    }

    #[test]
    fn rule_builder_modal_creates_previews_saves_edits_and_deletes() {
        let mut rt = mock_runtime();

        // Open the Rule Builder modal from the sidebar.
        rt.click("new-smart-playlist");
        rt.frame(0.3);
        assert!(rt.state.smart_playlist_editor.is_some());
        assert!(rt.find("sp-editor-card").is_some());
        assert!(rt.find("sp-name-input").is_some());
        assert!(rt.find("sp-add-rule").is_some());
        assert!(rt.find("sp-preview-count").is_some());
        assert!(rt.find("sp-save").is_some());

        // Type playlist name and configure rule 0 (Genre contains "Electronic").
        rt.update(|s, _| {
            let ed = s.smart_playlist_editor.as_mut().unwrap();
            ed.name = TextEdit::new("Electronic Atmos");
            ed.rules[0].value = TextEdit::new("Electronic");
        });
        rt.frame(0.2);

        // Add a second rule, switch its field to Dolby Atmos via the inline field picker.
        rt.click("sp-add-rule");
        rt.frame(0.2);
        assert_eq!(
            rt.state.smart_playlist_editor.as_ref().unwrap().rules.len(),
            2
        );
        assert!(rt.find("sp-rule-1-value").is_some());

        rt.click("sp-rule-1-field");
        rt.frame(0.2);
        assert!(rt.find("sp-pick-field-1-dolby-atmos").is_some());
        rt.click("sp-pick-field-1-dolby-atmos");
        rt.frame(0.2);
        // Boolean ops hide the value input cleanly.
        assert!(rt.find("sp-rule-1-value").is_none());

        // Live match count updates dynamically for Electronic + Dolby Atmos tracks.
        let expected_matches = {
            let preview = rt
                .state
                .smart_playlist_editor
                .as_ref()
                .unwrap()
                .to_smart_playlist("preview".into());
            rt.state.evaluate_smart_playlist(&preview).len()
        };
        assert!(expected_matches > 0);
        let preview_label = format!("Matches {expected_matches} songs in your library");
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some(preview_label.as_str())),
            "expected live preview text `{preview_label}`"
        );

        // Save the smart playlist and verify sidebar + page navigation.
        rt.click("sp-save");
        rt.frame(0.3);
        assert!(rt.state.smart_playlist_editor.is_none());
        let created_id = match &rt.state.page {
            Page::SmartPlaylist(id) => id.clone(),
            other => panic!("expected SmartPlaylist page, got {other:?}"),
        };
        let sidebar_key = format!("smart-pl-{created_id}");
        assert!(
            rt.find(&sidebar_key).is_some(),
            "created smart playlist must appear in memoized sidebar"
        );
        assert!(rt.find("sp-tracks").is_some());

        // Re-open via Edit Rules, rename, toggle limit, and save.
        rt.click("sp-edit");
        rt.frame(0.3);
        assert_eq!(
            rt.state
                .smart_playlist_editor
                .as_ref()
                .and_then(|e| e.editing_id.as_deref()),
            Some(created_id.as_str())
        );
        rt.update(|s, _| {
            let ed = s.smart_playlist_editor.as_mut().unwrap();
            ed.name = TextEdit::new("Electronic Atmos Top");
        });
        rt.click("sp-limit-toggle");
        rt.frame(0.2);
        rt.click("sp-limit-sort");
        rt.frame(0.2);
        rt.click("sp-pick-sort-title");
        rt.frame(0.2);
        rt.click("sp-save");
        rt.frame(0.3);
        assert_eq!(
            rt.state.smart_playlist(&created_id).unwrap().name,
            "Electronic Atmos Top"
        );
        assert!(
            rt.state
                .smart_playlist(&created_id)
                .unwrap()
                .limit
                .is_some()
        );

        // Delete the smart playlist and verify it disappears from state and sidebar.
        rt.click("sp-delete");
        rt.frame(0.3);
        assert!(rt.state.smart_playlist(&created_id).is_none());
        assert!(rt.find(&sidebar_key).is_none());
    }

    #[test]
    fn smart_playlist_summary_pill_is_content_sized_and_headers_track_queue_drawer() {
        let mut rt = mock_runtime();

        // Open Recently Added (30 Days), which now has recent mock tracks + a limit chip.
        rt.click("smart-pl-smart-recent-30");
        rt.frame(0.3);
        assert_eq!(rt.state.page, Page::SmartPlaylist("smart-recent-30".into()));
        let info_r = rt.presented("sp-hero-info").expect("sp-hero-info").0;
        let summary_r = rt.presented("sp-summary").expect("sp-summary").0;
        assert!(
            summary_r[2] < info_r[2] * 0.65,
            "sp-summary must be content-sized, not stretched across hero width: summary={summary_r:?} info={info_r:?}"
        );
        assert!(rt.find("sp-limit-chip").is_some());

        // Open Queue drawer and verify sp-tl-head stays in lockstep with virtual rows on every frame.
        rt.click("queue-toggle");
        for step in 0..8 {
            rt.frame(0.05);
            let elems = rt.elements();
            let alb_h = elems
                .iter()
                .find(|e| e.key.as_deref() == Some("sp-tl-head-album") && !e.exiting)
                .expect("sp-tl-head-album")
                .rect;
            let alb_r = elems
                .iter()
                .find(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("row-album-"))
                        && !e.exiting
                })
                .expect("row-album")
                .rect;
            assert!(
                (alb_h[0] - alb_r[0]).abs() < 1.0,
                "frame {step}: sp-tl-head-album x ({:.1}) diverged from row album x ({:.1})",
                alb_h[0],
                alb_r[0]
            );
        }

        // Clicking sp-summary opens the Rule Editor directly.
        rt.click("sp-summary");
        rt.frame(0.2);
        assert!(rt.state.smart_playlist_editor.is_some());
    }

    #[test]
    fn smart_playlist_beta_badges_escape_picker_order_validation_export_busy_undo_and_560x520() {
        let mut app = crate::app::Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::SmartPlaylist("smart-atmos".into()));

        let mut rt = Runtime::new(app, view, (560.0, 520.0), Env::default());
        rt.on_key = Some(crate::keys::on_key);
        rt.frame(0.0);
        rt.frame(0.2);

        // Hero Beta badge present; export_busy disables Save as Playlist with "Saving…".
        assert!(rt.find("sp-hero-beta").is_some());
        rt.update(|s, _| s.export_busy = true);
        rt.frame(0.1);
        let exp = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("sp-export"))
            .expect("sp-export");
        assert!(exp.disabled);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("Saving…"))
        );
        rt.update(|s, _| s.export_busy = false);

        // Delete triggers Undo toast that restores the Smart Playlist.
        rt.click("sp-delete");
        rt.frame(0.2);
        assert!(rt.state.smart_playlist("smart-atmos").is_none());
        assert!(rt.find("toast-undo").is_some());
        rt.click("toast-undo");
        rt.frame(0.2);
        assert!(rt.state.smart_playlist("smart-atmos").is_some());
        assert_eq!(rt.state.page, Page::SmartPlaylist("smart-atmos".into()));

        // Open Rule Editor at 560x520: Beta badge renders, footer buttons stay inside viewport.
        rt.click("sp-edit");
        rt.frame(0.2);
        assert!(rt.find("sp-editor-beta").is_some());
        let save_r = rt.presented("sp-save").expect("sp-save").0;
        let cancel_r = rt.presented("sp-cancel").expect("sp-cancel").0;
        assert!(
            save_r[1] + save_r[3] <= 520.0 && cancel_r[1] + cancel_r[3] <= 520.0,
            "editor footer buttons clipped at 560x520: save={save_r:?} cancel={cancel_r:?}"
        );

        // Validation error renders inline when submitting blank rule value.
        rt.click("sp-add-rule");
        rt.frame(0.1);
        rt.click("sp-save");
        rt.frame(0.1);
        assert!(rt.state.smart_playlist_editor.is_some());
        assert!(rt.find("sp-editor-error").is_some());

        // Escape closes open picker BEFORE closing the editor modal.
        rt.click("sp-rule-0-field");
        rt.frame(0.1);
        assert!(
            rt.state
                .smart_playlist_editor
                .as_ref()
                .unwrap()
                .open_picker
                .is_some()
        );
        rt.key(rune::KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        });
        rt.frame(0.1);
        assert!(rt.state.smart_playlist_editor.is_some());
        assert!(
            rt.state
                .smart_playlist_editor
                .as_ref()
                .unwrap()
                .open_picker
                .is_none()
        );

        // Second Escape closes the editor itself.
        rt.key(rune::KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        });
        rt.frame(0.1);
        assert!(rt.state.smart_playlist_editor.is_none());
    }
}
