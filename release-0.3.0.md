# Trackline v0.3.0

## New video effect

- **Deep Glow** — a cascaded HDR bloom: a soft-knee bright pass feeds a 13-tap downsample / tent
  upsample pyramid added back in linear light and tone-mapped, with a halo that grows the alpha.
  Lights & Glows section; Radius, Exposure, Threshold, Soft Knee, Falloff, Tint and Iterations.

## New audio effect

- **OTT Compressor** — an aggressive three-band upward + downward compressor with phase-coherent
  LR4 crossovers at 88.3 Hz and 2500 Hz, fixed per-band OTT voicing and a 6 dB soft knee.
  Amplitude and Compression section; Depth, Time, In/Out Gain, Upward/Downward Strength and
  Low/Mid/High Gain.

## Masks

- **Transform box** — double-click a mask in the Program monitor to get a screen-space box with
  eight edge and corner handles for scaling and rotation, with hover cursors that show what each
  zone does.
- **Copy, paste and drag a mask between effects** — right-click a mask in Effect Controls for
  `Copy Mask` / `Paste Mask` (all parameters plus keyframes kept relative to the clip's start,
  through the shared clipboard), or drag the mask onto another effect to move it there.

## Project panel

- **Import into the selected bin** — with a folder selected, `Ctrl+V` and `Ctrl+I` (File ▸ Import)
  drop new footage straight into that folder.

## Fixes

- **Remove Silence with Ripple Delete** now shifts only the processed clip's fragments instead of
  the whole track tail, so later clips and linked audio/video stay in sync.
