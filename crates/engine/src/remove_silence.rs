//! Clip ▸ Remove Silence: cut the stretches of a clip's audio that fall below a threshold and,
//! where the picture is linked to (or selected with) the sound, the matching picture.
//!
//! `clip.removeSilence {clips?, thresholdDb=-40, paddingFrames=0, removeEmptySpace=true}` analyses
//! every selected audio clip (plus the clips linked to them). Each sequence frame's peak level
//! (clip gain and clip effects included, through [`filmcraft_render::audio::clip_signal`]) is
//! compared with `thresholdDb` (dBFS). Runs of frames below the threshold are the silence; each run
//! is widened by `paddingFrames` frames on both sides (capped at two seconds, as the dialog says),
//! then the resulting ranges are removed in one undo step:
//!
//! - `removeEmptySpace` on: the ranges are **extracted** — removed and the gap closed (ripple);
//! - `removeEmptySpace` off: the ranges are **lifted** — removed leaving the gap.
//!
//! The picture goes with the sound: a linked video clip's track is affected too, and a selected
//! video clip is affected even when it is not linked. With no video selected and no linked picture,
//! only the audio tracks change.
//!
//! `clip.silenceRanges` is the read-only twin the dialog draws its red overlay from: the same
//! detection, without changing anything.

use filmcraft_edit as edit;
use filmcraft_project::{ClipId, TrackId, TrackItem, TrackKind};
use filmcraft_render::SourceProvider;
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad, bool_p, clips_p, f64_p, has_seq};
use crate::{Result, Session};

/// Threshold the dialog starts at: −40 dBFS.
pub const DEFAULT_THRESHOLD_DB: f64 = -40.0;

/// Padding may reach two seconds, as the dialog promises.
pub const MAX_PADDING_SECONDS: f64 = 2.0;

/// A `clip.silenceRanges` / `clip.removeSilence` plan: the timeline ranges to remove and the tracks
/// they are removed from.
pub struct Plan {
    pub ranges: Vec<TimeRange>,
    pub tracks: Vec<TrackId>,
    /// How many selected (or linked) audio clips were analysed.
    pub audio: usize,
}

