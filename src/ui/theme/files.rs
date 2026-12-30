//! Theme files: export / import (one file, with the fonts and the picture inside), the user's
//! saved themes, and the folder of fonts and pictures themes use (`assets`, named by content).

use super::{Face, Look, Palette, Theme};
use crate::ui::layouts::Layout;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The largest font or picture a theme takes, and the largest theme file.
const MAX_ASSET: usize = 24 << 20;
const MAX_FILE: u64 = 110 << 20;

/// A theme file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThemeFile {
    pub name: String,
    pub palette: Palette,
    /// (missing in files from before themes had one)
    #[serde(default)]
    pub look: Look,
    /// Where the window's parts are, if the theme brings that along.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<Layout>,
    /// Fonts and pictures by asset name, base64 (exports only).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, String>,
}

/// The user's themes: `themes` in the settings folder.
pub fn dir() -> PathBuf {
    crate::settings::config_dir().join("themes")
}

/// A theme name without control characters, at most 40 long.
pub fn clean_name(s: &str) -> String {
    s.trim().chars().filter(|c| !c.is_control()).take(40).collect::<String>().trim().to_string()
}

impl ThemeFile {
    pub fn new(name: &str, t: &Theme) -> Self {
        Self { name: name.into(), palette: t.palette, look: t.look.clone(), layout: None, assets: BTreeMap::new() }
    }
    pub fn theme(&self) -> Theme {
        Theme { palette: self.palette, look: self.look.clone() }
    }
    fn clean(&mut self) {
        self.look.sanitize();
        if let Some(l) = &mut self.layout {
            l.sanitize();
        }
    }
    /// The assets the theme uses.
    fn used(&self) -> Vec<String> {
        let mut v = Vec::new();
        for f in [&self.look.style.font, &self.look.style.mono] {
            if let Face::File(n) = f {
                v.push(n.clone());
            }
        }
        v.extend(std::iter::once(&self.look.picture).chain(self.look.pictures.values()).map(|p| p.file.clone()).filter(|f| !f.is_empty()));
        v.sort();
        v.dedup();
        v
    }
    /// Write the theme with its fonts and picture inside, to give to others.
    pub fn export(mut self, path: &Path, dir: &Path) -> anyhow::Result<()> {
        let mut size = 0;
        for n in self.used() {
            let bytes = read_asset(dir, &n).ok_or_else(|| anyhow::anyhow!("the theme's font or picture is missing"))?;
            // (what `import` takes, base64 being a third longer)
            size += bytes.len() as u64 * 4 / 3;
            if size > MAX_FILE - (1 << 20) {
                anyhow::bail!("its pictures and fonts are too large together (at most {} MB)", (MAX_FILE >> 20) * 3 / 4);
            }
            self.assets.insert(n, base64::engine::general_purpose::STANDARD.encode(bytes));
        }
        write(path, &self)
    }
    /// Read a theme and keep its fonts and picture in `dir`.
    pub fn import(path: &Path, dir: &Path) -> anyhow::Result<Self> {
        if std::fs::metadata(path)?.len() > MAX_FILE {
            anyhow::bail!("the file is too large for a theme");
        }
        let mut t: Self = serde_json::from_slice(&std::fs::read(path)?).map_err(|e| anyhow::anyhow!("not a Karvus theme: {e}"))?;
        t.name = clean_name(&t.name);
        if t.name.is_empty() {
            t.name = path.file_stem().map(|s| clean_name(&s.to_string_lossy())).filter(|n| !n.is_empty()).unwrap_or_else(|| "Custom".into());
        }
        t.clean();
        let mut assets = std::mem::take(&mut t.assets);
        for n in t.used() {
            if let Some(b) = assets.remove(&n) {
                let bytes = base64::engine::general_purpose::STANDARD.decode(b)?;
                let kept = if is_font_name(&n) { add_font_in(dir, bytes)? } else { add_picture_in(dir, bytes)? };
                if kept != n {
                    anyhow::bail!("a font or picture in the theme is damaged");
                }
            }
        }
        Ok(t)
    }
}

fn write(path: &Path, t: &ThemeFile) -> anyhow::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    // write then rename, so a crash never leaves half a file
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(t)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

// ---------------------------------------------------------------- saved themes

/// Where a saved theme goes: readable, and safe for any name (the hash keeps names apart that
/// only differ in left-out characters).
fn file_of(dir: &Path, name: &str) -> PathBuf {
    let plain: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    dir.join(format!("{plain}-{}.json", &hash(name.as_bytes())[..8]))
}

