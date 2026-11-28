//! Clip ▸ Remove Silence…: the threshold, pre-roll / post-roll / hold, Remove Empty Space and
//! Crossfade of a silence removal, with a live preview of the segments Apply will delete (drawn
//! red on the Timeline) and the speech it will keep (drawn green).
//!
//! Apply runs `clip.removeSilence` (one undo step). The preview comes from `clip.silenceRanges`,
//! recomputed when the parameters, the selection or the project change.
//!
//! Automation ids: `removeSilence.threshold`, `removeSilence.preRoll`, `removeSilence.postRoll`,
//! `removeSilence.hold`, `removeSilence.removeEmptySpace`, `removeSilence.crossfade`,
//! `removeSilence.crossfadeMs`, `removeSilence.info`, `removeSilence.ok` (Apply),
//! `removeSilence.cancel`.

use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::RemoveSilenceDraft;

fn cache_id() -> egui::Id {
    egui::Id::unique("remove-silence-preview")
}

/// The preview key: the parameters, selection and revision the cached preview was made for.
fn preview_key(app: &FilmcraftApp) -> (u64, u64, u64, u64, u64, Vec<u64>) {
    let d = &app.ui.remove_silence;
    (
        app.session.revision,
        d.threshold_db.to_bits(),
        d.pre_roll_ms.to_bits(),
        d.post_roll_ms.to_bits(),
        d.hold_ms.to_bits(),
        app.session.state.selection.iter().map(|c| c.0).collect::<Vec<_>>(),
    )
}

/// Recompute the preview from `clip.silenceRanges` unless the parameters, selection and revision
/// are the ones the cached preview was made for (`force` recomputes anyway).
fn recompute(app: &mut FilmcraftApp, ctx: &egui::Context, force: bool) {
    let key = preview_key(app);
    if !force && ctx.data(|x| x.get_temp::<(u64, u64, u64, u64, u64, Vec<u64>)>(cache_id())) == Some(key.clone()) {
        return;
    }
    let d = &app.ui.remove_silence;
    let params = json!({
        "thresholdDb": d.threshold_db,
        "preRollMs": d.pre_roll_ms,
        "postRollMs": d.post_roll_ms,
        "holdMs": d.hold_ms,
    });
    let result = app.session.execute("clip.silenceRanges", params);
    let d = &mut app.ui.remove_silence;
    match result {
        Ok(v) => {
            let pairs =
                |a: Option<&Vec<Value>>| a.map(|a| a.iter().filter_map(|x| Some((x["start"].as_i64()?, x["end"].as_i64()?))).collect()).unwrap_or_default();
            d.ranges = pairs(v["ranges"].as_array());
            d.kept = pairs(v["kept"].as_array());
            d.tracks = v["tracks"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
            d.count = v["count"].as_u64().unwrap_or(0) as usize;
            d.seconds = v["seconds"].as_f64().unwrap_or(0.0);
            d.kept_count = v["keptCount"].as_u64().unwrap_or(0) as usize;
            d.kept_seconds = v["keptSeconds"].as_f64().unwrap_or(0.0);
            d.message = if d.count == 0 { tl!("No silence found at this threshold").to_string() } else { String::new() };
        }
        Err(e) => {
            d.ranges.clear();
            d.kept.clear();
            d.tracks.clear();
            d.count = 0;
            d.seconds = 0.0;
            d.kept_count = 0;
            d.kept_seconds = 0.0;
            d.message = e.to_string();
        }
    }
    ctx.data_mut(|x| x.insert_temp(cache_id(), key));
}

/// Open the dialog for the current selection (the menu entry, the shortcut and the clip context
/// menu, all without parameters).
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    filmcraft_engine::find_command("clip.removeSilence").map_or(Ok(()), |c| (c.enabled)(&app.session))?;
    app.ui.remove_silence = RemoveSilenceDraft {
        open: true,
        threshold_db: filmcraft_engine::remove_silence::DEFAULT_THRESHOLD_DB,
        pre_roll_ms: filmcraft_engine::remove_silence::DEFAULT_PRE_ROLL_MS,
        post_roll_ms: filmcraft_engine::remove_silence::DEFAULT_POST_ROLL_MS,
        hold_ms: filmcraft_engine::remove_silence::DEFAULT_HOLD_MS,
        ..Default::default()
    };
    recompute(app, ctx, true);
    Ok(json!({"dialog": "removeSilence"}))
}

pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if !app.ui.remove_silence.open {
        return;
    }
    recompute(app, ctx, false);
    let mut d = app.ui.remove_silence.clone();
    let max_roll = (filmcraft_engine::remove_silence::MAX_ROLL_SECONDS * 1000.0).round();
    let max_hold = (filmcraft_engine::remove_silence::MAX_HOLD_SECONDS * 1000.0).round();
    let min_fade = filmcraft_engine::remove_silence::MIN_CROSSFADE_MS;
    let max_fade = filmcraft_engine::remove_silence::MAX_CROSSFADE_MS;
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
            ui.set_min_width(360.0);
            egui::Grid::new("remove-silence").num_columns(2).spacing([12.0, 10.0]).show(ui, |ui| {
                ui.label(tl!("Threshold (dB):"));
                let r = ui.add(crate::widgets::number_drag(&mut d.threshold_db).speed(0.5).range(-96.0..=0.0).suffix(" dB"));
                elems.push(("removeSilence.threshold".into(), r.rect, format!("{:.1} dB", d.threshold_db)));
                ui.end_row();
                ui.label(tl!("Pre-roll (ms):"));
                let r = ui.add(crate::widgets::number_drag(&mut d.pre_roll_ms).speed(5.0).range(0.0..=max_roll).suffix(" ms"));
                elems.push(("removeSilence.preRoll".into(), r.rect, format!("{:.0} ms", d.pre_roll_ms)));
                ui.end_row();
                ui.label(tl!("Post-roll (ms):"));
                let r = ui.add(crate::widgets::number_drag(&mut d.post_roll_ms).speed(5.0).range(0.0..=max_roll).suffix(" ms"));
                elems.push(("removeSilence.postRoll".into(), r.rect, format!("{:.0} ms", d.post_roll_ms)));
                ui.end_row();
                ui.label(tl!("Hold Pauses (ms):"));
                let r = ui.add(crate::widgets::number_drag(&mut d.hold_ms).speed(5.0).range(0.0..=max_hold).suffix(" ms"));
                elems.push(("removeSilence.hold".into(), r.rect, format!("{:.0} ms", d.hold_ms)));
                ui.end_row();
                ui.label(tl!("Crossfade (ms):"));
                let r = ui.add_enabled(d.crossfade, crate::widgets::number_drag(&mut d.crossfade_ms).speed(5.0).range(min_fade..=max_fade).suffix(" ms"));
                elems.push(("removeSilence.crossfadeMs".into(), r.rect, format!("{:.0} ms", d.crossfade_ms)));
                ui.end_row();
            });
            let r = ui.checkbox(&mut d.remove_empty_space, tl!("Remove Empty Space"));
            elems.push(("removeSilence.removeEmptySpace".into(), r.rect, "Remove Empty Space".into()));
            let r = ui.checkbox(&mut d.crossfade, tl!("Linear Crossfade"));
            elems.push(("removeSilence.crossfade".into(), r.rect, "Linear Crossfade".into()));
            ui.add_space(6.0);
            let info = if d.count == 0 {
                d.message.clone()
            } else {
                tlf!(
                    "Remove {n} segment(s) · {s} s, keep {k} · {ks} s",
                    n = d.count,
                    s = format!("{:.2}", d.seconds),
                    k = d.kept_count,
                    ks = format!("{:.2}", d.kept_seconds)
                )
            };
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
    let changed = (d.threshold_db, d.pre_roll_ms, d.post_roll_ms, d.hold_ms)
        != (app.ui.remove_silence.threshold_db, app.ui.remove_silence.pre_roll_ms, app.ui.remove_silence.post_roll_ms, app.ui.remove_silence.hold_ms);
    if changed {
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
        let p = json!({
            "thresholdDb": d.threshold_db,
            "preRollMs": d.pre_roll_ms,
            "postRollMs": d.post_roll_ms,
            "holdMs": d.hold_ms,
            "removeEmptySpace": d.remove_empty_space,
            "crossfade": d.crossfade,
            "crossfadeMs": d.crossfade_ms,
        });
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
    /// on the audio track and on the linked picture's track, and the speech it keeps.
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
        app.ui.remove_silence.hold_ms = 0.0;
        recompute(&mut app, &ctx, true);
        assert!(app.ui.remove_silence.count > 0, "{}", app.ui.remove_silence.message);
        assert!(!app.ui.remove_silence.ranges.is_empty());
        assert!(app.ui.remove_silence.tracks.contains(&v0_track.0), "the linked picture is shown too");
    }
}
