# Security policy

## Supported versions

Karvus has no stable releases yet. Security fixes go to the `main` branch only;
please check that a problem still happens on the latest `main` before reporting it.

## Reporting a vulnerability

**Please don't open a public issue for security problems.**

Report them privately through GitHub:
[Security → Report a vulnerability](https://github.com/ctgsr/Karvus/security/advisories/new).

Include what you can of:

- what an attacker can do, and what they need (a crafted file the user opens, a plugin, network access…);
- the steps or a sample file that reproduces it (a minimal `.karvus`, `.flp`, `.mid`, audio or video file);
- the Karvus commit, your OS (Linux distribution or Windows version) and how you built it (nix or plain cargo).

You should get a first answer within a week. Once a fix is on `main`, the advisory is
published with credit to you, unless you'd rather stay anonymous.

## Scope

Karvus opens files that may come from anyone, so these are in scope:

- **Project files** (`.karvus` and its `NAME_files/` folder): a project must not be able to
  read or write files outside what the user chose, run programs, or make ffmpeg reach the
  network (ffmpeg inputs and outputs are restricted to local files).
- **Imported files**: FL Studio `.flp`, MIDI files, audio, video and pictures, and the
  source finder's scans.
- **Downloads**: MuScriptor models are fetched at a pinned revision and checked by sha256; a
  way to make Karvus accept a file that doesn't match is a vulnerability.
- **Autosave and recovery**, settings, caches and temporary files (for example, files other
  users can read or replace).
- Crashes or hangs from a crafted file are worth reporting too, though they're usually
  treated as ordinary bugs unless they lead to more.

Out of scope:

- **Plugins** (VST2, VST3, CLAP). They are native code that runs with your permissions;
  loading one means trusting it. Karvus describes new plugins in a child process so a
  crashing one can't take it down, but that is not a sandbox.
- Bugs in ffmpeg, Rubber Band, plugin SDKs or other dependencies themselves: report those
  upstream (do tell us if Karvus uses them in an unsafe way).
- Anything that needs an attacker to already control your account or your Karvus binary.
