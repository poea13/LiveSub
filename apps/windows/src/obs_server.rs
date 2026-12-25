//! Minimal built-in localhost HTTP server for OBS Browser Source (`http://127.0.0.1:<port>/obs`).
//! Zero external crates, zero GPU usage, transparent vector-rendered subtitles in OBS.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const MAX_CONCURRENT_CONNS: usize = 16;

#[derive(Debug, Clone)]
pub struct ObsLatestEntry {
    pub id: u64,
    pub source: String,
    pub translated: String,
    pub lang: String,
}

#[derive(Debug, Clone)]
pub struct ObsPayload {
    pub version: u64,
    pub paused: bool,
    pub bilingual: bool,
    pub target_lang: String,
    pub age_ms: u64,
    pub draft_source: String,
    pub draft_translated: String,
    pub latest: Option<ObsLatestEntry>,
    pub prev: Option<ObsLatestEntry>,
}

impl ObsPayload {
    pub fn to_json(&self) -> String {
        let mut s = String::with_capacity(384);
        let _ = write!(
            s,
            "{{\"version\":{},\"paused\":{},\"bilingual\":{},\"target_lang\":\"{}\",\"age_ms\":{},\"draft_source\":\"{}\",\"draft_translated\":\"{}\",\"latest\":",
            self.version,
            if self.paused { "true" } else { "false" },
            if self.bilingual { "true" } else { "false" },
            json_escape(&self.target_lang),
            self.age_ms,
            json_escape(&self.draft_source),
            json_escape(&self.draft_translated),
        );
        write_entry_json(&mut s, &self.latest);
        s.push_str(",\"prev\":");
        write_entry_json(&mut s, &self.prev);
        s.push('}');
        s
    }
}

