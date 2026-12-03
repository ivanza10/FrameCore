use std::{io, mem::size_of, ptr, sync::mpsc, thread};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
                DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW,
                GetWindowLongPtrW, IDI_APPLICATION, LoadIconW, MF_STRING, MSG, PostMessageW,
                PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
                SetWindowLongPtrW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
                TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK, WM_NULL,
                WM_RBUTTONUP, WNDCLASSW,
            },
        },
    },
    w,
};

const ICON_MESSAGE: u32 = WM_APP + 1;
const SHOW: usize = 1;
const EXIT: usize = 2;

#[derive(Clone, Copy)]
pub enum Action {
    Open,
    Exit,
}

pub struct Tray(isize);

impl Tray {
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
                unsafe { Shell_NotifyIconW(NIM_DELETE, &window.icon) };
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
    icon: NOTIFYICONDATAW,
    taskbar_created: u32,
}

impl Window {
    fn create(notify: Box<dyn Fn(Action) + Send>) -> io::Result<(Box<Self>, HWND)> {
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
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: ICON_MESSAGE,
            hIcon: unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION) },
            ..Default::default()
        };
        for (out, ch) in icon.szTip.iter_mut().zip("FrameCore".encode_utf16()) {
            *out = ch;
        }
        if unsafe { Shell_NotifyIconW(NIM_ADD, &icon) } == 0 {
            unsafe { DestroyWindow(hwnd) };
            return Err(io::Error::other(
                "Windows не добавила значок FrameCore в трей.",
            ));
        }
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        Ok((
            Box::new(Self {
                notify,
                icon,
                taskbar_created,
            }),
            hwnd,
        ))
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
            unsafe { Shell_NotifyIconW(NIM_ADD, &window.icon) };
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
