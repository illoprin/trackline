//! Clip ▸ Remove Silence: cut the stretches of a clip's audio that fall below a threshold and,
//! where a picture is selected with the sound, the matching picture.
//!
//! `clip.removeSilence {clips?, thresholdDb=-40, preRollMs=150, postRollMs=250, holdMs=400,
//! removeEmptySpace=true, crossfade=false, crossfadeMs=50}` analyses the one selected audio clip.
//! Each sequence frame's peak level (clip gain and clip effects included, through
//! [`filmcraft_render::audio::clip_signal`]) is compared with `thresholdDb` (dBFS). Runs of frames
//! below the threshold are the silence, shaped by three margins so speech keeps its edges:
//!
//! - **Pre-roll** (`preRollMs`): silence kept before the speech that follows a gap, so the quiet
//!   plosives and the breath that open a phrase are not clipped;
//! - **Post-roll** (`postRollMs`): silence kept after the speech before a gap, so the room's decay
//!   is not cut short;
//! - **Hold** (`holdMs`): a gap shorter than this is a micro-pause inside one thought and is left
//!   alone entirely.
//!
//! A gap at the clip's very start or end has no speech on one side, so that side's margin does not
//! apply. The resulting ranges are removed in one undo step:
//!
//! - `removeEmptySpace` on: the ranges are **extracted** — removed and the gap closed (ripple);
//! - `removeEmptySpace` off: the ranges are **lifted** — removed leaving the gap.
//!
//! With `crossfade` on, every piece the removal leaves gets a short **linear** (Constant Gain)
//! fade-in at its start, so it opens from silence instead of clicking. `crossfadeMs` (20–300 ms)
//! sets the fade length.
//!
//! Only the **selected** clips are touched: the audio clip that drives the detection and every
//! picture the editor selected with it (selecting through the Timeline brings a link group along).
//! The ripple stays inside each processed clip: its own pieces slide left to close the gaps, while a
//! clip that merely follows it on the track keeps its place, so a later linked picture never loses
//! sync. No other track moves, not even a sync-locked one. The run needs exactly one audio clip in
//! the selection.
//!
//! `clip.silenceRanges` is the read-only twin the dialog draws its overlay from: the same detection
//! without changing anything, reporting both the ranges that would be **removed** and the speech
//! that would be **kept**, so the dialog can show the editor what it is about to cut.

use filmcraft_edit as edit;
use filmcraft_project::{ClipId, EffectKind, Sequence, Track, TrackId, TrackItem, TrackKind, Transition, TransitionAlign, TransitionId};
use filmcraft_render::SourceProvider;
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad, bool_p, clips_p, f64_p, has_seq};
use crate::{Result, Session};

/// Threshold the dialog starts at: −40 dBFS.
pub const DEFAULT_THRESHOLD_DB: f64 = -40.0;

/// Pre-roll the dialog starts at: 150 ms of silence kept before speech.
pub const DEFAULT_PRE_ROLL_MS: f64 = 150.0;

/// Post-roll the dialog starts at: 250 ms of silence kept after speech.
pub const DEFAULT_POST_ROLL_MS: f64 = 250.0;

/// Hold the dialog starts at: pauses under 400 ms are kept.
pub const DEFAULT_HOLD_MS: f64 = 400.0;

/// Pre-roll and post-roll may reach two seconds, as the dialog promises.
pub const MAX_ROLL_SECONDS: f64 = 2.0;

/// Hold may reach five seconds.
pub const MAX_HOLD_SECONDS: f64 = 5.0;

/// Crossfade length the dialog starts at, in milliseconds.
pub const DEFAULT_CROSSFADE_MS: f64 = 50.0;

/// Shortest and longest linear fade the dialog offers, in milliseconds.
pub const MIN_CROSSFADE_MS: f64 = 20.0;
pub const MAX_CROSSFADE_MS: f64 = 300.0;

