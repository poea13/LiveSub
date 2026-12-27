//! Pure-std HTTP/1.1 server implementing `SubNode v1` REST endpoints + built-in Chinese Web console.
//! Streams large binary uploads (up to 256 MB) directly to temp files to stay lightweight.

use crate::worker::{JobRequest, WorkerHandle};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_JSON_BODY: usize = 16 * 1024 * 1024;
const MAX_UPLOAD_BODY: u64 = 256 * 1024 * 1024;
const FAVICON_PNG: &[u8] = include_bytes!("../assets/favicon.png");
static UPLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

const INDEX_HTML: &str = include_str!("../assets/index.html");

pub fn run_http_server(port: u16, worker: WorkerHandle) -> Result<(), String> {
    let listener = TcpListener::bind(("0.0.0.0", port))
        .map_err(|e| format!("无法绑定 HTTP 端口 {}: {}", port, e))?;

    for stream in listener.incoming().flatten() {
        let w = worker.clone();
        let _ = thread::Builder::new()
            .name("subnode-http".to_string())
            .spawn(move || {
                let _ = handle_connection(stream, w);
            });
    }
    Ok(())
}

pub fn is_allowed_loopback_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return false;
    };
    if rest.contains(['/', '?', '#', '@', '\\']) {
        return false;
    }
    let (host, port_ok) = match rest.split_once(':') {
        Some((h, p)) => (h, !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
        None => (rest, true),
    };
    port_ok && matches!(host.to_ascii_lowercase().as_str(), "127.0.0.1" | "localhost")
}

fn send_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) {
    let mut head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n",
        status,
        content_type,
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn validate_lan_http_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("URL 格式非法或包含空白字符".to_string());
    }
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| "仅支持局域网 http:// 直读地址".to_string())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .trim();
    let ip: Ipv4Addr = host
        .parse()
        .map_err(|_| "直读地址主机必须是局域网 IPv4".to_string())?;
    if ip.is_private() || ip.is_loopback() || ip.is_link_local() {
        Ok(())
    } else {
        Err(format!("拒绝非局域网地址: {}", ip))
    }
}

fn send_json(stream: &mut TcpStream, status: &str, val: &Value) {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    send_response(stream, status, "application/json; charset=utf-8", &bytes, &[]);
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(10 + b - b'a'),
        b'A'..=b'F' => Some(10 + b - b'A'),
        _ => None,
    }
}

fn sanitize_ext(ext: &str) -> String {
    let clean: String = ext
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if clean.is_empty() {
        "bin".to_string()
    } else {
        clean.to_ascii_lowercase()
    }
}

fn read_exact_to_vec<R: Read>(reader: &mut R, len: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|e| format!("读取请求体失败: {}", e))?;
    Ok(buf)
}

fn stream_body_to_temp<R: Read>(reader: &mut R, len: u64, ext: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("livesub-node-uploads");
    let _ = fs::create_dir_all(&dir);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("upload-{}-{}.{}", ts, seq, sanitize_ext(ext)));
    let mut file = File::create(&path).map_err(|e| format!("创建临时文件失败: {}", e))?;

    let mut remaining = len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = reader
            .read(&mut buf[..to_read])
            .map_err(|e| {
                let _ = fs::remove_file(&path);
                format!("接收音频流失败: {}", e)
            })?;
        if n == 0 {
            let _ = fs::remove_file(&path);
            return Err("上传连接提前中断".to_string());
        }
        file.write_all(&buf[..n]).map_err(|e| {
            let _ = fs::remove_file(&path);
            format!("写入临时文件失败: {}", e)
        })?;
        remaining -= n as u64;
    }
    let _ = file.flush();
    Ok(path)
}

fn extract_http_url_host(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.split(':').next()?.trim();
    if crate::smb::is_allowed_lan_ip(host) {
        Some(host.to_string())
    } else {
        None
    }
}

