use crate::audio_wasapi::AudioDeviceInfo;
use crate::logger::log_line;
use crate::pipeline::{LivePipeline, WM_APP_SUBTITLE_UPDATED};
use crate::tray::{
    add_tray_icon, remove_tray_icon, show_context_menu, MenuState, CMD_ASR_QWEN3,
    CMD_ASR_STREAMING, CMD_AUDIO_LOOPBACK, CMD_AUDIO_MIC, CMD_COPY_OBS_URL, CMD_DEV_BASE,
    CMD_DEV_DEFAULT, CMD_DEV_MAX, CMD_EXIT, CMD_EXPORT_SRT, CMD_MODE_BILINGUAL,
    CMD_MODE_TRANSLATED_ONLY, CMD_OPEN_DATA_DIR, CMD_PACE_FAST, CMD_PACE_LONG, CMD_TGT_EN,
    CMD_TGT_JA, CMD_TGT_ZH, CMD_TOGGLE_CLICK_THROUGH, CMD_TOGGLE_OVERLAY_VISIBLE,
    CMD_TOGGLE_PAUSE, CMD_TR_GOOGLE, CMD_TR_NONE, CMD_TR_OLLAMA, CMD_TR_OPUS_MT, WM_APP_TRAY,
};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use sub_core::{export_srt, AppConfig, AsrBackend, AudioSource, TranslateBackend};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::Graphics::GdiPlus::{
    FontStyleBold, FontStyleRegular, GdipAddPathArc, GdipClosePathFigure,
    GdipCreateBitmapFromScan0, GdipCreateFont, GdipCreateFontFamilyFromName, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDrawPath, GdipDrawString, GdipFillPath,
    GdipGetImageGraphicsContext, GdipGraphicsClear, GdipSetSmoothingMode,
    GdipSetStringFormatAlign, GdipSetStringFormatLineAlign, GdipSetTextRenderingHint,
    GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBitmap, GpBrush, GpFont, GpFontFamily,
    GpGraphics, GpPath, GpPen, GpSolidFill, GpStringFormat, SmoothingModeAntiAlias,
    StringAlignmentCenter, StringAlignmentNear, TextRenderingHintAntiAliasGridFit, UnitPixel,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, ReleaseCapture, UnregisterHotKey, MOD_ALT, MOD_CONTROL,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongW, GetWindowRect, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassW, SendMessageW, SetTimer, SetWindowLongW, SetWindowPos,
    ShowWindow, TranslateMessage, UpdateLayeredWindow, GWL_EXSTYLE, HTCAPTION, HWND_TOPMOST,
    IDC_ARROW, MSG, SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_COMMAND, WM_DESTROY,
    WM_EXITSIZEMOVE, WM_HOTKEY, WM_LBUTTONDOWN, WM_MOUSEWHEEL, WM_NCLBUTTONDOWN, WM_RBUTTONUP,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

// GDI+ PixelFormat32bppPARGB = 11 | (32 << 8) | PixelFormatAlpha | PixelFormatPAlpha | PixelFormatGDI
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;

const HOTKEY_CLICK_THROUGH: i32 = 1;
const HOTKEY_PAUSE: i32 = 2;
const HOTKEY_AUDIO_SOURCE: i32 = 3;
const TIMER_METER_ID: usize = 1;

const OVERLAY_HEIGHT: i32 = 188;

static PIPELINE: OnceLock<Arc<LivePipeline>> = OnceLock::new();
static LAST_MENU_DEVICES: OnceLock<Mutex<Vec<AudioDeviceInfo>>> = OnceLock::new();
static OVERLAY_VISIBLE: AtomicBool = AtomicBool::new(true);

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn run_overlay(mut cfg: AppConfig) -> Result<(), String> {
    // Always start unlocked so the user can drag or right-click immediately; toggle via Ctrl+Alt+T.
    cfg.overlay.click_through = false;
    unsafe {
        // Initialize GDI+
        let mut gdip_token: usize = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let status = GdiplusStartup(&mut gdip_token, &input, ptr::null_mut());
        if status.0 != 0 {
            return Err(format!("GdiplusStartup failed with status {}", status.0));
        }

        let hinstance: HINSTANCE = GetModuleHandleW(None)
            .map_err(|e| format!("GetModuleHandleW failed: {}", e))?
            .into();

        let class_name = to_wide_null("LiveSubOverlayClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let screen_h = GetSystemMetrics(SM_CYSCREEN);
        let win_w = cfg.overlay.width.clamp(480, screen_w.max(600) - 40);
        let win_h = OVERLAY_HEIGHT;
        let max_x = (screen_w - win_w).max(0);
        let max_y = (screen_h - win_h).max(0);
        let win_x = cfg
            .overlay
            .x
            .unwrap_or((screen_w - win_w) / 2)
            .clamp(0, max_x);
        let win_y = cfg
            .overlay
            .y
            .unwrap_or(screen_h - win_h - 86)
            .clamp(0, max_y);

        let mut ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if cfg.overlay.click_through {
            ex_style |= WS_EX_TRANSPARENT;
        }

        let title = to_wide_null("LiveSub");
        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            win_x,
            win_y,
            win_w,
            win_h,
            None,
            None,
            hinstance,
            None,
        )
        .map_err(|e| format!("CreateWindowExW failed: {}", e))?;

        let hwnd_raw = hwnd.0 as isize;
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let h = HWND(hwnd_raw as *mut _);
            let _ = PostMessageW(h, WM_APP_SUBTITLE_UPDATED, WPARAM(0), LPARAM(0));
        });

        let pipeline = LivePipeline::start(cfg.clone(), notify);
        let _ = PIPELINE.set(pipeline);

        let _ = add_tray_icon(hwnd);
        let _ = RegisterHotKey(hwnd, HOTKEY_CLICK_THROUGH, MOD_CONTROL | MOD_ALT, b'T' as u32);
        let _ = RegisterHotKey(hwnd, HOTKEY_PAUSE, MOD_CONTROL | MOD_ALT, b'S' as u32);
        let _ = RegisterHotKey(hwnd, HOTKEY_AUDIO_SOURCE, MOD_CONTROL | MOD_ALT, b'M' as u32);
        let _ = SetTimer(hwnd, TIMER_METER_ID, 450, None);

        render_overlay(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        log_line(&format!(
            "Overlay window shown at ({}, {}) size {}x{}",
            win_x, win_y, win_w, win_h
        ));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(hwnd, TIMER_METER_ID);
        let _ = UnregisterHotKey(hwnd, HOTKEY_CLICK_THROUGH);
        let _ = UnregisterHotKey(hwnd, HOTKEY_PAUSE);
        let _ = UnregisterHotKey(hwnd, HOTKEY_AUDIO_SOURCE);
        remove_tray_icon(hwnd);
        if let Some(p) = PIPELINE.get() {
            p.stop();
        }
        GdiplusShutdown(gdip_token);
    }
    Ok(())
}