/// The saved themes, by name.
pub fn saved(dir: &Path) -> Vec<ThemeFile> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<ThemeFile> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice::<ThemeFile>(&std::fs::read(e.path()).ok()?).ok())
        .map(|mut t| {
            t.clean();
            t
        })
        .collect();
    v.sort_by_key(|t| t.name.to_lowercase());
    v
}

/// Save a theme under its name (replacing the one that has it).
pub fn save(dir: &Path, t: &ThemeFile) -> anyhow::Result<()> {
    write(&file_of(dir, &t.name), t)
}

pub fn delete(dir: &Path, name: &str) -> anyhow::Result<()> {
    Ok(std::fs::remove_file(file_of(dir, name))?)
}

/// `name`, or "name 2", "name 3"… when it is taken.
pub fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let name = clean_name(name);
    if !taken(&name) {
        return name;
    }
    let base: String = name.chars().take(35).collect();
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap_or(name)
}

// ---------------------------------------------------------------- fonts and pictures

fn hash(b: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect()
}

/// Is this the name of a file in the assets folder (never a path)?
pub fn is_asset(name: &str) -> bool {
    name.split_once('.').is_some_and(|(h, x)| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) && matches!(x, "ttf" | "png" | "jpg" | "webp"))
}

fn is_font_name(name: &str) -> bool {
    name.ends_with(".ttf")
}

pub(super) fn read_asset(dir: &Path, name: &str) -> Option<Vec<u8>> {
    if !is_asset(name) {
        return None;
    }
    std::fs::read(dir.join("assets").join(name)).ok()
}

fn keep(dir: &Path, bytes: &[u8], ext: &str) -> anyhow::Result<String> {
    let name = format!("{}.{ext}", hash(bytes));
    let p = dir.join("assets").join(&name);
    if !p.exists() {
        std::fs::create_dir_all(dir.join("assets"))?;
        std::fs::write(p, bytes)?;
    }
    Ok(name)
}

fn read_capped(path: &Path) -> anyhow::Result<Vec<u8>> {
    if std::fs::metadata(path)?.len() > MAX_ASSET as u64 {
        anyhow::bail!("the file is larger than {} MB", MAX_ASSET >> 20);
    }
    Ok(std::fs::read(path)?)
}

/// Keep a font file for themes; returns its asset name.
pub fn add_font(path: &Path) -> anyhow::Result<String> {
    add_font_in(&dir(), read_capped(path)?)
}

fn add_font_in(dir: &Path, bytes: Vec<u8>) -> anyhow::Result<String> {
    if bytes.len() > MAX_ASSET || !font_works(&bytes) {
        anyhow::bail!("not a font Karvus can use (.ttf or .otf)");
    }
    keep(dir, &bytes, "ttf")
}

/// Does egui load the font and find letters in it? (It panics on fonts it can't read.)
fn font_works(bytes: &[u8]) -> bool {
    use ab_glyph::Font as _;
    // most broken files stop here, without a panic
    let Ok(f) = ab_glyph::FontRef::try_from_slice(bytes) else { return false };
    if f.glyph_id('a').0 == 0 {
        return false;
    }
    let bytes = bytes.to_vec();
    std::panic::catch_unwind(move || {
        let mut defs = egui::FontDefinitions::empty();
        defs.font_data.insert("f".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        for list in defs.families.values_mut() {
            list.push("f".into());
        }
        let mut fonts = egui::epaint::text::Fonts::new(Default::default(), defs);
        let g = fonts.with_pixels_per_point(1.0).layout_no_wrap("Karvus 123".into(), egui::FontId::proportional(13.0), egui::Color32::WHITE);
        g.size().x > 1.0
    })
    .unwrap_or(false)
}

/// The bytes of a kept font, if it is there and loads.
pub(super) fn font_bytes(name: &str) -> Option<Vec<u8>> {
    read_asset(&dir(), name).filter(|b| font_works(b))
}

/// Keep a picture for themes; returns its asset name.
pub fn add_picture(path: &Path) -> anyhow::Result<String> {
    add_picture_in(&dir(), read_capped(path)?)
}

fn add_picture_in(dir: &Path, bytes: Vec<u8>) -> anyhow::Result<String> {
    if bytes.len() > MAX_ASSET {
        anyhow::bail!("the picture is too large");
    }
    let ext = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::Jpeg) => "jpg",
        Ok(image::ImageFormat::WebP) => "webp",
        _ => anyhow::bail!("not a PNG, JPEG or WebP picture"),
    };
    decode(&bytes)?;
    keep(dir, &bytes, ext)
}

