# Spatial audio data

Built into podsd (`src/spatial.rs`); written to `$XDG_RUNTIME_DIR/podsd/spatial/` when spatial
audio is on. Mono, 48 kHz, 32-bit float WAV.

- `eq-ku100.wav`, `eq-kemar.wav`: the tone correction for each head model (HRTF). Each makes a
  sound in the middle of a stereo mix, and wide stereo content, come out at the same level and
  close to the tone of plain playback (within about ±2 dB per band), with the light room's
  reflections and reverb included. They were designed from measurements of PipeWire's real
  output (noise played through the filter into a null sink, recorded, and compared), because
  libmysofa rescales each head model as it loads it. They fit only the head model, room and
  crossover podsd builds.
- `reverb-left.wav`, `reverb-right.wav`: the light room's late reverb, a different tail per ear
  (decaying noise, 0.45 s for lows and 0.25 s for highs, from 18 ms).

## Credits

- **SADIE II, subject D1 (Neumann KU 100)**: AudioLab, Department of Electronic Engineering,
  University of York. Licensed under the Apache License 2.0;
  https://zenodo.org/records/12092466. `eq-ku100.wav` is derived from it. podsd does not include
  the head model itself: `install.sh` offers to download it.
- **MIT KEMAR (normal pinna)**: Bill Gardner and Keith Martin, MIT Media Lab, 1994; the copy
  shipped with libmysofa is used. `eq-kemar.wav` is derived from it.