fn write_entry_json(s: &mut String, entry: &Option<ObsLatestEntry>) {
    if let Some(ref e) = entry {
        let _ = write!(
            s,
            "{{\"id\":{},\"source\":\"{}\",\"translated\":\"{}\",\"lang\":\"{}\"}}",
            e.id,
            json_escape(&e.source),
            json_escape(&e.translated),
            json_escape(&e.lang),
        );
    } else {
        s.push_str("null");
    }
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

pub struct ObsServer {
    port: u16,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl ObsServer {
    /// Start on `127.0.0.1:<preferred_port>`, falling back to `+1..=+10` if busy.
    /// Pass `0` in tests to let the OS assign an ephemeral port.
    pub fn start(
        preferred_port: u16,
        provider: Arc<dyn Fn() -> ObsPayload + Send + Sync>,
    ) -> Result<Self, String> {
        let listener = if preferred_port == 0 {
            TcpListener::bind(("127.0.0.1", 0))
                .map_err(|e| format!("failed to bind ephemeral OBS port: {}", e))?
        } else {
            let mut bound = None;
            let mut last_err = None;
            for offset in 0..=10u16 {
                let p = preferred_port.saturating_add(offset);
                match TcpListener::bind(("127.0.0.1", p)) {
                    Ok(l) => {
                        bound = Some(l);
                        break;
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            bound.ok_or_else(|| {
                format!(
                    "failed to bind OBS port {}..={}: {:?}",
                    preferred_port,
                    preferred_port.saturating_add(10),
                    last_err
                )
            })?
        };

        let port = listener
            .local_addr()
            .map_err(|e| format!("failed to read OBS local_addr: {}", e))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to set OBS listener nonblocking: {}", e))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let active = Arc::new(AtomicUsize::new(0));

        let join = thread::Builder::new()
            .name("livesub-obs-http".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if active.load(Ordering::Relaxed) >= MAX_CONCURRENT_CONNS {
                                drop(stream);
                                continue;
                            }
                            active.fetch_add(1, Ordering::Relaxed);
                            let prov = Arc::clone(&provider);
                            let act = Arc::clone(&active);
                            thread::spawn(move || {
                                handle_connection(stream, prov);
                                act.fetch_sub(1, Ordering::Relaxed);
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn OBS HTTP thread: {}", e))?;

        Ok(Self {
            port,
            stop,
            join: Some(join),
        })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/obs", self.port)
    }

    #[cfg(test)]
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for ObsServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    provider: Arc<dyn Fn() -> ObsPayload + Send + Sync>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_nonblocking(false);

    let mut buf = [0u8; 2048];
    let n = match stream.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or("/");

    if method == "OPTIONS" {
        let _ = write_response(&mut stream, "204 No Content", "text/plain; charset=utf-8", b"");
        return;
    }

    match path {
        "/" | "/obs" => {
            let _ = write_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                OBS_HTML.as_bytes(),
            );
        }
        "/api/subtitle" => {
            let json = provider().to_json();
            let _ = write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                json.as_bytes(),
            );
        }
        "/health" => {
            let _ = write_response(&mut stream, "200 OK", "text/plain; charset=utf-8", b"ok");
        }
        _ => {
            let _ = write_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"not found",
            );
        }
    }
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

const OBS_HTML: &str = r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>LiveSub OBS Overlay</title>
<style>
  html, body {
    margin: 0;
    padding: 0;
    width: 100%;
    height: 100%;
    background: transparent !important;
    overflow: hidden;
    font-family: "Microsoft YaHei UI", "Microsoft YaHei", "PingFang SC", "Segoe UI", sans-serif;
    -webkit-font-smoothing: antialiased;
  }
  #stage {
    box-sizing: border-box;
    width: 100%;
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-end;
    padding: 20px 36px 28px;
  }
  #box {
    max-width: 92%;
    text-align: center;
    border-radius: 14px;
    padding: 12px 26px;
    background: rgba(14, 16, 22, 0.58);
    transition: opacity 0.22s ease, transform 0.16s ease;
    opacity: 0;
    transform: translateY(4px);
  }
  #box.visible {
    opacity: 1;
    transform: translateY(0);
  }
  #box.no-bg {
    background: transparent !important;
    padding: 4px 12px;
  }
  #prev {
    font-size: 24px;
    font-weight: 500;
    line-height: 1.28;
    color: rgba(235, 240, 248, 0.72);
    margin-bottom: 6px;
    text-shadow:
      0 1px 4px rgba(0, 0, 0, 0.88),
      0 0 2px rgba(0, 0, 0, 0.9);
    word-break: break-word;
  }
  #prev:empty {
    display: none;
  }
  #primary {
    font-size: 34px;
    font-weight: 700;
    line-height: 1.32;
    color: #fff6d6;
    text-shadow:
      0 2px 6px rgba(0, 0, 0, 0.92),
      0 0 2px rgba(0, 0, 0, 0.95),
      1px 1px 0 rgba(0, 0, 0, 0.85),
      -1px -1px 0 rgba(0, 0, 0, 0.85);
    word-break: break-word;
  }
  #primary.draft {
    color: #e6ecf5;
  }
  #secondary {
    margin-top: 6px;
    font-size: 22px;
    font-weight: 500;
    line-height: 1.3;
    color: rgba(232, 238, 246, 0.92);
    text-shadow:
      0 2px 5px rgba(0, 0, 0, 0.92),
      0 0 2px rgba(0, 0, 0, 0.95);
    word-break: break-word;
  }
  #secondary:empty {
    display: none;
  }
</style>
</head>
<body>
<div id="stage">
  <div id="box">
    <div id="prev"></div>
    <div id="primary"></div>
    <div id="secondary"></div>
  </div>
