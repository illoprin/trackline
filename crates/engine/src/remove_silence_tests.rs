//! Clip ▸ Remove Silence: silence detection over a clip's own signal, the pre-roll / post-roll /
//! hold shaping of the ranges, the kept-speech preview, the selected-only scope, the
//! `removeEmptySpace` choice and the crossfade.

use std::sync::Arc;

use crate::remove_silence::{MAX_CROSSFADE_MS, MIN_CROSSFADE_MS};
use filmcraft_project::ClipId;
use filmcraft_time::TICKS_PER_SECOND;
use serde_json::json;

use super::*;

const SR: u32 = 48_000;
/// The tests' sequence rate: one second is 24 frames.
const FPS: i64 = 24;

/// A stereo signal: a 1 s tone, 1 s of silence, 1 s tone, 0.5 s silence, 0.5 s tone.
fn tone_then_silence() -> Vec<f32> {
    let tone = |secs: f64| -> Vec<f32> {
        (0..(secs * SR as f64) as usize)
            .flat_map(|i| {
                let v = (0.5 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / SR as f64).sin()) as f32;
                [v, v]
            })
            .collect()
    };
    let silence = |secs: f64| -> Vec<f32> { vec![0.0; (secs * SR as f64) as usize * 2] };
    let mut x = tone(1.0);
    x.extend(silence(1.0));
    x.extend(tone(1.0));
    x.extend(silence(0.5));
    x.extend(tone(0.5));
    x
}

/// A 24 fps sequence with the tone/silence signal on A1 at 0.
fn session_with_signal() -> (Session, ClipId) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "rs", "fps": FPS, "audio": 1, "video": 1})).unwrap();
    let bytes: Arc<[u8]> = crate::previews::write_wav_f32(&tone_then_silence(), SR).into();
    let item = crate::commands::import_bytes(&mut s, "/tone.wav", bytes, None).unwrap();
    let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let c = ClipId(r["clips"][0].as_u64().unwrap());
    s.execute("edit.deselectAll", json!({})).unwrap();
    (s, c)
}

fn ranges(v: &serde_json::Value) -> Vec<(i64, i64)> {
    v["ranges"].as_array().unwrap().iter().map(|x| (x["start"].as_i64().unwrap(), x["end"].as_i64().unwrap())).collect()
}

fn kept_ranges(v: &serde_json::Value) -> Vec<(i64, i64)> {
    v["kept"].as_array().unwrap().iter().map(|x| (x["start"].as_i64().unwrap(), x["end"].as_i64().unwrap())).collect()
}

fn audio_items(s: &Session) -> Vec<(i64, i64)> {
    s.active_sequence().unwrap().audio_tracks[0].items.iter().map(|i| (i.start.0, i.duration.0)).collect()
}

/// Milliseconds that are exactly `frames` at [`FPS`].
fn ms(frames: i64) -> f64 {
    1000.0 / FPS as f64 * frames as f64
}

/// Detection parameters with no margins: the raw silent runs.
fn raw() -> serde_json::Value {
    json!({"thresholdDb": -40.0, "preRollMs": 0.0, "postRollMs": 0.0, "holdMs": 0.0})
}

#[test]
fn commands_are_registered_and_need_a_sequence() {
    for id in ["clip.removeSilence", "clip.silenceRanges"] {
        let c = crate::find_command(id).unwrap_or_else(|| panic!("{id} missing"));
        assert!(!c.label.is_empty() && !c.params.is_empty());
    }
    assert_eq!(crate::find_command("clip.removeSilence").unwrap().shortcut, Some("Cmd+Alt+S"));
    assert!(!Session::default().is_enabled("clip.removeSilence"), "needs a sequence and an audio clip");
}

#[test]
fn finds_the_silent_gaps_of_a_clip() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let mut p = raw();
    p["clips"] = json!([c.0]);
    let v = s.execute("clip.silenceRanges", p).unwrap();
    assert_eq!(ranges(&v), vec![(rate.tick_of(24).0, rate.tick_of(48).0), (rate.tick_of(72).0, rate.tick_of(84).0)]);
    assert_eq!(v["count"], json!(2));
    assert!((v["seconds"].as_f64().unwrap() - 1.5).abs() < 1e-9);
}

