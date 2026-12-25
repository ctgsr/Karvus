//! Tells synths that know MTS-ESP the song's tuning, through the library its installer puts
//! on the system (nothing of it comes with Karvus). Karvus is the "master" of the session.

use libloading::Library;
use parking_lot::Mutex;
use std::ffi::{c_void, CString};
use std::path::PathBuf;

struct Master {
    lib: Library,
    /// The table it was told last, in semitones.
    told: Option<[f64; 128]>,
}

static MASTER: Mutex<Option<Master>> = Mutex::new(None);

fn path() -> Option<PathBuf> {
    // (for tests: a library of one's own)
    if let Some(p) = std::env::var_os("KARVUS_MTS_LIB") {
        return Some(p.into());
    }
    #[cfg(windows)]
    let p = PathBuf::from(std::env::var_os("CommonProgramFiles")?).join("MTS-ESP").join("LIBMTS.dll");
    #[cfg(not(windows))]
    let p = PathBuf::from("/usr/local/lib/libMTS.so");
    p.is_file().then_some(p)
}

pub fn installed() -> bool {
    path().is_some()
}

macro_rules! call {
    ($lib:expr, $name:literal, fn($($t:ty),*) $(-> $r:ty)?, $($a:expr),*) => {
        // SAFETY: names and types are those of the library's own header
        unsafe { $lib.get::<unsafe extern "C" fn($($t),*) $(-> $r)?>($name).ok().map(|f| f($($a),*)) }
    };
}

/// Tells the tuning of all keys (in semitones, 69 = 440 Hz), or leaves with None. UI thread.
pub fn tell(keys: Option<(&[f64; 128], &str)>) -> Result<(), String> {
    let mut m = MASTER.lock();
    let Some((keys, name)) = keys else {
        if let Some(m) = m.take() {
            call!(m.lib, b"MTS_DeregisterMaster\0", fn(),);
        }
        return Ok(());
    };
    if m.is_none() {
        let p = path().ok_or("MTS-ESP isn't installed: synths need its library")?;
        // SAFETY: a library the user installed for this, at the place its installer uses
        let lib = unsafe { Library::new(&p) }.map_err(|e| e.to_string())?;
        if call!(lib, b"MTS_HasMaster\0", fn() -> bool,) == Some(true) {
            return Err("another program or plugin sets the MTS-ESP tuning".into());
        }
        call!(lib, b"MTS_RegisterMaster\0", fn(*mut c_void), std::ptr::null_mut()).ok_or("this MTS-ESP library can't be used")?;
        *m = Some(Master { lib, told: None });
    }
    let Some(m) = m.as_mut().filter(|m| m.told.as_ref() != Some(keys)) else { return Ok(()) };
    let hz = keys.map(|k| 440.0 * ((k - 69.0) / 12.0).exp2());
    call!(m.lib, b"MTS_SetNoteTunings\0", fn(*const f64), hz.as_ptr());
    if let Ok(n) = CString::new(name) {
        call!(m.lib, b"MTS_SetScaleName\0", fn(*const std::ffi::c_char), n.as_ptr());
    }
    m.told = Some(*keys);
    Ok(())
}

/// Is Karvus telling a tuning?
pub fn on() -> bool {
    MASTER.lock().is_some()
}

/// How many synths listen.
#[cfg(all(test, target_os = "linux"))]
fn clients() -> Option<i32> {
    MASTER.lock().as_ref().and_then(|m| call!(m.lib, b"MTS_GetNumClients\0", fn() -> std::ffi::c_int,))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    /// Against a stand-in for the library (made with the C compiler that builds Karvus).
    #[test]
    fn tells_the_library() {
        let dir = std::env::temp_dir().join(format!("karvus_mts_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (c, so) = (dir.join("m.c"), dir.join("m.so"));
        std::fs::write(&c, "#include <stdbool.h>\nstatic bool on; double hz[128];\nvoid MTS_RegisterMaster(void*p){on=true;}\nvoid MTS_DeregisterMaster(void){on=false;}\nbool MTS_HasMaster(void){return on;}\nvoid MTS_SetNoteTunings(const double*f){for(int i=0;i<128;i++)hz[i]=f[i];}\nvoid MTS_SetScaleName(const char*n){}\nint MTS_GetNumClients(void){return (int)hz[69];}\n").unwrap();
        let cc = std::env::var("CC").unwrap_or("cc".into());
        if !std::process::Command::new(cc).args(["-shared", "-fPIC", "-o"]).arg(&so).arg(&c).status().is_ok_and(|s| s.success()) {
            eprintln!("no C compiler: skipped");
            return;
        }
        // SAFETY: only `path` reads it
        unsafe { std::env::set_var("KARVUS_MTS_LIB", &so) };
        let keys = std::array::from_fn(|k| k as f64 + 12.0);
        super::tell(Some((&keys, "up"))).unwrap();
        assert!(super::on() && super::clients() == Some(880));
        super::tell(None).unwrap();
        assert!(!super::on());
        unsafe { std::env::remove_var("KARVUS_MTS_LIB") };
        let _ = std::fs::remove_dir_all(&dir);
    }
}
