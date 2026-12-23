# asio-sys in Karvus

ASIO for cpal on Windows: asio-sys 0.4.0 (https://github.com/RustAudio/cpal at commit
e1612d5d98152f8dc2a62e1b51ef7cbf4f7f26b7, Apache-2.0, `LICENSE`), used through
`[patch.crates-io]` in Karvus's Cargo.toml.

`sdk/` has the host side of Steinberg's ASIO SDK 2.3.5 (2026-12-10), unchanged. Steinberg offers
it under its own licence or the GPL version 3 (`sdk/LICENSE.txt`); Karvus uses it under the
**GPL version 3**. ASIO is a trademark and software of Steinberg Media Technologies GmbH.

Changes, marked `KARVUS`:

- the SDK is part of the crate and the bindings are made already
  (`src/bindings/asio_bindings.rs`), so building needs no download and no LLVM; `karvus.cpp`
  gives the SDK's functions C names so the same bindings fit MSVC and MinGW;
- `set_only`: a single driver can be asked for, without loading every other one on the way;
- `control_panel`: opens the settings window of the loaded driver;
- the driver gets a window handle (the desktop's) where it was given uninitialised memory.

To make the bindings again: `bindgen bindings.hpp` with an `--allowlist-type` / `-function` for
each name in the file, `--bitfield-enum AsioTimeInfoFlags --bitfield-enum ASIOTimeCodeFlags`,
then `-- -x c++ -std=c++14 --target=x86_64-pc-windows-gnu -Isdk/common -Isdk/host -Isdk`.