/// Pre-roll keeps silence before the speech that follows a gap and post-roll keeps it after the
/// speech before one, so both shrink the removed range from its ends.
#[test]
fn pre_and_post_roll_shrink_the_removed_range() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let v = s.execute("clip.silenceRanges", json!({"clips": [c.0], "thresholdDb": -40.0, "preRollMs": ms(2), "postRollMs": ms(2), "holdMs": 0.0})).unwrap();
    assert_eq!(ranges(&v), vec![(rate.tick_of(26).0, rate.tick_of(46).0), (rate.tick_of(74).0, rate.tick_of(82).0)]);
}

/// A gap shorter than the hold is a micro-pause inside one thought and is left alone.
#[test]
fn hold_keeps_micro_pauses() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    // the 0.5 s (12 frame) gap is under a 0.6 s (14 frame) hold; the 1 s gap is over it
    let v = s.execute("clip.silenceRanges", json!({"clips": [c.0], "thresholdDb": -40.0, "preRollMs": 0.0, "postRollMs": 0.0, "holdMs": 600.0})).unwrap();
    assert_eq!(ranges(&v), vec![(rate.tick_of(24).0, rate.tick_of(48).0)]);
}

/// The preview reports the speech that stays as well as the silence that goes, so the dialog can
/// show both.
#[test]
fn kept_ranges_are_reported() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let mut p = raw();
    p["clips"] = json!([c.0]);
    let v = s.execute("clip.silenceRanges", p).unwrap();
    assert_eq!(kept_ranges(&v), vec![(0, rate.tick_of(24).0), (rate.tick_of(48).0, rate.tick_of(72).0), (rate.tick_of(84).0, rate.tick_of(96).0)]);
    assert_eq!(v["keptCount"], json!(3));
}

#[test]
fn removing_silence_lifts_the_gaps() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let mut p = raw();
    p["clips"] = json!([c.0]);
    p["removeEmptySpace"] = json!(false);
    let v = s.execute("clip.removeSilence", p).unwrap();
    assert_eq!(v["removed"], json!(2));
    // three pieces, with the gaps left where the silence was
    let items = audio_items(&s);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].0, 0);
    assert_eq!(items[0].1, rate.tick_of(24).0);
    assert_eq!(items[1].0, rate.tick_of(48).0);
    assert_eq!(items[2].0, rate.tick_of(84).0);
    // one undo step
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(audio_items(&s).len(), 1);
}

#[test]
fn remove_empty_space_ripples_the_remaining_pieces_together() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let mut p = raw();
    p["clips"] = json!([c.0]);
    p["removeEmptySpace"] = json!(true);
    s.execute("clip.removeSilence", p).unwrap();
    let items = audio_items(&s);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].0, 0);
    assert_eq!(items[1].0, rate.tick_of(24).0);
    assert_eq!(items[2].0, rate.tick_of(48).0);
    assert_eq!(items[2].1, rate.tick_of(12).0, "the last tone is half a second");
}

/// With `crossfade` on, every piece the removal leaves opens with a linear fade-in, and only the
/// start edge gets one (no fade-out).
#[test]
fn crossfade_adds_linear_fades_at_the_starts() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let mut p = raw();
    p["clips"] = json!([c.0]);
    p["removeEmptySpace"] = json!(true);
    p["crossfade"] = json!(true);
    s.execute("clip.removeSilence", p).unwrap();
    let q = s.active_sequence().unwrap();
    let trs = &q.audio_tracks[0].transitions;
    assert_eq!(trs.len(), 2, "{trs:?}");
    assert!(trs.iter().all(|t| t.effect.effect == "constant_gain"), "linear fades");
    assert!(trs.iter().all(|t| t.from.is_none() && t.to.is_some()), "fade-ins only, never a fade-out");
    for cut in [rate.tick_of(24), rate.tick_of(48)] {
        assert!(trs.iter().any(|t| t.start == cut), "a fade-in starts on the cut at {cut:?}");
    }
}

