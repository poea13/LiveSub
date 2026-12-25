pub mod subnode;

use serde::{Deserialize, Serialize};
use std::net::UdpSocket;

pub use subnode::{
    detect_lan_ipv4s, discover_nodes_once, spawn_udp_beacon_responder, DiscoverMessage, JobInfo,
    JobStage, NodeBeacon, NodeCapabilities, NodeKind, SUBNODE_DISCOVERY_PORT, SUBNODE_HTTP_PORT,
    SUBNODE_PROTOCOL,
};

pub const DEFAULT_SYNC_PORT: u16 = 18766;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitlePacket {
    pub seq: u64,
    pub is_final: bool,
    pub source: String,
    pub translated: String,
    pub lang: String,
    pub timestamp_ms: u64,
}

impl SubtitlePacket {
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| format!("failed to serialize packet: {}", e))
    }

    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("failed to deserialize packet: {}", e))
    }
}

/// Lightweight LAN UDP broadcaster for streaming subtitles to Android TV / companion receivers.
pub struct UdpBroadcaster {
    socket: UdpSocket,
    target_addr: String,
}

impl UdpBroadcaster {
    pub fn bind_broadcast(port: u16) -> Result<Self, String> {
        let socket = UdpSocket::bind("0.0.0.0:0")
            .map_err(|e| format!("failed to bind UDP socket: {}", e))?;
        socket
            .set_broadcast(true)
            .map_err(|e| format!("failed to enable UDP broadcast: {}", e))?;
        Ok(Self {
            socket,
            target_addr: format!("255.255.255.255:{}", port),
        })
    }

    pub fn send(&self, packet: &SubtitlePacket) -> Result<(), String> {
        let data = packet.to_json_bytes()?;
        self.socket
            .send_to(&data, &self.target_addr)
            .map_err(|e| format!("failed to broadcast subtitle packet: {}", e))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_packet_roundtrip() {
        let pkt = SubtitlePacket {
            seq: 42,
            is_final: true,
            source: "Good evening".to_string(),
            translated: "晚上好".to_string(),
            lang: "en".to_string(),
            timestamp_ms: 123_456,
        };
        let bytes = pkt.to_json_bytes().expect("serialize");
        let back = SubtitlePacket::from_json_bytes(&bytes).expect("deserialize");
        assert_eq!(pkt, back);
    }
}
