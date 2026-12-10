//! Desktop integration on Linux: `karvus --install-desktop` writes a desktop entry and the
//! icon into the user's data folder (`~/.local/share`), so launchers list Karvus and Wayland
//! compositors (which take a window's icon from the entry matching its app id, `karvus`)
//! show the logo. `--uninstall-desktop` removes them again.

use std::path::{Path, PathBuf};

const ICON_SVG: &str = include_str!("../assets/karvus-icon.svg");

/// The files `install` writes, under a data folder like `~/.local/share`.
pub fn files(base: &Path) -> [PathBuf; 3] {
    [
        base.join("applications/karvus.desktop"),
        base.join("icons/hicolor/scalable/apps/karvus.svg"),
        base.join("icons/hicolor/256x256/apps/karvus.png"),
    ]
}

/// The desktop entry for the program at `exe`.
pub fn entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Karvus\n\
         GenericName=Sample editor and DAW\n\
         Comment=A DAW and sample editor for YTPMV work\n\
         Exec={} %f\n\
         Icon=karvus\n\
         Terminal=false\n\
         Categories=AudioVideo;Audio;Midi;Sequencer;\n\
         Keywords=DAW;sampler;YTPMV;pitch;video;\n\
         StartupWMClass=karvus\n",
        exec_arg(&exe.to_string_lossy())
    )
}

/// A path as an `Exec=` argument: bare when it is plain, otherwise quoted with the
/// characters the desktop entry spec reserves escaped (and backslashes doubled again,
/// because the value itself is unescaped first).
fn exec_arg(p: &str) -> String {
    if p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        return p.to_string();
    }
    let mut q = String::from("\"");
    for c in p.chars() {
        match c {
            '"' | '`' | '$' => {
                q.push_str("\\\\");
                q.push(c);
            }
            '\\' => q.push_str("\\\\\\\\"),
            '%' => q.push_str("%%"),
            _ => q.push(c),
        }
    }
    q.push('"');
    q
}

/// Write the entry and icons under `base`; returns the files written.
pub fn install(base: &Path, exe: &Path) -> std::io::Result<Vec<PathBuf>> {
    let [desktop, svg, png] = files(base);
    let entry = entry(exe);
    let contents: [(&PathBuf, &[u8]); 3] = [(&desktop, entry.as_bytes()), (&svg, ICON_SVG.as_bytes()), (&png, crate::ui::about::ICON_PNG)];
    let mut done = Vec::new();
    for (path, bytes) in contents {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, bytes)?;
        done.push(path.clone());
    }
    Ok(done)
}

/// Remove what `install` wrote; returns the files that were there.
pub fn uninstall(base: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut gone = Vec::new();
    for f in files(base) {
        match std::fs::remove_file(&f) {
            Ok(()) => gone.push(f),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(gone)
}

/// Ask the desktop to notice the new files, where the tools exist (best effort).
pub fn refresh(base: &Path) {
    let _ = std::process::Command::new("update-desktop-database").arg(base.join("applications")).output();
    let _ = std::process::Command::new("gtk-update-icon-cache").args(["-f", "-t"]).arg(base.join("icons/hicolor")).output();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_and_uninstall() {
        let base = std::env::temp_dir().join(format!("karvus-desktop-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let written = install(&base, Path::new("/opt/karvus/karvus")).unwrap();
        assert_eq!(written.len(), 3);
        let e = std::fs::read_to_string(base.join("applications/karvus.desktop")).unwrap();
        assert!(e.contains("Exec=/opt/karvus/karvus %f\n"), "{e}");
        assert!(e.contains("Icon=karvus\n") && e.contains("StartupWMClass=karvus\n"));
        assert!(std::fs::read_to_string(&written[1]).unwrap().contains("<svg"));
        assert!(std::fs::read(&written[2]).unwrap().starts_with(b"\x89PNG"));
        assert_eq!(uninstall(&base).unwrap().len(), 3);
        assert!(files(&base).iter().all(|f| !f.exists()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn exec_paths_are_quoted() {
        assert_eq!(exec_arg("/usr/bin/karvus"), "/usr/bin/karvus");
        assert_eq!(exec_arg("/my apps/karvus"), "\"/my apps/karvus\"");
        assert_eq!(exec_arg("/a$b/100%"), "\"/a\\\\$b/100%%\"");
    }
}
