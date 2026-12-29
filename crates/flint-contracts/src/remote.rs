//! Shared Peer remote assistance constants, invite URI codec, secret hashing, and address policy.

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use thiserror::Error;

pub const LOCAL_NODE_ID: &str = "local";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeTarget<'a> {
    Omitted,
    Local,
    Peer(&'a str),
}

pub fn parse_node_target(node_id: Option<&str>) -> NodeTarget<'_> {
    match node_id.filter(|n| !n.is_empty()) {
        None => NodeTarget::Omitted,
        Some(LOCAL_NODE_ID) => NodeTarget::Local,
        Some(peer_id) => NodeTarget::Peer(peer_id),
    }
}
pub const PEER_PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_CAPABILITIES: &[&str] = &["apps", "shell", "attach", "preview", "exec"];

pub const MAX_INVITE_ADDRESSES: usize = 8;
pub const PEER_PREAUTH_MAX_FRAME_BYTES: usize = 64 * 1024;
pub const PEER_PREAUTH_TIMEOUT: Duration = Duration::from_secs(10);

pub const INVITE_TTL: Duration = Duration::from_secs(30 * 60);
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
pub const RECONNECT_WINDOW: Duration = Duration::from_secs(2 * 60);
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub const GOODBYE_WRITE_TIMEOUT: Duration = Duration::from_secs(1);
pub const PEER_LIST_APPS_TIMEOUT: Duration = Duration::from_secs(3);