unsafe fn set_click_through_style(hwnd: HWND, enabled: bool) {
    let mut style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if enabled {
        style |= WS_EX_TRANSPARENT.0;
    } else {
        style &= !WS_EX_TRANSPARENT.0;
    }
    SetWindowLongW(hwnd, GWL_EXSTYLE, style as i32);
    let _ = SetWindowPos(
        hwnd,
        None,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );
}

unsafe fn open_context_menu(hwnd: HWND) {
    let Some(p) = PIPELINE.get() else {
        return;
    };
    let cfg = p.config.lock().unwrap().clone();
    let snap = p.snapshot();
    let devices = p.list_render_devices();
    let slot = LAST_MENU_DEVICES.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut g) = slot.lock() {
        *g = devices.clone();
    }
    let state = MenuState {
        paused: snap.is_paused,
        click_through: cfg.overlay.click_through,
        overlay_visible: OVERLAY_VISIBLE.load(Ordering::Relaxed),
        obs_url: p.obs_url(),
        is_loopback: cfg.audio_source == AudioSource::Loopback,
        selected_device_id: cfg.audio_device_id.clone(),
        render_devices: devices,
        asr_backend: cfg.asr_backend,
        translate_backend: cfg.translate_backend,
        target_lang: cfg.target_lang,
        bilingual: cfg.overlay.bilingual,
        fast_mode: cfg.fast_mode,
    };
    show_context_menu(hwnd, &state);
}

