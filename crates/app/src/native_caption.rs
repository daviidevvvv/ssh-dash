use std::io;
use std::ptr::null_mut;

use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError, HWND};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, GetWindowLongW, LoadImageW, SendMessageW, SetWindowLongW, SetWindowPos,
    GWLP_HINSTANCE, GWL_STYLE, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_SETICON, WS_CAPTION,
};

fn hwnd(window: &Window) -> io::Result<HWND> {
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(io::Error::other("handle Win32 non disponibile"));
    };
    Ok(handle.hwnd.get() as HWND)
}

pub(crate) fn enable(window: &Window) -> io::Result<()> {
    apply(hwnd(window)?)
}

pub(crate) fn set_app_icon(window: &Window) -> io::Result<()> {
    let hwnd = hwnd(window)?;
    // Matches the icon group embedded by app.rc. LR_SHARED lets Windows own the handle.
    const APP_ICON: u16 = 1;
    // SAFETY: this is our own live window and APP_ICON is a Win32 integer resource ID.
    unsafe {
        let instance =
            GetWindowLongPtrW(hwnd, GWLP_HINSTANCE) as windows_sys::Win32::Foundation::HINSTANCE;
        if instance.is_null() {
            return Err(io::Error::last_os_error());
        }
        let icon = LoadImageW(
            instance,
            APP_ICON as usize as *const u16,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        );
        if icon.is_null() {
            return Err(io::Error::last_os_error());
        }
        for kind in [ICON_SMALL, ICON_BIG] {
            SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
        }
    }
    Ok(())
}

fn apply(hwnd: HWND) -> io::Result<()> {
    // GPUI 0.1.22 keeps WS_SYSMENU and the minimize/maximize boxes on a
    // normal window but omits WS_CAPTION. Enable the standard frame after
    // creation while retaining its size, position, and other window styles.
    // SAFETY: hwnd belongs to our window on this GUI thread.
    unsafe {
        SetLastError(0);
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        if style == 0 && GetLastError() != 0 {
            return Err(io::Error::last_os_error());
        }
        let caption = WS_CAPTION as i32;
        if style & caption == caption {
            return Ok(());
        }
        SetLastError(0);
        let previous = SetWindowLongW(hwnd, GWL_STYLE, style | caption);
        if previous == 0 && GetLastError() != 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        if SetWindowPos(hwnd, null_mut(), 0, 0, 0, 0, flags) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{apply, HWND};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongW, GetWindowRect,
        SendMessageW, SetWindowLongPtrW, GWLP_WNDPROC, GWL_STYLE, HTCAPTION, HTCLOSE, WM_NCHITTEST,
        WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU, WS_THICKFRAME,
    };

    struct TestWindow(HWND);

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: this is a fixture window created and owned by this thread.
            unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    fn restores_native_drag_and_close_regions() {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let style = WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;

        // SAFETY: all pointers are either null or point to valid arguments.
        let window = TestWindow(unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                style,
                100,
                100,
                500,
                300,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        });
        assert!(!window.0.is_null());
        // SAFETY: this window is ours and DefWindowProcW matches WNDPROC.
        assert_ne!(
            unsafe {
                SetWindowLongPtrW(window.0, GWLP_WNDPROC, DefWindowProcW as *const () as isize)
            },
            0
        );
        apply(window.0).unwrap();

        // SAFETY: window is alive for all these read-only native messages.
        let applied = unsafe { GetWindowLongW(window.0, GWL_STYLE) } as u32;
        assert_eq!(applied & (style | WS_CAPTION), style | WS_CAPTION);
        let mut rect = RECT::default();
        assert_ne!(unsafe { GetWindowRect(window.0, &mut rect) }, 0);
        let hit_test = |x: i32, y: i32| {
            let position = (x & 0xFFFF) as isize | (((y & 0xFFFF) as isize) << 16);
            unsafe { SendMessageW(window.0, WM_NCHITTEST, 0, position) }
        };
        let mut title_y = rect.top + 6..rect.top + 55;
        assert!(title_y
            .clone()
            .any(|y| hit_test(rect.left + 155, y) == HTCAPTION as isize));
        assert!(title_y.any(|y| {
            (rect.right - 50..rect.right - 6).any(|x| hit_test(x, y) == HTCLOSE as isize)
        }));
    }
}
