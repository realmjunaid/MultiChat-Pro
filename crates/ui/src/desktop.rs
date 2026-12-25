//! The few Windows calls the app needs beside Slint.

use std::{
    ffi::c_void,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    ptr::{null, null_mut},
};

type Handle = *mut c_void;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetForegroundWindow() -> Handle;
    fn GetWindowThreadProcessId(window: Handle, process: *mut u32) -> u32;
    fn IsWindowVisible(window: Handle) -> i32;
    fn IsIconic(window: Handle) -> i32;
    fn SetForegroundWindow(window: Handle) -> i32;
    fn FindWindowW(class: *const u16, title: *const u16) -> Handle;
    fn AllowSetForegroundWindow(process: u32) -> i32;
    fn SystemParametersInfoW(action: u32, number: u32, value: *mut c_void, flags: u32) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        window: Handle,
        verb: *const u16,
        file: *const u16,
        parameters: *const u16,
        folder: *const u16,
        show: i32,
    ) -> Handle;
}

/// `DATA_BLOB`
#[repr(C)]
struct Blob {
    len: u32,
    data: *mut u8,
}

type Crypt = unsafe extern "system" fn(
    *const Blob,
    *const c_void,
    *const c_void,
    *const c_void,
    *const c_void,
    u32,
    *mut Blob,
) -> i32;

#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptProtectData(
        input: *const Blob,
        description: *const c_void,
        entropy: *const c_void,
        reserved: *const c_void,
        prompt: *const c_void,
        flags: u32,
        output: *mut Blob,
    ) -> i32;
    fn CryptUnprotectData(
        input: *const Blob,
        description: *const c_void,
        entropy: *const c_void,
        reserved: *const c_void,
        prompt: *const c_void,
        flags: u32,
        output: *mut Blob,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn CreateEventW(security: *const c_void, manual: i32, set: i32, name: *const u16) -> Handle;
    fn SetEvent(event: Handle) -> i32;
    fn WaitForSingleObject(object: Handle, milliseconds: u32) -> u32;
}

const ANY_PROCESS: u32 = u32::MAX;
const FOREVER: u32 = u32::MAX;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn process_of(window: Handle) -> u32 {
    let mut process = 0;
    // SAFETY: accepts any window handle, null included, and `process` outlives the call.
    unsafe { GetWindowThreadProcessId(window, &mut process) };
    process
}

/// Whether the window the user works in is a visible one of this process.
/// The tray menu belongs to a hidden window, so it does not count.
pub fn in_front() -> bool {
    // SAFETY: these calls accept any window handle, null included.
    unsafe {
        let window = GetForegroundWindow();
        process_of(window) == std::process::id() && IsWindowVisible(window) != 0 && IsIconic(window) == 0
    }
}

/// Asks Windows to put this process's window with the title in front.
pub fn bring_to_front(title: &str) {
    let title = wide(title);
    // SAFETY: `title` ends with a zero and outlives the call; a stale handle only makes it fail.
    unsafe {
        let window = FindWindowW(null(), title.as_ptr());
        if process_of(window) == std::process::id() {
            SetForegroundWindow(window);
        }
    }
}

/// Whether "Animation effects" is on in the Windows settings.
pub fn animations() -> bool {
    const GET_CLIENT_AREA_ANIMATION: u32 = 0x1042;
    let mut on = 1_i32;
    // SAFETY: this action writes one `BOOL`, and `on` outlives the call. It stays as it is on failure.
    unsafe { SystemParametersInfoW(GET_CLIENT_AREA_ANIMATION, 0, (&raw mut on).cast(), 0) };
    on != 0
}

/// Encrypts for the current Windows user, so that a copied file is of no use elsewhere.
pub fn protect(secret: &[u8]) -> Option<Vec<u8>> {
    crypt(CryptProtectData, secret)
}

/// Undoes `protect`; `None` for another user's or a damaged file.
pub fn unprotect(sealed: &[u8]) -> Option<Vec<u8>> {
    crypt(CryptUnprotectData, sealed)
}

fn crypt(work: Crypt, input: &[u8]) -> Option<Vec<u8>> {
    const NO_DIALOG: u32 = 1;
    let input = Blob { len: input.len().try_into().ok()?, data: input.as_ptr().cast_mut() };
    let mut output = Blob { len: 0, data: null_mut() };
    // SAFETY: `input` describes a live slice that is only read. On success Windows fills `output`
    // with memory that is ours to copy and then free.
    unsafe {
        if work(&input, null(), null(), null(), null(), NO_DIALOG, &mut output) == 0 || output.data.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(output.data, output.len as usize).to_vec();
        LocalFree(output.data.cast());
        Some(bytes)
    }
}

/// Opens a web page in the user's browser. Anything but https is ignored.
pub fn open_link(url: &str) {
    if url.starts_with("https://") {
        let (verb, url) = (wide("open"), wide(url));
        const SHOW_NORMAL: i32 = 1;
        // SAFETY: both texts end with a zero and outlive the call; the rest may be null.
        unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), url.as_ptr(), null(), null(), SHOW_NORMAL) };
    }
}

/// A named signal between two starts of the app on the same data folder.
pub struct Summons(Handle);

// SAFETY: an event handle may be used from any thread.
unsafe impl Send for Summons {}

impl Summons {
    pub fn new(root: &Path) -> Option<Self> {
        let mut hasher = DefaultHasher::new();
        std::fs::canonicalize(root).ok()?.hash(&mut hasher);
        let name = wide(&format!("Local\\MultiChatPro-{:016x}", hasher.finish()));
        // SAFETY: `name` ends with a zero and outlives the call. Opens the event if it exists.
        let event = unsafe { CreateEventW(null(), 0, 0, name.as_ptr()) };
        (!event.is_null()).then_some(Self(event))
    }

    /// Asks the running app to show itself.
    pub fn call(&self) {
        // SAFETY: the handle is a live event. The user started this process, so it may pass on
        // the right to come to the front.
        unsafe {
            AllowSetForegroundWindow(ANY_PROCESS);
            SetEvent(self.0);
        }
    }

    /// Waits for the next call. False when waiting is not possible.
    pub fn wait(&self) -> bool {
        // SAFETY: the handle is a live event.
        unsafe { WaitForSingleObject(self.0, FOREVER) == 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_data_comes_back_and_damage_is_noticed() {
        let mut sealed = protect(b"secret").unwrap();
        assert!(!sealed.windows(6).any(|part| part == b"secret"));
        assert_eq!(unprotect(&sealed).unwrap(), b"secret");
        *sealed.last_mut().unwrap() ^= 1;
        assert!(unprotect(&sealed).is_none());
    }

    #[test]
    fn a_second_start_reaches_the_first_on_the_same_folder() {
        let root = tempfile::tempdir().unwrap();
        let first = Summons::new(root.path()).unwrap();
        // Windows remembers the call, so the order does not matter.
        Summons::new(root.path()).unwrap().call();
        assert!(first.wait());
    }
}
