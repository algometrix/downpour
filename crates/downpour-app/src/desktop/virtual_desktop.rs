//! Windows' virtual desktops.
//!
//! A window belongs to one of them, and restoring it leaves it there. Asked
//! to show itself from another desktop, the app would open out of sight, so
//! the window moves to the desktop the user is on first.

use std::io;

use windows::core::GUID;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

use super::com::{Apartment, ComApartment, ComError};
use crate::platform::MainWindow;

/// Where Explorer keeps the current desktop's ID on Windows 11. The
/// documented interface tells whether a window is on the current desktop, but
/// not which one that is.
const DESKTOPS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops";
/// Many Windows 10 builds keep it per sign-in session, below this key.
const SESSIONS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo";
const CURRENT_DESKTOP_VALUE: &str = "CurrentVirtualDesktop";

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("read the current virtual desktop: {0}")]
    CurrentDesktop(io::Error),
    #[error("the current virtual desktop's ID has {0} bytes instead of 16")]
    DesktopId(usize),
    #[error(transparent)]
    Com(#[from] ComError),
    #[error("virtual desktops: {0}")]
    Windows(#[from] windows::core::Error),
}

/// Whether the window had to move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    AlreadyThere,
    Moved,
}

/// Moves this process's `window` to the desktop the user is on.
pub fn bring_to_current(window: MainWindow) -> Result<Placement, MoveError> {
    let hwnd = HWND(window.hwnd());
    let _apartment = ComApartment::enter(Apartment::SingleThreaded)?;
    // SAFETY: plain COM calls inside the apartment entered above, on a live
    // window of this process; `desktops` drops before the apartment is left.
    unsafe {
        let desktops: IVirtualDesktopManager =
            CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_INPROC_SERVER)?;
        if desktops.IsWindowOnCurrentVirtualDesktop(hwnd)?.as_bool() {
            return Ok(Placement::AlreadyThere);
        }
        desktops.MoveWindowToDesktop(hwnd, &current_desktop()?)?;
    }
    Ok(Placement::Moved)
}

fn current_desktop() -> Result<GUID, MoveError> {
    let id = match current_desktop_in(DESKTOPS_KEY) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => session_id().and_then(|session| {
            current_desktop_in(&format!(r"{SESSIONS_KEY}\{session}\VirtualDesktops"))
        }),
        found => found,
    }
    .map_err(MoveError::CurrentDesktop)?;
    guid_from_bytes(&id).ok_or(MoveError::DesktopId(id.len()))
}

fn current_desktop_in(key: &str) -> io::Result<Vec<u8>> {
    let value = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(key)?
        .get_raw_value(CURRENT_DESKTOP_VALUE)?;
    Ok(value.bytes)
}

