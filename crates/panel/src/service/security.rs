//! Security extensions stored in the generic KVS table.
//!
//! The panel is single-admin, so these settings are small JSON blobs rather
//! than dedicated tables: TOTP state, an IP allowlist, API-token metadata and
//! recent login sessions. Keeping them in KVS avoids schema migrations for
//! additive features and stays compatible with SQLite and PostgreSQL.

use crate::db::repo::KvsRepository;
use axum::extract::ConnectInfo;
use axum::http::{Extensions, HeaderMap};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};

pub const TOTP_KEY: &str = "security:totp";
pub const IP_ALLOWLIST_KEY: &str = "security:ip_allowlist";
pub const API_TOKENS_KEY: &str = "security:api_tokens";
pub const SESSIONS_KEY: &str = "security:sessions";

const MAX_SESSIONS: usize = 50;
const TOTP_PERIOD_SECS: i64 = 30;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TotpState {
    pub enabled: bool,
    pub secret: String,
    pub pending_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApiTokenRecord {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub hash: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub user_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApiTokenPublic {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

impl From<&ApiTokenRecord> for ApiTokenPublic {
    fn from(r: &ApiTokenRecord) -> Self {
        Self {
            id: r.id.clone(),
            name: r.name.clone(),
            prefix: r.prefix.clone(),
            created_at: r.created_at.clone(),
            last_used_at: r.last_used_at.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    pub ip: Option<String>,
    pub user_agent: String,
    pub created_at: String,
    pub last_seen_at: String,
    pub revoked: bool,
}

async fn load_json<T: for<'de> Deserialize<'de> + Default, R: KvsRepository + ?Sized>(
    db: &R,
    key: &str,
) -> T {
    db.get(key)
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

async fn save_json<T: Serialize, R: KvsRepository + ?Sized>(
    db: &R,
    key: &str,
    value: &T,
) -> Result<(), String> {
    let raw = serde_json::to_string(value).map_err(|e| e.to_string())?;
    db.set(key, &raw).await.map_err(|e| e.to_string())
}

pub async fn load_totp<R: KvsRepository + ?Sized>(db: &R) -> TotpState {
    load_json(db, TOTP_KEY).await
}

pub async fn save_totp<R: KvsRepository + ?Sized>(db: &R, state: &TotpState) -> Result<(), String> {
    save_json(db, TOTP_KEY, state).await
}

pub async fn totp_enabled<R: KvsRepository + ?Sized>(db: &R) -> bool {
    let state = load_totp(db).await;
    state.enabled && !state.secret.is_empty()
}

pub async fn load_ip_allowlist<R: KvsRepository + ?Sized>(db: &R) -> Vec<String> {
    load_json(db, IP_ALLOWLIST_KEY).await
}

pub async fn save_ip_allowlist<R: KvsRepository + ?Sized>(
    db: &R,
    cidrs: &[String],
) -> Result<(), String> {
    save_json(db, IP_ALLOWLIST_KEY, &cidrs).await
}

pub async fn load_api_tokens<R: KvsRepository + ?Sized>(db: &R) -> Vec<ApiTokenRecord> {
    load_json(db, API_TOKENS_KEY).await
}

pub async fn save_api_tokens<R: KvsRepository + ?Sized>(
    db: &R,
    tokens: &[ApiTokenRecord],
) -> Result<(), String> {
    save_json(db, API_TOKENS_KEY, &tokens).await
}

pub async fn load_sessions<R: KvsRepository + ?Sized>(db: &R) -> Vec<SessionRecord> {
    load_json(db, SESSIONS_KEY).await
}

pub async fn save_sessions<R: KvsRepository + ?Sized>(
    db: &R,
    sessions: &[SessionRecord],
) -> Result<(), String> {
    save_json(db, SESSIONS_KEY, &sessions).await
}

pub async fn create_api_token<R: KvsRepository + ?Sized>(
    db: &R,
    name: &str,
    user_id: i64,
) -> Result<(ApiTokenRecord, String), String> {
    let raw = generate_api_token();
    let now = chrono::Utc::now().to_rfc3339();
    let record = ApiTokenRecord {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.trim().chars().take(64).collect(),
        prefix: raw.chars().take(11).collect(),
        hash: hash_api_token(&raw),
        created_at: now,
        last_used_at: None,
        user_id,
    };
    let mut tokens = load_api_tokens(db).await;
    tokens.push(record.clone());
    save_api_tokens(db, &tokens).await?;
    Ok((record, raw))
}

pub async fn revoke_api_token<R: KvsRepository + ?Sized>(db: &R, id: &str) -> Result<bool, String> {
    let mut tokens = load_api_tokens(db).await;
    let before = tokens.len();
    tokens.retain(|t| t.id != id);
    save_api_tokens(db, &tokens).await?;
    Ok(tokens.len() != before)
}

pub async fn find_api_token<R: KvsRepository + ?Sized>(
    db: &R,
    raw_token: &str,
) -> Option<ApiTokenRecord> {
    let wanted = hash_api_token(raw_token);
    load_api_tokens(db)
        .await
        .into_iter()
        .find(|t| t.hash == wanted)
}

/// Best-effort last-used timestamp update for an API token.
pub async fn touch_api_token<R: KvsRepository + ?Sized>(db: &R, id: &str) {
    let mut tokens = load_api_tokens(db).await;
    let now = chrono::Utc::now().to_rfc3339();
    let mut changed = false;
    for token in &mut tokens {
        if token.id == id {
            token.last_used_at = Some(now.clone());
            changed = true;
            break;
        }
    }
    if changed {
        let _ = save_api_tokens(db, &tokens).await;
    }
}

pub async fn record_session<R: KvsRepository + ?Sized>(
    db: &R,
    ip: Option<IpAddr>,
    user_agent: &str,
) -> Result<String, String> {
    let now = chrono::Utc::now().to_rfc3339();
    let id = uuid::Uuid::new_v4().to_string();
    let mut sessions = load_sessions(db).await;
    sessions.push(SessionRecord {
        id: id.clone(),
        ip: ip.map(|v| v.to_string()),
        user_agent: user_agent.chars().take(256).collect(),
        created_at: now.clone(),
        last_seen_at: now,
        revoked: false,
    });
    if sessions.len() > MAX_SESSIONS {
        let drop_n = sessions.len() - MAX_SESSIONS;
        sessions.drain(0..drop_n);
    }
    save_sessions(db, &sessions).await?;
    Ok(id)
}

pub async fn session_active<R: KvsRepository + ?Sized>(db: &R, sid: &str) -> bool {
    if sid.is_empty() {
        // Tokens issued before the session-list feature have no sid. Keep them
        // working until they expire / token_version is bumped.
        return true;
    }
    load_sessions(db)
        .await
        .into_iter()
        .any(|s| s.id == sid && !s.revoked)
}

pub async fn revoke_session<R: KvsRepository + ?Sized>(db: &R, sid: &str) -> Result<bool, String> {
    let mut sessions = load_sessions(db).await;
    let mut changed = false;
    for s in &mut sessions {
        if s.id == sid && !s.revoked {
            s.revoked = true;
            changed = true;
        }
    }
    if changed {
        save_sessions(db, &sessions).await?;
    }
    Ok(changed)
}

pub async fn revoke_all_sessions<R: KvsRepository + ?Sized>(db: &R) -> Result<(), String> {
    let mut sessions = load_sessions(db).await;
    for s in &mut sessions {
        s.revoked = true;
    }
    save_sessions(db, &sessions).await
}

/// Returns `true` when the request comes from an allowed address. An empty
/// allowlist means unrestricted access (the default).
pub fn ip_allowed(ip: Option<IpAddr>, allowlist: &[String]) -> bool {
    if allowlist.is_empty() {
        return true;
    }
    match ip {
        Some(addr) => allowlist.iter().any(|cidr| cidr_contains(cidr, addr)),
        None => false,
    }
}

pub fn client_ip_for_peer(peer: Option<SocketAddr>, headers: &HeaderMap) -> Option<IpAddr> {
    // Only trust proxy headers from a local/private peer, and only the last
    // forwarded hop (the one appended by our own reverse proxy).
    crate::api::auth_throttle::client_ip(peer, headers)
}

pub fn client_ip(headers: &HeaderMap, extensions: &Extensions) -> Option<IpAddr> {
    let peer = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| *addr);
    client_ip_for_peer(peer, headers)
}

pub fn normalize_cidrs(input: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for raw in input {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (addr_str, prefix_str) = match trimmed.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (trimmed, None),
        };
        let addr: IpAddr = addr_str
            .parse()
            .map_err(|_| format!("无效的 IP 地址：{addr_str}"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix_str {
            Some(p) => p
                .parse::<u8>()
                .map_err(|_| format!("无效的 CIDR 前缀：{trimmed}"))?,
            None => max,
        };
        if prefix > max {
            return Err(format!("CIDR 前缀超出范围：{trimmed}"));
        }
        out.push(format!("{addr}/{prefix}"));
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn cidr_contains(cidr: &str, ip: IpAddr) -> bool {
    let Some((addr_str, prefix_str)) = cidr.split_once('/') else {
        return cidr.parse::<IpAddr>().ok() == Some(ip);
    };
    let Ok(network) = addr_str.parse::<IpAddr>() else {
        return false;
    };
    let Ok(prefix) = prefix_str.parse::<u8>() else {
        return false;
    };
    match (network, ip) {
        (IpAddr::V4(net), IpAddr::V4(addr)) => {
            if prefix > 32 {
                return false;
            }
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(net) & mask) == (u32::from(addr) & mask)
        }
        (IpAddr::V6(net), IpAddr::V6(addr)) => {
            if prefix > 128 {
                return false;
            }
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(net) & mask) == (u128::from(addr) & mask)
        }
        _ => false,
    }
}

pub fn generate_totp_secret() -> String {
    let mut bytes = [0u8; 20];
    getrandom::getrandom(&mut bytes).expect("OS randomness unavailable");
    base32_encode(&bytes)
}

pub fn totp_uri(secret: &str, account: &str) -> String {
    format!(
        "otpauth://totp/RelayPanel:{account}?secret={secret}&issuer=RelayPanel&algorithm=SHA1&digits=6&period=30"
    )
}

pub fn verify_totp(secret: &str, code: &str, now_secs: i64) -> bool {
    let cleaned: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.len() != 6 || !cleaned.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let counter = now_secs / TOTP_PERIOD_SECS;
    (-1..=1).any(|offset| totp_code(secret, counter + offset).as_deref() == Some(cleaned.as_str()))
}

fn totp_code(secret: &str, counter: i64) -> Option<String> {
    let key = base32_decode(secret)?;
    if key.is_empty() {
        return None;
    }
    let mut mac = Hmac::<Sha1>::new_from_slice(&key).ok()?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let binary = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    Some(format!("{:06}", binary % 1_000_000))
}

fn base32_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &b in bytes {
        buffer = (buffer << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((buffer >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(v);
        bits += 5;
        if bits >= 8 {
            out.push((buffer >> (bits - 8)) as u8);
            bits -= 8;
        }
    }
    (bits < 8).then_some(out)
}

pub fn generate_api_token() -> String {
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes).expect("OS randomness unavailable");
    format!("rp_{}", hex_encode(&bytes))
}

pub fn hash_api_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::error::DbError;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemoryKvs {
        data: Mutex<HashMap<String, String>>,
    }

    #[async_trait]
    impl KvsRepository for MemoryKvs {
        async fn get(&self, key: &str) -> Result<Option<String>, DbError> {
            Ok(self.data.lock().unwrap().get(key).cloned())
        }
        async fn set(&self, key: &str, value: &str) -> Result<(), DbError> {
            self.data
                .lock()
                .unwrap()
                .insert(key.to_string(), value.to_string());
            Ok(())
        }
        async fn delete(&self, key: &str) -> Result<u64, DbError> {
            Ok(self
                .data
                .lock()
                .unwrap()
                .remove(key)
                .map(|_| 1)
                .unwrap_or(0))
        }
        async fn scan_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, DbError> {
            Ok(self
                .data
                .lock()
                .unwrap()
                .iter()
                .filter(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect())
        }
    }

    #[test]
    fn base32_round_trip() {
        let bytes = b"hello relaypanel";
        let encoded = base32_encode(bytes);
        assert_eq!(base32_decode(&encoded).unwrap(), bytes);
    }

    #[test]
    fn totp_known_vector() {
        // RFC 6238 SHA1 test secret "12345678901234567890" in base32.
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        assert_eq!(totp_code(secret, 59 / 30).as_deref(), Some("287082"));
        assert!(verify_totp(secret, "287082", 59));
        assert!(!verify_totp(secret, "000000", 59));
    }

    #[test]
    fn cidr_matching() {
        assert!(ip_allowed(
            Some("192.0.2.5".parse().unwrap()),
            &["192.0.2.0/24".into()]
        ));
        assert!(!ip_allowed(
            Some("192.0.3.5".parse().unwrap()),
            &["192.0.2.0/24".into()]
        ));
        assert!(ip_allowed(
            Some("2001:db8::1".parse().unwrap()),
            &["2001:db8::/32".into()]
        ));
        assert!(ip_allowed(None, &[]));
        assert!(!ip_allowed(None, &["10.0.0.0/8".into()]));
    }

    #[test]
    fn cidr_validation() {
        assert_eq!(
            normalize_cidrs(&[" 192.0.2.7 ".into(), "192.0.2.7/32".into()]).unwrap(),
            vec!["192.0.2.7/32"]
        );
        assert!(normalize_cidrs(&["999.1.1.1/24".into()]).is_err());
        assert!(normalize_cidrs(&["192.0.2.0/33".into()]).is_err());
    }

    #[tokio::test]
    async fn api_tokens_are_hashed_found_and_revocable() {
        let db = MemoryKvs::default();
        let (record, raw) = create_api_token(&db, " 监控 ", 1).await.unwrap();
        assert!(raw.starts_with("rp_"));
        assert_eq!(record.name, "监控");
        assert_eq!(record.hash, hash_api_token(&raw));
        assert_ne!(record.hash, raw);
        assert_eq!(find_api_token(&db, &raw).await.unwrap().id, record.id);
        touch_api_token(&db, &record.id).await;
        assert!(find_api_token(&db, &raw)
            .await
            .unwrap()
            .last_used_at
            .is_some());
        assert!(revoke_api_token(&db, &record.id).await.unwrap());
        assert!(find_api_token(&db, &raw).await.is_none());
    }

    #[tokio::test]
    async fn sessions_can_be_revoked_individually_and_all_at_once() {
        let db = MemoryKvs::default();
        let first = record_session(&db, Some("192.0.2.1".parse().unwrap()), "ua-1")
            .await
            .unwrap();
        let second = record_session(&db, None, "ua-2").await.unwrap();
        assert!(session_active(&db, &first).await);
        assert!(revoke_session(&db, &first).await.unwrap());
        assert!(!session_active(&db, &first).await);
        assert!(session_active(&db, &second).await);
        revoke_all_sessions(&db).await.unwrap();
        assert!(!session_active(&db, &second).await);
    }

    #[tokio::test]
    async fn totp_and_allowlist_round_trip_through_kvs() {
        let db = MemoryKvs::default();
        let state = TotpState {
            enabled: true,
            secret: generate_totp_secret(),
            pending_secret: String::new(),
        };
        save_totp(&db, &state).await.unwrap();
        assert_eq!(load_totp(&db).await, state);
        assert!(totp_enabled(&db).await);
        save_ip_allowlist(&db, &["10.0.0.0/8".into()])
            .await
            .unwrap();
        assert_eq!(load_ip_allowlist(&db).await, vec!["10.0.0.0/8"]);
    }
}
