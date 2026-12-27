//! SubNode v1 LAN auto-discovery & job protocol shared by Windows/macOS/Linux PC nodes,
//! Android phone companion nodes, cloud relays, and Android TV clients.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const SUBNODE_PROTOCOL: &str = "subnode/1";
pub const SUBNODE_DISCOVERY_PORT: u16 = 18768;
pub const SUBNODE_HTTP_PORT: u16 = 18769;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Pc,
    Phone,
    Cloud,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NodeCapabilities {
    pub asr: Vec<String>,
    pub translate: Vec<String>,
    pub extract_media: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeBeacon {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub protocol: String,
    pub node_id: String,
    pub node_name: String,
    pub node_kind: NodeKind,
    pub http_port: u16,
    pub lan_ips: Vec<String>,
    pub capabilities: NodeCapabilities,
    pub status: String,
    pub active_job: Option<String>,
}

impl NodeBeacon {
    pub fn new(
        node_id: String,
        node_name: String,
        node_kind: NodeKind,
        http_port: u16,
        capabilities: NodeCapabilities,
    ) -> Self {
        Self {
            msg_type: "beacon".to_string(),
            protocol: SUBNODE_PROTOCOL.to_string(),
            node_id,
            node_name,
            node_kind,
            http_port,
            lan_ips: detect_lan_ipv4s(),
            capabilities,
            status: "idle".to_string(),
            active_job: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverMessage {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub protocol: String,
}

impl DiscoverMessage {
    pub fn new() -> Self {
        Self {
            msg_type: "discover".to_string(),
            protocol: SUBNODE_PROTOCOL.to_string(),
        }
    }
}

impl Default for DiscoverMessage {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStage {
    Queued,
    Extracting,
    Transcribing,
    Translating,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobInfo {
    pub job_id: String,
    pub title: String,
    pub mode: String,
    pub stage: JobStage,
    pub progress: u8,
    pub detail: String,
    pub elapsed_ms: u64,
    pub subtitle_count: usize,
    pub sidecar_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_sidecar_path: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_secondary_srt: bool,
    pub error: Option<String>,
}

/// Detects likely LAN IPv4 addresses using pure-std UDP route probes (no packets sent).
pub fn detect_lan_ipv4s() -> Vec<String> {
    let mut ips = Vec::new();
    for target in ["192.168.1.1:80", "10.0.0.1:80", "172.16.0.1:80", "8.8.8.8:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    let ip = addr.ip();
                    if let std::net::IpAddr::V4(v4) = ip {
                        if !v4.is_loopback() && !v4.is_unspecified() {
                            let s = v4.to_string();
                            if !ips.contains(&s) {
                                ips.push(s);
                            }
                        }
                    }
                }
            }
        }
    }
    ips
}

/// Starts a background UDP beacon responder & periodic broadcaster.
/// Replies immediately to `{"type":"discover",...}` with a unicast `NodeBeacon`,
/// and broadcasts a beacon every 2 seconds to `255.255.255.255:<port>`.
pub fn spawn_udp_beacon_responder(
    state_fn: Arc<dyn Fn() -> NodeBeacon + Send + Sync>,
    port: u16,
    stop: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, String> {
    let socket = UdpSocket::bind(("0.0.0.0", port))
        .map_err(|e| format!("failed to bind UDP discovery port {}: {}", port, e))?;
    socket
        .set_broadcast(true)
        .map_err(|e| format!("failed to enable SO_BROADCAST: {}", e))?;
    socket
        .set_read_timeout(Some(Duration::from_millis(400)))
        .map_err(|e| format!("failed to set UDP read timeout: {}", e))?;

    let handle = thread::Builder::new()
        .name("subnode-udp-beacon".to_string())
        .spawn(move || {
            let mut buf = [0u8; 2048];
            let mut last_broadcast = Instant::now() - Duration::from_secs(10);
            let bcast_addr = format!("255.255.255.255:{}", port);

            while !stop.load(Ordering::Relaxed) {
                if last_broadcast.elapsed() >= Duration::from_secs(2) {
                    if let Ok(data) = serde_json::to_vec(&state_fn()) {
                        let _ = socket.send_to(&data, &bcast_addr);
                    }
                    last_broadcast = Instant::now();
                }

                match socket.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        if let Ok(msg) = serde_json::from_slice::<DiscoverMessage>(&buf[..n]) {
                            if msg.msg_type == "discover"
                                && msg.protocol.starts_with("subnode/")
                            {
                                if let Ok(data) = serde_json::to_vec(&state_fn()) {
                                    let _ = socket.send_to(&data, src);
                                }
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => {
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        })
        .map_err(|e| format!("failed to spawn UDP beacon thread: {}", e))?;

    Ok(handle)
}

/// Sends a UDP discover probe (both broadcast and loopback) and collects responding nodes.
pub fn discover_nodes_once(port: u16, timeout_ms: u64) -> Vec<(String, NodeBeacon)> {
    let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_read_timeout(Some(Duration::from_millis(120)));

    let Ok(payload) = serde_json::to_vec(&DiscoverMessage::new()) else {
        return Vec::new();
    };
    let _ = socket.send_to(&payload, format!("255.255.255.255:{}", port));
    let _ = socket.send_to(&payload, format!("127.0.0.1:{}", port));

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(150));
    let mut found: HashMap<String, (String, NodeBeacon)> = HashMap::new();
    let mut buf = [0u8; 4096];

    while Instant::now() < deadline {
        match socket.recv_from(&mut buf) {
            Ok((n, src)) => {
                if let Ok(beacon) = serde_json::from_slice::<NodeBeacon>(&buf[..n]) {
                    if beacon.msg_type == "beacon" && beacon.protocol.starts_with("subnode/") {
                        found.insert(beacon.node_id.clone(), (src.ip().to_string(), beacon));
                    }
                }
            }
            Err(_) => {}
        }
    }

    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacon_and_job_json_roundtrip() {
        let beacon = NodeBeacon::new(
            "node-test-1".to_string(),
            "TestPC".to_string(),
            NodeKind::Pc,
            SUBNODE_HTTP_PORT,
            NodeCapabilities {
                asr: vec!["qwen3-asr-1.7b-vulkan".to_string()],
                translate: vec!["ollama:gemma4:e2b".to_string()],
                extract_media: true,
            },
        );
        let j = serde_json::to_string(&beacon).expect("encode beacon");
        assert!(j.contains(r#""type":"beacon""#));
        assert!(j.contains(r#""node_kind":"pc""#));
        let back: NodeBeacon = serde_json::from_str(&j).expect("decode beacon");
        assert_eq!(beacon, back);

        let job = JobInfo {
            job_id: "j-1".to_string(),
            title: "Breaking.Bad.S01E01".to_string(),
            mode: "srt_translate".to_string(),
            stage: JobStage::Translating,
            progress: 50,
            detail: "4/8".to_string(),
            elapsed_ms: 1200,
            subtitle_count: 8,
            sidecar_path: None,
            secondary_sidecar_path: None,
            has_secondary_srt: false,
            error: None,
        };
        let jj = serde_json::to_string(&job).expect("encode job");
        assert!(jj.contains(r#""stage":"translating""#));
        let jback: JobInfo = serde_json::from_str(&jj).expect("decode job");
        assert_eq!(job, jback);

        // Backward-compat: legacy JSON omitting secondary fields must still decode cleanly.
        let legacy = r#"{"job_id":"j-0","title":"old","mode":"srt_translate","stage":"done","progress":100,"detail":"ok","elapsed_ms":50,"subtitle_count":1,"sidecar_path":null,"error":null}"#;
        let lback: JobInfo = serde_json::from_str(legacy).expect("decode legacy job");
        assert!(!lback.has_secondary_srt);
        assert!(lback.secondary_sidecar_path.is_none());
    }

    #[test]
    fn udp_discover_roundtrip_on_ephemeral_port() {
        let probe_sock = UdpSocket::bind("0.0.0.0:0").expect("bind probe");
        let port = probe_sock.local_addr().unwrap().port();
        drop(probe_sock);

        let stop = Arc::new(AtomicBool::new(false));
        let state_fn = Arc::new(|| {
            NodeBeacon::new(
                "unit-node-42".to_string(),
                "UnitPC".to_string(),
                NodeKind::Pc,
                18769,
                NodeCapabilities {
                    asr: vec!["qwen3-asr-1.7b-vulkan".to_string()],
                    translate: vec!["ollama:gemma4:e2b".to_string()],
                    extract_media: true,
                },
            )
        });
        let handle = spawn_udp_beacon_responder(state_fn, port, stop.clone())
            .expect("spawn udp beacon");
        thread::sleep(Duration::from_millis(60));

        let nodes = discover_nodes_once(port, 600);
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();

        assert!(
            nodes.iter().any(|(_, b)| b.node_id == "unit-node-42" && b.http_port == 18769),
            "expected unit-node-42 in discovered nodes: {:?}",
            nodes
        );
    }
}
