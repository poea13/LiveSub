use crate::audio_wasapi::AudioDeviceInfo;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, SetForegroundWindow,
    TrackPopupMenu, HMENU, IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON,
};

pub const WM_APP_TRAY: u32 = 0x8000 + 102;
const TRAY_ICON_ID: u32 = 1;

pub const CMD_TOGGLE_PAUSE: u32 = 1001;
pub const CMD_TOGGLE_CLICK_THROUGH: u32 = 1002;
pub const CMD_TOGGLE_OVERLAY_VISIBLE: u32 = 1003;
pub const CMD_AUDIO_LOOPBACK: u32 = 1010;
pub const CMD_AUDIO_MIC: u32 = 1011;
pub const CMD_ASR_STREAMING: u32 = 1015;
pub const CMD_ASR_QWEN3: u32 = 1016;
pub const CMD_TR_OPUS_MT: u32 = 1019;
pub const CMD_TR_GOOGLE: u32 = 1020;
pub const CMD_TR_OLLAMA: u32 = 1021;
pub const CMD_TR_NONE: u32 = 1022;
pub const CMD_TGT_ZH: u32 = 1030;
pub const CMD_TGT_EN: u32 = 1031;
pub const CMD_TGT_JA: u32 = 1032;
pub const CMD_MODE_BILINGUAL: u32 = 1040;
pub const CMD_MODE_TRANSLATED_ONLY: u32 = 1041;
pub const CMD_PACE_FAST: u32 = 1045;
pub const CMD_PACE_LONG: u32 = 1046;
pub const CMD_EXPORT_SRT: u32 = 1050;
pub const CMD_OPEN_DATA_DIR: u32 = 1051;
pub const CMD_COPY_OBS_URL: u32 = 1052;
pub const CMD_EXIT: u32 = 1099;

pub const CMD_DEV_DEFAULT: u32 = 1100;
pub const CMD_DEV_BASE: u32 = 1101;
pub const CMD_DEV_MAX: u32 = 1116;

pub struct MenuState {
    pub paused: bool,
    pub click_through: bool,
    pub overlay_visible: bool,
    pub obs_url: String,
    pub is_loopback: bool,
    pub selected_device_id: Option<String>,
    pub render_devices: Vec<AudioDeviceInfo>,
    pub asr_backend: sub_core::AsrBackend,
    pub translate_backend: sub_core::TranslateBackend,
    pub target_lang: String,
    pub bilingual: bool,
    pub fast_mode: bool,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn add_tray_icon(hwnd: HWND) -> bool {
    unsafe {
        let icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        let tip = to_wide_null("LiveSub 实时翻译字幕");
        let n = tip.len().min(nid.szTip.len());
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
    }
}

pub fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn append_item(menu: HMENU, id: u32, text: &str, checked: bool) {
    let w = to_wide_null(text);
    let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
    unsafe {
        let _ = AppendMenuW(menu, flags, id as usize, windows::core::PCWSTR(w.as_ptr()));
    }
}

fn append_sep(menu: HMENU) {
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
    }
}

