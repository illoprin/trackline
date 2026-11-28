//! Clip ▸ Remove Silence…: the threshold, padding and Remove Empty Space of a silence removal,
//! with a live preview of the segments Apply will delete (drawn red on the Timeline).
//!
//! Apply runs `clip.removeSilence` (one undo step). The preview comes from `clip.silenceRanges`,
//! recomputed when the parameters, the selection or the project change.
//!
//! Automation ids: `removeSilence.threshold`, `removeSilence.padding`,
//! `removeSilence.removeEmptySpace`, `removeSilence.info`, `removeSilence.ok` (Apply),
//! `removeSilence.cancel`.

use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::RemoveSilenceDraft;

fn cache_id() -> egui::Id {
    egui::Id::unique("remove-silence-preview")
}

/// Recompute the preview from `clip.silenceRanges` unless the parameters, selection and revision
/// are the ones the cached preview was made for (`force` recomputes anyway).
fn recompute(app: &mut FilmcraftApp, ctx: &egui::Context, force: bool) {
    let d = &app.ui.remove_silence;
    let key = (app.session.revision, d.threshold_db.to_bits(), d.padding_frames, app.session.state.selection.iter().map(|c| c.0).collect::<Vec<_>>());
    if !force && ctx.data(|x| x.get_temp::<(u64, u64, i64, Vec<u64>)>(cache_id())) == Some(key.clone()) {
        return;
    }
    let result = app.session.execute("clip.silenceRanges", json!({"thresholdDb": d.threshold_db, "paddingFrames": d.padding_frames}));
    let d = &mut app.ui.remove_silence;
    match result {
        Ok(v) => {
            d.ranges = v["ranges"].as_array().map(|a| a.iter().filter_map(|x| Some((x["start"].as_i64()?, x["end"].as_i64()?))).collect()).unwrap_or_default();
            d.tracks = v["tracks"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
            d.count = v["count"].as_u64().unwrap_or(0) as usize;
            d.seconds = v["seconds"].as_f64().unwrap_or(0.0);
            d.message = if d.count == 0 { tl!("No silence found at this threshold").to_string() } else { String::new() };
        }
        Err(e) => {
            d.ranges.clear();
            d.tracks.clear();
            d.count = 0;
            d.seconds = 0.0;
            d.message = e.to_string();
        }
    }
    ctx.data_mut(|x| x.insert_temp(cache_id(), key));
}

/// Open the dialog for the current selection (the menu entry, the shortcut and the clip context
/// menu, all without parameters).
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    filmcraft_engine::find_command("clip.removeSilence").map_or(Ok(()), |c| (c.enabled)(&app.session))?;
    app.ui.remove_silence = RemoveSilenceDraft { open: true, threshold_db: filmcraft_engine::remove_silence::DEFAULT_THRESHOLD_DB, ..Default::default() };
    recompute(app, ctx, true);
    Ok(json!({"dialog": "removeSilence"}))
}

pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if !app.ui.remove_silence.open {
        return;
    }
    recompute(app, ctx, false);
    let mut d = app.ui.remove_silence.clone();
    let fps = app.session.sequence_rate().as_f64();
    let max_padding = (filmcraft_engine::remove_silence::MAX_PADDING_SECONDS * fps).round() as i64;
    let mut apply = false;
    let mut cancel = false;
    let mut elems: Vec<(String, egui::Rect, String)> = Vec::new();
    egui::Window::new(tl!("Remove Silence"))
        .id(egui::Id::unique("Remove Silence"))
        .collapsible(false)
        .resizable(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(crate::widgets::dialog_center(ctx))
        .show(ctx, |ui| {
            ui.set_min_width(320.0);
            egui::Grid::new("remove-silence").num_columns(2).spacing([12.0, 10.0]).show(ui, |ui| {
                ui.label(tl!("Threshold (dB):"));
                let r = ui.add(crate::widgets::number_drag(&mut d.threshold_db).speed(0.5).range(-96.0..=0.0).suffix(" dB"));
                elems.push(("removeSilence.threshold".into(), r.rect, format!("{:.1} dB", d.threshold_db)));
                ui.end_row();
                ui.label(tl!("Padding (Frames):"));
                let r = ui.add(crate::widgets::number_drag(&mut d.padding_frames).range(0..=max_padding.max(0)).suffix(" fr"));
                elems.push(("removeSilence.padding".into(), r.rect, format!("{} fr", d.padding_frames)));
                ui.end_row();
            });
            let r = ui.checkbox(&mut d.remove_empty_space, tl!("Remove Empty Space"));
            elems.push(("removeSilence.removeEmptySpace".into(), r.rect, "Remove Empty Space".into()));
            ui.add_space(6.0);
            let info = if d.count == 0 { d.message.clone() } else { tlf!("{n} segment(s) · {s} s", n = d.count, s = format!("{:.2}", d.seconds)) };
            let r = ui.weak(&info);
            elems.push(("removeSilence.info".into(), r.rect, info.clone()));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let c = ui.button(tl!("Cancel"));
                elems.push(("removeSilence.cancel".into(), c.rect, "Cancel".into()));
                if c.clicked() {
                    cancel = true;
                }
                let o = ui.add_enabled(d.count > 0, egui::Button::new(egui::RichText::new(tl!("Apply")).color(egui::Color32::WHITE)).fill(app.tokens.accent));
                elems.push(("removeSilence.ok".into(), o.rect, "Apply".into()));
                if o.clicked() {
                    apply = true;
                }
            });
        });
    for (id, r, l) in elems {
        app.auto.add(&id, r, &l);
    }
    if crate::widgets::escape_closes(ctx) {
        cancel = true;
    }
    // the parameters changed this frame: store them and refresh the preview (and the Timeline overlay)
    if (d.threshold_db, d.padding_frames) != (app.ui.remove_silence.threshold_db, app.ui.remove_silence.padding_frames) {
        app.ui.remove_silence = d.clone();
        recompute(app, ctx, true);
        d = app.ui.remove_silence.clone();
    } else {
        app.ui.remove_silence = d.clone();
    }
    if cancel {
        app.ui.remove_silence = RemoveSilenceDraft::default();
        return;
    }
    if apply {
        let p = json!({"thresholdDb": d.threshold_db, "paddingFrames": d.padding_frames, "removeEmptySpace": d.remove_empty_space});
        match app.session.execute("clip.removeSilence", p) {
            Ok(v) => app.ui.status = tlf!("Removed {n} silent segment(s)", n = v["removed"].as_u64().unwrap_or(0)),
            Err(e) => app.ui.status = e.to_string(),
        }
        app.ui.remove_silence = RemoveSilenceDraft::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dialog previews the ranges of the selected audio clip (through `clip.silenceRanges`),
    /// on the audio track and on the linked picture's track.
    #[test]
    fn open_previews_the_silent_ranges_of_the_selection() {
        let mut app = crate::FilmcraftApp::new(filmcraft_engine::Session::default());
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let q = app.session.active_sequence().unwrap();
        let a0 = q.audio_tracks[0].items[0].id;
        let v0_track = q.video_tracks[0].id;
        app.session.execute("timeline.select", json!({"clips": [a0.0]})).unwrap();
        let ctx = egui::Context::default();
        open(&mut app, &ctx).unwrap();
        assert!(app.ui.remove_silence.open);
        // a 0 dB threshold marks the whole clip silent, so there is something to remove
        app.ui.remove_silence.threshold_db = 0.0;
        recompute(&mut app, &ctx, true);
        assert!(app.ui.remove_silence.count > 0, "{}", app.ui.remove_silence.message);
        assert!(!app.ui.remove_silence.ranges.is_empty());
        assert!(app.ui.remove_silence.tracks.contains(&v0_track.0), "the linked picture is shown too");
    }
}