/// A `clip.silenceRanges` / `clip.removeSilence` plan: the timeline ranges to remove, the speech
/// that stays, and the tracks they are removed from.
pub struct Plan {
    /// The silent ranges to remove, merged and in time order.
    pub ranges: Vec<TimeRange>,
    /// The speech that stays, merged and in time order.
    pub kept: Vec<TimeRange>,
    pub tracks: Vec<TrackId>,
    /// How many selected audio clips were analysed: 0 or 1 when the selection can drive a run.
    pub audio: usize,
}

/// The clips a run touches: exactly the selected clips, never the tracks above or below them. The
/// audio clips among them are the ones analysed; every selected clip's track is returned too, so
/// the picture the editor selected over a silent stretch goes with the sound. A linked partner is
/// cut only when the selection already holds it (selecting through the Timeline brings a link group
/// along), so a picture left out of the selection stays put.
fn targets(s: &Session, p: &Value) -> (Vec<ClipId>, Vec<TrackId>) {
    let Some(q) = s.active_sequence() else { return (Vec::new(), Vec::new()) };
    let mut audio = Vec::new();
    let mut tracks = Vec::new();
    for c in clips_p(s, p) {
        let Some((tid, _)) = q.find_item(c) else { continue };
        let Some(tr) = q.track(tid) else { continue };
        if !tracks.contains(&tid) {
            tracks.push(tid);
        }
        if tr.kind == TrackKind::Audio {
            audio.push(c);
        }
    }
    (audio, tracks)
}

/// What a run needs to start: exactly one audio clip to analyse, plus any picture to cut with it.
/// `None` when the selection is right, otherwise the message the dialog and the command show.
fn selection_error(audio: usize) -> Option<&'static str> {
    match audio {
        0 => Some("select an audio clip to analyse, plus any picture to cut with it"),
        1 => None,
        _ => Some("select a single audio clip, plus any picture to cut with it"),
    }
}

/// Frames one block of audio is read in: bounds the memory a long clip's analysis allocates.
const READ_BLOCK_FRAMES: usize = 256;

/// The peak level (dBFS) of each sequence frame of a clip, from its own signal (clip gain and clip
/// effects included, Volume / Panner excluded). `None` when the clip has no audio source.
fn frame_levels_db(item: &TrackItem, sr: u32, rate: FrameRate, sources: &dyn SourceProvider) -> Option<Vec<f64>> {
    if sources.source(item.item).is_none_or(|src| !src.info().has_audio()) {
        return None;
    }
    let fd = rate.frame_duration();
    let n = (item.duration.0 / fd.0.max(1)).max(0) as usize;
    let mut out = Vec::with_capacity(n);
    let mut k = 0;
    while k < n {
        let k1 = (k + READ_BLOCK_FRAMES).min(n);
        let t0 = item.start + Tick(fd.0 * k as i64);
        let t1 = item.start + Tick(fd.0 * k1 as i64);
        let a0 = t0.to_units_floor(sr as i64);
        let a1 = t1.to_units_floor(sr as i64);
        let len = (a1 - a0).max(0) as usize;
        let buf = filmcraft_render::audio::clip_signal(item, a0, len, sr, sources)?;
        for j in k..k1 {
            let fs = (item.start + Tick(fd.0 * j as i64)).to_units_floor(sr as i64) - a0;
            let fe = (item.start + Tick(fd.0 * (j + 1) as i64)).to_units_floor(sr as i64) - a0;
            let (s, e) = (fs.max(0) as usize, fe.max(0) as usize);
            let mut peak = 0.0f32;
            for ch in &buf {
                for &v in ch.get(s..e).unwrap_or(&[]) {
                    peak = peak.max(v.abs());
                }
            }
            out.push(if peak > 0.0 { 20.0 * (peak as f64).log10() } else { f64::NEG_INFINITY });
        }
        k = k1;
    }
    Some(out)
}

