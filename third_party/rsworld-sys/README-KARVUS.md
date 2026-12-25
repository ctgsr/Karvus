# rsworld-sys in Karvus

Bindings to the WORLD vocoder: rsworld-sys 0.1.0 from crates.io (MIT) with the WORLD sources it
comes with (Masanori Morise, modified BSD licence, `World/LICENSE.txt`), used through
`[patch.crates-io]` in Karvus's Cargo.toml. WORLD's examples, tests and projects are left out.

Changes, marked `KARVUS`:

- the random numbers of the synthesiser are kept per thread: they were shared, so keys rendered
  at the same time changed each other's breath noise;
- built with `-O2` instead of `-O1`;
- `extern "C"` spelled out and options zeroed before WORLD fills them, for a build without warnings.
- D4C's voicing bands and StoneMask's harmonics stay inside the spectrum: at low sample rates
  they reached past the end of their buffers.
