//! The public MEGA protocol: link parsing, key derivation, metadata,
//! folder listing and the chunk MACs used to prove a download is intact.

use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::Duration;

const API_URL: &str = "https://g.api.mega.co.nz/cs";
pub const USER_AGENT: &str = concat!("GrabAll/", env!("CARGO_PKG_VERSION"));

const B64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// Decodes MEGA's URL-safe base64, also accepting the classic alphabet and padding.
pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    let clean: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    B64.decode(clean.as_bytes())
        .map_err(|_| "the link's key is invalid".to_string())
}

pub fn b64_encode(data: &[u8]) -> String {
    B64.encode(data)
}

/// A parsed MEGA link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    File { id: String, key: Vec<u8> },
    Folder { id: String, key: Vec<u8>, sub: Option<String> },
}

pub fn is_mega(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.contains("mega.nz/") || l.contains("mega.co.nz/") || l.contains("mega.io/")
}

fn clean_id(s: &str) -> String {
    s.chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

fn decode_key(k: &str, expected: usize) -> Result<Vec<u8>, String> {
    let k: String = k
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/' | '='))
        .collect();
    if k.is_empty() {
        return Err("the link has no key (the part after #)".into());
    }
    let raw = b64_decode(&k)?;
    if raw.len() != expected {
        return Err("the link's key is incomplete. Copy the whole link".into());
    }
    Ok(raw)
}

/// Understands every link shape MEGA has used:
/// `/file/ID#KEY`, `/folder/ID#KEY[/file|/folder/SUB]`, `#!ID!KEY` and `#F!ID!KEY[!SUB]`.
pub fn parse_link(input: &str) -> Result<Link, String> {
    let s = input.trim();
    if !is_mega(s) {
        return Err("not a MEGA link".into());
    }
    let lower = s.to_ascii_lowercase();

    if let Some(pos) = lower.find("/folder/") {
        let rest = &s[pos + "/folder/".len()..];
        let (id, after) = rest
            .split_once('#')
            .ok_or("the link has no key (the part after #)")?;
        let mut parts = after.splitn(3, '/');
        let key = parts.next().unwrap_or("");
        let sub = match (parts.next(), parts.next()) {
            (Some(_), Some(h)) if !clean_id(h).is_empty() => Some(clean_id(h)),
            _ => None,
        };
        return Ok(Link::Folder { id: clean_id(id), key: decode_key(key, 16)?, sub });
    }
    if let Some(pos) = lower.find("/file/") {
        let rest = &s[pos + "/file/".len()..];
        let (id, key) = rest
            .split_once('#')
            .ok_or("the link has no key (the part after #)")?;
        return Ok(Link::File { id: clean_id(id), key: decode_key(key, 32)? });
    }
    if let Some(pos) = s.find("#F!") {
        let mut it = s[pos + 3..].split('!');
        let id = clean_id(it.next().unwrap_or(""));
        let key = it.next().unwrap_or("");
        let sub = it.next().map(clean_id).filter(|x| !x.is_empty());
        return Ok(Link::Folder { id, key: decode_key(key, 16)?, sub });
    }
    if let Some(pos) = s.find("#!") {
        let mut it = s[pos + 2..].split('!');
        let id = clean_id(it.next().unwrap_or(""));
        let key = it.next().unwrap_or("");
        return Ok(Link::File { id, key: decode_key(key, 32)? });
    }
    Err("unrecognised MEGA link format".into())
}

/// The three secrets packed in a 32-byte MEGA file key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileKey {
    pub aes: [u8; 16],
    pub nonce: [u8; 8],
    pub meta_mac: [u8; 8],
}

impl FileKey {
    pub fn from_raw(raw: &[u8]) -> Result<Self, String> {
        if raw.len() != 32 {
            return Err("file key has the wrong length".into());
        }
        let mut aes = [0u8; 16];
        for i in 0..16 {
            aes[i] = raw[i] ^ raw[i + 16];
        }
        let mut nonce = [0u8; 8];
        nonce.copy_from_slice(&raw[16..24]);
        let mut meta_mac = [0u8; 8];
        meta_mac.copy_from_slice(&raw[24..32]);
        Ok(Self { aes, nonce, meta_mac })
    }