/// Silent frame spans from per-frame levels: runs below `threshold_db` longer than `hold` frames,
/// each keeping `post_roll` frames after the speech before it and `pre_roll` frames before the
/// speech after it. A run at the clip's first or last frame has no speech on that side, so that
/// side's margin does not apply. The tuple is a half-open `[start, end)` in frames.
fn silent_frame_spans(levels: &[f64], threshold_db: f64, pre_roll: usize, post_roll: usize, hold: usize) -> Vec<(usize, usize)> {
    let n = levels.len();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < n {
        if levels[i] < threshold_db {
            let a = i;
            while i < n && levels[i] < threshold_db {
                i += 1;
            }
            let b = i;
            if b - a < hold {
                continue;
            }
            let s = if a == 0 { a } else { (a + post_roll).min(b) };
            let e = if b == n { b } else { b.saturating_sub(pre_roll).max(a) };
            if e > s {
                spans.push((s, e));
            }
        } else {
            i += 1;
        }
    }
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (s, e) in spans {
        match out.last_mut() {
            Some(l) if s <= l.1 => l.1 = l.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// A millisecond parameter as whole sequence frames, clamped to `[0, max_seconds]`.
fn ms_frames(s: &Session, p: &Value, key: &str, default_ms: f64, max_seconds: f64) -> usize {
    let fps = s.sequence_rate().as_f64();
    let max = (max_seconds * fps).round();
    let ms = f64_p(p, key).unwrap_or(default_ms).max(0.0);
    (ms / 1000.0 * fps).round().clamp(0.0, max.max(0.0)) as usize
}

/// The ranges and tracks a run would affect, without changing anything.
pub fn plan(s: &Session, p: &Value) -> Plan {
    let (audio, tracks) = targets(s, p);
    let mut ranges = Vec::new();
    let mut kept = Vec::new();
    if let Some(q) = s.active_sequence() {
        let rate = q.settings.frame_rate;
        let sr = q.settings.sample_rate;
        let threshold = f64_p(p, "thresholdDb").unwrap_or(DEFAULT_THRESHOLD_DB).clamp(-120.0, 0.0);
        let pre_roll = ms_frames(s, p, "preRollMs", DEFAULT_PRE_ROLL_MS, MAX_ROLL_SECONDS);
        let post_roll = ms_frames(s, p, "postRollMs", DEFAULT_POST_ROLL_MS, MAX_ROLL_SECONDS);
        let hold = ms_frames(s, p, "holdMs", DEFAULT_HOLD_MS, MAX_HOLD_SECONDS);
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        let fd = rate.frame_duration();
        for c in &audio {
            let Some((_, it)) = q.find_item(*c) else { continue };
            let Some(levels) = frame_levels_db(it, sr, rate, &provider) else { continue };
            let spans = silent_frame_spans(&levels, threshold, pre_roll, post_roll, hold);
            let n = levels.len();
            let mut cur = 0usize;
            for &(a, b) in &spans {
                let start = it.start + Tick(fd.0 * a as i64);
                let end = (it.start + Tick(fd.0 * b as i64)).min(it.end());
                if end > start {
                    ranges.push(TimeRange::from_bounds(start, end));
                }
                if a > cur {
                    kept.push(TimeRange::from_bounds(it.start + Tick(fd.0 * cur as i64), it.start + Tick(fd.0 * a as i64)));
                }
                cur = b;
            }
            if cur < n {
                kept.push(TimeRange::from_bounds(it.start + Tick(fd.0 * cur as i64), it.end()));
            }
        }
    }
    Plan { ranges: filmcraft_edit::transcript::merge_ranges(ranges), kept: filmcraft_edit::transcript::merge_ranges(kept), tracks, audio: audio.len() }
}

fn has_audio_selection(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    let (audio, _) = targets(s, &json!({}));
    if audio.is_empty() { Err(selection_error(0).unwrap_or("select an audio clip").into()) } else { Ok(()) }
}

fn range_json(r: TimeRange) -> Value {
    json!({"start": r.start.0, "end": r.end().0})
}

/// `clip.silenceRanges`: what [`remove`] would remove and keep, for the dialog's overlay.
fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan(s, p);
    if let Some(e) = selection_error(plan.audio) {
        return Err(bad("clip.silenceRanges", e));
    }
    let total = plan.ranges.iter().fold(Tick::ZERO, |sum, r| sum + r.duration);
    let kept_total = plan.kept.iter().fold(Tick::ZERO, |sum, r| sum + r.duration);
    Ok(json!({
        "ranges": plan.ranges.iter().map(|r| range_json(*r)).collect::<Vec<_>>(),
        "kept": plan.kept.iter().map(|r| range_json(*r)).collect::<Vec<_>>(),
        "tracks": plan.tracks.iter().map(|t| t.0).collect::<Vec<_>>(),
        "count": plan.ranges.len(),
        "ticks": total.0,
        "seconds": total.0 as f64 / TICKS_PER_SECOND as f64,
        "keptCount": plan.kept.len(),
        "keptSeconds": kept_total.0 as f64 / TICKS_PER_SECOND as f64,
    }))
}

/// Add (or replace) a one-sided Constant Gain fade-in at the start of `clip` on `track`, over at
/// most `duration` (and at most the clip). The linear ramp a crossfaded opening wants.
fn set_fade_in(q: &mut Sequence, track: TrackId, clip: ClipId, duration: Tick, ctx: &mut edit::EditCtx) {
    let Some(def) = filmcraft_project::vtransition::find_transition("constant_gain", EffectKind::AudioTransition) else { return };
    let Some(tr) = q.track_mut(track) else { return };
    let Some((start, idur)) = tr.item(clip).map(|it| (it.start, it.duration)) else { return };
    let dur = duration.min(idur);
    if dur <= Tick::ZERO {
        return;
    }
    let is_fade_in = |x: &Transition| x.effect.def().is_some_and(|d| d.kind == EffectKind::AudioTransition) && x.to == Some(clip) && x.from.is_none();
    if let Some(i) = tr.transitions.iter().position(is_fade_in) {
        let x = &mut tr.transitions[i];
        x.start = start;
        x.duration = dur;
        x.from = None;
        x.to = Some(clip);
        x.align = TransitionAlign::StartAtCut;
        x.reverse = false;
        x.effect = def.instance();
    } else {
        let id = TransitionId(ctx.alloc());
        tr.transitions.push(Transition {
            id,
            effect: def.instance(),
            start,
            duration: dur,
            from: None,
            to: Some(clip),
            align: TransitionAlign::StartAtCut,
            reverse: false,
        });
        tr.sort();
    }
}

/// The span each selected clip covered, with its track, when the run began. The ripple is bounded
/// by these spans (see [`shift_clip_fragments`]), so only pieces of the clips the editor selected
/// move and a clip that merely follows them keeps its place.
fn clip_spans(s: &Session, p: &Value) -> Vec<(TrackId, Tick, Tick)> {
    let Some(q) = s.active_sequence() else { return Vec::new() };
    let mut out = Vec::new();
    for c in clips_p(s, p) {
        if let Some((tid, it)) = q.find_item(c) {
            out.push((tid, it.start, it.end()));
        }
    }
    out
}

/// Slide the pieces of the processed clips that begin at or after `range`'s end left by the range's
/// length, leaving every other clip on the track where it is. A piece belongs to the processed clips
/// when it lies inside one of their spans ([`clip_spans`]) and that span overlaps the range, so a
/// clip that only follows the range keeps its place and a later linked picture keeps its sync.
fn shift_clip_fragments(tr: &mut Track, range: TimeRange, spans: &[(Tick, Tick)]) {
    let delta = -range.duration;
    if delta == Tick::ZERO {
        return;
    }
    let owns = |i: &TrackItem| spans.iter().any(|&(s, e)| TimeRange::from_bounds(s, e).overlaps(&range) && i.start >= range.end() && i.end() <= e);
    let mut moved: Vec<ClipId> = Vec::new();
    for i in &mut tr.items {
        if owns(i) {
            moved.push(i.id);
            i.start += delta;
        }
    }
    for x in &mut tr.transitions {
        let on_moved = x.from.is_some_and(|c| moved.contains(&c)) || x.to.is_some_and(|c| moved.contains(&c));
        if x.start >= range.end() && on_moved {
            x.start += delta;
        }
    }
    tr.sort();
}

/// Remove `range` on the tracks the selected clips sit on and close the gaps inside each processed
/// clip only. Unlike [`edit::extract`], no sync-locked track is rippled and no clip the editor did
/// not select moves: only the pieces of the processed clips that follow the range slide left.
fn extract_targeted(q: &mut Sequence, tracks: &[TrackId], spans: &[(TrackId, Tick, Tick)], range: TimeRange, ctx: &mut edit::EditCtx) {
    let mut links = std::collections::HashMap::new();
    for tr in q.all_tracks_mut() {
        if tr.locked || !tracks.contains(&tr.id) {
            continue;
        }
        edit::clear_track_range(tr, range, ctx, &mut links);
        let bounds: Vec<(Tick, Tick)> = spans.iter().filter(|(t, _, _)| *t == tr.id).map(|(_, s, e)| (*s, *e)).collect();
        shift_clip_fragments(tr, range, &bounds);
    }
}

/// `clip.removeSilence`: remove the silent ranges in one undo step.
fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan(s, p);
    if let Some(e) = selection_error(plan.audio) {
        return Err(bad("clip.removeSilence", e));
    }
    if plan.ranges.is_empty() {
        return Ok(json!({"removed": 0, "ticks": 0, "seconds": 0.0}));
    }
    let remove_empty_space = bool_p(p, "removeEmptySpace").unwrap_or(true);
    let crossfade = bool_p(p, "crossfade").unwrap_or(false);
    let crossfade_ms = f64_p(p, "crossfadeMs").unwrap_or(DEFAULT_CROSSFADE_MS).clamp(MIN_CROSSFADE_MS, MAX_CROSSFADE_MS);
    // the fade is a length of time, not a whole number of frames
    let fade = Tick((crossfade_ms / 1000.0 * TICKS_PER_SECOND as f64).round() as i64);
    let tracks = plan.tracks.clone();
    let spans = clip_spans(s, p);
    let audio_tracks: Vec<TrackId> =
        plan.tracks.iter().copied().filter(|t| s.active_sequence().and_then(|q| q.track(*t)).is_some_and(|tr| tr.kind == TrackKind::Audio)).collect();
    let ranges = plan.ranges.clone();
    let total = s.edit_sequence("Remove Silence", |q, ctx, _| {
        let mut total = Tick::ZERO;
        for r in ranges.iter().rev() {
            if r.duration <= Tick::ZERO {
                continue;
            }
            if remove_empty_space {
                extract_targeted(q, &tracks, &spans, *r, ctx);
            } else {
                edit::lift(q, &tracks, *r, ctx);
            }
            // The piece that opens the gap's far side gets a linear fade-in: it starts at the cut
            // once rippled, or at the range's end when the gap is left.
            if crossfade && fade > Tick::ZERO {
                let at = if remove_empty_space { r.start } else { r.end() };
                for &t in &audio_tracks {
                    let right = q.track(t).and_then(|tr| tr.items.iter().find(|i| i.start == at).map(|i| i.id));
                    if let Some(id) = right {
                        set_fade_in(q, t, id, fade, ctx);
                    }
                }
            }
            total += r.duration;
        }
        Ok(total)
    })?;
    Ok(json!({
        "removed": plan.ranges.len(),
        "ticks": total.0,
        "seconds": total.0 as f64 / TICKS_PER_SECOND as f64,
        "emptySpace": remove_empty_space,
        "crossfade": crossfade,
    }))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "clip.removeSilence",
            label: "Remove Silence…",
            menu: &["Clip"],
            shortcut: Some("Cmd+Alt+S"),
            params: r#"{"clips":[id]?,"thresholdDb":f=-40,"preRollMs":f=150,"postRollMs":f=250,"holdMs":f=400,"removeEmptySpace":bool=true,"crossfade":bool=false,"crossfadeMs":f=50}"#,
            enabled: has_audio_selection,
            run: remove,
            journal: true,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: "clip.silenceRanges",
            label: "Inspect Silence Ranges",
            menu: &[],
            shortcut: None,
            params: r#"{"clips":[id]?,"thresholdDb":f=-40,"preRollMs":f=150,"postRollMs":f=250,"holdMs":f=400}"#,
            enabled: always,
            run: inspect,
            journal: false,
            named: NamedKeys::NONE,
        },
    ]
}
