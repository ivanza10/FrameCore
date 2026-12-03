use std::{cell::Cell, io, mem::size_of, ptr, slice, sync::mpsc, thread};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
            DeleteObject,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
                DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
                GetCursorPos, GetMessageW, GetWindowLongPtrW, HICON, ICONINFO, MF_STRING, MSG,
                PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
                SetForegroundWindow, SetWindowLongPtrW, TPM_NONOTIFY, TPM_RETURNCMD,
                TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY,
                WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
            },
        },
    },
    w,
};

const ICON_MESSAGE: u32 = WM_APP + 1;
const UPDATE_ICON: u32 = WM_APP + 2;
const SHOW: usize = 1;
const EXIT: usize = 2;

#[derive(Clone, Copy)]
pub enum Action {
    Open,
    Exit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Indicator {
    Off,
    Waiting,
    Active,
    Problem,
}

#[derive(Clone, Copy)]
pub struct StatusHandle(isize);

impl StatusHandle {
    pub fn set(self, indicator: Indicator) {
        // The tray thread owns the HWND and updates the icon when it receives this message.
        unsafe { PostMessageW(self.0 as HWND, UPDATE_ICON, indicator as usize, 0) };
    }
}

pub struct Tray(isize);

impl Tray {
    pub fn status_handle(&self) -> StatusHandle {
        StatusHandle(self.0)
    }

    pub fn new(notify: impl Fn(Action) + Send + 'static) -> io::Result<Self> {
        let (ready, result) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("framecore-tray".into())
            .spawn(move || {
                // The window, its callback data, and its message loop are owned by this thread.
                let (mut window, hwnd) = match Window::create(Box::new(notify)) {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = ready.send(Err(err));
                        return;
                    }
                };
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *window as *mut Window) as isize);
                }
                if ready.send(Ok(hwnd as isize)).is_ok() {
                    let mut message = MSG::default();
                    while unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) } > 0 {
                        unsafe {
                            TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                    }
                }
                // Remove the notification icon before the callback data is released.
                unsafe { Shell_NotifyIconW(NIM_DELETE, &window.icon_data()) };
            })?;
        result.recv().map_err(io::Error::other)?.map(Self)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let hwnd = self.0 as HWND;
        let icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        // Remove the notification from the shell before allowing this process to exit.
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &icon);
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        };
    }
}

struct Window {
    notify: Box<dyn Fn(Action) + Send>,
    hwnd: HWND,
    inactive_icon: TrayIcon,
    active_icon: TrayIcon,
    status: Cell<Indicator>,
    taskbar_created: u32,
}

impl Window {
    fn create(notify: Box<dyn Fn(Action) + Send>) -> io::Result<(Box<Self>, HWND)> {
        let inactive_icon = TrayIcon::new(false)?;
        let active_icon = TrayIcon::new(true)?;
        let module = unsafe { GetModuleHandleW(ptr::null()) };
        let class_name = w!("FrameCore.Tray.Window");
        let class = WNDCLASSW {
            hInstance: module,
            lpszClassName: class_name,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // A hidden top-level window receives Explorer's taskbar-recreation broadcast.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name,
                w!("FrameCore"),
                0,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                module,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let window = Box::new(Self {
            notify,
            hwnd,
            inactive_icon,
            active_icon,
            status: Cell::new(Indicator::Off),
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        });
        if unsafe { Shell_NotifyIconW(NIM_ADD, &window.icon_data()) } == 0 {
            unsafe { DestroyWindow(hwnd) };
            return Err(io::Error::other(
                "Windows не добавила значок FrameCore в трей.",
            ));
        }
        Ok((window, hwnd))
    }

    fn icon_data(&self) -> NOTIFYICONDATAW {
        let status = self.status.get();
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: ICON_MESSAGE,
            hIcon: if status == Indicator::Active {
                self.active_icon.0
            } else {
                self.inactive_icon.0
            },
            ..Default::default()
        };
        let tooltip = match status {
            Indicator::Off => "FrameCore · Booster выключен",
            Indicator::Waiting => "FrameCore · Booster ждёт игру",
            Indicator::Active => "FrameCore · Booster активен",
            Indicator::Problem => "FrameCore · Проверьте состояние Booster",
        };
        for (out, ch) in data.szTip.iter_mut().zip(tooltip.encode_utf16()) {
            *out = ch;
        }
        data
    }
}