    /// Inverse of `from_raw`, used by tests that build MEGA-style files.
    pub fn to_raw(&self) -> [u8; 32] {
        let mut raw = [0u8; 32];
        raw[16..24].copy_from_slice(&self.nonce);
        raw[24..32].copy_from_slice(&self.meta_mac);
        for i in 0..16 {
            raw[i] = self.aes[i] ^ raw[i + 16];
        }
        raw
    }
}

pub fn encrypt_block(c: &Aes128, block: &mut [u8; 16]) {
    c.encrypt_block(GenericArray::from_mut_slice(block));
}

pub fn decrypt_block(c: &Aes128, block: &mut [u8; 16]) {
    c.decrypt_block(GenericArray::from_mut_slice(block));
}

/// Decrypts a node key with the folder key (AES-ECB over 16-byte blocks).
fn ecb_decrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let c = Aes128::new(key.into());
    let mut out = data.to_vec();
    for chunk in out.chunks_exact_mut(16) {
        let mut b = [0u8; 16];
        b.copy_from_slice(chunk);
        decrypt_block(&c, &mut b);
        chunk.copy_from_slice(&b);
    }
    out
}

/// Decrypts a node's attribute blob ("MEGA{...json...}") and returns its name.
pub fn decrypt_name(at: &str, key: &[u8; 16]) -> Option<String> {
    let mut data = b64_decode(at).ok()?;
    if data.is_empty() {
        return None;
    }
    while data.len() % 16 != 0 {
        data.push(0);
    }
    let c = Aes128::new(key.into());
    let mut prev = [0u8; 16];
    for chunk in data.chunks_exact_mut(16) {
        let mut cur = [0u8; 16];
        cur.copy_from_slice(chunk);
        let mut b = cur;
        decrypt_block(&c, &mut b);
        for i in 0..16 {
            chunk[i] = b[i] ^ prev[i];
        }
        prev = cur;
    }
    let text = String::from_utf8_lossy(&data);
    let text = text.trim_end_matches('\0');
    let body = text.strip_prefix("MEGA")?;
    let v: Value = serde_json::from_str(body).ok()?;
    v.get("n").and_then(|n| n.as_str()).map(|s| s.to_string())
}

/// CBC-MAC of one MEGA chunk, fed incrementally while the data streams in.
#[derive(Clone)]
pub struct ChunkMac {
    mac: [u8; 16],
    buf: [u8; 16],
    fill: usize,
}

impl ChunkMac {
    pub fn new(nonce: &[u8; 8]) -> Self {
        let mut mac = [0u8; 16];
        mac[..8].copy_from_slice(nonce);
        mac[8..].copy_from_slice(nonce);
        Self { mac, buf: [0u8; 16], fill: 0 }
    }

    #[inline]
    fn block(&mut self, c: &Aes128, b: &[u8]) {
        for i in 0..16 {
            self.mac[i] ^= b[i];
        }
        encrypt_block(c, &mut self.mac);
    }

