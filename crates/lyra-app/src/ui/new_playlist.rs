//! The new-playlist sheet: a name, an optional description, and Create.
//! Description is sent only with the create call. Apple documents no later edit.

use lyra_core::Track;
use rune::{Color, El, Tx, col, el, row, text, text_input};

use crate::app::Lyra;
use crate::theme::{self, Theme};

use super::kit::{self, ChildOpt};

/// Fields for a playlist that does not exist yet. `tracks` are optional songs
/// to put on it (Add to New Playlist…).
#[derive(Clone, Debug)]
pub struct NewPlaylistEditor {
    pub name: rune::TextEdit,
    pub description: rune::TextEdit,
    pub tracks: Vec<Track>,
}

pub fn sheet(_s: &Lyra, editor: &NewPlaylistEditor, t: Theme) -> El {
    let blank = editor.name.text.trim().is_empty();
    let count = editor.tracks.len();
    let field = |key: &str,
                 label: &str,
                 edit: &rune::TextEdit,
                 single: bool,
                 h: f32,
                 f: fn(&mut Lyra) -> &mut rune::TextEdit| {
        let mut input = text_input(edit, theme::BODY)
            .key(key)
            .label(label)
            .w_full()
            .h(h)
            .placeholder(label, t.text3)
            .color(t.text)
            .on_edit(f)
            .on_submit(|s: &mut Lyra, _: &mut Tx| s.submit_new_playlist());
        if single {
            input = input.single_line();
        }
        el().key(format!("{key}-box"))
            .w_full()
            .px(12.0)
            .py(if single { 0.0 } else { 8.0 })
            .radius(10.0)
            .fill(if t.dark {
                Color::WHITE.alpha(0.06)
            } else {
                Color::BLACK.alpha(0.04)
            })
            .child(input)
    };
    let create = if blank {
        kit::secondary_btn("new-playlist-create", None, "Create", t)
            .h(32.0)
            .focusable(false)
            .disabled(true)
            .opacity(0.55)
    } else {
        kit::accent_btn("new-playlist-create", None, "Create", t)
            .h(32.0)
            .on_press(|s: &mut Lyra| s.submit_new_playlist())
    };
    let body = col()
        .w(400.0)
        .px(22.0)
        .py(20.0)
        .gap(14.0)
        .child(text("New Playlist").font(theme::H3).color(t.text))
        .child_opt((count > 0).then(|| {
            let songs = if count == 1 { "song" } else { "songs" };
            text(format!("{count} {songs}"))
                .font(theme::SMALL)
                .color(t.text2)
        }))
        .child(field(
            "new-playlist-name",
            "Playlist Name",
            &editor.name,
            true,
            36.0,
            |s| &mut s.new_playlist.as_mut().expect("new playlist").name,
        ))
        .child(field(
            "new-playlist-description",
            "Description",
            &editor.description,
            false,
            72.0,
            |s| &mut s.new_playlist.as_mut().expect("new playlist").description,
        ))
        .child(
            row()
                .key("new-playlist-actions")
                .w_full()
                .gap(8.0)
                .justify_end()
                .child(
                    kit::secondary_btn("new-playlist-cancel", None, "Cancel", t)
                        .h(32.0)
                        .on_press(|s: &mut Lyra| s.cancel_new_playlist()),
                )
                .child(create),
        );
    kit::modal_sheet(
        body,
        "new-playlist-layer",
        "new-playlist-dim",
        "new-playlist-card",
        "New Playlist",
        t,
        Lyra::cancel_new_playlist,
    )
}
