//! Native Windows UTF-16 (`CF_UNICODETEXT`) clipboard helper with retry handling.

#[cfg(windows)]
pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    use std::ffi::c_void;
    use std::time::Duration;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;

    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0);
    let byte_len = utf16.len() * std::mem::size_of::<u16>();

    let mut opened = false;
    for attempt in 0..3 {
        if unsafe { OpenClipboard(HWND(std::ptr::null_mut::<c_void>())).is_ok() } {
            opened = true;
            break;
        }
        if attempt < 2 { std::thread::sleep(Duration::from_millis(3)); }
    }
    if !opened {
        return Err("OpenClipboard failed (clipboard busy)".to_string());
    }

    let result = unsafe {
        let res = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(hmem);
                return Err("GlobalLock failed".to_string());
            }
            std::ptr::copy_nonoverlapping(utf16.as_ptr() as *const u8, ptr as *mut u8, byte_len);
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.0)).is_err() {
                let _ = GlobalFree(hmem);
                return Err("SetClipboardData(CF_UNICODETEXT) failed".to_string());
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    };

    result
}

#[cfg(not(windows))]
pub fn copy_text_to_clipboard(_text: &str) -> Result<(), String> {
    Ok(())
}
