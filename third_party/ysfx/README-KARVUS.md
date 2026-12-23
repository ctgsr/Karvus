# ysfx in Karvus

The JSFX runtime: ysfx 0.0.47 from https://github.com/JoepVanlier/ysfx at commit
5c3452fee62583aa3d1b7e877d0c758c4024af89 (2026-08-19), with its submodule dr_libs at f13cbcfd.
`build.rs` compiles it with the `cc` crate and links it into karvus (`src/plugins/jsfx.rs`).

Licence: Apache-2.0 (`LICENSE`). The bundled parts keep their own: WDL, EEL2, LICE and SWELL
(`thirdparty/WDL/LICENSE.txt`), `sources/eel2-gas/LICENSE.txt`, dr_libs and stb
(`thirdparty/*/LICENSE`).

Left out: the JUCE plugin, tests, tools, SWELL's Cocoa files, nlohmann json, clap-juce-extensions.

Changes:

- marked `LYNX`, taken from LYNX SHARE's copy (AGPL-3.0): a filter for the files a script may
  read, the caller's floating-point state is put back after a script ran, and EEL2's
  preprocessor table is made once under a lock.
- `thirdparty/stb/stb_image.h` is v2.34 (https://github.com/nothings/stb at commit
  1da9ade1e66195252114f5da497f244704a6c58d): the 2.27 that came with ysfx writes out of bounds
  on damaged JPEGs. Keep it at least that new when ysfx is updated.
- marked `KARVUS`: three reads and writes past the end of memory a script could cause are
  refused (`str_setchar` with a wide type, `gfx_transformblit`, unfinished `config:` lines); on Linux, text in `@gfx` is drawn with glyphs from the host
  (`ysfx_karvus_set_glyph_host`), so neither FreeType nor fontconfig is needed.
