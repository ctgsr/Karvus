//! Hardware video encoders: which of NVIDIA's NVENC, Intel's QSV, AMD's AMF and VAAPI (Linux)
//! the installed ffmpeg can actually use here, found by encoding one tiny frame with each.
//! The video render uses one for H.264 / H.265 when Settings allow it and falls back to the
//! software encoder if the hardware one fails.

use super::tool;
use crate::daw::render::{Quality, VideoFormat};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hw {
    Nvenc,
    Qsv,
    Amf,
    Vaapi,
}

impl Hw {
    pub fn label(self) -> &'static str {
        match self {
            Hw::Nvenc => "NVIDIA NVENC",
            Hw::Qsv => "Intel Quick Sync",
            Hw::Amf => "AMD AMF",
            Hw::Vaapi => "VA-API",
        }
    }
    const ALL: [Hw; 4] = [Hw::Nvenc, Hw::Qsv, Hw::Amf, Hw::Vaapi];

    fn encoder(self, hevc: bool) -> &'static str {
        match (self, hevc) {
            (Hw::Nvenc, false) => "h264_nvenc",
            (Hw::Nvenc, true) => "hevc_nvenc",
            (Hw::Qsv, false) => "h264_qsv",
            (Hw::Qsv, true) => "hevc_qsv",
            (Hw::Amf, false) => "h264_amf",
            (Hw::Amf, true) => "hevc_amf",
            (Hw::Vaapi, false) => "h264_vaapi",
            (Hw::Vaapi, true) => "hevc_vaapi",
        }
    }
}

/// The render device VAAPI uses.
const VAAPI_DEVICE: &str = "/dev/dri/renderD128";

/// Video arguments for `hw` at quality `q` (the audio is added by the caller). The input is
/// raw RGBA frames.
fn video_args(hw: Hw, hevc: bool, q: Quality) -> Vec<String> {
    let qi = q as usize;
    // a little above the software CRF values: hardware encoders spend bits less cleverly
    let cq = if hevc { ["20", "24", "28", "32"][qi] } else { ["17", "21", "25", "30"][qi] };
    let enc = hw.encoder(hevc);
    let v: Vec<&str> = match hw {
        Hw::Nvenc => vec!["-c:v", enc, "-preset", "p5", "-tune", "hq", "-rc", "vbr", "-cq", cq, "-b:v", "0", "-pix_fmt", "yuv420p"],
        Hw::Qsv => vec!["-c:v", enc, "-preset", "medium", "-global_quality", cq, "-pix_fmt", "nv12"],
        Hw::Amf => vec!["-c:v", enc, "-quality", "quality", "-rc", "cqp", "-qp_i", cq, "-qp_p", cq, "-pix_fmt", "yuv420p"],
        Hw::Vaapi => vec!["-vaapi_device", VAAPI_DEVICE, "-vf", "format=nv12,hwupload", "-c:v", enc, "-qp", cq],
    };
    let mut v: Vec<String> = v.into_iter().map(String::from).collect();
    if hevc {
        v.extend(["-tag:v", "hvc1"].map(String::from));
    }
    v
}

/// Whether `hw` encodes `hevc` (or H.264) here: one 256 × 144 frame into nothing.
fn works(hw: Hw, hevc: bool) -> bool {
    if hw == Hw::Vaapi && (!cfg!(target_os = "linux") || !std::path::Path::new(VAAPI_DEVICE).exists()) {
        return false;
    }
    if matches!(hw, Hw::Amf) && !cfg!(windows) {
        return false;
    }
    let mut cmd = Command::new(tool("ffmpeg"));
    cmd.args(["-v", "error", "-nostdin", "-f", "lavfi", "-i", "color=c=gray:s=256x144:d=0.04", "-frames:v", "1"]);
    cmd.args(video_args(hw, hevc, Quality::High));
    cmd.args(["-f", "null", "-"]);
    let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    // a broken driver can hang: give up after a few seconds
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.success(),
            Ok(None) if start.elapsed() < std::time::Duration::from_secs(8) => std::thread::sleep(std::time::Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// The hardware encoder found for H.264 and for H.265.
#[derive(Clone, Copy, Debug, Default)]
pub struct Found {
    pub h264: Option<Hw>,
    pub hevc: Option<Hw>,
}

static FOUND: OnceLock<Found> = OnceLock::new();

/// Probe (once per run; the first call waits for it, a second or so).
pub fn found() -> Found {
    *FOUND.get_or_init(|| {
        let tests: Vec<(Hw, bool)> = Hw::ALL.iter().flat_map(|h| [(*h, false), (*h, true)]).collect();
        let ok: Vec<bool> = std::thread::scope(|s| {
            let hs: Vec<_> = tests.iter().map(|(h, hevc)| s.spawn(move || works(*h, *hevc))).collect();
            hs.into_iter().map(|h| h.join().unwrap_or(false)).collect()
        });
        let pick = |hevc: bool| tests.iter().zip(&ok).find(|((_, e), ok)| *e == hevc && **ok).map(|((h, _), _)| *h);
        Found { h264: pick(false), hevc: pick(true) }
    })
}

/// Probe in the background (the Render window calls this so the answer is ready).
pub fn probe_soon() {
    if FOUND.get().is_none() {
        std::thread::spawn(|| {
            let _ = found();
        });
    }
}

/// The probe's answer if it has finished.
pub fn found_now() -> Option<Found> {
    FOUND.get().copied()
}

/// The hardware encoder `fmt` would use (None: software).
pub fn for_format(fmt: VideoFormat) -> Option<Hw> {
    if !crate::settings::get().video_hw_encode {
        return None;
    }
    match fmt {
        VideoFormat::Mp4H264 => found().h264,
        VideoFormat::Mp4H265 => found().hevc,
        _ => None,
    }
}

/// `fmt.args`, with the video encoded by `hw`.
pub fn args(fmt: VideoFormat, hw: Hw, q: Quality, kbps: u32) -> Vec<String> {
    let mut v = video_args(hw, fmt == VideoFormat::Mp4H265, q);
    v.extend(["-c:a", "aac", "-b:a", &format!("{kbps}k"), "-movflags", "+faststart"].map(String::from));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_args_keep_the_audio_and_container() {
        for hw in Hw::ALL {
            for fmt in [VideoFormat::Mp4H264, VideoFormat::Mp4H265] {
                let a = args(fmt, hw, Quality::High, 192);
                assert!(a.windows(2).any(|w| w[0] == "-c:v" && w[1] == hw.encoder(fmt == VideoFormat::Mp4H265)), "{a:?}");
                assert!(a.windows(2).any(|w| w[0] == "-b:a" && w[1] == "192k"));
                assert!(a.contains(&"+faststart".to_string()));
                assert_eq!(a.contains(&"hvc1".to_string()), fmt == VideoFormat::Mp4H265);
            }
        }
    }
}
