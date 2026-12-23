//! Plugin states as other programs store them: `.vstpreset` (VST3), `.fxp` / `.fxb` (VST2)
//! and `.clap-preset`. The layouts are the published ones; the CLAP one follows DawVert's
//! objects/file/preset_clap.py (SPDX-FileCopyrightText: 2024 SatyrDiamond, GPL-3.0-or-later).

/// A saved plugin state.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Component and controller state.
    Vst3(Vec<u8>, Vec<u8>),
    /// A VST2 chunk: of the whole bank, or of one program.
    Vst2 { chunk: Vec<u8>, bank: bool },
    /// Parameter values 0..1 (VST2 plugins without chunks).
    Values(Vec<f32>),
    Clap(Vec<u8>),
}

fn u32_be(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}
fn i64_le(d: &[u8], at: usize) -> Option<usize> {
    usize::try_from(i64::from_le_bytes(d.get(at..at.checked_add(8)?)?.try_into().ok()?)).ok()
}
fn part(d: &[u8], at: usize, len: usize) -> Option<&[u8]> {
    d.get(at..at.checked_add(len)?)
}

/// Read a `.vstpreset`: the class id (32 hex digits, lower case) and the state.
pub fn read_vstpreset(d: &[u8]) -> Option<(String, State)> {
    if d.get(..4)? != b"VST3" {
        return None;
    }
    let id = String::from_utf8_lossy(d.get(8..40)?).to_lowercase();
    let list = i64_le(d, 40)?;
    if part(d, list, 4)? != b"List" {
        return None;
    }
    let n = u32::from_le_bytes(part(d, list + 4, 4)?.try_into().ok()?).min(128) as usize;
    let (mut comp, mut ctrl) = (None, Vec::new());
    for i in 0..n {
        let e = part(d, list + 8 + i * 20, 20)?;
        let body = part(d, i64_le(e, 4)?, i64_le(e, 12)?)?;
        match &e[..4] {
            b"Comp" => comp = Some(body.to_vec()),
            b"Cont" => ctrl = body.to_vec(),
            _ => {}
        }
    }
    Some((id, State::Vst3(comp?, ctrl)))
}

pub fn write_vstpreset(class_id: &str, comp: &[u8], ctrl: &[u8]) -> Vec<u8> {
    let mut o = b"VST3".to_vec();
    o.extend(1u32.to_le_bytes());
    o.extend(format!("{:0<32.32}", class_id.to_uppercase()).into_bytes());
    let list = 48 + comp.len() + ctrl.len();
    o.extend((list as i64).to_le_bytes());
    o.extend_from_slice(comp);
    o.extend_from_slice(ctrl);
    o.extend(b"List");
    let parts = [(b"Comp", 48, comp.len()), (b"Cont", 48 + comp.len(), ctrl.len())];
    let parts = &parts[..if ctrl.is_empty() { 1 } else { 2 }];
    o.extend((parts.len() as u32).to_le_bytes());
    for (id, at, len) in parts {
        o.extend(*id);
        o.extend((*at as i64).to_le_bytes());
        o.extend((*len as i64).to_le_bytes());
    }
    o
}

/// Read an `.fxp` / `.fxb`.
pub fn read_fx(d: &[u8]) -> Option<State> {
    if d.get(..4)? != b"CcnK" {
        return None;
    }
    let chunk = |at: usize| part(d, at + 4, u32_be(d, at)? as usize).map(|c| c.to_vec());
    match d.get(8..12)? {
        b"FPCh" => Some(State::Vst2 { chunk: chunk(56)?, bank: false }),
        b"FBCh" => Some(State::Vst2 { chunk: chunk(156)?, bank: true }),
        b"FxCk" => program(d),
        b"FxBk" => {
            // a bank of programs: the current one
            let cur = u32_be(d, 28).unwrap_or(0);
            let mut at = 156usize;
            for i in 0..=cur.min(4096) {
                let len = u32_be(d, at + 4)? as usize + 8;
                if i == cur {
                    return program(part(d, at, len)?);
                }
                at = at.checked_add(len)?;
            }
            None
        }
        _ => None,
    }
}

fn program(d: &[u8]) -> Option<State> {
    if d.get(8..12)? != b"FxCk" {
        return None;
    }
    let n = u32_be(d, 24)? as usize;
    let v = part(d, 56, n.checked_mul(4)?)?;
    Some(State::Values(v.as_chunks::<4>().0.iter().map(|b| f32::from_be_bytes(*b)).collect()))
}

