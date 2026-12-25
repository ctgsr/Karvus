# The libraries Karvus and the plugins it hosts load at run time. Their folders are baked into
# the binary by build.rs (KARVUS_RPATH). Used by shell.nix and nix/package.nix.
pkgs: with pkgs; [
  alsa-lib libGL libxkbcommon wayland vulkan-loader rubberband
  libx11 libxcursor libxrandr libxi libxcb
  # dlopen()ed by hosted plugins (JUCE, DPF, ...) for their editor windows
  libxext libxinerama libxrender libxfixes freetype fontconfig curl
  # JACK clients through PipeWire (libjack is loaded at run time by the JACK backend)
  pipewire.jack
  # file dialogs: rfd talks to the desktop portal through a dlopen()ed libdbus
  dbus
]