/// Decode a picture, refusing absurd sizes.
pub(super) fn decode(bytes: &[u8]) -> anyhow::Result<image::DynamicImage> {
    let mut r = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut l = image::Limits::default();
    l.max_image_width = Some(16384);
    l.max_image_height = Some(16384);
    l.max_alloc = Some(768 << 20);
    r.limits(l);
    Ok(r.decode()?)
}

#[cfg(test)]
mod tests {
    use super::super::presets;
    use super::*;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(n: &str) -> Self {
            let d = std::env::temp_dir().join(format!("karvus_theme_{n}_{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Tmp(d)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(8, 4, image::Rgba([9, 80, 200, 255]))).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A theme goes from one computer to another in one file, its fonts and all its pictures included, and the layout.
    #[test]
    fn export_import_with_assets() {
        let (a, b) = (Tmp::new("a"), Tmp::new("b"));
        let mut t = presets::find("Terminal").unwrap().theme();
        t.look.picture.file = add_picture_in(&a.0, png()).unwrap();
        t.look.style.font = Face::File(add_font_in(&a.0, epaint_default_fonts::HACK_REGULAR.to_vec()).unwrap());
        let mut other = png();
        other.extend(b"more");
        let mixer = add_picture_in(&a.0, other.clone()).unwrap();
        t.look.pictures.insert("mixer".into(), super::super::Picture { file: mixer.clone(), ..Default::default() });
        let f = a.0.join("out.json");
        let layout = Some(Layout { wide_dock: true, ..Default::default() });
        ThemeFile { layout: layout.clone(), ..ThemeFile::new("Mine", &t) }.export(&f, &a.0).unwrap();
        let back = ThemeFile::import(&f, &b.0).unwrap();
        assert_eq!(back.layout, layout);
        assert_eq!(read_asset(&b.0, &mixer).unwrap(), other);
        assert_eq!((back.name.as_str(), back.theme()), ("Mine", t.clone()));
        assert_eq!(read_asset(&b.0, &t.look.picture.file).unwrap(), png());
        assert!(back.assets.is_empty());
        // an asset that isn't what its name says is refused
        let text = std::fs::read_to_string(&f).unwrap();
        let mut j: serde_json::Value = serde_json::from_str(&text).unwrap();
        j["assets"][&t.look.picture.file] = "AAAA".into();
        std::fs::write(&f, j.to_string()).unwrap();
        assert!(ThemeFile::import(&f, &b.0).is_err());
    }

    /// Theme files from before themes had a look load; other files are errors.
    #[test]
    fn old_and_bad_files() {
        let d = Tmp::new("old");
        let f = d.0.join("Old one.json");
        std::fs::write(&f, r#"{"name": " \n ", "palette": {"accent": [1, 2, 3]}}"#).unwrap();
        let t = ThemeFile::import(&f, &d.0).unwrap();
        assert_eq!((t.name.as_str(), t.palette.accent, t.look), ("Old one", [1, 2, 3], Look::default()));
        for bad in [r#"{"name": 3}"#, r##"{"name": "x", "palette": {}, "look": {"colors": {"text": "#zz"}}}"##, "GIF89a"] {
            std::fs::write(&f, bad).unwrap();
            assert!(ThemeFile::import(&f, &d.0).is_err(), "{bad}");
        }
        assert!(add_font_in(&d.0, b"not a font".to_vec()).is_err());
        assert!(add_font_in(&d.0, epaint_default_fonts::HACK_REGULAR[..5000].to_vec()).is_err());
        assert!(add_picture_in(&d.0, png()[..20].to_vec()).is_err());
    }

    /// Saved themes: any name is safe, saving again replaces, names are kept apart.
    #[test]
    fn saved_themes() {
        let d = Tmp::new("saved");
        let t = Theme::default();
        for n in ["../../x", "CON", "a/b", "a?b", "ünï"] {
            save(&d.0, &ThemeFile::new(n, &t)).unwrap();
        }
        save(&d.0, &ThemeFile::new("CON", &presets::find("Light").unwrap().theme())).unwrap();
        let v = saved(&d.0);
        assert_eq!(v.len(), 5);
        assert_eq!(v.iter().find(|x| x.name == "CON").unwrap().palette, presets::find("Light").unwrap().palette);
        delete(&d.0, "a/b").unwrap();
        assert!(saved(&d.0).iter().all(|x| x.name != "a/b"));
        assert_eq!(free_name("CON", |n| v.iter().any(|x| x.name == n)), "CON 2");
    }
}
