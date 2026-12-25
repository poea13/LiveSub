//! Native Windows desktop shell integration:
//! - Single-instance detection against localhost health endpoint
//! - Edge/Chrome standalone `--app=` window launcher (isolated profile, zero browser chrome)
//! - Native Win32 `GetOpenFileNameW` picker for instant in-place local subtitle generation
//! - System tray icon (`Shell_NotifyIconW`) with left-click open and right-click context menu

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicIsize, AtomicU16, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, PostMessageW, PostQuitMessage,
        RegisterClassW, SetForegroundWindow, TrackPopupMenu, TranslateMessage, CW_USEDEFAULT,
        IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
        TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
        WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const WM_TRAY: u32 = WM_APP + 1;
    const TRAY_ICON_ID: u32 = 1;
    const CMD_OPEN_UI: usize = 1001;
    const CMD_COPY_LAN: usize = 1002;
    const CMD_EXIT: usize = 1003;

    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static HTTP_PORT: AtomicU16 = AtomicU16::new(18769);
    static LAN_HINT: Mutex<Option<String>> = Mutex::new(None);
    static SHUTDOWN_CB: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn is_existing_instance_alive(port: u16) -> bool {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
        if stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .is_err()
        {
            return false;
        }
        let mut buf = [0u8; 64];
        match stream.read(&mut buf) {
            Ok(n) if n > 0 => {
                let text = String::from_utf8_lossy(&buf[..n]);
                text.contains("200 OK")
            }
            _ => false,
        }
    }

    fn copy_to_clipboard(text: &str) {
        let mut cmd = Command::new("clip");
        cmd.creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Ok(mut child) = cmd.spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }

    fn find_app_browser() -> Option<PathBuf> {
        let candidates = [
            std::env::var("ProgramFiles(x86)")
                .ok()
                .map(|p| PathBuf::from(p).join("Microsoft/Edge/Application/msedge.exe")),
            std::env::var("ProgramFiles")
                .ok()
                .map(|p| PathBuf::from(p).join("Microsoft/Edge/Application/msedge.exe")),
            std::env::var("ProgramFiles")
                .ok()
                .map(|p| PathBuf::from(p).join("Google/Chrome/Application/chrome.exe")),
            std::env::var("ProgramFiles(x86)")
                .ok()
                .map(|p| PathBuf::from(p).join("Google/Chrome/Application/chrome.exe")),
        ];
        candidates.into_iter().flatten().find(|p| p.exists())
    }

    pub fn launch_app_window(port: u16) {
        let url = format!("http://127.0.0.1:{}", port);
        if let Some(browser) = find_app_browser() {
            let profile_dir = std::env::var("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|_| std::env::temp_dir())
                .join("LiveSub")
                .join("ui-profile");
            let _ = std::fs::create_dir_all(&profile_dir);

            let app_arg = format!("--app={}", url);
            let data_arg = format!("--user-data-dir={}", profile_dir.display());
            let launched = Command::new(browser)
                .args([
                    app_arg.as_str(),
                    "--window-size=1120,760",
                    "--no-first-run",
                    "--no-default-browser-check",
                    data_arg.as_str(),
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .is_ok();
            if launched {
                return;
            }
        }
        let _ = Command::new("cmd")
            .args(["/C", "start", "", &url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    pub fn pick_media_file_dialog() -> Option<String> {
        let filter_parts = [
            "音视频与字幕文件",
            "*.mkv;*.mp4;*.mov;*.avi;*.ts;*.m2ts;*.wmv;*.webm;*.srt;*.mp3;*.m4a;*.aac;*.wav;*.flac;*.ogg;*.opus",
            "所有文件 (*.*)",
            "*.*",
            "",
        ];
        let mut filter_w: Vec<u16> = Vec::new();
        for part in filter_parts {
            filter_w.extend(OsStr::new(part).encode_wide());
            filter_w.push(0);
        }

        let title_w = to_wide("选择需要生成双语字幕的影片或字幕文件");
        let mut file_buf = vec![0u16; 4096];

        let mut ofn = OPENFILENAMEW::default();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = PCWSTR(filter_w.as_ptr());
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = PWSTR(file_buf.as_mut_ptr());
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.lpstrTitle = PCWSTR(title_w.as_ptr());
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

        let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
        if !ok {
            return None;
        }
        let end = file_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(file_buf.len());
        let selected = String::from_utf16_lossy(&file_buf[..end]).trim().to_string();
        if selected.is_empty() {
            None
        } else {
            Some(selected)
        }
    }

    unsafe fn show_context_menu(hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let open_w = to_wide("打开 LiveSub 工作台");
        let lan_label = LAN_HINT
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .map(|url| format!("复制局域网地址 ({})", url))
            .unwrap_or_else(|| "复制局域网地址".to_string());
        let lan_w = to_wide(&lan_label);
        let exit_w = to_wide("退出算力服务");

        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_UI, PCWSTR(open_w.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, CMD_COPY_LAN, PCWSTR(lan_w.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, PCWSTR(exit_w.as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, 0, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }

    unsafe fn delete_tray_icon(hwnd: HWND) {
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TRAY => {
                let evt = (lparam.0 & 0xFFFF) as u32;
                if evt == WM_LBUTTONUP || evt == WM_LBUTTONDBLCLK {
                    let port = HTTP_PORT.load(Ordering::Relaxed);
                    thread::spawn(move || launch_app_window(port));
                } else if evt == WM_RBUTTONUP {
                    show_context_menu(hwnd);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let cmd_id = wparam.0 & 0xFFFF;
                match cmd_id {
                    CMD_OPEN_UI => {
                        let port = HTTP_PORT.load(Ordering::Relaxed);
                        thread::spawn(move || launch_app_window(port));
                    }
                    CMD_COPY_LAN => {
                        let text = LAN_HINT
                            .lock()
                            .ok()
                            .and_then(|g| g.clone())
                            .unwrap_or_else(|| {
                                format!("http://127.0.0.1:{}", HTTP_PORT.load(Ordering::Relaxed))
                            });
                        copy_to_clipboard(&text);
                    }
                    CMD_EXIT => {
                        delete_tray_icon(hwnd);
                        let cb = SHUTDOWN_CB.lock().ok().and_then(|g| g.clone());
                        PostQuitMessage(0);
                        if let Some(f) = cb {
                            f();
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                delete_tray_icon(hwnd);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn spawn_tray_icon(
        port: u16,
        lan_hint: String,
        shutdown_cb: Arc<dyn Fn() + Send + Sync>,
    ) {
        HTTP_PORT.store(port, Ordering::Relaxed);
        if let Ok(mut g) = LAN_HINT.lock() {
            *g = Some(lan_hint);
        }
        if let Ok(mut g) = SHUTDOWN_CB.lock() {
            *g = Some(shutdown_cb);
        }

        let _ = thread::Builder::new()
            .name("livesub-tray".to_string())
            .spawn(move || unsafe {
                let hmod = match GetModuleHandleW(None) {
                    Ok(h) => h,
                    Err(_) => return,
                };
                let hinst = HINSTANCE(hmod.0);
                let cls_name = to_wide("LiveSubNodeTrayWindow");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinst,
                    lpszClassName: PCWSTR(cls_name.as_ptr()),
                    ..Default::default()
                };
                RegisterClassW(&wc);

                let Ok(hwnd) = CreateWindowExW(
                    Default::default(),
                    PCWSTR(cls_name.as_ptr()),
                    PCWSTR(cls_name.as_ptr()),
                    WS_OVERLAPPEDWINDOW,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    None,
                    None,
                    hinst,
                    None,
                ) else {
                    return;
                };
                TRAY_HWND.store(hwnd.0 as isize, Ordering::Release);

                // Prefer embedded EXE icon resource #1 (chosen icon), fall back to system default.
                let hicon = LoadIconW(hinst, PCWSTR(1 as *const u16))
                    .or_else(|_| LoadIconW(HINSTANCE::default(), IDI_APPLICATION))
                    .unwrap_or_default();

                let mut nid = NOTIFYICONDATAW::default();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = TRAY_ICON_ID;
                nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                nid.uCallbackMessage = WM_TRAY;
                nid.hIcon = hicon;

                let tip = to_wide("LiveSub 局域网算力节点 (点击打开工作台)");
                let copy_len = tip.len().min(nid.szTip.len());
                nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

                let _ = Shell_NotifyIconW(NIM_ADD, &nid);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            });
    }

    pub fn remove_tray_icon() {
        let raw = TRAY_HWND.swap(0, Ordering::AcqRel);
        if raw != 0 {
            unsafe {
                delete_tray_icon(HWND(raw as *mut _));
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::Arc;
    pub fn is_existing_instance_alive(_port: u16) -> bool {
        false
    }
    pub fn launch_app_window(_port: u16) {}
    pub fn pick_media_file_dialog() -> Option<String> {
        None
    }
    pub fn spawn_tray_icon(
        _port: u16,
        _lan_hint: String,
        _shutdown_cb: Arc<dyn Fn() + Send + Sync>,
    ) {
    }
    pub fn remove_tray_icon() {}
}

pub use imp::{
    is_existing_instance_alive, launch_app_window, pick_media_file_dialog, remove_tray_icon,
    spawn_tray_icon,
};
