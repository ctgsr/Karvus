# Bungee

Time stretching and pitch shifting by Parabola Research Limited (MPL-2.0, see `LICENSE`), unchanged:

- `bungee/`, `src/` from https://github.com/bungee-audio-stretch/bungee at `f52feafedd8e7423982daba1a9a48f7ddfd76f85`
- `pffft/` (Julien Pommier and others, a BSD-like licence at the top of its files) at `02fe7715a5bf8bfd914681c53429600f94e0f536`
- `eigen/` (MPL-2.0, some files BSD) at `c29c800126982c561e8d0b9255dc65474cd98de3`: only the headers that Bungee includes

`karvus.cpp` is Karvus's own: a whole sound stretched and shifted in one C function, for `src/dsp/bungee.rs`.