/// The clips a run touches: the selection plus, for each selected clip, its linked partners. The
/// audio clips among them are the ones analysed; every affected track is returned too, so the
/// picture over a silent stretch goes with the sound.
fn targets(s: &Session, p: &Value) -> (Vec<ClipId>, Vec<TrackId>) {
    let Some(q) = s.active_sequence() else { return (Vec::new(), Vec::new()) };
    let selected = clips_p(s, p);
    let mut affected = selected.clone();
    for c in &selected {
        if let Some((_, it)) = q.find_item(*c)
            && let Some(l) = it.link
        {
            for tr in q.all_tracks() {
                for x in &tr.items {
                    if x.link == Some(l) && !affected.contains(&x.id) {
                        affected.push(x.id);
                    }
                }
            }
        }
    }
    let mut audio = Vec::new();
    let mut tracks = Vec::new();
    for c in &affected {
        let Some((tid, _)) = q.find_item(*c) else { continue };
        let Some(tr) = q.track(tid) else { continue };
        if !tracks.contains(&tid) {
            tracks.push(tid);
        }
        if tr.kind == TrackKind::Audio {
            audio.push(*c);
        }
    }
    (audio, tracks)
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

/// Silent frame spans from per-frame levels: runs below `threshold_db`, each widened by
/// `padding_frames` on both sides and clamped to the clip, overlapping runs merged. The tuple is a
/// half-open `[start, end)` in frames.
fn silent_frame_spans(levels: &[f64], threshold_db: f64, padding_frames: i64) -> Vec<(usize, usize)> {
    let n = levels.len();
    let pad = padding_frames.max(0) as usize;
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < n {
        if levels[i] < threshold_db {
            let a = i;
            while i < n && levels[i] < threshold_db {
                i += 1;
            }
            let b = i;
            let s = a.saturating_sub(pad);
            let e = (b + pad).min(n);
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

/// `paddingFrames` from params, clamped to [`MAX_PADDING_SECONDS`].
fn padding_frames(s: &Session, p: &Value) -> i64 {
    let max = (MAX_PADDING_SECONDS * s.sequence_rate().as_f64()).round() as i64;
    let v = p.get("paddingFrames").and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64))).unwrap_or(0);
    v.clamp(0, max.max(0))
}

/// The ranges and tracks a run would affect, without changing anything.
pub fn plan(s: &Session, p: &Value) -> Plan {
    let (audio, tracks) = targets(s, p);
    let mut ranges = Vec::new();
    if let Some(q) = s.active_sequence() {
        let rate = q.settings.frame_rate;
        let sr = q.settings.sample_rate;
        let threshold = f64_p(p, "thresholdDb").unwrap_or(DEFAULT_THRESHOLD_DB).clamp(-120.0, 0.0);
        let padding = padding_frames(s, p);
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        let fd = rate.frame_duration();
        for c in &audio {
            let Some((_, it)) = q.find_item(*c) else { continue };
            let Some(levels) = frame_levels_db(it, sr, rate, &provider) else { continue };
            for (a, b) in silent_frame_spans(&levels, threshold, padding) {
                let start = it.start + Tick(fd.0 * a as i64);
                let end = (it.start + Tick(fd.0 * b as i64)).min(it.end());
                if end > start {
                    ranges.push(TimeRange::from_bounds(start, end));
                }
            }
        }
    }
    Plan { ranges: filmcraft_edit::transcript::merge_ranges(ranges), tracks, audio: audio.len() }
}

fn has_audio_selection(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    let (audio, _) = targets(s, &json!({}));
    if audio.is_empty() { Err("select an audio clip (or a picture linked to one) in the timeline".into()) } else { Ok(()) }
}

fn range_json(r: TimeRange) -> Value {
    json!({"start": r.start.0, "end": r.end().0})
}

/// `clip.silenceRanges`: what [`remove`] would remove, for the dialog's overlay.
fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan(s, p);
    let total = plan.ranges.iter().fold(Tick::ZERO, |sum, r| sum + r.duration);
    Ok(json!({
        "ranges": plan.ranges.iter().map(|r| range_json(*r)).collect::<Vec<_>>(),
        "tracks": plan.tracks.iter().map(|t| t.0).collect::<Vec<_>>(),
        "count": plan.ranges.len(),
        "ticks": total.0,
        "seconds": total.0 as f64 / TICKS_PER_SECOND as f64,
    }))
}

/// `clip.removeSilence`: remove the silent ranges in one undo step.
fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan(s, p);
    if plan.audio == 0 {
        return Err(bad("clip.removeSilence", "select an audio clip (or a picture linked to one) in the timeline"));
    }
    if plan.ranges.is_empty() {
        return Ok(json!({"removed": 0, "ticks": 0, "seconds": 0.0}));
    }
    let remove_empty_space = bool_p(p, "removeEmptySpace").unwrap_or(true);
    let tracks = plan.tracks.clone();
    let ranges = plan.ranges.clone();
    let total = s.edit_sequence("Remove Silence", |q, ctx, _| {
        let mut total = Tick::ZERO;
        for r in ranges.iter().rev() {
            if r.duration <= Tick::ZERO {
                continue;
            }
            if remove_empty_space {
                edit::extract(q, &tracks, *r, ctx);
            } else {
                edit::lift(q, &tracks, *r, ctx);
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
    }))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "clip.removeSilence",
            label: "Remove Silence…",
            menu: &["Clip"],
            shortcut: Some("Alt+Shift+S"),
            params: r#"{"clips":[id]?,"thresholdDb":f=-40,"paddingFrames":n=0,"removeEmptySpace":bool=true}"#,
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
            params: r#"{"clips":[id]?,"thresholdDb":f=-40,"paddingFrames":n=0}"#,
            enabled: always,
            run: inspect,
            journal: false,
            named: NamedKeys::NONE,
        },
    ]
}