pub fn show_context_menu(hwnd: HWND, state: &MenuState) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };

        append_item(
            menu,
            CMD_TOGGLE_PAUSE,
            if state.paused {
                "继续识别 (Ctrl+Alt+S)"
            } else {
                "暂停识别 (Ctrl+Alt+S)"
            },
            state.paused,
        );
        append_item(
            menu,
            CMD_TOGGLE_CLICK_THROUGH,
            if state.click_through {
                "解锁鼠标穿透 (Ctrl+Alt+T)"
            } else {
                "锁定鼠标穿透 (Ctrl+Alt+T)"
            },
            state.click_through,
        );
        append_item(
            menu,
            CMD_TOGGLE_OVERLAY_VISIBLE,
            if state.overlay_visible {
                "隐藏桌面悬浮窗 (仅 OBS 字幕)"
            } else {
                "显示桌面悬浮窗"
            },
            !state.overlay_visible,
        );
        if !state.obs_url.is_empty() {
            append_item(
                menu,
                CMD_COPY_OBS_URL,
                &format!("复制 OBS 浏览器源地址 ({})", state.obs_url),
                false,
            );
        }
        append_sep(menu);

        append_item(
            menu,
            CMD_AUDIO_LOOPBACK,
            "音频源：系统声音内录 (WASAPI)",
            state.is_loopback,
        );
        append_item(
            menu,
            CMD_AUDIO_MIC,
            "音频源：麦克风 (Ctrl+Alt+M)",
            !state.is_loopback,
        );
        if state.is_loopback {
            append_item(
                menu,
                CMD_DEV_DEFAULT,
                "  设备：系统默认播放设备 (自动)",
                state.selected_device_id.is_none(),
            );
            for (idx, dev) in state.render_devices.iter().take(16).enumerate() {
                let checked = state.selected_device_id.as_deref() == Some(dev.id.as_str());
                append_item(
                    menu,
                    CMD_DEV_BASE + idx as u32,
                    &format!("  设备：{}", dev.name),
                    checked,
                );
            }
        }
        append_sep(menu);

        append_item(
            menu,
            CMD_ASR_STREAMING,
            "识别：流式 Zipformer-EN (推荐/0显存/边说边出字)",
            matches!(
                state.asr_backend,
                sub_core::AsrBackend::Auto | sub_core::AsrBackend::StreamingZipformer
            ),
        );
        append_item(
            menu,
            CMD_ASR_QWEN3,
            "识别：Qwen3-1.7B (Vulkan高精/分段)",
            state.asr_backend == sub_core::AsrBackend::Qwen3Vulkan,
        );
        append_sep(menu);

        append_item(
            menu,
            CMD_TR_OPUS_MT,
            "翻译：本地 Opus-MT 离线极速 (推荐/0显存)",
            state.translate_backend == sub_core::TranslateBackend::LocalOpusMt,
        );
        append_item(
            menu,
            CMD_TR_GOOGLE,
            "翻译：在线极速翻译 (免显存)",
            state.translate_backend == sub_core::TranslateBackend::GoogleFree,
        );
        append_item(
            menu,
            CMD_TR_OLLAMA,
            "翻译：本地 Ollama (CPU安全模式)",
            state.translate_backend == sub_core::TranslateBackend::Ollama,
        );
        append_item(
            menu,
            CMD_TR_NONE,
            "翻译：仅显示原文",
            state.translate_backend == sub_core::TranslateBackend::None,
        );
        append_sep(menu);

        let tl = state.target_lang.to_ascii_lowercase();
        append_item(menu, CMD_TGT_ZH, "目标语言：简体中文 (zh)", tl.starts_with("zh"));
        append_item(menu, CMD_TGT_EN, "目标语言：English (en)", tl.starts_with("en"));
        append_item(menu, CMD_TGT_JA, "目标语言：日本語 (ja)", tl.starts_with("ja"));
        append_sep(menu);

        append_item(menu, CMD_MODE_BILINGUAL, "显示：双语对照", state.bilingual);
        append_item(
            menu,
            CMD_MODE_TRANSLATED_ONLY,
            "显示：仅看译文",
            !state.bilingual,
        );
        append_item(
            menu,
            CMD_PACE_FAST,
            "节奏：极速跟嘴 (2.2s 切句)",
            state.fast_mode,
        );
        append_item(
            menu,
            CMD_PACE_LONG,
            "节奏：完整长句 (3.6s 切句)",
            !state.fast_mode,
        );
        append_sep(menu);

        append_item(menu, CMD_EXPORT_SRT, "导出本次字幕 (.srt)", false);
        append_item(menu, CMD_OPEN_DATA_DIR, "打开配置与日志目录", false);
        append_sep(menu);
        append_item(menu, CMD_EXIT, "退出 LiveSub", false);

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
        let _ = DestroyMenu(menu);
    }
}