struct TrayIcon(HICON);

impl TrayIcon {
    fn new(active: bool) -> io::Result<Self> {
        const SIDE: i32 = 32;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIDE,
                biHeight: -SIDE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = ptr::null_mut();
        // Allocate an aligned, top-down BGRA bitmap for this icon.
        let color = unsafe {
            CreateDIBSection(
                ptr::null_mut(),
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                ptr::null_mut(),
                0,
            )
        };
        if color.is_null() || bits.is_null() {
            if !color.is_null() {
                unsafe { DeleteObject(color) };
            }
            return Err(io::Error::last_os_error());
        }
        let pixels =
            unsafe { slice::from_raw_parts_mut(bits.cast::<u32>(), (SIDE * SIDE) as usize) };
        let mut mask = [0u8; 128];
        for y in 0..SIDE {
            for x in 0..SIDE {
                let badge = (x - 24).pow(2) + (y - 24).pow(2);
                let body = (x - 14).pow(2) + (y - 14).pow(2);
                let pulse = (5..=23).contains(&x)
                    && (y
                        - (if x < 11 {
                            15
                        } else if x < 16 {
                            24 - x
                        } else {
                            14
                        }))
                    .abs()
                        <= 1;
                let pixel = if active && badge <= 30 {
                    if badge <= 18 { 0xff4bdf82 } else { 0xff123044 }
                } else if body <= 157 {
                    if pulse { 0xffe6f4ff } else { 0xff245d8c }
                } else {
                    0
                };
                pixels[(y * SIDE + x) as usize] = pixel;
                if pixel == 0 {
                    let byte = ((SIDE - 1 - y) * 4 + x / 8) as usize;
                    mask[byte] |= 0x80 >> (x % 8);
                }
            }
        }
        // The monochrome mask has 4 bytes for each row, and CreateIconIndirect copies both bitmaps.
        let hmask = unsafe { CreateBitmap(SIDE, SIDE, 1, 1, mask.as_ptr().cast()) };
        let icon = if hmask.is_null() {
            ptr::null_mut()
        } else {
            let description = ICONINFO {
                fIcon: 1,
                hbmMask: hmask,
                hbmColor: color,
                ..Default::default()
            };
            unsafe { CreateIconIndirect(&description) }
        };
        let error = io::Error::last_os_error();
        unsafe {
            DeleteObject(color);
            if !hmask.is_null() {
                DeleteObject(hmask);
            }
        }
        if icon.is_null() {
            Err(error)
        } else {
            Ok(Self(icon))
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe { DestroyIcon(self.0) };
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // The owner assigns this pointer before entering the message loop and keeps it alive until exit.
    let window = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Window;
    if let Some(window) = unsafe { window.as_ref() } {
        if window.taskbar_created != 0 && message == window.taskbar_created {
            unsafe { Shell_NotifyIconW(NIM_ADD, &window.icon_data()) };
            return 0;
        }
        if message == UPDATE_ICON {
            let status = match wparam {
                value if value == Indicator::Active as usize => Indicator::Active,
                value if value == Indicator::Waiting as usize => Indicator::Waiting,
                value if value == Indicator::Problem as usize => Indicator::Problem,
                _ => Indicator::Off,
            };
            window.status.set(status);
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &window.icon_data()) };
            return 0;
        }
        if message == ICON_MESSAGE {
            match lparam as u32 {
                WM_LBUTTONDBLCLK => (window.notify)(Action::Open),
                WM_RBUTTONUP => {
                    if let Some(action) = menu(hwnd) {
                        (window.notify)(action);
                    }
                }
                _ => {}
            }
            return 0;
        }
    }
    if message == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
        return 0;
    }
    // DefWindowProc handles WM_CLOSE and destroys the hidden window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn menu(hwnd: HWND) -> Option<Action> {
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return None;
    }
    let mut point = POINT::default();
    let command = unsafe {
        AppendMenuW(menu, MF_STRING, SHOW, w!("Открыть FrameCore"));
        AppendMenuW(menu, MF_STRING, EXIT, w!("Выйти"));
        SetForegroundWindow(hwnd);
        GetCursorPos(&mut point);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            0,
            hwnd,
            ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        command
    };
    match command as usize {
        SHOW => Some(Action::Open),
        EXIT => Some(Action::Exit),
        _ => None,
    }
}
