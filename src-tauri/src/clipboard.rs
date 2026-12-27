#[cfg(target_os = "linux")]
use crate::updater::strip_linux_compat_env;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
fn read_clipboard_command(bin: &str, args: &[&str]) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(bin);
    #[cfg(target_os = "linux")]
    strip_linux_compat_env(&mut cmd);
    let mut child = cmd
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    // Drain stdout concurrently while waiting so large clipboards never deadlock the kernel pipe buffer.
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut limited = stdout.take(16 * 1024);
        let _ = limited.read_to_end(&mut buf);
        // Drain remaining bytes briefly or drop stdout so child receives SIGPIPE instead of blocking.
        buf
    });
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let buf = reader.join().unwrap_or_default();
                if !status.success() && buf.is_empty() {
                    return None;
                }
                return Some(String::from_utf8_lossy(&buf).chars().take(4096).collect());
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

#[cfg(unix)]
fn write_clipboard_command(bin: &str, args: &[&str], text: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(bin);
    #[cfg(target_os = "linux")]
    strip_linux_compat_env(&mut cmd);
    let Ok(mut child) = cmd
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let writer = child.stdin.take().map(|mut stdin| {
        let payload = text.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
        })
    });
    let deadline = std::time::Instant::now() + Duration::from_millis(600);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if let Some(handle) = writer {
                    let _ = handle.join();
                }
                return status.success();
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(handle) = writer {
                        let _ = handle.join();
                    }
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(handle) = writer {
                    let _ = handle.join();
                }
                return false;
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn write_clipboard_text_native(text: &str) -> bool {
    write_clipboard_command("/usr/bin/pbcopy", &[], text)
}

#[cfg(target_os = "windows")]
pub(crate) fn write_clipboard_text_native(text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut std::ffi::c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut std::ffi::c_void;
        fn GlobalLock(hmem: *mut std::ffi::c_void) -> *mut u16;
        fn GlobalUnlock(hmem: *mut std::ffi::c_void) -> i32;
        fn GlobalFree(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let ok = (|| {
            if EmptyClipboard() == 0 {
                return false;
            }
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if hmem.is_null() {
                return false;
            }
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                GlobalFree(hmem);
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                GlobalFree(hmem);
                return false;
            }
            true
        })();
        CloseClipboard();
        ok
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn write_clipboard_text_native(text: &str) -> bool {
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && write_clipboard_command("wl-copy", &[], text)
    {
        return true;
    }
    write_clipboard_command("xclip", &["-selection", "clipboard"], text)
        || write_clipboard_command("xsel", &["-b", "-i"], text)
}

#[cfg(target_os = "macos")]
pub(crate) fn read_clipboard_text_native() -> String {
    read_clipboard_command("/usr/bin/pbpaste", &[]).unwrap_or_default()
}

#[cfg(target_os = "windows")]
pub(crate) fn read_clipboard_text_native() -> String {
    const CF_UNICODETEXT: u32 = 13;
    const MAX_WCHARS: usize = 8192;
    extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut std::ffi::c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut std::ffi::c_void;
        fn GlobalLock(hmem: *mut std::ffi::c_void) -> *const u16;
        fn GlobalSize(hmem: *mut std::ffi::c_void) -> usize;
        fn GlobalUnlock(hmem: *mut std::ffi::c_void) -> i32;
    }
    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return String::new();
        }
        let _guard = ClipboardGuard;
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            return String::new();
        }
        let byte_size = GlobalSize(handle);
        let max_len = (byte_size / std::mem::size_of::<u16>()).min(MAX_WCHARS);
        if max_len == 0 {
            return String::new();
        }
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while len < max_len && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice).chars().take(4096).collect();
        GlobalUnlock(handle);
        text
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn read_clipboard_text_native() -> String {
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        if let Some(text) = read_clipboard_command("wl-paste", &["--no-newline", "--type", "text/plain"]) {
            return text;
        }
    }
    read_clipboard_command("xclip", &["-o", "-selection", "clipboard"])
        .or_else(|| read_clipboard_command("xsel", &["-ob"]))
        .unwrap_or_default()
}

