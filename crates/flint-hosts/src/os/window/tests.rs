use super::platform;
use std::{ptr::null_mut, sync::Mutex};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        HiDpi::{
            AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_UNAWARE,
            GetThreadDpiAwarenessContext, SetThreadDpiAwarenessContext,
        },
        WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, IsIconic, SW_SHOWMINNOACTIVE, ShowWindow, WS_OVERLAPPEDWINDOW, WS_POPUP,
        },
    },
};

static WINDOW_TEST_LOCK: Mutex<()> = Mutex::new(());

struct TestWindow(HWND);

impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

struct RestoreDpi(isize);

impl Drop for RestoreDpi {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                SetThreadDpiAwarenessContext(self.0 as _);
            }
        }
    }
}

#[test]
fn per_monitor_dpi_guard_switches_awareness_and_restores_previous_context() {
    let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE) };
    let _restore = RestoreDpi(previous as isize);
    assert_ne!(
        unsafe { AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), DPI_AWARENESS_CONTEXT_UNAWARE) },
        0
    );
    {
        let _guard = platform::PerMonitorDpi::enter();
        assert_ne!(
            unsafe {
                AreDpiAwarenessContextsEqual(
                    GetThreadDpiAwarenessContext(),
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                )
            },
            0
        );
    }
    assert_ne!(
        unsafe { AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), DPI_AWARENESS_CONTEXT_UNAWARE) },
        0
    );
}

#[test]
fn minimized_window_reports_why_capture_is_unavailable_without_restoring_it() {
    let _lock = WINDOW_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let window = TestWindow(unsafe {
        CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            windows_sys::w!("Flint preview fixture"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            640,
            480,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        )
    });
    assert!(!window.0.is_null());
    unsafe {
        ShowWindow(window.0, SW_SHOWMINNOACTIVE);
    }
    assert_ne!(unsafe { IsIconic(window.0) }, 0);
    let info = platform::window_info(std::process::id()).unwrap();
    assert_eq!(info.title, "Flint preview fixture");
    assert!(info.minimized);
    assert!(
        platform::capture(std::process::id())
            .unwrap_err()
            .to_string()
            .to_lowercase()
            .contains("minimized")
    );
    assert_ne!(unsafe { IsIconic(window.0) }, 0);
}

#[test]
fn window_bounds_returns_physical_pixels_from_dpi_unaware_thread() {
    let _lock = WINDOW_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let _restore = RestoreDpi(previous as isize);
    let window = TestWindow(unsafe {
        CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            windows_sys::w!("Flint DPI bounds fixture"),
            WS_POPUP,
            0,
            0,
            320,
            240,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        )
    });
    assert!(!window.0.is_null());
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
    }
    let dpi = platform::PerMonitorDpi::enter();
    assert_eq!(platform::window_bounds(&dpi, window.0).unwrap(), (320, 240));
}