/// The sign-in session this process runs in.
fn session_id() -> io::Result<u32> {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut session = 0;
    // SAFETY: `session` outlives the call, which writes only to it.
    let found = unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
    if found == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

/// A GUID as Windows stores it: its first three fields are little-endian.
fn guid_from_bytes(bytes: &[u8]) -> Option<GUID> {
    let bytes: [u8; 16] = bytes.try_into().ok()?;
    let [a, b, c, d, e, f, g, h, rest @ ..] = bytes;
    Some(GUID::from_values(
        u32::from_le_bytes([a, b, c, d]),
        u16::from_le_bytes([e, f]),
        u16::from_le_bytes([g, h]),
        rest,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform;

    #[test]
    fn a_desktop_id_is_read_in_windows_byte_order() {
        let bytes = [
            0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD,
            0xEE, 0xFF,
        ];
        assert_eq!(
            guid_from_bytes(&bytes),
            Some(GUID::from_u128(0x00112233_4455_6677_8899_AABBCCDDEEFF))
        );
        assert_eq!(guid_from_bytes(&bytes[..15]), None);
    }

    /// A desktop the user is not on.
    fn another_desktop() -> GUID {
        let current = current_desktop().unwrap();
        let ids = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(DESKTOPS_KEY)
            .and_then(|key| key.get_raw_value("VirtualDesktopIDs"))
            .unwrap()
            .bytes;
        ids.chunks(16)
            .filter_map(guid_from_bytes)
            .find(|id| *id != current)
            .expect("a second virtual desktop")
    }

    /// An off-screen window of the test's own that never takes the focus.
    struct TestWindow(windows_sys::Win32::Foundation::HWND);

    impl TestWindow {
        fn on(desktop: &GUID) -> TestWindow {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, ShowWindow, SW_SHOWNOACTIVATE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
                WS_OVERLAPPEDWINDOW,
            };
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            // SAFETY: creates and shows a window of a system class, named by
            // a NUL-terminated string.
            let window = TestWindow(unsafe {
                CreateWindowExW(
                    WS_EX_APPWINDOW | WS_EX_NOACTIVATE,
                    class.as_ptr(),
                    class.as_ptr(),
                    WS_OVERLAPPEDWINDOW,
                    -20000,
                    -20000,
                    300,
                    200,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            });
            assert!(!window.0.is_null());
            // SAFETY: the window was just created by this thread.
            unsafe { ShowWindow(window.0, SW_SHOWNOACTIVATE) };
            // Explorer learns of a new window a moment later.
            std::thread::sleep(std::time::Duration::from_millis(500));
            // SAFETY: as above, inside the test's COM apartment.
            unsafe { desktops().MoveWindowToDesktop(HWND(window.0), desktop) }.unwrap();
            assert!(!window.is_on_current_desktop());
            window
        }

        fn native(&self) -> MainWindow {
            MainWindow::for_test(self.0)
        }

        fn is_on_current_desktop(&self) -> bool {
            // SAFETY: the window lives until `drop`.
            unsafe { desktops().IsWindowOnCurrentVirtualDesktop(HWND(self.0)) }
                .unwrap()
                .as_bool()
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: destroys this thread's own window, once.
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
        }
    }

    fn desktops() -> IVirtualDesktopManager {
        // SAFETY: plain COM object creation; the test entered an apartment.
        unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_INPROC_SERVER) }.unwrap()
    }

    /// Run with `DOWNPOUR_SCREENSHOT` set, so showing the window takes no focus:
    /// `cargo test -p downpour-app virtual_desktop -- --ignored`.
    #[test]
    #[ignore = "needs a desktop session with two virtual desktops"]
    fn a_window_left_on_another_desktop_opens_on_the_current_one() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsIconic, ShowWindow, SW_SHOWMINNOACTIVE,
        };
        assert!(!platform::may_take_focus(), "set DOWNPOUR_SCREENSHOT first");
        let _apartment = ComApartment::enter(Apartment::SingleThreaded).unwrap();
        let elsewhere = another_desktop();
        // SAFETY: the window belongs to this thread and is alive.
        let minimize = |window: &TestWindow| unsafe {
            ShowWindow(window.0, SW_SHOWMINNOACTIVE);
        };
        let hide_to_tray = |window: &TestWindow| {
            platform::minimize_to_tray_native(window.native());
        };
        for (state, leave) in [
            ("minimized", &minimize as &dyn Fn(&TestWindow)),
            ("in the tray", &hide_to_tray),
        ] {
            let window = TestWindow::on(&elsewhere);
            leave(&window);
            platform::show_native(window.native());
            std::thread::sleep(std::time::Duration::from_millis(500));
            assert!(window.is_on_current_desktop(), "{state}");
            // SAFETY: as above.
            assert_eq!(unsafe { IsIconic(window.0) }, 0, "{state}");
        }
    }

    /// As when a second copy asks over IPC.
    #[test]
    #[ignore = "needs a desktop session with two virtual desktops"]
    fn another_thread_can_bring_the_window() {
        let _apartment = ComApartment::enter(Apartment::SingleThreaded).unwrap();
        let window = TestWindow::on(&another_desktop());
        let native = window.native();
        let bring = move || bring_to_current(native).unwrap();
        assert_eq!(std::thread::spawn(bring).join().unwrap(), Placement::Moved);
        assert_eq!(bring(), Placement::AlreadyThere);
    }
}
