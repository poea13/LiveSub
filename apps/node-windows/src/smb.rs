//! LAN SMB automatic writeback for Android TV / Zidoo / NAS external drives.
//! Security rules:
//! - Only allows private, loopback, or link-local IPv4 UNC targets.
//! - Rejects `..` path traversal and only writes `<stem>.zh.srt` after verifying
//!   that the original video file exists at the resolved directory.
//! - Persists only `enabled`, `root_path`, and `username` (never plaintext passwords).

use crate::worker::sidecar_zh_srt_path;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmbConfig {
    pub enabled: bool,
    pub root_path: String,
    pub username: String,
}

impl Default for SmbConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            root_path: String::new(),
            username: String::new(),
        }
    }
}

impl SmbConfig {
    fn config_path() -> Option<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(base).join("LiveSub").join("smb_config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path().ok_or_else(|| "无法定位 LOCALAPPDATA 目录".to_string())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {}", e))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, body).map_err(|e| format!("保存 SMB 配置失败: {}", e))
    }
}

pub enum SmbWritebackOutcome {
    Written(PathBuf),
    Skipped(String),
    Failed(String),
}

pub enum SmbDeleteOutcome {
    Deleted(PathBuf),
    Skipped(String),
    Failed(String),
}

/// Strict whitelist: remote SMB delete may only remove subtitle files, never videos.
pub fn is_allowed_subtitle_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt")
}

/// Safely deletes a subtitle file on a LAN TV/Zidoo/NAS drive over SMB.
pub fn try_delete_subtitle(
    cfg: &SmbConfig,
    tv_ip: Option<&str>,
    subtitle_path: &str,
) -> SmbDeleteOutcome {
    if !cfg.enabled {
        return SmbDeleteOutcome::Skipped("SMB 功能已关闭".to_string());
    }
    let Some((vol_id, rel_parts)) = extract_android_volume_and_rel(subtitle_path) else {
        return SmbDeleteOutcome::Failed("非法字幕路径（拒绝包含 .. 跳转）".to_string());
    };
    let Some(file_name) = rel_parts.last() else {
        return SmbDeleteOutcome::Failed("字幕路径缺少文件名".to_string());
    };
    if !is_allowed_subtitle_file(Path::new(file_name)) {
        return SmbDeleteOutcome::Failed("安全限制：仅允许删除 .srt / .ass / .ssa / .vtt 字幕文件".to_string());
    }

    let root = if !cfg.root_path.trim().is_empty() {
        let r = cfg.root_path.trim().to_string();
        if let Some(host) = parse_unc_host(&r) {
            if !is_allowed_lan_ip(&host) {
                return SmbDeleteOutcome::Failed(format!("拒绝访问非局域网地址: {}", host));
            }
            if !probe_smb_port(&host, 400) {
                return SmbDeleteOutcome::Failed(format!("{} 的 SMB 端口 (445) 未开启", host));
            }
        }
        PathBuf::from(r)
    } else {
        let Some(ip) = tv_ip.map(str::trim).filter(|s| !s.is_empty()) else {
            return SmbDeleteOutcome::Skipped("未检测到电视 IP".to_string());
        };
        if !is_allowed_lan_ip(ip) {
            return SmbDeleteOutcome::Failed(format!("拒绝访问非局域网地址: {}", ip));
        }
        if !probe_smb_port(ip, 400) {
            return SmbDeleteOutcome::Skipped(format!("{} 的 445 端口未开启", ip));
        }
        PathBuf::from(format!("\\\\{}\\Share", ip))
    };

    let Some(target) = find_matching_video_under_root(&root, vol_id.as_deref(), &rel_parts) else {
        return SmbDeleteOutcome::Failed(format!("未在 {} 下定位到该字幕文件", root.display()));
    };
    if !is_allowed_subtitle_file(&target) {
        return SmbDeleteOutcome::Failed("安全限制：目标不是字幕文件".to_string());
    }
    match fs::remove_file(&target) {
        Ok(()) => SmbDeleteOutcome::Deleted(target),
        Err(e) => SmbDeleteOutcome::Failed(explain_windows_smb_error(&e)),
    }
}

