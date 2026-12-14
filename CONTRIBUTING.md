# Contributing to Karvus

Thanks for helping. Bug reports, fixes, new effects and devices, docs and testing on
systems we don't use are all welcome.

Security problems: please don't open an issue. See [SECURITY.md](SECURITY.md).

## Reporting bugs

Open an issue with:

- what you did, what you expected and what happened;
- your OS (Linux distribution or Windows version), how you built Karvus (nix or plain
  cargo) and the commit (click KARVUS in the top-left corner, then "Copy build info");
- for crashes, the terminal output (run `karvus` from a terminal) and, if you can, a small
  project or file that shows it;
- for plugin problems, the plugin's name, format (VST2 / VST3 / CLAP) and version.
  `karvus --plugin-test PATH` often tells us a lot.

## Before you start

For anything bigger than a small fix, open an issue first so we can agree on the approach.
Karvus has a few firm rules (threading, undo, saving) and it's easier to talk about them
before the code is written.

## Building and testing

[BUILDING.md](BUILDING.md) has the steps for each system. In short:

```sh
cargo build --release
cargo test --release
```

(on NixOS, inside `nix-shell --run '…'`).

- Use **release** builds: the DSP is far too slow in debug for the tests.
- Keep the build at **zero warnings**.
- Karvus runs on **Linux and Windows**; keep both building. OS-specific code goes in
  `src/platform.rs` or behind `#[cfg(...)]` (`libc` and `x11rb` are Unix-only, `windows-sys`
  is Windows-only).
- Add tests for what you change. UI behaviour is tested headlessly with synthetic egui
  events (see `ui::daw::pianoroll::tests`); the `--daw-test`, `--video-test` and other CLIs in
  `src/main.rs` check things end to end.
- For UI changes, include a screenshot in the pull request.

## How the code is organised

[AGENTS.md](AGENTS.md) is the detailed guide to the layout, architecture rules and UI
conventions. It's written for coding agents but is the best map for people too. The
rules that matter most:

- The UI thread owns the `Project`; the audio thread only sees an immutable `Snap`. Set
  `daw.snap_dirty = true` after changing anything that affects sound.
- The audio thread must not allocate, block for long or drop plugins.
- Anything saved in a project must load in older projects' shape too: keep `file.rs`
  backward compatible.
- Use `Project::tempo()` to turn beats into time, never `project.bpm` directly.
- Project files are untrusted: paths from them go to ffmpeg only through
  `media::local_input` / `video::local_output`.
- Draw with the theme palette (`pal::…`), not fixed colours.

## Pull requests

- Keep each pull request to one change, with a clear description of what and why.
- Run `cargo build --release` and `cargo test --release` and make sure both pass with no
  warnings.
- Update `FEATURES.md` when user-facing behaviour changes, and `BUILDING.md` when build or
  runtime dependencies do.
- Don't commit build output, WAVs, screenshots or test projects.
- Don't put personal paths (`/home/<you>/…`), usernames or hostnames in code, tests, docs or
  commit messages.

## Licence

Karvus is licensed under the GNU AGPL, version 3 or later. By contributing you agree that
your contribution is licensed under the same terms. Code ported from other projects must
be under a compatible licence and credited (see `src/daw/flp/parse.rs` for an example).
Don't add machine-learning model files to the repository: they're downloaded at run time.