pub const INVITE_URI_PREFIX: &str = "flint://assist?v=1&p=";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitePayload {
    pub v: u32,
    pub addrs: Vec<String>,
    /// Base64URL-encoded SHA-256 fingerprint of the initiator's ephemeral TLS public key (SPKI DER).
    pub fp: String,
    /// High-entropy 256-bit one-time invite secret (Base64URL).
    pub secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

pub fn generate_secret_256() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| anyhow::anyhow!("cannot read OS randomness: {err}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn generate_peer_id() -> Result<String> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).map_err(|err| anyhow::anyhow!("cannot read OS randomness: {err}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn hash_secret(secret: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hasher.finalize().into()
}

pub fn sha256_base64url(data: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(data).into();
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    !a.is_empty() && a.len() == b.len() && a.iter().zip(b.iter()).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[derive(Debug, Error)]
pub enum PeerAddressError {
    #[error("invalid remote peer address {raw:?}: {source}")]
    InvalidFormat {
        raw: String,
        #[source]
        source: std::net::AddrParseError,
    },
    #[error("remote peer port must be non-zero in {raw:?}")]
    ZeroPort { raw: String },
    #[error("remote peer address {ip} is outside allowed private or Tailscale network ranges")]
    PolicyBlocked { ip: IpAddr },
}

pub fn is_ula_ipv6(v6: std::net::Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

pub fn is_link_local_ipv6(v6: std::net::Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            // CGNAT / Tailscale shared address space 100.64.0.0/10
            octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
        }
        IpAddr::V6(v6) => {
            // Tailscale ULA prefix fd7a:115c:a1e0::/48
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

pub fn classify_ip(ip: IpAddr) -> crate::protocol::NetworkAddressKind {
    use crate::protocol::NetworkAddressKind;
    if ip.is_loopback() {
        NetworkAddressKind::Loopback
    } else if is_tailscale_ip(ip) {
        NetworkAddressKind::Tailscale
    } else {
        match ip {
            IpAddr::V4(v4) if v4.is_private() => NetworkAddressKind::Lan,
            IpAddr::V6(v6) if is_ula_ipv6(v6) => NetworkAddressKind::Lan,
            _ => NetworkAddressKind::Unknown,
        }
    }
}

pub fn is_allowed_peer_ip(ip: IpAddr) -> bool {
    if cfg!(any(feature = "test-runtime", test)) && ip.is_loopback() {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || is_tailscale_ip(ip),
        IpAddr::V6(v6) => is_ula_ipv6(v6) || is_link_local_ipv6(v6),
    }
}

pub fn parse_peer_addr_checked(raw: &str) -> std::result::Result<SocketAddr, PeerAddressError> {
    let addr: SocketAddr = raw.parse().map_err(|source| PeerAddressError::InvalidFormat {
        raw: raw.to_string(),
        source,
    })?;
    if addr.port() == 0 {
        return Err(PeerAddressError::ZeroPort { raw: raw.to_string() });
    }
    if !is_allowed_peer_ip(addr.ip()) {
        return Err(PeerAddressError::PolicyBlocked { ip: addr.ip() });
    }
    Ok(addr)
}

pub fn parse_allowed_peer_addr(raw: &str) -> Result<SocketAddr> {
    Ok(parse_peer_addr_checked(raw)?)
}

pub fn encode_invite(payload: &InvitePayload) -> Result<String> {
    validate_invite(payload)?;
    let json = serde_json::to_vec(payload)?;
    Ok(format!("{INVITE_URI_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
}

#[cfg(any(feature = "test-runtime", test))]
pub fn encode_invite_unfiltered(payload: &InvitePayload) -> Result<String> {
    validate_invite_envelope(payload)?;
    let json = serde_json::to_vec(payload)?;
    Ok(format!("{INVITE_URI_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
}

/// Decodes and checks structural invite validity (version, address count, fingerprint, secret)
/// without filtering individual addresses, allowing dialers to report per-address policy errors.
pub fn decode_invite_envelope(raw: &str) -> Result<InvitePayload> {
    let trimmed = raw.trim();
    let encoded = trimmed
        .strip_prefix(INVITE_URI_PREFIX)
        .context("invite must start with flint://assist?v=1&p=")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .context("invite payload is not valid base64url")?;
    let payload: InvitePayload = serde_json::from_slice(&bytes).context("invite payload is not valid JSON")?;
    validate_invite_envelope(&payload)?;
    Ok(payload)
}

pub fn decode_invite(raw: &str) -> Result<InvitePayload> {
    let payload = decode_invite_envelope(raw)?;
    validate_invite_addresses(&payload)?;
    Ok(payload)
}

fn validate_invite_envelope(payload: &InvitePayload) -> Result<()> {
    anyhow::ensure!(payload.v == 1, "unsupported invite version {}", payload.v);
    anyhow::ensure!(
        !payload.addrs.is_empty() && payload.addrs.len() <= MAX_INVITE_ADDRESSES,
        "invite must contain between 1 and {MAX_INVITE_ADDRESSES} candidate addresses"
    );
    let fp_bytes = URL_SAFE_NO_PAD
        .decode(&payload.fp)
        .context("invite fingerprint is not valid base64url")?;
    anyhow::ensure!(
        fp_bytes.len() == 32,
        "invite fingerprint must be a 32-byte SHA-256 digest"
    );
    let secret_bytes = URL_SAFE_NO_PAD
        .decode(&payload.secret)
        .context("invite secret is not valid base64url")?;
    anyhow::ensure!(secret_bytes.len() >= 32, "invite secret must be at least 256 bits");
    Ok(())
}

fn validate_invite_addresses(payload: &InvitePayload) -> Result<()> {
    for raw in &payload.addrs {
        parse_allowed_peer_addr(raw)?;
    }
    Ok(())
}

pub fn validate_invite(payload: &InvitePayload) -> Result<()> {
    validate_invite_envelope(payload)?;
    validate_invite_addresses(payload)
}

pub fn redact_invite(_raw: &str) -> &'static str {
    "flint://assist?<redacted>"
}

pub fn default_capabilities() -> Vec<String> {
    DEFAULT_CAPABILITIES.iter().map(|s| (*s).to_owned()).collect()
}

pub fn intersect_capabilities(a: &[String], b: &[String]) -> Vec<String> {
    let mut result: Vec<String> = a
        .iter()
        .filter(|cap| b.iter().any(|other| other == *cap))
        .cloned()
        .collect();
    result.sort();
    result.dedup();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_roundtrip_and_lan_policy() -> Result<()> {
        let payload = InvitePayload {
            v: 1,
            addrs: vec!["192.168.1.42:6321".into(), "10.0.0.8:6321".into()],
            fp: sha256_base64url(b"test-spki"),
            secret: generate_secret_256()?,
            hint: Some("Kei".into()),
        };
        let uri = encode_invite(&payload)?;
        assert!(uri.starts_with(INVITE_URI_PREFIX));
        let decoded = decode_invite(&uri)?;
        assert_eq!(decoded, payload);

        // Reject public internet IP
        let mut bad = payload.clone();
        bad.addrs = vec!["8.8.8.8:6321".into()];
        assert!(encode_invite(&bad).is_err());

        // Reject > MAX_INVITE_ADDRESSES
        let mut too_many = payload;
        too_many.addrs = (1..=9).map(|i| format!("192.168.1.{i}:6321")).collect();
        assert!(encode_invite(&too_many).is_err());
        Ok(())
    }

    #[test]
    fn constant_time_secret_hash_comparison() {
        let h1 = hash_secret("secret-one");
        let h2 = hash_secret("secret-one");
        let h3 = hash_secret("secret-two");
        assert!(constant_time_eq(&h1, &h2));
        assert!(!constant_time_eq(&h1, &h3));
        assert!(!constant_time_eq(&[], &[]));
    }

    #[test]
    fn node_target_normalizes_empty_and_local() {
        assert_eq!(parse_node_target(None), NodeTarget::Omitted);
        assert_eq!(parse_node_target(Some("")), NodeTarget::Omitted);
        assert_eq!(parse_node_target(Some(LOCAL_NODE_ID)), NodeTarget::Local);
        assert_eq!(parse_node_target(Some("peer-1")), NodeTarget::Peer("peer-1"));
    }
}