    pub fn update(&mut self, c: &Aes128, mut data: &[u8]) {
        if self.fill > 0 {
            let take = (16 - self.fill).min(data.len());
            self.buf[self.fill..self.fill + take].copy_from_slice(&data[..take]);
            self.fill += take;
            data = &data[take..];
            if self.fill == 16 {
                let b = self.buf;
                self.block(c, &b);
                self.fill = 0;
            }
        }
        while data.len() >= 16 {
            self.block(c, &data[..16]);
            data = &data[16..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.fill = data.len();
        }
    }

    pub fn finish(mut self, c: &Aes128) -> [u8; 16] {
        if self.fill > 0 {
            for i in self.fill..16 {
                self.buf[i] = 0;
            }
            let b = self.buf;
            self.block(c, &b);
        }
        self.mac
    }
}

/// MEGA's chunk layout: 128 KiB, 256 KiB … 1 MiB, then 1 MiB steps.
pub fn chunk_bounds(size: u64) -> Vec<(u64, u64)> {
    let mut v = Vec::new();
    let mut p = 0u64;
    let mut i = 1u64;
    while p < size {
        let len = if i <= 8 { i * 131_072 } else { 1_048_576 };
        let e = (p + len).min(size);
        v.push((p, e));
        p = e;
        i += 1;
    }
    v
}

/// Folds the chunk MACs into the 8-byte value stored in the link key.
pub fn condensed_mac(aes_key: &[u8; 16], chunk_macs: &[[u8; 16]]) -> [u8; 8] {
    let c = Aes128::new(aes_key.into());
    let mut m = [0u8; 16];
    for cm in chunk_macs {
        for i in 0..16 {
            m[i] ^= cm[i];
        }
        encrypt_block(&c, &mut m);
    }
    let mut out = [0u8; 8];
    for i in 0..4 {
        out[i] = m[i] ^ m[i + 4];
        out[i + 4] = m[i + 8] ^ m[i + 12];
    }
    out
}

/// A file that can be downloaded, possibly inside a shared folder.
#[derive(Clone, Debug)]
pub struct RemoteFile {
    pub handle: String,
    pub folder: Option<String>,
    pub key: FileKey,
    pub name: String,
    pub size: u64,
    /// Sub-path inside the shared folder ("Pasta/Sub"), empty for single files.
    pub rel_dir: String,
}

pub fn error_text(code: i64) -> String {
    match code {
        -2 => "MEGA refused the request (malformed link)".into(),
        -3 => "MEGA is busy, try again in a moment".into(),
        -4 => "too many attempts. MEGA asked to wait".into(),
        -6 => "MEGA refused: too many attempts".into(),
        -9 => "the file no longer exists (deleted, or the link is wrong)".into(),
        -11 => "no permission for this file".into(),
        -14 => "the link's key doesn't open this file".into(),
        -16 => "the file was taken down by MEGA".into(),
        -17 => "MEGA's transfer quota ran out".into(),
        -18 => "MEGA is temporarily down".into(),
        c => format!("MEGA answered with error {c}"),
    }
}

/// What can go wrong when asking MEGA for a download address.
#[derive(Debug)]
pub enum UrlError {
    /// Free transfer quota used up; retry after this many seconds.
    Quota(u64),
    Other(String),
}

/// Thin client for MEGA's JSON command API.
pub struct Api {
    agent: ureq::Agent,
    seq: AtomicU64,
}

impl Default for Api {
    fn default() -> Self {
        Self::new()
    }
}

impl Api {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(60))
            .user_agent(USER_AGENT)
            .build();
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1)
            % 1_000_000_000;
        Self { agent, seq: AtomicU64::new(seed) }
    }

    /// Sends one command; retries while MEGA says "busy" (-3) or the network hiccups.
    pub fn request(&self, cmd: Value, node: Option<&str>) -> Result<Value, i64> {
        let mut wait = 1u64;
        for attempt in 0..7 {
            let id = self.seq.fetch_add(1, Ordering::Relaxed);
            let mut url = format!("{API_URL}?id={id}");
            if let Some(n) = node {
                url.push_str("&n=");
                url.push_str(n);
            }
            let body = json!([cmd]).to_string();
            let resp = self
                .agent
                .post(&url)
                .set("Content-Type", "application/json")
                .send_string(&body);
            let retry = match resp {
                Ok(r) => match r.into_json::<Value>() {
                    Ok(v) => {
                        let first = if let Some(code) = v.as_i64() {
                            Value::from(code)
                        } else {
                            v.get(0).cloned().unwrap_or(Value::Null)
                        };
                        match first.as_i64() {
                            Some(-3) => true,
                            Some(code) if code < 0 => return Err(code),
                            _ => return Ok(first),
                        }
                    }
                    Err(_) => true,
                },
                Err(ureq::Error::Status(code, _)) if code >= 500 => true,
                Err(ureq::Error::Status(_, _)) => return Err(-2),
                Err(ureq::Error::Transport(_)) => attempt < 6,
            };
            if !retry {
                break;
            }
            sleep(Duration::from_secs(wait));
            wait = (wait * 2).min(16);
        }
        Err(-1)
    }

    /// Name and size of a public file link.
    pub fn file_info(&self, id: &str, key: &FileKey) -> Result<RemoteFile, String> {
        let r = self
            .request(json!({"a": "g", "p": id}), None)
            .map_err(api_err)?;
        let size = r.get("s").and_then(|v| v.as_u64()).ok_or("MEGA didn't send the size")?;
        let name = r
            .get("at")
            .and_then(|v| v.as_str())
            .and_then(|at| decrypt_name(at, &key.aes))
            .ok_or("the link's key doesn't open this file")?;
        Ok(RemoteFile {
            handle: id.to_string(),
            folder: None,
            key: *key,
            name,
            size,
            rel_dir: String::new(),
        })
    }

    /// A fresh, temporary download address for a file.
    pub fn download_url(&self, handle: &str, folder: Option<&str>) -> Result<String, UrlError> {
        let cmd = if folder.is_some() {
            json!({"a": "g", "g": 1, "ssl": 2, "n": handle})
        } else {
            json!({"a": "g", "g": 1, "ssl": 2, "p": handle})
        };
        match self.request(cmd, folder) {
            Ok(r) => {
                if let Some(g) = r.get("g").and_then(|v| v.as_str()) {
                    if !g.is_empty() {
                        return Ok(g.to_string());
                    }
                }
                if let Some(tl) = r.get("tl").and_then(|v| v.as_u64()) {
                    return Err(UrlError::Quota(tl.max(60)));
                }
                if let Some(e) = r.get("e").and_then(|v| v.as_i64()) {
                    if e == -17 {
                        return Err(UrlError::Quota(1800));
                    }
                    return Err(UrlError::Other(error_text(e)));
                }
                Err(UrlError::Other("MEGA didn't allow the download".into()))
            }
            Err(-17) => Err(UrlError::Quota(1800)),
            Err(code) => Err(UrlError::Other(api_err(code))),
        }
    }

    /// Every file inside a shared folder (or only the part a sub-link points at).
    pub fn folder_files(
        &self,
        folder_id: &str,
        folder_key: &[u8],
        sub: Option<&str>,
    ) -> Result<(String, Vec<RemoteFile>), String> {
        let mut fk = [0u8; 16];
        fk.copy_from_slice(&folder_key[..16]);
        let r = self
            .request(json!({"a": "f", "c": 1, "ca": 1, "r": 1}), Some(folder_id))
            .map_err(api_err)?;
        let nodes = r
            .get("f")
            .and_then(|v| v.as_array())
            .ok_or("MEGA didn't list the folder")?;

        struct Node {
            parent: String,
            name: String,
            is_dir: bool,
            key: Option<FileKey>,
            size: u64,
        }
        let mut map: HashMap<String, Node> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for n in nodes {
            let h = n.get("h").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let p = n.get("p").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let t = n.get("t").and_then(|v| v.as_i64()).unwrap_or(-1);
            if h.is_empty() || !(t == 0 || t == 1) {
                continue;
            }
            let k = n.get("k").and_then(|v| v.as_str()).unwrap_or("");
            let mut node_key: Option<Vec<u8>> = None;
            for piece in k.split('/') {
                if let Some((_, kb)) = piece.split_once(':') {
                    if let Ok(enc) = b64_decode(kb) {
                        if enc.len() % 16 == 0 && !enc.is_empty() {
                            node_key = Some(ecb_decrypt(&fk, &enc));
                            break;
                        }
                    }
                }
            }
            let Some(nk) = node_key else { continue };
            let at = n.get("a").and_then(|v| v.as_str()).unwrap_or("");
            let (name, key) = if t == 0 {
                let Ok(fkey) = FileKey::from_raw(&nk) else { continue };
                (decrypt_name(at, &fkey.aes), Some(fkey))
            } else {
                let mut k16 = [0u8; 16];
                k16.copy_from_slice(&nk[..16]);
                (decrypt_name(at, &k16), None)
            };
            let size = n.get("s").and_then(|v| v.as_u64()).unwrap_or(0);
            order.push(h.clone());
            map.insert(
                h,
                Node {
                    parent: p,
                    name: name.unwrap_or_else(|| "no name".into()),
                    is_dir: t == 1,
                    key,
                    size,
                },
            );
        }

        let path_of = |start: &str| -> (Vec<String>, Vec<String>) {
            // (folder names from the top, handles on the way up)
            let mut names = Vec::new();
            let mut chain = Vec::new();
            let mut cur = start.to_string();
            let mut guard = 0;
            while let Some(node) = map.get(&cur) {
                chain.push(cur.clone());
                names.push(node.name.clone());
                cur = node.parent.clone();
                guard += 1;
                if guard > 64 {
                    break;
                }
            }
            names.reverse();
            (names, chain)
        };

        let root_title = order
            .iter()
            .find(|h| map.get(*h).map(|n| n.is_dir && !map.contains_key(&n.parent)).unwrap_or(false))
            .and_then(|h| map.get(h))
            .map(|n| n.name.clone())
            .unwrap_or_else(|| "MEGA folder".into());

        let mut files = Vec::new();
        for h in &order {
            let node = &map[h];
            if node.is_dir {
                continue;
            }
            let (dir_names, chain) = path_of(&node.parent);
            if let Some(s) = sub {
                if h != s && !chain.iter().any(|c| c == s) {
                    continue;
                }
            }
            files.push(RemoteFile {
                handle: h.clone(),
                folder: Some(folder_id.to_string()),
                key: node.key.unwrap(),
                name: node.name.clone(),
                size: node.size,
                rel_dir: dir_names.join("/"),
            });
        }
        files.sort_by(|a, b| (a.rel_dir.as_str(), a.name.as_str()).cmp(&(b.rel_dir.as_str(), b.name.as_str())));
        Ok((root_title, files))
    }
}

