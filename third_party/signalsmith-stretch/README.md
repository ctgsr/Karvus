# Signalsmith Stretch

Pitch shifting and time stretching by Geraint Luff / Signalsmith Audio Ltd. (MIT, see `LICENSE.txt`), unchanged:

- `signalsmith-stretch.h` from https://github.com/Signalsmith-Audio/signalsmith-stretch at `88061fd4eda56a2353c5d65c74aa3f4ccf76f9da`
- `signalsmith-linear/` from https://github.com/Signalsmith-Audio/linear at `7bb1c8f36794d6980080ce817c91f8da8fe56a66`
  (only the headers that are used, without the ones for other maths libraries)

`karvus.cpp` is Karvus's own: the few calls `src/dsp/signalsmith.rs` needs, as C functions. It always starts from the
same random seed, so a render sounds the same every time.
