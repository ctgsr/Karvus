//! Subtitle files (.srt, .vtt) as text clips.

use anyhow::{bail, Result};
use std::path::Path;

/// Seconds from, to, and the text.
pub type Caption = (f64, f64, String);

fn time(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', ".");
    let mut t = 0.0;
    let n = s.split(':').count();
    if !(2..=3).contains(&n) {
        return None;
    }
    for p in s.split(':') {
        t = t * 60.0 + p.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
    }
    Some(t)
}

/// Markup (`<i>`, `<c.name>`, `{\an8}`) taken out, and the few names of characters put in.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut until = None;
    for c in s.chars() {
        match (until, c) {
            (Some(e), c) if c == e => until = None,
            (Some(_), _) => {}
            (None, '<') => until = Some('>'),
            (None, '{') => until = Some('}'),
            (None, c) => out.push(c),
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ").replace("&amp;", "&").trim().to_string()
}

pub fn parse(text: &str) -> Vec<Caption> {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let mut v = Vec::new();
    for block in text.split("\n\n") {
        let mut lines = block.lines().skip_while(|l| !l.contains("-->"));
        let Some((a, b)) = lines.next().and_then(|l| l.split_once("-->")) else { continue };
        // (vtt has settings after the time)
        let Some((a, b)) = time(a).zip(b.split_whitespace().next().and_then(time)) else { continue };
        let t = plain(&lines.collect::<Vec<_>>().join("\n"));
        if b > a && !t.is_empty() {
            v.push((a, b, t));
        }
    }
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

pub fn read(p: &Path) -> Result<Vec<Caption>> {
    if std::fs::metadata(p)?.len() > 16 << 20 {
        bail!("{} is too big for subtitles", p.display());
    }
    let v = parse(&String::from_utf8_lossy(&std::fs::read(p)?));
    if v.is_empty() {
        bail!("no subtitles in {}", p.display());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    #[test]
    fn srt_and_vtt() {
        let srt = "\u{feff}1\r\n00:00:01,500 --> 00:00:03,000\r\n<i>Hello</i>\r\nthere\r\n\r\n2\r\n01:00:04,000 --> 01:00:05,000\r\nA &amp; B\r\n";
        assert_eq!(super::parse(srt), vec![(1.5, 3.0, "Hello\nthere".to_string()), (3604.0, 3605.0, "A & B".to_string())]);
        let vtt = "WEBVTT\n\nNOTE no\n\nintro\n00:02.000 --> 00:04.000 line:90% align:start\n<v Bob>Hi\n\n00:05.000 --> 00:04.000\nbackwards";
        assert_eq!(super::parse(vtt), vec![(2.0, 4.0, "Hi".to_string())]);
    }
}