/// Write a chunk as an `.fxb`.
pub fn write_fxb(id: i32, version: i32, chunk: &[u8]) -> Vec<u8> {
    let mut o = b"CcnK".to_vec();
    o.extend((152 + chunk.len() as u32).to_be_bytes());
    o.extend(b"FBCh");
    for v in [2, id, version, 1] {
        o.extend(v.to_be_bytes());
    }
    o.extend([0u8; 128]);
    o.extend((chunk.len() as u32).to_be_bytes());
    o.extend_from_slice(chunk);
    o
}

/// Read a `.clap-preset`: with the "clap" header and the plugin's id, or the bare state.
pub fn read_clap(d: &[u8]) -> State {
    let body = || {
        if d.get(..4)? != b"clap" {
            return None;
        }
        // (the length's byte order differs between writers)
        let raw: [u8; 4] = d.get(4..8)?.try_into().ok()?;
        let n = u32::from_be_bytes(raw).min(u32::from_le_bytes(raw)) as usize;
        part(d, 8, n).filter(|id| n < 256 && id.iter().all(|c| c.is_ascii_graphic()))?;
        d.get(8 + n..)
    };
    State::Clap(body().unwrap_or(d).to_vec())
}

pub fn write_clap(id: &str, state: &[u8]) -> Vec<u8> {
    let mut o = b"clap".to_vec();
    o.extend((id.len() as u32).to_be_bytes());
    o.extend(id.bytes());
    o.extend_from_slice(state);
    o
}

/// A VST3 class id as Karvus stores it (the bytes in memory) to or from the way it is
/// written everywhere else. They only differ on Windows, where the first eight bytes are
/// numbers; the swap is its own inverse.
pub fn vst3_id(id: &str) -> String {
    let id: String = id.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_lowercase();
    if !cfg!(windows) || id.len() != 32 {
        return id;
    }
    let b = |i: usize| &id[i * 2..i * 2 + 2];
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    order.iter().map(|i| b(*i)).collect()
}

/// Bytes written as hex text, with any white space in it.
pub fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 2);
    let mut hi = None;
    for c in s.chars().filter(|c| !c.is_whitespace()) {
        let v = c.to_digit(16)? as u8;
        match hi.take() {
            Some(h) => out.push(h << 4 | v),
            None => hi = Some(v),
        }
    }
    hi.is_none().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip() {
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(read_vstpreset(&write_vstpreset(id, b"component", b"ctrl")), Some((id.into(), State::Vst3(b"component".to_vec(), b"ctrl".to_vec()))));
        assert_eq!(read_vstpreset(&write_vstpreset(id, b"c", b"")), Some((id.into(), State::Vst3(b"c".to_vec(), Vec::new()))));
        assert_eq!(read_fx(&write_fxb(7, 1, b"chunk")), Some(State::Vst2 { chunk: b"chunk".to_vec(), bank: true }));
        assert_eq!(read_clap(&write_clap("org.x.y", b"state")), State::Clap(b"state".to_vec()));
        assert_eq!(read_clap(b"plain"), State::Clap(b"plain".to_vec()));
        assert_eq!(vst3_id(&vst3_id(id)), id);
        assert_eq!(hex_bytes(" 0A fF\n01 "), Some(vec![10, 255, 1]));
        assert_eq!(hex_bytes("0"), None);
        assert_eq!(hex_bytes("0g"), None);
        let mut fxp = b"CcnK\0\0\0\0FxCk".to_vec();
        for v in [1u32, 5, 1, 2] {
            fxp.extend(v.to_be_bytes());
        }
        fxp.extend([0u8; 28]);
        fxp.extend(0.25f32.to_be_bytes());
        fxp.extend(1.0f32.to_be_bytes());
        assert_eq!(read_fx(&fxp), Some(State::Values(vec![0.25, 1.0])));
    }

    /// Cut-off and lying files are refused, not read past their end.
    #[test]
    fn broken_states() {
        let good = [write_vstpreset("00", b"component", b"ctrl"), write_fxb(7, 1, b"chunk"), write_clap("a.b", b"s")];
        for g in &good {
            for n in 0..g.len() {
                let _ = (read_vstpreset(&g[..n]), read_fx(&g[..n]), read_clap(&g[..n]));
            }
            for i in 0..g.len() {
                let mut b = g.clone();
                b[i] = 0xff;
                let _ = (read_vstpreset(&b), read_fx(&b), read_clap(&b));
            }
        }
    }
}
