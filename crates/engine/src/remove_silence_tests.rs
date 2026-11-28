//! Clip ▸ Remove Silence: silence detection over a clip's own signal, the ranges it removes, the
//! linked-picture behaviour and the `removeEmptySpace` choice.

use std::sync::Arc;

use filmcraft_project::ClipId;
use serde_json::json;

use super::*;

const SR: u32 = 48_000;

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
    s.execute("file.newSequence", json!({"name": "rs", "fps": 24, "audio": 1, "video": 1})).unwrap();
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

fn audio_items(s: &Session) -> Vec<(i64, i64)> {
    s.active_sequence().unwrap().audio_tracks[0].items.iter().map(|i| (i.start.0, i.duration.0)).collect()
}

#[test]
fn commands_are_registered_and_need_a_sequence() {
    for id in ["clip.removeSilence", "clip.silenceRanges"] {
        let c = crate::find_command(id).unwrap_or_else(|| panic!("{id} missing"));
        assert!(!c.label.is_empty() && !c.params.is_empty());
    }
    assert_eq!(crate::find_command("clip.removeSilence").unwrap().shortcut, Some("Alt+Shift+S"));
    assert!(!Session::default().is_enabled("clip.removeSilence"), "needs a sequence and an audio clip");
}

#[test]
fn finds_the_silent_gaps_of_a_clip() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let v = s.execute("clip.silenceRanges", json!({"clips": [c.0], "thresholdDb": -40.0, "paddingFrames": 0})).unwrap();
    assert_eq!(ranges(&v), vec![(rate.tick_of(24).0, rate.tick_of(48).0), (rate.tick_of(72).0, rate.tick_of(84).0)]);
    assert_eq!(v["count"], json!(2));
    assert!((v["seconds"].as_f64().unwrap() - 1.5).abs() < 1e-9);
}

#[test]
fn padding_widens_the_removed_range_on_both_sides() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let v = s.execute("clip.silenceRanges", json!({"clips": [c.0], "thresholdDb": -40.0, "paddingFrames": 2})).unwrap();
    assert_eq!(ranges(&v), vec![(rate.tick_of(22).0, rate.tick_of(50).0), (rate.tick_of(70).0, rate.tick_of(86).0)]);
}

#[test]
fn removing_silence_lifts_the_gaps() {
    let (mut s, c) = session_with_signal();
    let rate = s.sequence_rate();
    let v = s.execute("clip.removeSilence", json!({"clips": [c.0], "thresholdDb": -40.0, "paddingFrames": 0, "removeEmptySpace": false})).unwrap();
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
    s.execute("clip.removeSilence", json!({"clips": [c.0], "thresholdDb": -40.0, "paddingFrames": 0, "removeEmptySpace": true})).unwrap();
    let items = audio_items(&s);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].0, 0);
    assert_eq!(items[1].0, rate.tick_of(24).0);
    assert_eq!(items[2].0, rate.tick_of(48).0);
    assert_eq!(items[2].1, rate.tick_of(12).0, "the last tone is half a second");
}

#[test]
fn a_linked_picture_goes_with_its_sound() {
    // The demo project's first V1/A1 clips are a linked pair; a threshold of 0 dB marks the whole
    // clip silent, so both the sound and the picture over it must go.
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let a0 = q.audio_tracks[0].items[0].id;
    let v_before = q.video_tracks[0].items.len();
    let a_before = q.audio_tracks[0].items.len();
    s.execute("timeline.select", json!({"clips": [a0.0]})).unwrap();
    let v = s.execute("clip.removeSilence", json!({"thresholdDb": 0.0, "paddingFrames": 0, "removeEmptySpace": false})).unwrap();
    assert!(v["removed"].as_u64().unwrap() >= 1);
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items.len(), v_before - 1, "the linked picture is removed too");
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
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), v_before, "no picture was selected or linked");
}