unsafe fn copy_text_to_clipboard(hwnd: HWND, text: &str) -> bool {
    if OpenClipboard(hwnd).is_err() {
        return false;
    }
    let _ = EmptyClipboard();
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    let ok = match GlobalAlloc(GMEM_MOVEABLE, byte_len) {
        Ok(hmem) => {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(hmem);
                SetClipboardData(
                    CF_UNICODETEXT.0 as u32,
                    windows::Win32::Foundation::HANDLE(hmem.0),
                )
                .is_ok()
            } else {
                false
            }
        }
        Err(_) => false,
    };
    let _ = CloseClipboard();
    ok
}

unsafe fn export_srt_to_desktop() {
    let Some(p) = PIPELINE.get() else {
        return;
    };
    let entries = p.all_entries();
    let cfg = p.config.lock().unwrap().clone();
    let content = export_srt(&entries, cfg.overlay.bilingual);

    let desktop = std::env::var("USERPROFILE")
        .map(|h| std::path::PathBuf::from(h).join("Desktop"))
        .unwrap_or_else(|_| AppConfig::app_data_dir());
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let out_path = desktop.join(format!("LiveSub_{}.srt", ts));
    if std::fs::write(&out_path, content).is_ok() {
        if let Ok(mut s) = p.stabilizer.lock() {
            s.set_status(format!("已导出 SRT: {}", out_path.display()));
        }
    }
}

unsafe fn open_data_dir() {
    let dir = AppConfig::app_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let w_dir = to_wide_null(&dir.to_string_lossy());
    let w_open = to_wide_null("open");
    ShellExecuteW(
        None,
        PCWSTR(w_open.as_ptr()),
        PCWSTR(w_dir.as_ptr()),
        PCWSTR::null(),
        PCWSTR::null(),
        SW_SHOWNOACTIVATE,
    );
}