pub fn is_allowed_lan_ip(host: &str) -> bool {
    let Ok(ip) = host.trim().parse::<Ipv4Addr>() else {
        return false;
    };
    ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

pub fn parse_unc_host(path: &str) -> Option<String> {
    let unified = path.trim().replace('/', "\\");
    let rest = unified.strip_prefix("\\\\")?;
    let host = rest.split('\\').next()?.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

pub fn normalize_share_root_for_net_use(path: &str) -> Option<String> {
    let unified = path.trim().replace('/', "\\");
    let rest = unified.strip_prefix("\\\\")?;
    let mut parts = rest.split('\\').filter(|s| !s.is_empty());
    let host = parts.next()?;
    let share = parts.next()?;
    Some(format!("\\\\{}\\{}", host, share))
}

pub fn extract_android_volume_and_rel(source_path: &str) -> Option<(Option<String>, Vec<String>)> {
    let unified = source_path.trim().replace('\\', "/");
    if unified.is_empty() || unified.contains('\0') {
        return None;
    }
    let raw_parts: Vec<&str> = unified.split('/').filter(|s| !s.is_empty()).collect();
    if raw_parts.is_empty() {
        return None;
    }
    if raw_parts.iter().any(|p| *p == "..") {
        return None;
    }

    if raw_parts.len() >= 4
        && raw_parts[0] == "storage"
        && raw_parts[1] == "emulated"
        && raw_parts[2] == "0"
    {
        return Some((
            Some("emulated".to_string()),
            raw_parts[3..].iter().map(|s| s.to_string()).collect(),
        ));
    }

    if raw_parts.len() >= 3 && raw_parts[0] == "storage" {
        let vol = raw_parts[1];
        if vol != "self" && vol != "emulated" {
            return Some((
                Some(vol.to_string()),
                raw_parts[2..].iter().map(|s| s.to_string()).collect(),
            ));
        }
    }

    if raw_parts.len() >= 4
        && raw_parts[0] == "mnt"
        && (raw_parts[1] == "media_rw" || raw_parts[1] == "usb")
    {
        return Some((
            Some(raw_parts[2].to_string()),
            raw_parts[3..].iter().map(|s| s.to_string()).collect(),
        ));
    }

    Some((None, raw_parts.iter().map(|s| s.to_string()).collect()))
}

fn join_parts(base: &Path, parts: &[String]) -> PathBuf {
    let mut p = base.to_path_buf();
    for seg in parts {
        p.push(seg);
    }
    p
}

/// Searches `root` for the real original video file matching `rel_parts`.
/// Only returns a path when `.is_file()` succeeds.
pub fn find_matching_video_under_root(
    root: &Path,
    vol_id: Option<&str>,
    rel_parts: &[String],
) -> Option<PathBuf> {
    if rel_parts.is_empty() {
        return None;
    }

    // 1. Direct match: `<root>/<rel_parts>`
    let direct = join_parts(root, rel_parts);
    if direct.is_file() {
        return Some(direct);
    }

    // 2. Volume-prefixed match: `<root>/<vol_id>/<rel_parts>`
    if let Some(vol) = vol_id {
        if !vol.is_empty() && vol != ".." && !vol.contains(['/', '\\']) {
            let mut p = root.join(vol);
            for seg in rel_parts {
                p.push(seg);
            }
            if p.is_file() {
                return Some(p);
            }
        }
    }

    // 3. Zidoo 1-level disk label auto-match: `<root>/<disk_label>/<rel_parts>`
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let child = entry.path();
            if child.is_dir() {
                let candidate = join_parts(&child, rel_parts);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    // 4. Deep configured root: strip leading prefixes of `rel_parts` (keep at least filename)
    if rel_parts.len() > 1 {
        for skip in 1..rel_parts.len() {
            let candidate = join_parts(root, &rel_parts[skip..]);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

pub fn probe_smb_port(host: &str, timeout_ms: u64) -> bool {
    let Ok(ip) = host.trim().parse::<Ipv4Addr>() else {
        return false;
    };
    if !is_allowed_lan_ip(host) {
        return false;
    }
    let addr = SocketAddr::from((ip, 445));
    TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms)).is_ok()
}

pub fn explain_windows_smb_error(err: &std::io::Error) -> String {
    match err.raw_os_error() {
        Some(1272) => {
            "Win11 默认拦截无密码来宾访问 (错误 1272)。请在芝杜 Samba 设置账号密码，并在下方填入连接一次".to_string()
        }
        Some(1326) | Some(5) | Some(86) => {
            "SMB 账号或密码验证失败，请核对芝杜/NAS 的 Samba 凭据后重新连接".to_string()
        }
        Some(53) | Some(67) | Some(64) => {
            "共享路径不存在或目标设备未开启 Samba 服务".to_string()
        }
        Some(1219) => {
            "Windows 已用其他凭据连接过该共享，请先断开或改用同一组账号连接".to_string()
        }
        Some(code) => format!("SMB 错误 ({}): {}", code, err),
        None => err.to_string(),
    }
}

pub fn connect_smb_share(root_path: &str, username: &str, password: &str) -> Result<String, String> {
    let share_root = normalize_share_root_for_net_use(root_path)
        .ok_or_else(|| "请输入有效的 UNC 共享路径，例如 \\\\192.168.2.88\\Share".to_string())?;
    let host = parse_unc_host(&share_root)
        .ok_or_else(|| "无法从共享路径解析主机 IP".to_string())?;
    if !is_allowed_lan_ip(&host) {
        return Err(format!("安全限制：仅允许连接局域网 IPv4 地址（当前: {}）", host));
    }
    if !probe_smb_port(&host, 800) {
        return Err(format!("{} 的 445 端口未响应，请确认芝杜已开启 Samba 服务", host));
    }

    let mut cmd = Command::new("net");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.arg("use").arg(&share_root).arg(password);
    let user_trim = username.trim();
    if !user_trim.is_empty() {
        cmd.arg(format!("/user:{}", user_trim));
    }
    cmd.arg("/persistent:yes");

    let output = cmd
        .output()
        .map_err(|e| format!("无法执行 Windows net use: {}", e))?;
    if output.status.success() {
        Ok(format!("已通过 Windows 凭据连接 {}", share_root))
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        if detail.contains("1272") {
            Err("Win11 默认拦截无密码来宾访问 (1272)，请在芝杜开启带密码的 Samba 账号".to_string())
        } else {
            Err(format!("连接 {} 失败: {}", share_root, detail))
        }
    }
}

pub fn try_writeback_subtitle(
    cfg: &SmbConfig,
    client_ip: Option<&str>,
    source_path: &str,
    srt_bytes: &[u8],
) -> SmbWritebackOutcome {
    if !cfg.enabled {
        return SmbWritebackOutcome::Skipped("SMB 自动回写已关闭".to_string());
    }
    let Some((vol_id, rel_parts)) = extract_android_volume_and_rel(source_path) else {
        return SmbWritebackOutcome::Skipped("源路径格式非法，跳过 SMB 回写".to_string());
    };

    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut probed_hosts: Vec<(String, bool)> = Vec::new();
    let mut last_error: Option<String> = None;

    let mut is_host_reachable = |host: &str| -> bool {
        if let Some((_, ok)) = probed_hosts.iter().find(|(h, _)| h == host) {
            return *ok;
        }
        let ok = probe_smb_port(host, 400);
        probed_hosts.push((host.to_string(), ok));
        ok
    };

    let custom_root = cfg.root_path.trim();
    if !custom_root.is_empty() {
        if let Some(host) = parse_unc_host(custom_root) {
            if !is_allowed_lan_ip(&host) {
                return SmbWritebackOutcome::Failed(format!(
                    "拒绝非局域网 SMB 主机: {}",
                    host
                ));
            }
            if is_host_reachable(&host) {
                candidates.push(PathBuf::from(custom_root.replace('/', "\\")));
            } else {
                last_error = Some(format!(
                    "自定义 SMB 主机 {} 未开启 Samba 服务（445 端口未响应）",
                    host
                ));
            }
        } else {
            // Mapped local drive path such as Z:\Movies
            candidates.push(PathBuf::from(custom_root));
        }
    }

    if let Some(ip) = client_ip.map(str::trim).filter(|s| !s.is_empty()) {
        if is_allowed_lan_ip(ip) {
            if is_host_reachable(ip) {
                candidates.push(PathBuf::from(format!("\\\\{}\\Share", ip)));
                if let Some(ref vol) = vol_id {
                    if !vol.is_empty() && vol != "emulated" && vol != ".." {
                        candidates.push(PathBuf::from(format!("\\\\{}\\{}", ip, vol)));
                    }
                }
                candidates.push(PathBuf::from(format!("\\\\{}\\Storage", ip)));
            } else if last_error.is_none() {
                last_error = Some(format!(
                    "目标设备 {} 未开启 Samba 服务（445 端口未响应）",
                    ip
                ));
            }
        }
    }

    if candidates.is_empty() {
        return SmbWritebackOutcome::Failed(
            last_error.unwrap_or_else(|| "未配置 SMB 路径且未获取到可用的电视局域网 IP".to_string()),
        );
    }

    for root in candidates {
        match fs::read_dir(&root) {
            Ok(_) => {
                if let Some(video_path) =
                    find_matching_video_under_root(&root, vol_id.as_deref(), &rel_parts)
                {
                    let dest = sidecar_zh_srt_path(&video_path);
                    return match fs::write(&dest, srt_bytes) {
                        Ok(()) => SmbWritebackOutcome::Written(dest),
                        Err(e) => SmbWritebackOutcome::Failed(format!(
                            "写入 {} 失败: {}",
                            dest.display(),
                            explain_windows_smb_error(&e)
                        )),
                    };
                }
            }
            Err(e) => {
                let code = e.raw_os_error();
                if matches!(code, Some(1272) | Some(1326) | Some(5) | Some(86) | Some(1219)) {
                    last_error = Some(explain_windows_smb_error(&e));
                } else if last_error.is_none() {
                    last_error = Some(format!(
                        "访问 {} 失败: {}",
                        root.display(),
                        explain_windows_smb_error(&e)
                    ));
                }
            }
        }
    }

    SmbWritebackOutcome::Failed(last_error.unwrap_or_else(|| {
        format!(
            "已连上 SMB 共享，但未在共享目录下匹配到原视频：{}",
            rel_parts.join("/")
        )
    }))
}

pub fn test_smb_connection(cfg: &SmbConfig, fallback_ip: Option<&str>) -> Value {
    let custom_root = cfg.root_path.trim();
    let target = if !custom_root.is_empty() {
        if let Some(host) = parse_unc_host(custom_root) {
            if !is_allowed_lan_ip(&host) {
                return json!({
                    "ok": false,
                    "target": custom_root,
                    "folders": [],
                    "message": format!("安全限制：仅允许局域网 IPv4 地址 ({})", host)
                });
            }
            if !probe_smb_port(&host, 800) {
                return json!({
                    "ok": false,
                    "target": custom_root,
                    "folders": [],
                    "message": format!("{} 的 445 端口未响应，请先在芝杜开启 Samba 服务", host)
                });
            }
        }
        custom_root.replace('/', "\\")
    } else if let Some(ip) = fallback_ip.map(str::trim).filter(|s| is_allowed_lan_ip(s)) {
        if !probe_smb_port(ip, 800) {
            return json!({
                "ok": false,
                "target": format!("\\\\{}\\Share", ip),
                "folders": [],
                "message": format!("{} 的 445 端口未响应，请先在芝杜开启 Samba 服务", ip)
            });
        }
        format!("\\\\{}\\Share", ip)
    } else {
        return json!({
            "ok": false,
            "target": "",
            "folders": [],
            "message": "请填入芝杜/NAS 共享路径（如 \\\\192.168.2.88\\Share），或先让电视连接一次本机"
        });
    };

    match fs::read_dir(&target) {
        Ok(entries) => {
            let mut folders: Vec<String> = entries
                .flatten()
                .filter_map(|e| {
                    if e.path().is_dir() {
                        e.file_name().to_str().map(|s| s.to_string())
                    } else {
                        None
                    }
                })
                .take(12)
                .collect();
            folders.sort();
            json!({
                "ok": true,
                "target": target,
                "folders": folders,
                "message": format!("已连上 {}（发现 {} 个子目录）", target, folders.len())
            })
        }
        Err(e) => json!({
            "ok": false,
            "target": target,
            "folders": [],
            "message": explain_windows_smb_error(&e)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("livesub-smb-test-{}-{}", tag, nanos));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_lan_ips_and_unc_hosts() {
        assert!(is_allowed_lan_ip("192.168.2.88"));
        assert!(is_allowed_lan_ip("10.0.0.12"));
        assert!(is_allowed_lan_ip("127.0.0.1"));
        assert!(!is_allowed_lan_ip("8.8.8.8"));
        assert!(!is_allowed_lan_ip("example.com"));

        assert_eq!(
            parse_unc_host(r"\\192.168.2.88\Share\SATA"),
            Some("192.168.2.88".to_string())
        );
        assert_eq!(
            normalize_share_root_for_net_use(r"\\192.168.2.88\Share\SATA\Movies"),
            Some(r"\\192.168.2.88\Share".to_string())
        );
        assert_eq!(parse_unc_host("Z:\\Movies"), None);
    }

    #[test]
    fn extracts_android_volumes_and_blocks_traversal() {
        assert_eq!(
            extract_android_volume_and_rel("/storage/ABCD-1234/Shows/S02E01.mkv"),
            Some((
                Some("ABCD-1234".to_string()),
                vec!["Shows".to_string(), "S02E01.mkv".to_string()]
            ))
        );
        assert_eq!(
            extract_android_volume_and_rel("/mnt/media_rw/sda1/Movies/a.mkv"),
            Some((
                Some("sda1".to_string()),
                vec!["Movies".to_string(), "a.mkv".to_string()]
            ))
        );
        assert_eq!(
            extract_android_volume_and_rel("/storage/emulated/0/Download/a.mkv"),
            Some((
                Some("emulated".to_string()),
                vec!["Download".to_string(), "a.mkv".to_string()]
            ))
        );
        assert!(extract_android_volume_and_rel("/storage/ABCD-1234/../etc/passwd").is_none());
    }

    #[test]
    fn matches_video_direct_zidoo_child_and_deep_root() {
        let base = make_temp_dir("match");
        let direct_video = base.join("Movies").join("Dune.mkv");
        fs::create_dir_all(direct_video.parent().unwrap()).unwrap();
        fs::write(&direct_video, b"v").unwrap();

        let zidoo_video = base.join("SATA_4TB").join("Shows").join("S02E01.mkv");
        fs::create_dir_all(zidoo_video.parent().unwrap()).unwrap();
        fs::write(&zidoo_video, b"v").unwrap();

        // Direct match
        let hit1 = find_matching_video_under_root(
            &base,
            None,
            &["Movies".to_string(), "Dune.mkv".to_string()],
        );
        assert_eq!(hit1, Some(direct_video));

        // Zidoo 1-level disk label auto-match
        let hit2 = find_matching_video_under_root(
            &base,
            Some("ABCD-1234"),
            &["Shows".to_string(), "S02E01.mkv".to_string()],
        );
        assert_eq!(hit2, Some(zidoo_video.clone()));

        // Deep configured root (prefix stripping)
        let deep_root = base.join("SATA_4TB").join("Shows");
        let hit3 = find_matching_video_under_root(
            &deep_root,
            Some("ABCD-1234"),
            &["Shows".to_string(), "S02E01.mkv".to_string()],
        );
        assert_eq!(hit3, Some(zidoo_video));

        // Missing file returns None
        let miss = find_matching_video_under_root(
            &base,
            Some("ABCD-1234"),
            &["Shows".to_string(), "Missing.mkv".to_string()],
        );
        assert!(miss.is_none());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn deletes_only_subtitle_files_and_refuses_videos() {
        let base = make_temp_dir("delete-sub");
        let show_dir = base.join("SATA_4TB").join("Shows");
        fs::create_dir_all(&show_dir).unwrap();
        let video = show_dir.join("S01E01.mkv");
        let srt = show_dir.join("S01E01.zh.srt");
        fs::write(&video, b"video").unwrap();
        fs::write(&srt, b"1\n00:00:01,000 --> 00:00:02,000\nHi\n").unwrap();

        let cfg = SmbConfig {
            enabled: true,
            root_path: base.to_string_lossy().into_owned(),
            username: String::new(),
        };

        // Must refuse video deletion
        match try_delete_subtitle(&cfg, None, "/storage/ABCD-1234/Shows/S01E01.mkv") {
            SmbDeleteOutcome::Failed(_) => {}
            _ => panic!("should refuse deleting video"),
        }
        assert!(video.exists());

        // Must refuse traversal
        match try_delete_subtitle(&cfg, None, "/storage/ABCD-1234/../Shows/S01E01.zh.srt") {
            SmbDeleteOutcome::Failed(_) => {}
            _ => panic!("should refuse path traversal"),
        }
        assert!(srt.exists());

        // Must delete valid subtitle file
        match try_delete_subtitle(&cfg, None, "/storage/ABCD-1234/Shows/S01E01.zh.srt") {
            SmbDeleteOutcome::Deleted(p) => assert_eq!(p, srt),
            _ => panic!("expected subtitle deletion to succeed"),
        }
        assert!(!srt.exists());
        assert!(video.exists());

        let _ = fs::remove_dir_all(&base);
    }
}