/// The fade length follows `crossfadeMs`, clamped to the offered 20–300 ms.
#[test]
fn crossfade_length_follows_the_parameter_and_is_clamped() {
    fn fade_in_ms(ms: f64) -> f64 {
        let (mut s, c) = session_with_signal();
        let mut p = raw();
        p["clips"] = json!([c.0]);
        p["removeEmptySpace"] = json!(true);
        p["crossfade"] = json!(true);
        p["crossfadeMs"] = json!(ms);
        s.execute("clip.removeSilence", p).unwrap();
        let q = s.active_sequence().unwrap();
        let ticks = q.audio_tracks[0].transitions.iter().map(|t| t.duration.0).max().unwrap_or(0);
        ticks as f64 / TICKS_PER_SECOND as f64 * 1000.0
    }
    let short = fade_in_ms(MIN_CROSSFADE_MS);
    let long = fade_in_ms(MAX_CROSSFADE_MS);
    assert!(long > short, "a longer crossfade is a longer fade");
    assert_eq!(fade_in_ms(1.0), short, "below the minimum clamps up");
    assert_eq!(fade_in_ms(10_000.0), long, "above the maximum clamps down");
}

#[test]
fn a_selected_picture_goes_with_its_sound() {
    // The demo project's first V1/A1 clips are a linked pair; selecting the sound through the
    // Timeline brings the picture along. A threshold of 0 dB marks the whole clip silent, so both
    // the sound and the picture over it must go.
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let a0 = q.audio_tracks[0].items[0].id;
    let v_before = q.video_tracks[0].items.len();
    let a_before = q.audio_tracks[0].items.len();
    s.execute("timeline.select", json!({"clips": [a0.0]})).unwrap();
    let v =
        s.execute("clip.removeSilence", json!({"thresholdDb": 0.0, "preRollMs": 0.0, "postRollMs": 0.0, "holdMs": 0.0, "removeEmptySpace": false})).unwrap();
    assert!(v["removed"].as_u64().unwrap() >= 1);
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items.len(), v_before - 1, "the selected picture is removed too");
    assert_eq!(q.audio_tracks[0].items.len(), a_before - 1);
}

#[test]
fn an_unlinked_audio_clip_leaves_the_picture_alone() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let a0 = s.active_sequence().unwrap().audio_tracks[0].items[0].id;
    // unlink the pair so the sound stands on its own
    s.execute("timeline.select", json!({"clips": [a0.0]})).unwrap();
    s.execute("clip.link", json!({})).unwrap();
    let v_before = s.active_sequence().unwrap().video_tracks[0].items.len();
    s.execute("clip.removeSilence", json!({"clips": [a0.0], "thresholdDb": 0.0, "removeEmptySpace": false})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), v_before, "no picture was selected");
}

/// A linked picture the editor left out of the selection is not touched: only the selected clips
/// are cut, never a partner that happens to share a link group.
#[test]
fn an_unselected_linked_picture_stays() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let a0 = s.active_sequence().unwrap().audio_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [a0.0], "linked": false})).unwrap();
    let v_before = s.active_sequence().unwrap().video_tracks[0].items.len();
    s.execute("clip.removeSilence", json!({"clips": [a0.0], "thresholdDb": 0.0, "removeEmptySpace": false})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), v_before, "only the selected clip goes");
}

/// Remove Empty Space ripples only the selected clip's track: a sync-locked track above or below
/// keeps every clip where it is.
#[test]
fn only_the_selected_track_ripples() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "rs", "fps": FPS, "audio": 2, "video": 1})).unwrap();
    let bytes: Arc<[u8]> = crate::previews::write_wav_f32(&tone_then_silence(), SR).into();
    let item = crate::commands::import_bytes(&mut s, "/tone.wav", bytes, None).unwrap();
    let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let a1 = ClipId(r["clips"][0].as_u64().unwrap());
    s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A2", "seconds": 0.0})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    let a2_before: Vec<(i64, i64)> = s.active_sequence().unwrap().audio_tracks[1].items.iter().map(|i| (i.start.0, i.duration.0)).collect();
    s.execute(
        "clip.removeSilence",
        json!({"clips": [a1.0], "thresholdDb": -40.0, "preRollMs": 0.0, "postRollMs": 0.0, "holdMs": 0.0, "removeEmptySpace": true}),
    )
    .unwrap();
    let q = s.active_sequence().unwrap();
    assert!(q.audio_tracks[0].items.len() > 1, "the selected track rippled");
    let a2_after: Vec<(i64, i64)> = q.audio_tracks[1].items.iter().map(|i| (i.start.0, i.duration.0)).collect();
    assert_eq!(a2_after, a2_before, "the sync-locked track above is untouched");
}