unsafe fn handle_command(hwnd: HWND, cmd: u32) {
    let Some(p) = PIPELINE.get() else {
        return;
    };
    match cmd {
        CMD_TOGGLE_PAUSE => {
            p.toggle_pause();
        }
        CMD_TOGGLE_CLICK_THROUGH => {
            let next = !p.config.lock().unwrap().overlay.click_through;
            p.set_click_through(next);
            set_click_through_style(hwnd, next);
            render_overlay(hwnd);
        }
        CMD_TOGGLE_OVERLAY_VISIBLE => {
            let next = !OVERLAY_VISIBLE.load(Ordering::Relaxed);
            OVERLAY_VISIBLE.store(next, Ordering::Relaxed);
            if next {
                render_overlay(hwnd);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        CMD_COPY_OBS_URL => {
            let url = p.obs_url();
            if !url.is_empty() && copy_text_to_clipboard(hwnd, &url) {
                log_line(&format!("Copied OBS Browser Source URL: {}", url));
                p.set_transient_notice("已复制 OBS 地址");
            }
        }
        CMD_AUDIO_LOOPBACK => {
            p.set_audio_source(AudioSource::Loopback);
        }
        CMD_AUDIO_MIC => {
            p.set_audio_source(AudioSource::Microphone);
        }
        CMD_DEV_DEFAULT => {
            p.set_audio_device(None);
        }
        id if (CMD_DEV_BASE..=CMD_DEV_MAX).contains(&id) => {
            let idx = (id - CMD_DEV_BASE) as usize;
            let dev_id = LAST_MENU_DEVICES
                .get()
                .and_then(|m| m.lock().ok())
                .and_then(|list| list.get(idx).map(|d| d.id.clone()));
            if let Some(id_str) = dev_id {
                p.set_audio_device(Some(id_str));
            }
        }
        CMD_ASR_STREAMING => {
            p.set_asr_backend(AsrBackend::StreamingZipformer);
        }
        CMD_ASR_QWEN3 => {
            p.set_asr_backend(AsrBackend::Qwen3Vulkan);
        }
        CMD_TR_OPUS_MT => {
            p.set_translate_backend(TranslateBackend::LocalOpusMt);
        }
        CMD_TR_GOOGLE => {
            p.set_translate_backend(TranslateBackend::GoogleFree);
        }
        CMD_TR_OLLAMA => {
            p.set_translate_backend(TranslateBackend::Ollama);
        }
        CMD_TR_NONE => {
            p.set_translate_backend(TranslateBackend::None);
        }
        CMD_TGT_ZH => {
            p.set_target_lang("zh");
        }
        CMD_TGT_EN => {
            p.set_target_lang("en");
        }
        CMD_TGT_JA => {
            p.set_target_lang("ja");
        }
        CMD_MODE_BILINGUAL => {
            p.set_bilingual(true);
        }
        CMD_MODE_TRANSLATED_ONLY => {
            p.set_bilingual(false);
        }
        CMD_PACE_FAST => {
            p.set_fast_mode(true);
        }
        CMD_PACE_LONG => {
            p.set_fast_mode(false);
        }
        CMD_EXPORT_SRT => {
            export_srt_to_desktop();
            render_overlay(hwnd);
        }
        CMD_OPEN_DATA_DIR => {
            open_data_dir();
        }
        CMD_EXIT => {
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_SUBTITLE_UPDATED => {
            render_overlay(hwnd);
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            if event == WM_RBUTTONUP {
                open_context_menu(hwnd);
            } else if event == 0x0202 /* WM_LBUTTONUP */ {
                if let Some(p) = PIPELINE.get() {
                    let cur = p.config.lock().unwrap().overlay.click_through;
                    p.set_click_through(!cur);
                    set_click_through_style(hwnd, !cur);
                    render_overlay(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            handle_command(hwnd, (wparam.0 & 0xFFFF) as u32);
            LRESULT(0)
        }
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HOTKEY_CLICK_THROUGH => handle_command(hwnd, CMD_TOGGLE_CLICK_THROUGH),
                HOTKEY_PAUSE => handle_command(hwnd, CMD_TOGGLE_PAUSE),
                HOTKEY_AUDIO_SOURCE => {
                    if let Some(p) = PIPELINE.get() {
                        p.toggle_audio_source();
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = ReleaseCapture();
            let _ = SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            open_context_menu(hwnd);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            if let Some(p) = PIPELINE.get() {
                p.adjust_font_size(if delta > 0 { 2.0 } else { -2.0 });
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_METER_ID {
                if let Some(p) = PIPELINE.get() {
                    if p.format_status_with_meter() {
                        render_overlay(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                if let Some(p) = PIPELINE.get() {
                    p.save_position(rect.left, rect.top);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

unsafe fn draw_rounded_rect(
    g: *mut GpGraphics,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    fill_argb: u32,
    border_argb: u32,
) {
    let mut path: *mut GpPath = ptr::null_mut();
    if GdipCreatePath(
        windows::Win32::Graphics::GdiPlus::FillModeAlternate,
        &mut path,
    )
    .0 != 0
        || path.is_null()
    {
        return;
    }
    let d = r * 2.0;
    let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    let _ = GdipClosePathFigure(path);

    let mut brush: *mut GpSolidFill = ptr::null_mut();
    if GdipCreateSolidFill(fill_argb, &mut brush).0 == 0 && !brush.is_null() {
        let _ = GdipFillPath(g, brush as *mut GpBrush, path);
        let _ = GdipDeleteBrush(brush as *mut GpBrush);
    }
    let mut pen: *mut GpPen = ptr::null_mut();
    if GdipCreatePen1(border_argb, 1.0, UnitPixel, &mut pen).0 == 0 && !pen.is_null() {
        let _ = GdipDrawPath(g, pen, path);
        let _ = GdipDeletePen(pen);
    }
    let _ = GdipDeletePath(path);
}

unsafe fn draw_text_line(
    g: *mut GpGraphics,
    family: *mut GpFontFamily,
    text: &str,
    size: f32,
    bold: bool,
    color_argb: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    centered: bool,
) {
    if text.is_empty() {
        return;
    }
    let style = if bold {
        FontStyleBold.0
    } else {
        FontStyleRegular.0
    };
    let mut font: *mut GpFont = ptr::null_mut();
    if GdipCreateFont(family, size, style, UnitPixel, &mut font).0 != 0 || font.is_null() {
        return;
    }
    let mut fmt: *mut GpStringFormat = ptr::null_mut();
    if GdipCreateStringFormat(0, 0, &mut fmt).0 != 0 || fmt.is_null() {
        let _ = GdipDeleteFont(font);
        return;
    }
    let align = if centered {
        StringAlignmentCenter
    } else {
        StringAlignmentNear
    };
    let _ = GdipSetStringFormatAlign(fmt, align);
    let _ = GdipSetStringFormatLineAlign(fmt, StringAlignmentNear);

    let wide: Vec<u16> = text.encode_utf16().collect();
    let shadow_rect = windows::Win32::Graphics::GdiPlus::RectF {
        X: x + 1.0,
        Y: y + 1.5,
        Width: w,
        Height: h,
    };
    let mut shadow_brush: *mut GpSolidFill = ptr::null_mut();
    if GdipCreateSolidFill(argb(180, 0, 0, 0), &mut shadow_brush).0 == 0 && !shadow_brush.is_null() {
        let _ = GdipDrawString(
            g,
            PCWSTR(wide.as_ptr()),
            wide.len() as i32,
            font,
            &shadow_rect,
            fmt,
            shadow_brush as *mut GpBrush,
        );
        let _ = GdipDeleteBrush(shadow_brush as *mut GpBrush);
    }

    let rect = windows::Win32::Graphics::GdiPlus::RectF {
        X: x,
        Y: y,
        Width: w,
        Height: h,
    };
    let mut brush: *mut GpSolidFill = ptr::null_mut();
    if GdipCreateSolidFill(color_argb, &mut brush).0 == 0 && !brush.is_null() {
        let _ = GdipDrawString(
            g,
            PCWSTR(wide.as_ptr()),
            wide.len() as i32,
            font,
            &rect,
            fmt,
            brush as *mut GpBrush,
        );
        let _ = GdipDeleteBrush(brush as *mut GpBrush);
    }

    let _ = GdipDeleteStringFormat(fmt);
    let _ = GdipDeleteFont(font);
}

unsafe fn paint_overlay_into_bits(
    bits: *mut u8,
    width: i32,
    height: i32,
    bg_alpha_cfg: u8,
    click_through: bool,
    bilingual: bool,
    font_size: f32,
    status_line: &str,
    prev_line: &str,
    primary: &str,
    secondary: &str,
    is_draft: bool,
    has_text: bool,
) -> Result<(), String> {
    let mut bitmap: *mut GpBitmap = ptr::null_mut();
    let stride = width * 4;
    let bmp_status = GdipCreateBitmapFromScan0(
        width,
        height,
        stride,
        PIXEL_FORMAT_32BPP_PARGB,
        Some(bits),
        &mut bitmap,
    );
    if bmp_status.0 != 0 || bitmap.is_null() {
        return Err(format!(
            "GdipCreateBitmapFromScan0 failed with status {} (fmt=0x{:08X})",
            bmp_status.0, PIXEL_FORMAT_32BPP_PARGB
        ));
    }

    let mut graphics: *mut GpGraphics = ptr::null_mut();
    let gfx_status = GdipGetImageGraphicsContext(bitmap as *mut _, &mut graphics);
    if gfx_status.0 != 0 || graphics.is_null() {
        let _ = windows::Win32::Graphics::GdiPlus::GdipDisposeImage(bitmap as *mut _);
        return Err(format!(
            "GdipGetImageGraphicsContext failed with status {}",
            gfx_status.0
        ));
    }

    let _ = GdipGraphicsClear(graphics, 0);
    let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
    let _ = GdipSetTextRenderingHint(graphics, TextRenderingHintAntiAliasGridFit);

    let bg_alpha = if click_through && has_text {
        bg_alpha_cfg.saturating_sub(25).max(140)
    } else {
        bg_alpha_cfg.max(195)
    };
    let border_alpha = if click_through { 40 } else { 85 };
    draw_rounded_rect(
        graphics,
        2.0,
        2.0,
        (width - 4) as f32,
        (height - 4) as f32,
        16.0,
        argb(bg_alpha, 16, 18, 24),
        argb(border_alpha, 255, 255, 255),
    );

    let font_name = to_wide_null("Microsoft YaHei UI");
    let mut family: *mut GpFontFamily = ptr::null_mut();
    let fam_status =
        GdipCreateFontFamilyFromName(PCWSTR(font_name.as_ptr()), ptr::null_mut(), &mut family);
    if fam_status.0 != 0 || family.is_null() {
        let fallback = to_wide_null("Microsoft YaHei");
        let _ =
            GdipCreateFontFamilyFromName(PCWSTR(fallback.as_ptr()), ptr::null_mut(), &mut family);
    }

    if !family.is_null() {
        let pad_x = 24.0;
        let inner_w = (width as f32) - pad_x * 2.0;

        let status_alpha = if click_through { 150 } else { 210 };
        let status_text = if click_through {
            format!("{} · [已锁定穿透]", status_line)
        } else {
            status_line.to_string()
        };
        draw_text_line(
            graphics,
            family,
            &status_text,
            12.5,
            false,
            argb(status_alpha, 180, 200, 225),
            pad_x,
            10.0,
            inner_w,
            22.0,
            false,
        );

        let main_size = font_size.clamp(14.0, 48.0);
        let prev_size = (main_size * 0.72).max(13.0);
        let sub_size = (main_size * 0.62).max(12.0);
        let prev_color = argb(185, 210, 218, 232);
        let primary_color = if is_draft {
            argb(235, 235, 242, 250)
        } else {
            argb(255, 255, 248, 220)
        };
        let secondary_color = if is_draft {
            argb(195, 205, 215, 228)
        } else {
            argb(230, 220, 228, 238)
        };

        let mut y_cursor = 34.0;
        if !prev_line.is_empty() {
            draw_text_line(
                graphics,
                family,
                prev_line,
                prev_size,
                false,
                prev_color,
                pad_x,
                y_cursor,
                inner_w,
                34.0,
                true,
            );
            y_cursor += 34.0;
        }

        if bilingual && !secondary.is_empty() {
            draw_text_line(
                graphics,
                family,
                primary,
                main_size,
                true,
                primary_color,
                pad_x,
                y_cursor,
                inner_w,
                60.0,
                true,
            );
            draw_text_line(
                graphics,
                family,
                secondary,
                sub_size,
                false,
                secondary_color,
                pad_x,
                y_cursor + 56.0,
                inner_w,
                42.0,
                true,
            );
        } else {
            draw_text_line(
                graphics,
                family,
                primary,
                main_size,
                true,
                primary_color,
                pad_x,
                y_cursor + 10.0,
                inner_w,
                86.0,
                true,
            );
        }

        let _ = GdipDeleteFontFamily(family);
    }

    let _ = GdipDeleteGraphics(graphics);
    let _ = windows::Win32::Graphics::GdiPlus::GdipDisposeImage(bitmap as *mut _);
    Ok(())
}

unsafe fn render_overlay(hwnd: HWND) {
    let Some(p) = PIPELINE.get() else {
        return;
    };
    let cfg = p.config.lock().unwrap().clone();
    let snap = p.snapshot();

    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return;
    }
    let width = (rect.right - rect.left).max(100);
    let height = (rect.bottom - rect.top).max(60);

    let screen_dc = GetDC(None);
    let mem_dc = CreateCompatibleDC(screen_dc);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut core::ffi::c_void = ptr::null_mut();
    let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        log_line("CreateDIBSection failed");
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        return;
    };
    if bits.is_null() {
        log_line("CreateDIBSection returned NULL bits");
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        return;
    }
    let old_obj = SelectObject(mem_dc, hbmp);

    let has_text = !snap.draft_source.is_empty() || !snap.recent_final.is_empty();
    let (prev_line, primary, secondary, is_draft) = if !snap.draft_source.is_empty() {
        let prev = snap
            .recent_final
            .last()
            .map(|e| {
                if !e.translated.is_empty() {
                    e.translated.clone()
                } else {
                    e.source.clone()
                }
            })
            .unwrap_or_default();
        let tr = if !snap.draft_translated.is_empty() {
            snap.draft_translated.clone()
        } else {
            snap.draft_source.clone()
        };
        let src = if cfg.overlay.bilingual && !snap.draft_translated.is_empty() {
            snap.draft_source.clone()
        } else {
            String::new()
        };
        (prev, tr, src, true)
    } else if let Some(last) = snap.recent_final.last() {
        let prev = if snap.recent_final.len() >= 2 {
            let p = &snap.recent_final[snap.recent_final.len() - 2];
            if !p.translated.is_empty() {
                p.translated.clone()
            } else {
                p.source.clone()
            }
        } else {
            String::new()
        };
        if !last.translated.is_empty() {
            let src = if cfg.overlay.bilingual {
                last.source.clone()
            } else {
                String::new()
            };
            (prev, last.translated.clone(), src, false)
        } else {
            (prev, last.source.clone(), String::new(), false)
        }
    } else {
        (
            String::new(),
            "等待音频输入... 播放外语视频或说话即可实时出字".to_string(),
            "左键拖动位置 · 滚轮缩放字号 · 右键打开菜单".to_string(),
            true,
        )
    };

    if let Err(err) = paint_overlay_into_bits(
        bits as *mut u8,
        width,
        height,
        cfg.overlay.bg_alpha,
        cfg.overlay.click_through,
        cfg.overlay.bilingual,
        cfg.overlay.font_size,
        &snap.status_line,
        &prev_line,
        &primary,
        &secondary,
        is_draft,
        has_text,
    ) {
        log_line(&err);
    }

    let pt_dst = POINT {
        x: rect.left,
        y: rect.top,
    };
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    if let Err(e) = UpdateLayeredWindow(
        hwnd,
        screen_dc,
        Some(&pt_dst),
        Some(&size),
        mem_dc,
        Some(&pt_src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    ) {
        log_line(&format!("UpdateLayeredWindow failed: {}", e));
    }

    SelectObject(mem_dc, old_obj);
    let _ = DeleteObject(hbmp);
    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, screen_dc);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdiplus_renders_visible_argb_pixels() {
        unsafe {
            let mut token: usize = 0;
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            let st = GdiplusStartup(&mut token, &input, ptr::null_mut());
            assert_eq!(st.0, 0, "GdiplusStartup failed: {}", st.0);

            let width = 640i32;
            let height = 188i32;
            let mut buf = vec![0u8; (width * height * 4) as usize];
            let res = paint_overlay_into_bits(
                buf.as_mut_ptr(),
                width,
                height,
                195,
                false,
                true,
                24.0,
                "● 测试设备 [▃▅ ] · Zipformer流式",
                "上一句定稿字幕",
                "欢迎来到实时字幕测试。",
                "Welcome to the real-time subtitle test.",
                false,
                true,
            );
            GdiplusShutdown(token);

            assert!(res.is_ok(), "paint failed: {:?}", res.err());

            let total_pixels = (width * height) as usize;
            let mut opaque_count = 0usize;
            let mut bright_text_pixels = 0usize;
            for px in buf.chunks_exact(4) {
                let b = px[0];
                let g = px[1];
                let r = px[2];
                let a = px[3];
                if a > 0 {
                    opaque_count += 1;
                    if r > 180 && g > 180 && b > 150 {
                        bright_text_pixels += 1;
                    }
                }
            }

            assert!(
                opaque_count > total_pixels / 2,
                "expected >50% non-transparent pixels, got {}/{}",
                opaque_count,
                total_pixels
            );
            assert!(
                bright_text_pixels > 50,
                "expected visible bright text pixels, got {}",
                bright_text_pixels
            );
        }
    }
}