</div>
<script>
(function () {
  const params = new URLSearchParams(window.location.search);
  const modeParam = (params.get("mode") || "").toLowerCase();
  const sizeParam = parseFloat(params.get("size") || "34");
  const bgParam = params.get("bg");
  const alignParam = (params.get("align") || "bottom").toLowerCase();
  const hideSec = parseFloat(params.get("hide") || "8");
  const linesParam = parseInt(params.get("lines") || "2", 10);

  const stage = document.getElementById("stage");
  const box = document.getElementById("box");
  const prevEl = document.getElementById("prev");
  const primaryEl = document.getElementById("primary");
  const secondaryEl = document.getElementById("secondary");

  if (alignParam === "top") {
    stage.style.justifyContent = "flex-start";
  } else if (alignParam === "center") {
    stage.style.justifyContent = "center";
  } else {
    stage.style.justifyContent = "flex-end";
  }

  const mainSize = Number.isFinite(sizeParam) && sizeParam >= 14 && sizeParam <= 96 ? sizeParam : 34;
  prevEl.style.fontSize = Math.max(14, Math.round(mainSize * 0.72)) + "px";
  primaryEl.style.fontSize = mainSize + "px";
  secondaryEl.style.fontSize = Math.max(12, Math.round(mainSize * 0.62)) + "px";

  if (bgParam !== null) {
    const alpha = parseFloat(bgParam);
    if (Number.isFinite(alpha)) {
      if (alpha <= 0) {
        box.classList.add("no-bg");
      } else {
        const a = Math.max(0, Math.min(1, alpha));
        box.style.background = "rgba(14, 16, 22, " + a + ")";
      }
    }
  }

  let lastVersion = -1;

  function pickLines(data) {
    const mode = modeParam || (data.bilingual ? "bilingual" : "translated");
    let prevText = "";
    let src = "";
    let tr = "";
    let isDraft = false;

    if (data.draft_source) {
      src = data.draft_source;
      tr = data.draft_translated || "";
      isDraft = true;
      if (linesParam >= 2 && data.latest) {
        prevText = (mode === "source" ? data.latest.source : (data.latest.translated || data.latest.source)) || "";
      }
    } else if (data.latest) {
      src = data.latest.source || "";
      tr = data.latest.translated || "";
      if (linesParam >= 2 && data.prev) {
        prevText = (mode === "source" ? data.prev.source : (data.prev.translated || data.prev.source)) || "";
      }
    }

    if (!src && !tr) {
      return { prev: "", primary: "", secondary: "", isDraft: false };
    }
    if (mode === "source") {
      return { prev: prevText, primary: src || tr, secondary: "", isDraft };
    }
    if (mode === "translated") {
      return { prev: prevText, primary: tr || src, secondary: "", isDraft };
    }
    if (tr && src) {
      return { prev: prevText, primary: tr, secondary: src, isDraft };
    }
    return { prev: prevText, primary: tr || src, secondary: "", isDraft };
  }

  async function poll() {
    try {
      const resp = await fetch("/api/subtitle", { cache: "no-store" });
      if (!resp.ok) return;
      const data = await resp.json();
      const lines = pickLines(data);
      const hasContent = !!lines.primary;

      if (data.version !== lastVersion) {
        lastVersion = data.version;
        prevEl.textContent = lines.prev;
        primaryEl.textContent = lines.primary;
        secondaryEl.textContent = lines.secondary;
        primaryEl.classList.toggle("draft", lines.isDraft);
      }

      const staleByServer = Number.isFinite(data.age_ms) && hideSec > 0 && data.age_ms > hideSec * 1000;
      const shouldShow = hasContent && !staleByServer;
      box.classList.toggle("visible", shouldShow);
    } catch (_err) {
      // Keep last subtitle briefly during transient polls.
    }
  }

  poll();
  setInterval(poll, 80);
})();
</script>
</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn http_get(port: u16, path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect failed");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            path, port
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn obs_server_serves_html_and_live_json() {
        let provider = Arc::new(|| ObsPayload {
            version: 7,
            paused: false,
            bilingual: true,
            target_lang: "zh".to_string(),
            age_ms: 120,
            draft_source: String::new(),
            draft_translated: String::new(),
            latest: Some(ObsLatestEntry {
                id: 3,
                source: "Hello \"OBS\"!".to_string(),
                translated: "你好 OBS！".to_string(),
                lang: "en".to_string(),
            }),
            prev: Some(ObsLatestEntry {
                id: 2,
                source: "Previous line".to_string(),
                translated: "上一句字幕".to_string(),
                lang: "en".to_string(),
            }),
        });
        let srv = ObsServer::start(0, provider).expect("ObsServer failed to start");
        let port = srv.port();

        let html = http_get(port, "/obs");
        assert!(html.starts_with("HTTP/1.1 200 OK"), "unexpected html status: {}", html);
        assert!(html.contains("background: transparent !important;"));
        assert!(html.contains("/api/subtitle"));

        let json = http_get(port, "/api/subtitle");
        assert!(json.starts_with("HTTP/1.1 200 OK"), "unexpected json status: {}", json);
        assert!(json.contains("\"version\":7"));
        assert!(json.contains("Hello \\\"OBS\\\"!"));
        assert!(json.contains("你好 OBS！"));
    }
}