fn api_err(code: i64) -> String {
    if code == -1 {
        "no answer from MEGA (check your internet)".into()
    } else {
        error_text(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{KeyIvInit, StreamCipher};

    #[test]
    fn parses_all_link_shapes() {
        let key32 = b64_encode(&[7u8; 32]);
        let key16 = b64_encode(&[9u8; 16]);
        match parse_link(&format!("https://mega.nz/file/AbC-12_x#{key32}")).unwrap() {
            Link::File { id, key } => {
                assert_eq!(id, "AbC-12_x");
                assert_eq!(key, vec![7u8; 32]);
            }
            _ => panic!(),
        }
        match parse_link(&format!("https://mega.co.nz/#!AbC12x!{key32}")).unwrap() {
            Link::File { id, .. } => assert_eq!(id, "AbC12x"),
            _ => panic!(),
        }
        match parse_link(&format!("https://mega.nz/folder/F0ld3r#{key16}/file/Sub1")).unwrap() {
            Link::Folder { id, sub, key } => {
                assert_eq!(id, "F0ld3r");
                assert_eq!(sub.as_deref(), Some("Sub1"));
                assert_eq!(key, vec![9u8; 16]);
            }
            _ => panic!(),
        }
        match parse_link(&format!("https://mega.nz/#F!F0ld3r!{key16}")).unwrap() {
            Link::Folder { sub, .. } => assert!(sub.is_none()),
            _ => panic!(),
        }
        assert!(parse_link("https://mega.nz/file/abc").is_err());
        assert!(parse_link("https://example.com/x").is_err());
    }

    #[test]
    fn chunk_layout_matches_mega() {
        let b = chunk_bounds(10 * 1_048_576);
        assert_eq!(b[0], (0, 131_072));
        assert_eq!(b[1], (131_072, 393_216));
        assert_eq!(b[7].1 - b[7].0, 8 * 131_072);
        assert_eq!(b[8].1 - b[8].0, 1_048_576);
        assert_eq!(b.last().unwrap().1, 10 * 1_048_576);
        assert!(chunk_bounds(0).is_empty());
    }

    /// Builds a file exactly the way MEGA's uploader does (CTR encryption,
    /// chunk CBC-MACs, condensed MAC in the key), then checks our side
    /// decrypts it and reproduces the same MAC.
    #[test]
    fn round_trip_like_mega_uploader() {
        let size = 3_500_000usize;
        let plain: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
        let aes_key = [0x42u8; 16];
        let nonce = [1, 2, 3, 4, 5, 6, 7, 8];
        let c = Aes128::new((&aes_key).into());

        // uploader: chunk macs + condensed mac
        let mut macs = Vec::new();
        for (s, e) in chunk_bounds(size as u64) {
            let mut m = ChunkMac::new(&nonce);
            m.update(&c, &plain[s as usize..e as usize]);
            macs.push(m.finish(&c));
        }
        let meta = condensed_mac(&aes_key, &macs);
        let key = FileKey { aes: aes_key, nonce, meta_mac: meta };
        assert_eq!(FileKey::from_raw(&key.to_raw()).unwrap(), key);

        // uploader: CTR encrypt
        let mut iv = [0u8; 16];
        iv[..8].copy_from_slice(&nonce);
        let mut enc = plain.clone();
        let mut ctr = ctr::Ctr128BE::<Aes128>::new((&aes_key).into(), (&iv).into());
        ctr.apply_keystream(&mut enc);

        // downloader: decrypt an arbitrary aligned slice in the middle
        let start = 1_179_648usize; // chunk boundary
        let mut iv2 = [0u8; 16];
        iv2[..8].copy_from_slice(&nonce);
        iv2[8..].copy_from_slice(&((start / 16) as u64).to_be_bytes());
        let mut part = enc[start..].to_vec();
        let mut ctr2 = ctr::Ctr128BE::<Aes128>::new((&aes_key).into(), (&iv2).into());
        ctr2.apply_keystream(&mut part);
        assert_eq!(&part[..], &plain[start..]);

        // downloader: macs fed in odd-sized pieces still match
        let mut macs2 = Vec::new();
        for (s, e) in chunk_bounds(size as u64) {
            let mut m = ChunkMac::new(&nonce);
            for piece in plain[s as usize..e as usize].chunks(7777) {
                m.update(&c, piece);
            }
            macs2.push(m.finish(&c));
        }
        assert_eq!(condensed_mac(&aes_key, &macs2), key.meta_mac);
    }

    #[test]
    fn attribute_names_decrypt() {
        // encrypt "MEGA{\"n\":\"teste.zip\"}" the way MEGA does (AES-CBC, zero IV)
        let key = [5u8; 16];
        let mut data = b"MEGA{\"n\":\"teste.zip\"}".to_vec();
        while data.len() % 16 != 0 {
            data.push(0);
        }
        let c = Aes128::new((&key).into());
        let mut prev = [0u8; 16];
        for chunk in data.chunks_exact_mut(16) {
            let mut b = [0u8; 16];
            for i in 0..16 {
                b[i] = chunk[i] ^ prev[i];
            }
            encrypt_block(&c, &mut b);
            chunk.copy_from_slice(&b);
            prev = b;
        }
        assert_eq!(decrypt_name(&b64_encode(&data), &key).as_deref(), Some("teste.zip"));
    }
}