fn handle_connection(stream: TcpStream, worker: WorkerHandle) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let peer_ip = stream.peer_addr().ok().map(|a| a.ip());
    let is_loopback = peer_ip.map(|ip| ip.is_loopback()).unwrap_or(false);
    let peer_ip_str = match peer_ip {
        Some(IpAddr::V4(v4)) if !v4.is_loopback() => {
            let s = v4.to_string();
            if let Ok(mut st) = worker.state.lock() {
                st.last_tv_ip = Some(s.clone());
            }
            Some(s)
        }
        _ => None,
    };
    let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::with_capacity(64 * 1024, stream);

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).map_err(|e| e.to_string())? == 0 {
        return Ok(());
    }
    let mut parts = req_line.trim().split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: u64 = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let origin_hdr = headers.get("origin").map(String::as_str);
    if method == "OPTIONS" {
        if let Some(orig) = origin_hdr {
            if is_allowed_loopback_origin(orig) {
                send_response(
                    &mut writer,
                    "204 No Content",
                    "text/plain",
                    &[],
                    &[
                        ("Access-Control-Allow-Origin", orig),
                        ("Vary", "Origin"),
                        ("Access-Control-Allow-Methods", "GET, POST, OPTIONS"),
                        (
                            "Access-Control-Allow-Headers",
                            "Content-Type, X-Title, X-Ext, X-Target-Lang, X-Bilingual, X-Source-Path",
                        ),
                    ],
                );
                return Ok(());
            }
        }
        send_response(&mut writer, "403 Forbidden", "text/plain", b"forbidden origin", &[]);
        return Ok(());
    }

    // Block cross-site CSRF POSTs from browsers (native TV OkHttp requests omit `Origin`).
    if method == "POST" {
        if let Some(orig) = origin_hdr {
            if !is_allowed_loopback_origin(orig) {
                send_json(
                    &mut writer,
                    "403 Forbidden",
                    &json!({"ok": false, "error": "拒绝跨站请求 (CSRF 防护)"}),
                );
                return Ok(());
            }
        }
    }

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            send_response(
                &mut writer,
                "200 OK",
                "text/html; charset=utf-8",
                INDEX_HTML.as_bytes(),
                &[],
            );
        }
        ("GET", "/favicon.png") | ("GET", "/favicon.ico") => {
            send_response(&mut writer, "200 OK", "image/png", FAVICON_PNG, &[]);
        }
        ("GET", "/health") => {
            send_response(&mut writer, "200 OK", "text/plain; charset=utf-8", b"ok", &[]);
        }
        ("GET", "/v1/probe") => {
            let beacon = {
                let s = worker.state.lock().unwrap();
                s.beacon()
            };
            let val = serde_json::to_value(&beacon).unwrap_or_else(|_| json!({}));
            send_json(&mut writer, "200 OK", &val);
        }
        ("POST", "/v1/refresh") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台刷新节点状态"}));
                return Ok(());
            }
            let beacon = {
                let mut s = worker.state.lock().unwrap();
                s.refresh_capabilities();
                s.beacon()
            };
            let val = serde_json::to_value(&beacon).unwrap_or_else(|_| json!({}));
            send_json(&mut writer, "200 OK", &val);
        }
        ("GET", "/v1/settings") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台读取设置"}));
                return Ok(());
            }
            let pacing = worker.state.lock().unwrap().user_config.subtitle_pacing.clone();
            send_json(&mut writer, "200 OK", &json!({ "subtitle_pacing": pacing }));
        }
        ("POST", "/v1/settings") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台修改设置"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": e.to_string()}));
                    return Ok(());
                }
            };
            let Some(pacing) = v.get("subtitle_pacing").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()) else {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "缺少 subtitle_pacing"}));
                return Ok(());
            };
            if !matches!(pacing.as_str(), "compact" | "standard" | "relaxed") {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "仅支持 compact / standard / relaxed"}));
                return Ok(());
            }
            {
                let mut s = worker.state.lock().unwrap();
                s.user_config.subtitle_pacing = pacing.clone();
                if let Err(e) = s.user_config.save() {
                    send_json(&mut writer, "500 Internal Server Error", &json!({"ok": false, "error": e}));
                    return Ok(());
                }
            }
            send_json(&mut writer, "200 OK", &json!({ "ok": true, "subtitle_pacing": pacing }));
        }
        ("GET", "/v1/version") => {
            let manifest_url = worker.state.lock().unwrap().user_config.update_manifest_url.clone();
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "pc_version": crate::models::APP_VERSION,
                    "tv_version": crate::models::TV_COMPANION_VERSION,
                    "update_manifest_url": manifest_url
                }),
            );
        }
        ("POST", "/v1/update/check") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台检查更新"}));
                return Ok(());
            }
            let body = if content_len > 0 && content_len <= MAX_JSON_BODY as u64 {
                read_exact_to_vec(&mut reader, content_len as usize)?
            } else {
                Vec::new()
            };
            let mut url = worker.state.lock().unwrap().user_config.update_manifest_url.clone();
            if !body.is_empty() {
                if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                    if let Some(new_u) = v.get("manifest_url").and_then(Value::as_str) {
                        let trimmed = new_u.trim().to_string();
                        if trimmed != url {
                            url = trimmed.clone();
                            let mut s = worker.state.lock().unwrap();
                            s.user_config.update_manifest_url = trimmed;
                            let _ = s.user_config.save();
                        }
                    }
                }
            }
            let res = crate::models::check_for_update(&url);
            send_json(&mut writer, "200 OK", &res);
        }
        ("GET", "/v1/models/catalog") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台读取模型目录"}));
                return Ok(());
            }
            let payload = {
                let s = worker.state.lock().unwrap();
                crate::models::build_catalog_payload(
                    &s.hardware,
                    &s.ollama_models,
                    &s.ollama_model,
                    &s.model_pulls,
                )
            };
            send_json(&mut writer, "200 OK", &payload);
        }
        ("POST", "/v1/models/select") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台切换模型"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            let model = v.get("model").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if model.is_empty() {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "缺少模型名"}));
                return Ok(());
            }
            let mut s = worker.state.lock().unwrap();
            s.user_config.selected_llm = Some(model.clone());
            s.user_config.llm_backend = "ollama".to_string();
            s.ollama_model = model.clone();
            if let Err(e) = s.user_config.save() {
                send_json(&mut writer, "500 Internal Server Error", &json!({"ok": false, "error": e}));
                return Ok(());
            }
            s.refresh_capabilities();
            send_json(&mut writer, "200 OK", &json!({"ok": true, "active_model": model}));
        }
        ("POST", "/v1/models/pull") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台下载模型"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            let model = v.get("model").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let (ollama_url, pulls) = {
                let s = worker.state.lock().unwrap();
                (s.ollama_url.clone(), s.model_pulls.clone())
            };
            match crate::models::start_ollama_pull(model.clone(), ollama_url, pulls, worker.state.clone()) {
                Ok(()) => send_json(&mut writer, "202 Accepted", &json!({"ok": true, "model": model})),
                Err(err) => send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": err})),
            }
        }
        ("POST", "/v1/models/delete") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台删除模型"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            let model = v.get("model").and_then(Value::as_str).unwrap_or("").trim().to_string();
            match crate::models::delete_ollama_model(&model, &worker.state) {
                Ok(()) => send_json(&mut writer, "200 OK", &json!({"ok": true})),
                Err(err) => send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": err})),
            }
        }
        ("POST", "/v1/models/install-ollama") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台安装组件"}));
                return Ok(());
            }
            let pulls = worker.state.lock().unwrap().model_pulls.clone();
            match crate::models::start_install_ollama_winget(pulls, worker.state.clone()) {
                Ok(()) => send_json(&mut writer, "202 Accepted", &json!({"ok": true})),
                Err(err) => send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": err})),
            }
        }
        ("GET", "/v1/api/config") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台读取 API 配置"}));
                return Ok(());
            }
            let cfg = worker.state.lock().unwrap().user_config.clone();
            let plain_mask = cfg
                .api_keys_enc
                .get(&cfg.api_preset)
                .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                .map(|k| crate::models::mask_api_key(&k))
                .unwrap_or_default();
            let has_key = !plain_mask.is_empty();
            let saved_presets: Vec<String> = cfg.api_keys_enc.keys().cloned().collect();
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "llm_backend": cfg.llm_backend,
                    "api_preset": cfg.api_preset,
                    "api_base_url": cfg.api_base_url,
                    "api_model": cfg.api_model,
                    "has_key": has_key,
                    "key_mask": plain_mask,
                    "saved_presets": saved_presets,
                    "presets": crate::models::api_presets_json()
                }),
            );
        }
        ("POST", "/v1/api/config") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台修改 API 配置"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            let mut s = worker.state.lock().unwrap();
            if let Some(b) = v.get("llm_backend").and_then(Value::as_str) {
                s.user_config.llm_backend = if b == "api" { "api".to_string() } else { "ollama".to_string() };
            }
            if let Some(p) = v.get("api_preset").and_then(Value::as_str) {
                let clean = p.trim();
                if !clean.is_empty() {
                    s.user_config.api_preset = clean.to_string();
                }
            }
            if let Some(u) = v.get("api_base_url").and_then(Value::as_str) {
                s.user_config.api_base_url = u.trim().to_string();
            }
            if let Some(m) = v.get("api_model").and_then(Value::as_str) {
                s.user_config.api_model = m.trim().to_string();
            }
            if let Some(raw_key) = v.get("api_key").and_then(Value::as_str) {
                let key_trim = raw_key.trim();
                if !key_trim.is_empty() {
                    match crate::models::dpapi_encrypt_key(key_trim) {
                        Ok(enc) => {
                            let preset = s.user_config.api_preset.clone();
                            s.user_config.api_keys_enc.insert(preset, enc);
                        }
                        Err(e) => {
                            send_json(&mut writer, "500 Internal Server Error", &json!({"ok": false, "error": e}));
                            return Ok(());
                        }
                    }
                }
            }
            if let Err(e) = s.user_config.save() {
                send_json(&mut writer, "500 Internal Server Error", &json!({"ok": false, "error": e}));
                return Ok(());
            }
            s.refresh_capabilities();
            let preset = s.user_config.api_preset.clone();
            let mask = s
                .user_config
                .api_keys_enc
                .get(&preset)
                .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                .map(|k| crate::models::mask_api_key(&k))
                .unwrap_or_default();
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "ok": true,
                    "llm_backend": s.user_config.llm_backend,
                    "api_preset": preset,
                    "has_key": !mask.is_empty(),
                    "key_mask": mask
                }),
            );
        }
        ("POST", "/v1/api/clear-key") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台清除密钥"}));
                return Ok(());
            }
            let body = if content_len > 0 && content_len <= MAX_JSON_BODY as u64 {
                read_exact_to_vec(&mut reader, content_len as usize)?
            } else {
                Vec::new()
            };
            let mut s = worker.state.lock().unwrap();
            let target_preset = if !body.is_empty() {
                serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|v| v.get("api_preset").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| s.user_config.api_preset.clone())
            } else {
                s.user_config.api_preset.clone()
            };
            s.user_config.api_keys_enc.remove(&target_preset);
            let _ = s.user_config.save();
            send_json(&mut writer, "200 OK", &json!({"ok": true, "api_preset": target_preset}));
        }
        ("POST", "/v1/api/test") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台测试 API"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let cfg = worker.state.lock().unwrap().user_config.clone();
            let preset = v
                .get("api_preset")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&cfg.api_preset);
            let base_url = v
                .get("api_base_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&cfg.api_base_url);
            let model = v
                .get("api_model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&cfg.api_model);
            let typed_key = v
                .get("api_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let key = if let Some(k) = typed_key {
                k.to_string()
            } else {
                cfg.api_keys_enc
                    .get(preset)
                    .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                    .unwrap_or_default()
            };
            if base_url.is_empty() || model.is_empty() {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "请填写 Base URL 和模型名称"}));
                return Ok(());
            }
            let tr = sub_translate::OpenAiBatchTranslator::new(base_url, model, &key);
            match tr.test_connection("zh") {
                Ok((ms, sample)) => send_json(
                    &mut writer,
                    "200 OK",
                    &json!({"ok": true, "latency_ms": ms, "sample": sample}),
                ),
                Err(err) => send_json(
                    &mut writer,
                    "200 OK",
                    &json!({"ok": false, "error": err}),
                ),
            }
        }
        ("GET", "/v1/asr/catalog") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台访问 ASR 模型目录"}));
                return Ok(());
            }
            let payload = {
                let mut s = worker.state.lock().unwrap();
                s.refresh_capabilities();
                crate::asr_models::build_asr_catalog_payload(&s)
            };
            send_json(&mut writer, "200 OK", &payload);
        }
        ("POST", "/v1/asr/select") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台切换 ASR 模型"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            let model = v.get("model").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !crate::asr_models::is_valid_asr_model_id(&model) {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "未知的 ASR 模型"}));
                return Ok(());
            }
            if !crate::asr_models::is_asr_model_installed(&model) {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "该 ASR 模型尚未下载完成"}));
                return Ok(());
            }
            {
                let mut s = worker.state.lock().unwrap();
                s.user_config.asr_backend = "local".to_string();
                s.user_config.selected_asr = Some(model.clone());
                if let Err(e) = s.user_config.save() {
                    send_json(&mut writer, "500 Internal Server Error", &json!({"ok": false, "error": e}));
                    return Ok(());
                }
                s.refresh_capabilities();
            }
            send_json(&mut writer, "200 OK", &json!({"ok": true, "selected_asr": model}));
        }
        ("POST", "/v1/asr/download") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台下载 ASR 模型"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            let model = v.get("model").and_then(Value::as_str).unwrap_or("").trim().to_string();
            match crate::asr_models::start_asr_model_download(worker.state.clone(), model) {
                Ok(()) => send_json(&mut writer, "202 Accepted", &json!({"ok": true})),
                Err(err) => send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": err})),
            }
        }
        ("POST", "/v1/asr/delete") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台删除 ASR 模型"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            let model = v.get("model").and_then(Value::as_str).unwrap_or("").trim();
            let res = {
                let mut s = worker.state.lock().unwrap();
                crate::asr_models::delete_asr_model(&mut s, model)
            };
            match res {
                Ok(()) => send_json(&mut writer, "200 OK", &json!({"ok": true})),
                Err(err) => send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": err})),
            }
        }
        ("GET", "/v1/asr/api/config") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台读取 ASR API 配置"}));
                return Ok(());
            }
            let cfg = worker.state.lock().unwrap().user_config.clone();
            let plain_mask = cfg
                .asr_api_keys_enc
                .get(&cfg.asr_api_preset)
                .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                .map(|k| crate::models::mask_api_key(&k))
                .unwrap_or_default();
            let assrt_mask = cfg
                .assrt_token_enc
                .as_deref()
                .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                .map(|k| crate::models::mask_api_key(&k))
                .unwrap_or_default();
            let saved_presets: Vec<String> = cfg.asr_api_keys_enc.keys().cloned().collect();
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "asr_backend": cfg.asr_backend,
                    "asr_api_preset": cfg.asr_api_preset,
                    "asr_api_base_url": cfg.asr_api_base_url,
                    "asr_api_model": cfg.asr_api_model,
                    "has_key": !plain_mask.is_empty(),
                    "key_mask": plain_mask,
                    "saved_presets": saved_presets,
                    "presets": crate::asr_models::asr_api_presets_json(),
                    "assrt_has_token": !assrt_mask.is_empty(),
                    "assrt_token_mask": assrt_mask
                }),
            );
        }
        ("POST", "/v1/asr/api/config") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台修改 ASR API 配置"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            let mut s = worker.state.lock().unwrap();
            if let Some(b) = v.get("asr_backend").and_then(Value::as_str) {
                s.user_config.asr_backend = if b == "api" { "api".to_string() } else { "local".to_string() };
            }
            if let Some(p) = v.get("asr_api_preset").and_then(Value::as_str) {
                let clean = p.trim();
                if !clean.is_empty() {
                    s.user_config.asr_api_preset = clean.to_string();
                }
            }
            if let Some(u) = v.get("asr_api_base_url").and_then(Value::as_str) {
                s.user_config.asr_api_base_url = u.trim().to_string();
            }
            if let Some(m) = v.get("asr_api_model").and_then(Value::as_str) {
                s.user_config.asr_api_model = m.trim().to_string();
            }
            if let Some(raw_key) = v.get("asr_api_key").and_then(Value::as_str) {
                let key_trim = raw_key.trim();
                if !key_trim.is_empty() {
                    match crate::models::dpapi_encrypt_key(key_trim) {
                        Ok(enc) => {
                            let preset = s.user_config.asr_api_preset.clone();
                            s.user_config.asr_api_keys_enc.insert(preset, enc);
                        }
                        Err(e) => {
                            send_json(&mut writer, "500 Internal Server Error", &json!({"ok": false, "error": e}));
                            return Ok(());
                        }
                    }
                }
            }
            if let Err(e) = s.user_config.save() {
                send_json(&mut writer, "500 Internal Server Error", &json!({"ok": false, "error": e}));
                return Ok(());
            }
            s.refresh_capabilities();
            let preset = s.user_config.asr_api_preset.clone();
            let mask = s
                .user_config
                .asr_api_keys_enc
                .get(&preset)
                .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                .map(|k| crate::models::mask_api_key(&k))
                .unwrap_or_default();
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "ok": true,
                    "asr_backend": s.user_config.asr_backend,
                    "asr_api_preset": preset,
                    "has_key": !mask.is_empty(),
                    "key_mask": mask
                }),
            );
        }
        ("POST", "/v1/asr/api/clear-key") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台清除 ASR 密钥"}));
                return Ok(());
            }
            let body = if content_len > 0 && content_len <= MAX_JSON_BODY as u64 {
                read_exact_to_vec(&mut reader, content_len as usize)?
            } else {
                Vec::new()
            };
            let mut s = worker.state.lock().unwrap();
            let target_preset = if !body.is_empty() {
                serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|v| v.get("asr_api_preset").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| s.user_config.asr_api_preset.clone())
            } else {
                s.user_config.asr_api_preset.clone()
            };
            s.user_config.asr_api_keys_enc.remove(&target_preset);
            let _ = s.user_config.save();
            send_json(&mut writer, "200 OK", &json!({"ok": true, "asr_api_preset": target_preset}));
        }
        ("POST", "/v1/asr/api/test") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台测试 ASR API"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let cfg = worker.state.lock().unwrap().user_config.clone();
            let preset = v
                .get("asr_api_preset")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&cfg.asr_api_preset);
            let base_url = v
                .get("asr_api_base_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&cfg.asr_api_base_url);
            let model = v
                .get("asr_api_model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&cfg.asr_api_model);
            let typed_key = v
                .get("asr_api_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let key = if let Some(k) = typed_key {
                k.to_string()
            } else {
                cfg.asr_api_keys_enc
                    .get(preset)
                    .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                    .unwrap_or_default()
            };
            match crate::asr_models::test_cloud_asr_connection(base_url, model, &key) {
                Ok((ms, sample)) => send_json(
                    &mut writer,
                    "200 OK",
                    &json!({"ok": true, "latency_ms": ms, "sample": sample}),
                ),
                Err(err) => send_json(&mut writer, "200 OK", &json!({"ok": false, "error": err})),
            }
        }
        ("POST", "/v1/subtitles/online/config") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台配置字幕源"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let clear = v.get("clear").and_then(Value::as_bool).unwrap_or(false);
            let mut s = worker.state.lock().unwrap();
            if clear {
                s.user_config.assrt_token_enc = None;
            } else if let Some(tok) = v.get("assrt_token").and_then(Value::as_str).map(str::trim) {
                if !tok.is_empty() {
                    match crate::models::dpapi_encrypt_key(tok) {
                        Ok(enc) => s.user_config.assrt_token_enc = Some(enc),
                        Err(e) => {
                            send_json(&mut writer, "500 Internal Server Error", &json!({"ok": false, "error": e}));
                            return Ok(());
                        }
                    }
                }
            }
            let _ = s.user_config.save();
            let mask = s
                .user_config
                .assrt_token_enc
                .as_deref()
                .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                .map(|k| crate::models::mask_api_key(&k))
                .unwrap_or_default();
            send_json(
                &mut writer,
                "200 OK",
                &json!({"ok": true, "assrt_has_token": !mask.is_empty(), "assrt_token_mask": mask}),
            );
        }
        ("POST", "/v1/subtitles/inspect") => {
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": e.to_string()}));
                    return Ok(());
                }
            };
            let info = if let Some(url) = v.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                if let Err(reason) = validate_lan_http_url(url) {
                    send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": reason}));
                    return Ok(());
                }
                crate::media::inspect_embedded_subtitles_url(url)
            } else if let Some(raw_p) = v.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                if !is_loopback {
                    send_json(&mut writer, "403 Forbidden", &json!({"ok": false, "error": "局域网请求不允许读取本机路径"}));
                    return Ok(());
                }
                let p = PathBuf::from(raw_p);
                if !p.is_file() {
                    send_json(&mut writer, "404 Not Found", &json!({"ok": false, "error": "视频文件不存在"}));
                    return Ok(());
                }
                crate::media::inspect_embedded_subtitles(&p)
            } else {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "缺少 path 或 url"}));
                return Ok(());
            };
            let mut val = serde_json::to_value(&info).unwrap_or_else(|_| json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("ok".to_string(), json!(true));
            }
            send_json(&mut writer, "200 OK", &val);
        }
        ("POST", "/v1/subtitles/extract-embedded") => {
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": e.to_string()}));
                    return Ok(());
                }
            };
            let Some(stream_index) = v.get("stream_index").and_then(Value::as_i64) else {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "缺少 stream_index"}));
                return Ok(());
            };
            let local_path = v.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let lan_url = v.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let extracted = if let Some(u) = lan_url {
                if let Err(reason) = validate_lan_http_url(u) {
                    send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": reason}));
                    return Ok(());
                }
                crate::media::extract_embedded_subtitle_by_index(std::ffi::OsStr::new(u), true, stream_index)
            } else if let Some(rp) = local_path {
                if !is_loopback {
                    send_json(&mut writer, "403 Forbidden", &json!({"ok": false, "error": "局域网请求不允许读取本机路径"}));
                    return Ok(());
                }
                let p = PathBuf::from(rp);
                crate::media::extract_embedded_subtitle_by_index(p.as_os_str(), false, stream_index)
            } else {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "缺少 path 或 url"}));
                return Ok(());
            };
            let srt_raw = match extracted {
                Ok(s) => s,
                Err(err) => {
                    send_json(&mut writer, "200 OK", &json!({"ok": false, "error": err}));
                    return Ok(());
                }
            };
            let mut entries = sub_core::parse_srt(&srt_raw);
            if entries.is_empty() {
                send_json(&mut writer, "200 OK", &json!({"ok": false, "error": "所选字幕轨为空"}));
                return Ok(());
            }
            sub_core::calibrate_subtitles(&mut entries);
            let count = entries.len();
            let out_bytes = sub_core::export_srt_utf8_bom(&entries, false);
            let srt_text = String::from_utf8_lossy(&out_bytes).into_owned();

            let mut written_path: Option<String> = None;
            if is_loopback {
                if let Some(rp) = local_path {
                    let p = PathBuf::from(rp);
                    let dest = crate::worker::sidecar_zh_srt_path(&p);
                    if fs::write(&dest, &out_bytes).is_ok() {
                        written_path = Some(dest.to_string_lossy().into_owned());
                    }
                }
            }
            if written_path.is_none() {
                if let Some(sp) = v.get("source_path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    let (cfg, fallback_ip) = {
                        let st = worker.state.lock().unwrap();
                        (st.smb_config.clone(), st.last_tv_ip.clone())
                    };
                    let lan_host = lan_url.and_then(extract_http_url_host);
                    let tv_ip = v.get("tv_ip").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                        .or(lan_host.as_deref())
                        .or(peer_ip_str.as_deref())
                        .or(fallback_ip.as_deref());
                    if let crate::smb::SmbWritebackOutcome::Written(dest) =
                        crate::smb::try_writeback_subtitle(&cfg, tv_ip, sp, &out_bytes)
                    {
                        written_path = Some(dest.to_string_lossy().into_owned());
                    }
                }
            }
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "ok": true,
                    "subtitle_count": count,
                    "written_path": written_path,
                    "srt_text": srt_text
                }),
            );
        }
        ("POST", "/v1/subtitles/online/search") => {
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": e.to_string()}));
                    return Ok(());
                }
            };
            let query = v.get("query").and_then(Value::as_str).unwrap_or("").trim();
            if query.is_empty() {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "搜索关键词不能为空"}));
                return Ok(());
            }
            let assrt_token = {
                let st = worker.state.lock().unwrap();
                st.user_config
                    .assrt_token_enc
                    .as_deref()
                    .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
            };
            let (queries_used, items) =
                crate::online_subs::search_online_subtitles(query, assrt_token.as_deref());
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "ok": true,
                    "queries_used": queries_used,
                    "items": items
                }),
            );
        }
        ("POST", "/v1/subtitles/online/download") => {
            let body = read_exact_to_vec(&mut reader, content_len.min(MAX_JSON_BODY as u64) as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": e.to_string()}));
                    return Ok(());
                }
            };
            let url = v.get("url").and_then(Value::as_str).unwrap_or("").trim();
            let ext = v.get("ext").and_then(Value::as_str).unwrap_or("srt").trim();
            let return_srt = v.get("return_srt").and_then(Value::as_bool).unwrap_or(true);
            if url.is_empty() {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "缺少下载 URL"}));
                return Ok(());
            }
            let assrt_token = {
                let st = worker.state.lock().unwrap();
                st.user_config
                    .assrt_token_enc
                    .as_deref()
                    .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
            };
            let (bytes, count) = match crate::online_subs::download_online_subtitle(
                url,
                ext,
                assrt_token.as_deref(),
            ) {
                Ok(pair) => pair,
                Err(err) => {
                    send_json(&mut writer, "200 OK", &json!({"ok": false, "error": err}));
                    return Ok(());
                }
            };

            let mut written_path: Option<String> = None;
            let mut smb_written = false;
            if is_loopback {
                if let Some(lp) = v.get("local_video_path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    let vp = PathBuf::from(lp);
                    if vp.is_file() {
                        let dest = crate::worker::sidecar_zh_srt_path(&vp);
                        if fs::write(&dest, &bytes).is_ok() {
                            written_path = Some(dest.to_string_lossy().into_owned());
                        }
                    }
                }
            }
            if written_path.is_none() {
                if let Some(sp) = v.get("source_path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    let (cfg, fallback_ip) = {
                        let st = worker.state.lock().unwrap();
                        (st.smb_config.clone(), st.last_tv_ip.clone())
                    };
                    let tv_ip = v.get("tv_ip").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                        .or(peer_ip_str.as_deref())
                        .or(fallback_ip.as_deref());
                    if let crate::smb::SmbWritebackOutcome::Written(dest) =
                        crate::smb::try_writeback_subtitle(&cfg, tv_ip, sp, &bytes)
                    {
                        written_path = Some(dest.to_string_lossy().into_owned());
                        smb_written = true;
                    }
                }
            }
            let include_text = return_srt || !smb_written;
            let srt_text = if include_text {
                Some(String::from_utf8_lossy(&bytes).into_owned())
            } else {
                None
            };
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "ok": true,
                    "subtitle_count": count,
                    "written_path": written_path,
                    "smb_written": smb_written,
                    "srt_text": srt_text
                }),
            );
        }
        ("POST", "/v1/pick-file") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台选择文件"}));
                return Ok(());
            }
            match crate::desktop::pick_media_file_dialog() {
                Some(path) => send_json(
                    &mut writer,
                    "200 OK",
                    &json!({ "cancelled": false, "path": path }),
                ),
                None => send_json(
                    &mut writer,
                    "200 OK",
                    &json!({ "cancelled": true }),
                ),
            }
        }
        ("POST", "/v1/shutdown") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台退出服务"}));
                return Ok(());
            }
            send_json(&mut writer, "200 OK", &json!({ "ok": true }));
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(250));
                crate::desktop::remove_tray_icon();
                std::process::exit(0);
            });
        }
        ("GET", "/v1/smb/config") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台读取 SMB 配置"}));
                return Ok(());
            }
            let (cfg, last_tv_ip) = {
                let s = worker.state.lock().unwrap();
                (s.smb_config.clone(), s.last_tv_ip.clone())
            };
            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "enabled": cfg.enabled,
                    "root_path": cfg.root_path,
                    "username": cfg.username,
                    "last_tv_ip": last_tv_ip
                }),
            );
        }
        ("POST", "/v1/smb/config") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台修改 SMB 设置"}));
                return Ok(());
            }
            if content_len > MAX_JSON_BODY as u64 {
                send_json(&mut writer, "413 Payload Too Large", &json!({"error": "body too large"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"error": e.to_string()}));
                    return Ok(());
                }
            };
            let enabled = v.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let root_path = v.get("root_path").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let username = v.get("username").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let password = v.get("password").and_then(Value::as_str).unwrap_or("");

            if !root_path.is_empty() {
                if let Some(host) = crate::smb::parse_unc_host(&root_path) {
                    if !crate::smb::is_allowed_lan_ip(&host) {
                        send_json(
                            &mut writer,
                            "400 Bad Request",
                            &json!({"error": format!("安全限制：仅允许局域网 IPv4 地址 ({})", host)}),
                        );
                        return Ok(());
                    }
                }
            }

            let new_cfg = crate::smb::SmbConfig {
                enabled,
                root_path: root_path.clone(),
                username: username.clone(),
            };
            if let Err(e) = new_cfg.save() {
                send_json(&mut writer, "500 Internal Server Error", &json!({"error": e}));
                return Ok(());
            }
            let fallback_ip = {
                let mut s = worker.state.lock().unwrap();
                s.smb_config = new_cfg.clone();
                s.last_tv_ip.clone()
            };

            let connect_msg = if !password.is_empty() {
                let target_root = if !root_path.is_empty() {
                    root_path
                } else if let Some(ip) = fallback_ip {
                    format!("\\\\{}\\Share", ip)
                } else {
                    String::new()
                };
                if target_root.is_empty() {
                    Some("已保存配置，请先填入共享路径后再连接账号密码".to_string())
                } else {
                    match crate::smb::connect_smb_share(&target_root, &username, password) {
                        Ok(msg) => Some(msg),
                        Err(err) => {
                            send_json(
                                &mut writer,
                                "200 OK",
                                &json!({
                                    "ok": false,
                                    "config": new_cfg,
                                    "connect_msg": err
                                }),
                            );
                            return Ok(());
                        }
                    }
                }
            } else {
                None
            };

            send_json(
                &mut writer,
                "200 OK",
                &json!({
                    "ok": true,
                    "config": new_cfg,
                    "connect_msg": connect_msg
                }),
            );
        }
        ("POST", "/v1/smb/test") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "仅允许本机工作台测试 SMB 连接"}));
                return Ok(());
            }
            let (cfg, last_tv_ip) = {
                let s = worker.state.lock().unwrap();
                (s.smb_config.clone(), s.last_tv_ip.clone())
            };
            let res = crate::smb::test_smb_connection(&cfg, last_tv_ip.as_deref());
            send_json(&mut writer, "200 OK", &res);
        }
        ("POST", "/v1/smb/delete-subtitle") => {
            if content_len > MAX_JSON_BODY as u64 {
                send_json(&mut writer, "413 Payload Too Large", &json!({"ok": false, "error": "body too large"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": e.to_string()}));
                    return Ok(());
                }
            };
            let subtitle_path = v
                .get("subtitle_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if subtitle_path.is_empty() {
                send_json(&mut writer, "400 Bad Request", &json!({"ok": false, "error": "缺少 subtitle_path"}));
                return Ok(());
            }
            let (cfg, fallback_ip) = {
                let s = worker.state.lock().unwrap();
                (s.smb_config.clone(), s.last_tv_ip.clone())
            };
            let tv_ip = v
                .get("tv_ip")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(peer_ip_str.as_deref())
                .or(fallback_ip.as_deref());

            match crate::smb::try_delete_subtitle(&cfg, tv_ip, subtitle_path) {
                crate::smb::SmbDeleteOutcome::Deleted(dest) => {
                    println!("[SMB] Delete subtitle OK -> {}", dest.display());
                    send_json(
                        &mut writer,
                        "200 OK",
                        &json!({
                            "ok": true,
                            "deleted_path": dest.to_string_lossy()
                        }),
                    );
                }
                crate::smb::SmbDeleteOutcome::Skipped(msg) => {
                    send_json(
                        &mut writer,
                        "200 OK",
                        &json!({
                            "ok": false,
                            "error": msg
                        }),
                    );
                }
                crate::smb::SmbDeleteOutcome::Failed(err) => {
                    send_json(
                        &mut writer,
                        "200 OK",
                        &json!({
                            "ok": false,
                            "error": err
                        }),
                    );
                }
            }
        }
        ("POST", "/v1/smb/writeback") => {
            if content_len > MAX_JSON_BODY as u64 {
                send_json(&mut writer, "413 Payload Too Large", &json!({"error": "body too large"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"error": e.to_string()}));
                    return Ok(());
                }
            };
            let source_path = v.get("source_path").and_then(Value::as_str).unwrap_or("").trim();
            let srt_text = v.get("srt").and_then(Value::as_str).unwrap_or("");
            if source_path.is_empty() || srt_text.trim().is_empty() {
                send_json(
                    &mut writer,
                    "400 Bad Request",
                    &json!({"ok": false, "error": "缺少 source_path 或字幕内容"}),
                );
                return Ok(());
            }
            let tv_ip = v
                .get("tv_ip")
                .and_then(Value::as_str)
                .filter(|s| crate::smb::is_allowed_lan_ip(s))
                .map(|s| s.to_string())
                .or_else(|| peer_ip_str.clone());
            let cfg = worker.state.lock().unwrap().smb_config.clone();
            match crate::smb::try_writeback_subtitle(
                &cfg,
                tv_ip.as_deref(),
                source_path,
                srt_text.as_bytes(),
            ) {
                crate::smb::SmbWritebackOutcome::Written(dest) => {
                    send_json(
                        &mut writer,
                        "200 OK",
                        &json!({
                            "ok": true,
                            "written_path": dest.to_string_lossy().into_owned(),
                            "error": null
                        }),
                    );
                }
                crate::smb::SmbWritebackOutcome::Skipped(msg) => {
                    send_json(
                        &mut writer,
                        "200 OK",
                        &json!({
                            "ok": false,
                            "written_path": null,
                            "error": msg
                        }),
                    );
                }
                crate::smb::SmbWritebackOutcome::Failed(err) => {
                    send_json(
                        &mut writer,
                        "200 OK",
                        &json!({
                            "ok": false,
                            "written_path": null,
                            "error": err
                        }),
                    );
                }
            }
        }
        ("GET", "/v1/jobs") => {
            let jobs = worker.state.lock().unwrap().list_jobs();
            let val = serde_json::to_value(&jobs).unwrap_or_else(|_| json!([]));
            send_json(&mut writer, "200 OK", &val);
        }
        ("POST", "/v1/jobs/translate-srt") => {
            if content_len > MAX_JSON_BODY as u64 {
                send_json(&mut writer, "413 Payload Too Large", &json!({"error":"srt too large"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len as usize)?;
            let ct = headers.get("content-type").map(String::as_str).unwrap_or("");
            let (title, srt_text, target_lang, bilingual, also_translate_en, source_path) = if ct.contains("json") {
                let v: Value = match serde_json::from_slice(&body) {
                    Ok(v) => v,
                    Err(e) => {
                        send_json(&mut writer, "400 Bad Request", &json!({"error": e.to_string()}));
                        return Ok(());
                    }
                };
                (
                    v.get("title").and_then(Value::as_str).unwrap_or("subtitle.srt").to_string(),
                    v.get("srt").and_then(Value::as_str).unwrap_or("").to_string(),
                    v.get("target_lang").and_then(Value::as_str).unwrap_or("zh").to_string(),
                    v.get("bilingual").and_then(Value::as_bool).unwrap_or(true),
                    v.get("also_translate_en").and_then(Value::as_bool).unwrap_or(false),
                    v.get("source_path")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                )
            } else {
                let t = headers
                    .get("x-title")
                    .map(|s| percent_decode(s))
                    .unwrap_or_else(|| "subtitle.srt".to_string());
                let lang = headers
                    .get("x-target-lang")
                    .cloned()
                    .unwrap_or_else(|| "zh".to_string());
                let bi = headers.get("x-bilingual").map(|s| s != "0").unwrap_or(true);
                let also_en = headers.get("x-also-translate-en").map(|s| s == "1").unwrap_or(false);
                let sp = headers
                    .get("x-source-path")
                    .map(|s| percent_decode(s))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                (t, String::from_utf8_lossy(&body).into_owned(), lang, bi, also_en, sp)
            };

            if srt_text.trim().is_empty() {
                send_json(&mut writer, "400 Bad Request", &json!({"error":"empty srt"}));
                return Ok(());
            }
            if crate::worker::is_asr_only_target(&target_lang) {
                send_json(
                    &mut writer,
                    "400 Bad Request",
                    &json!({"error": "仅听写模式仅适用于音视频文件；翻译 .srt 请选择「翻译为中文」或「翻译为英文」"}),
                );
                return Ok(());
            }
            let job_id = worker.submit(JobRequest::TranslateSrt {
                title,
                srt_text,
                target_lang,
                bilingual,
                also_translate_en,
                source_path,
                client_ip: peer_ip_str.clone(),
            });
            send_json(&mut writer, "202 Accepted", &json!({ "job_id": job_id }));
        }
        ("POST", "/v1/jobs/from-audio") => {
            if content_len == 0 || content_len > MAX_UPLOAD_BODY {
                send_json(
                    &mut writer,
                    "400 Bad Request",
                    &json!({"error": "invalid upload content-length (1..256MB)"}),
                );
                return Ok(());
            }
            let title = headers
                .get("x-title")
                .map(|s| percent_decode(s))
                .unwrap_or_else(|| "media".to_string());
            let ext = headers
                .get("x-ext")
                .map(String::as_str)
                .unwrap_or("bin");
            let target_lang = headers
                .get("x-target-lang")
                .cloned()
                .unwrap_or_else(|| "zh".to_string());
            let bilingual = headers.get("x-bilingual").map(|s| s != "0").unwrap_or(true);
            let also_translate_en = headers.get("x-also-translate-en").map(|s| s == "1").unwrap_or(false);
            let source_path = headers
                .get("x-source-path")
                .map(|s| percent_decode(s))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let tmp_path = stream_body_to_temp(&mut reader, content_len, ext)?;
            let job_id = worker.submit(JobRequest::FromAudioFile {
                title,
                file_path: tmp_path,
                target_lang,
                bilingual,
                also_translate_en,
                delete_after: true,
                source_path,
                client_ip: peer_ip_str.clone(),
            });
            send_json(&mut writer, "202 Accepted", &json!({ "job_id": job_id }));
        }
        ("POST", "/v1/jobs/from-path") => {
            if !is_loopback {
                send_json(&mut writer, "403 Forbidden", &json!({"error": "局域网请求不允许读取本机路径"}));
                return Ok(());
            }
            if content_len > MAX_JSON_BODY as u64 {
                send_json(&mut writer, "413 Payload Too Large", &json!({"error":"body too large"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"error": e.to_string()}));
                    return Ok(());
                }
            };
            let raw_p = v.get("path").and_then(Value::as_str).unwrap_or("").trim();
            if raw_p.is_empty() {
                send_json(&mut writer, "400 Bad Request", &json!({"error":"missing path"}));
                return Ok(());
            }
            let p = PathBuf::from(raw_p);
            if !p.exists() {
                send_json(
                    &mut writer,
                    "404 Not Found",
                    &json!({"error": format!("文件不存在: {}", p.display())}),
                );
                return Ok(());
            }
            let target_lang = v.get("target_lang").and_then(Value::as_str).unwrap_or("zh").to_string();
            let bilingual = v.get("bilingual").and_then(Value::as_bool).unwrap_or(true);
            let also_translate_en = v.get("also_translate_en").and_then(Value::as_bool).unwrap_or(false);
            let write_sidecar = v.get("write_sidecar").and_then(Value::as_bool).unwrap_or(true);
            let job_id = worker.submit(JobRequest::FromLocalPath {
                path: p,
                target_lang,
                bilingual,
                also_translate_en,
                write_sidecar,
            });
            send_json(&mut writer, "202 Accepted", &json!({ "job_id": job_id }));
        }
        ("POST", "/v1/jobs/from-url") => {
            if content_len > MAX_JSON_BODY as u64 {
                send_json(&mut writer, "413 Payload Too Large", &json!({"error":"body too large"}));
                return Ok(());
            }
            let body = read_exact_to_vec(&mut reader, content_len as usize)?;
            let v: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    send_json(&mut writer, "400 Bad Request", &json!({"error": e.to_string()}));
                    return Ok(());
                }
            };
            let url = v.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if let Err(reason) = validate_lan_http_url(&url) {
                send_json(&mut writer, "400 Bad Request", &json!({"error": reason}));
                return Ok(());
            }
            let title = v
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("lan-video")
                .to_string();
            let target_lang = v.get("target_lang").and_then(Value::as_str).unwrap_or("zh").to_string();
            let bilingual = v.get("bilingual").and_then(Value::as_bool).unwrap_or(true);
            let also_translate_en = v.get("also_translate_en").and_then(Value::as_bool).unwrap_or(false);
            let source_path = v
                .get("source_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let client_ip = extract_http_url_host(&url).or_else(|| peer_ip_str.clone());
            let job_id = worker.submit(JobRequest::FromLanUrl {
                title,
                url,
                target_lang,
                bilingual,
                also_translate_en,
                source_path,
                client_ip,
            });
            send_json(&mut writer, "202 Accepted", &json!({ "job_id": job_id }));
        }
        ("GET", p) if p.starts_with("/v1/jobs/") => {
            let rest = &p["/v1/jobs/".len()..];
            if let Some(job_id) = rest.strip_suffix("/result.en.srt") {
                match worker.state.lock().unwrap().get_secondary_result_srt(job_id) {
                    Some((title, suffix, bytes)) => {
                        let is_srt = std::path::Path::new(&title)
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.eq_ignore_ascii_case("srt"))
                            .unwrap_or(false);
                        let raw_stem = std::path::Path::new(&title)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&title);
                        let clean_stem = if is_srt {
                            crate::worker::strip_srt_lang_tag(raw_stem)
                        } else {
                            raw_stem
                        };
                        let safe_name = clean_stem.replace(['"', '\\', '/', ':'], "_");
                        let disp = format!("attachment; filename=\"{}{}\"", safe_name, suffix);
                        send_response(
                            &mut writer,
                            "200 OK",
                            "text/plain; charset=utf-8",
                            &bytes,
                            &[("Content-Disposition", &disp)],
                        );
                    }
                    None => send_json(&mut writer, "404 Not Found", &json!({"error":"secondary result not ready"})),
                }
            } else if let Some(job_id) = rest.strip_suffix("/result.srt") {
                match worker.state.lock().unwrap().get_result_srt(job_id) {
                    Some((title, suffix, bytes)) => {
                        let is_srt = std::path::Path::new(&title)
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.eq_ignore_ascii_case("srt"))
                            .unwrap_or(false);
                        let raw_stem = std::path::Path::new(&title)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&title);
                        let clean_stem = if is_srt {
                            crate::worker::strip_srt_lang_tag(raw_stem)
                        } else {
                            raw_stem
                        };
                        let safe_name = clean_stem.replace(['"', '\\', '/', ':'], "_");
                        let disp = format!("attachment; filename=\"{}{}\"", safe_name, suffix);
                        send_response(
                            &mut writer,
                            "200 OK",
                            "text/plain; charset=utf-8",
                            &bytes,
                            &[("Content-Disposition", &disp)],
                        );
                    }
                    None => send_json(&mut writer, "404 Not Found", &json!({"error":"result not ready"})),
                }
            } else {
                match worker.state.lock().unwrap().get_job(rest) {
                    Some(info) => {
                        let val = serde_json::to_value(&info).unwrap_or_else(|_| json!({}));
                        send_json(&mut writer, "200 OK", &val);
                    }
                    None => send_json(&mut writer, "404 Not Found", &json!({"error":"job not found"})),
                }
            }
        }
        _ => {
            send_json(&mut writer, "404 Not Found", &json!({"error": "not found"}));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_allowed_loopback_origin, validate_lan_http_url};

    #[test]
    fn validates_lan_http_urls() {
        assert!(validate_lan_http_url("http://192.168.1.100:18770/stream/abc/a.mkv").is_ok());
        assert!(validate_lan_http_url("http://10.0.0.5:18770/x").is_ok());
        assert!(validate_lan_http_url("http://127.0.0.1:18770/x").is_ok());
        assert!(validate_lan_http_url("https://example.com/a.mkv").is_err());
        assert!(validate_lan_http_url("http://8.8.8.8/a.mkv").is_err());
        assert!(validate_lan_http_url("file:///C:/a.mkv").is_err());
    }

    #[test]
    fn rejects_cross_origin_and_spoofed_localhost_origins() {
        assert!(is_allowed_loopback_origin("http://127.0.0.1:18769"));
        assert!(is_allowed_loopback_origin("http://localhost:18769"));
        assert!(is_allowed_loopback_origin("http://127.0.0.1"));
        assert!(is_allowed_loopback_origin("http://localhost"));
        assert!(!is_allowed_loopback_origin("https://evil.example"));
        assert!(!is_allowed_loopback_origin("http://localhost.evil.com"));
        assert!(!is_allowed_loopback_origin("http://127.0.0.1.evil.com"));
        assert!(!is_allowed_loopback_origin("http://127.0.0.1@evil.com"));
        assert!(!is_allowed_loopback_origin("https://127.0.0.1:18769"));
    }
}