/// Ripple closes the gaps inside the processed clip only: a clip that starts after it on the same
/// track keeps its place instead of sliding into the freed time.
#[test]
fn remove_empty_space_leaves_later_clips_in_place() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "rs", "fps": FPS, "audio": 1, "video": 1})).unwrap();
    let bytes: Arc<[u8]> = crate::previews::write_wav_f32(&tone_then_silence(), SR).into();
    let item = crate::commands::import_bytes(&mut s, "/tone.wav", bytes, None).unwrap();
    let first = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let a1 = ClipId(first["clips"][0].as_u64().unwrap());
    let later = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 10.0})).unwrap();
    let a2 = ClipId(later["clips"][0].as_u64().unwrap());
    s.execute("edit.deselectAll", json!({})).unwrap();
    let before = s.active_sequence().unwrap().audio_tracks[0].items.iter().find(|i| i.id == a2).unwrap().start;
    let mut p = raw();
    p["clips"] = json!([a1.0]);
    p["removeEmptySpace"] = json!(true);
    s.execute("clip.removeSilence", p).unwrap();
    let q = s.active_sequence().unwrap();
    let after = q.audio_tracks[0].items.iter().find(|i| i.id == a2).unwrap().start;
    assert_eq!(after, before, "a clip after the processed one keeps its place");
    assert!(q.audio_tracks[0].items.iter().filter(|i| i.id != a2).count() > 1, "the processed clip still closes its gaps");
}

/// The reported bug: with ripple on, a later linked pair lost its audio-video sync because the whole
/// audio track rippled while the picture track did not. Now only the processed clip's own pieces
/// move, so the pair after it stays together.
#[test]
fn remove_empty_space_keeps_a_later_linked_pair_in_sync() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let a0 = q.audio_tracks[0].items[0].id;
    let a1 = q.audio_tracks[0].items[1].id;
    let v1 = q.video_tracks[0].items[1].id;
    let a1_before = q.audio_tracks[0].items.iter().find(|i| i.id == a1).unwrap().start;
    let v1_before = q.video_tracks[0].items.iter().find(|i| i.id == v1).unwrap().start;
    assert_eq!(a1_before, v1_before, "the demo's pair starts together");
    // only the sound is selected: the picture track is not part of the run
    s.execute("timeline.select", json!({"clips": [a0.0], "linked": false})).unwrap();
    s.execute("clip.removeSilence", json!({"thresholdDb": 0.0, "preRollMs": 0.0, "postRollMs": 0.0, "holdMs": 0.0, "removeEmptySpace": true})).unwrap();
    let q = s.active_sequence().unwrap();
    let a1_after = q.audio_tracks[0].items.iter().find(|i| i.id == a1).unwrap().start;
    let v1_after = q.video_tracks[0].items.iter().find(|i| i.id == v1).unwrap().start;
    assert_eq!(a1_after, a1_before, "the later sound keeps its place");
    assert_eq!(v1_after, v1_before, "and so does its picture");
    assert_eq!(a1_after, v1_after, "the later pair stays in sync");
}

/// The run needs exactly one audio clip: two selected audio clips cannot share one detection.
#[test]
fn two_selected_audio_clips_are_refused() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "rs", "fps": FPS, "audio": 2, "video": 1})).unwrap();
    let bytes: Arc<[u8]> = crate::previews::write_wav_f32(&tone_then_silence(), SR).into();
    let item = crate::commands::import_bytes(&mut s, "/tone.wav", bytes, None).unwrap();
    let a1 = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap()["clips"][0].as_u64().unwrap();
    let a2 = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A2", "seconds": 0.0})).unwrap()["clips"][0].as_u64().unwrap();
    let e = s.execute("clip.removeSilence", json!({"clips": [a1, a2], "thresholdDb": -40.0})).unwrap_err().to_string();
    assert!(e.contains("single audio clip"), "{e}");
}
