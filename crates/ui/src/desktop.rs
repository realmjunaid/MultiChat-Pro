//! The few Windows calls the app needs beside Slint.

use std::{
    ffi::c_void,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    ptr::null,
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
}

#[link(name = "kernel32")]
unsafe extern "system" {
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
    fn a_second_start_reaches_the_first_on_the_same_folder() {
        let root = tempfile::tempdir().unwrap();
        let first = Summons::new(root.path()).unwrap();
        // Windows remembers the call, so the order does not matter.
        Summons::new(root.path()).unwrap().call();
        assert!(first.wait());
    }
}
