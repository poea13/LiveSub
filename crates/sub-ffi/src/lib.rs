//! Minimal C-ABI boundary for Android (JNI wrapper) and future Apple XCFramework shells.
//! Deliberately avoids Windows-specific crates and OpenSSL/native-tls dependencies.

use std::ffi::{c_char, c_float, CString};
use std::slice;
use std::sync::Mutex;
use sub_core::{EnergyVad, SubtitleStabilizer, VadConfig};

static VERSION: &[u8] = b"0.1.0\0";

pub struct LiveSubHandle {
    vad: Mutex<EnergyVad>,
    stabilizer: Mutex<SubtitleStabilizer>,
    pending_segments: Mutex<u64>,
}

#[no_mangle]
pub extern "C" fn livesub_version() -> *const c_char {
    VERSION.as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn livesub_sync_default_port() -> u16 {
    sub_sync::DEFAULT_SYNC_PORT
}

#[no_mangle]
pub extern "C" fn livesub_handle_create() -> *mut LiveSubHandle {
    let handle = Box::new(LiveSubHandle {
        vad: Mutex::new(EnergyVad::new(VadConfig::default())),
        stabilizer: Mutex::new(SubtitleStabilizer::new("ready")),
        pending_segments: Mutex::new(0),
    });
    Box::into_raw(handle)
}

#[no_mangle]
pub unsafe extern "C" fn livesub_handle_push_pcm_f32(
    handle: *mut LiveSubHandle,
    samples: *const c_float,
    len: usize,
) -> i32 {
    if handle.is_null() || samples.is_null() || len == 0 {
        return 0;
    }
    let h = &*handle;
    let slice = slice::from_raw_parts(samples, len);
    let segs = match h.vad.lock() {
        Ok(mut vad) => vad.push_samples(slice),
        Err(_) => return -1,
    };
    let count = segs.len() as i32;
    if count > 0 {
        if let Ok(mut pending) = h.pending_segments.lock() {
            *pending += count as u64;
        }
    }
    count
}

#[no_mangle]
pub unsafe extern "C" fn livesub_handle_poll_snapshot_json(
    handle: *mut LiveSubHandle,
) -> *mut c_char {
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    let h = &*handle;
    let snap = match h.stabilizer.lock() {
        Ok(st) => st.snapshot(2),
        Err(_) => return std::ptr::null_mut(),
    };
    let pending = h.pending_segments.lock().map(|g| *g).unwrap_or(0);
    let payload = serde_json::json!({
        "status": snap.status_line,
        "draft_source": snap.draft_source,
        "draft_translated": snap.draft_translated,
        "pending_segments": pending,
        "recent_count": snap.recent_final.len(),
    });
    match CString::new(payload.to_string()) {
        Ok(cs) => cs.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn livesub_handle_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        let _ = CString::from_raw(ptr);
    }
}

#[no_mangle]
pub unsafe extern "C" fn livesub_handle_destroy(handle: *mut LiveSubHandle) {
    if !handle.is_null() {
        let _ = Box::from_raw(handle);
    }
}
