//! FTS5 secure deletion requires the exact old tokenizer input.
//! Never fetch it by ID from the live database: by then it may be edited,
//! encrypted or gone. Keep only authenticated ciphertext beside the postings.
use super::Result;
use crate::infrastructure::encryption;
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    hmac, rand::{SecureRandom, SystemRandom},
};

const PREFIX: &str = "tiez-search-erasure-v3:";
const ERROR: &str = "无法确认索引删除材料";
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
pub(super) const MAX_RECORD: usize = 32768 + 8192 + 1 + NONCE_BYTES + 16;

pub(super) struct Erasure {
    cipher: LessSafeKey,
    terms: hmac::Key,
    rng: SystemRandom,
    sealed: String,
}

impl Erasure {
    pub fn create() -> Result<Self> {
        let mut secret = [0u8; 2 * KEY_BYTES];
        SystemRandom::new().fill(&mut secret).map_err(|_| ERROR)?;
        let protected = encryption::encrypt_value(&format!("{PREFIX}{}", STANDARD.encode(secret)))
            .filter(|s| s.starts_with(encryption::ENCRYPT_PREFIX)).ok_or(ERROR)?;
        Self::from_key(&secret, protected)
    }

    pub fn restore(proof: &str) -> Result<(Self, String)> {
        if !proof.starts_with(encryption::ENCRYPT_PREFIX) || proof.len() > 16384 { return Err(ERROR.into()); }
        let metadata = encryption::decrypt_value(proof).ok_or(ERROR)?;
        let (sealed, context): (String, String) = serde_json::from_str(&metadata)?;
        if !sealed.starts_with(encryption::ENCRYPT_PREFIX) || sealed.len() > 8192 {
            return Err(ERROR.into());
        }
        let text = encryption::decrypt_value(&sealed).ok_or(ERROR)?;
        let secret = STANDARD.decode(text.strip_prefix(PREFIX).ok_or(ERROR)?)?;
        Ok((Self::from_key(&secret, sealed)?, context))
    }

    fn from_key(secret: &[u8], sealed: String) -> Result<Self> {
        if secret.len() != KEY_BYTES * 2 { return Err(ERROR.into()); }
        let (data, terms) = secret.split_at(KEY_BYTES);
        let key = UnboundKey::new(&aead::AES_256_GCM, data).map_err(|_| ERROR)?;
        Ok(Self {
            cipher: LessSafeKey::new(key), terms: hmac::Key::new(hmac::HMAC_SHA256, terms),
            rng: SystemRandom::new(), sealed,
        })
    }

    /// Do not write readable trigrams, even during a crash between the main
    /// commit and garbage collection. Match SQLite LIKE's ASCII-only case
    /// folding. A collision can only add a candidate: SQL checks every hit.
    pub fn trigrams(&self, text: &str) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut output = String::with_capacity(text.len().saturating_sub(2) * 25);
        let mut window = [0u8; 12];
        for (n, ch) in text.chars().enumerate() {
            window.copy_within(4.., 0);
            window[8..].copy_from_slice(&(ch.to_ascii_lowercase() as u32).to_le_bytes());
            if n < 2 { continue; }
            if n > 2 { output.push(' '); }
            let tag = hmac::sign(&self.terms, &window);
            for byte in &tag.as_ref()[..12] {
                output.push(HEX[usize::from(byte >> 4)] as char);
                output.push(HEX[usize::from(byte & 15)] as char);
            }
        }
        output
    }

    pub fn proof(&self, context: &str) -> Result<String> {
        let metadata = serde_json::to_string(&(self.sealed.as_str(), context))?;
        Ok(encryption::encrypt_value(&metadata).filter(|s| {
            s.starts_with(encryption::ENCRYPT_PREFIX) && s.len() <= 16384
        }).ok_or(ERROR)?)
    }

    // A different, domain-separated key from the one used to form terms.
    // Authenticate the exact SQLite image without decrypting/re-tokenizing
    // every external-content row on a clean restart.
    pub fn file_tag(
        &self, mut file: std::fs::File, size: u64, domain: &'static [u8], interrupt: impl Fn() -> bool,
    ) -> Result<String> {
        use std::io::Read;
        let secret = hmac::sign(&self.terms, domain);
        let mut mac = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, secret.as_ref()));
        let mut buffer = vec![0; 256 * 1024];
        let mut remaining = size;
        while remaining > 0 {
            if interrupt() { return Err("搜索缓存校验已停止".into()); }
            let len = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..len])?;
            mac.update(&buffer[..len]);
            remaining -= len as u64;
        }
        if file.metadata()?.len() != size { return Err(ERROR.into()); }
        Ok(STANDARD.encode(mac.sign().as_ref()))
    }

    /// Only the private cache connection gets this function, after its schema
    /// has been checked. It is side-effect-free and can open only a bounded
    /// record authenticated for this cache and this ID. No DPAPI or main DB
    /// access from SQLite. Keep trusted_schema off even during a deletion.
    pub fn install(self: &std::sync::Arc<Self>, conn: &rusqlite::Connection) -> Result<()> {
        use rusqlite::{functions::FunctionFlags as Flags, Error};
        let cipher = self.clone();
        conn.create_scalar_function(
            "tiez_erase_field", 3,
            Flags::SQLITE_UTF8 | Flags::SQLITE_DETERMINISTIC | Flags::SQLITE_INNOCUOUS,
            move |ctx| {
                let id = ctx.get::<i64>(0)?;
                let input = ctx.get_raw(1).as_blob().map_err(|_| Error::InvalidQuery)?;
                if input.len() > MAX_RECORD { return Err(Error::InvalidQuery); }
                let mut bytes = input.to_vec();
                let (text, app) = cipher.decode(id, &mut bytes).map_err(Error::UserFunctionError)?;
                match ctx.get::<i64>(2)? {
                    0 => Ok(cipher.trigrams(text)),
                    1 => Ok(cipher.trigrams(app)),
                    _ => Err(Error::InvalidQuery),
                }
            },
        )?;
        Ok(())
    }

    pub fn encode(&self, id: i64, text: &str, app: &str) -> Result<Vec<u8>> {
        if text.len() > 32768 || app.len() > 8192 || text.contains('\0') || app.contains('\0') {
            return Err(ERROR.into());
        }
        let mut nonce = [0u8; NONCE_BYTES];
        self.rng.fill(&mut nonce).map_err(|_| ERROR)?;
        let mut bytes = Vec::with_capacity(text.len() + app.len() + 1 + NONCE_BYTES + 16);
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(app.as_bytes());
        self.cipher.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce), Aad::from(id.to_le_bytes()), &mut bytes,
        ).map_err(|_| ERROR)?;
        bytes.extend_from_slice(&nonce);
        Ok(bytes)
    }

    pub fn decode<'a>(&self, id: i64, bytes: &'a mut [u8]) -> Result<(&'a str, &'a str)> {
        if !(NONCE_BYTES + 17..=MAX_RECORD).contains(&bytes.len()) { return Err(ERROR.into()); }
        let (ciphertext, nonce) = bytes.split_at_mut(bytes.len() - NONCE_BYTES);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| ERROR)?;
        let plain = self.cipher.open_in_place(nonce, Aad::from(id.to_le_bytes()), ciphertext).map_err(|_| ERROR)?;
        Ok(std::str::from_utf8(plain)?.split_once('\0').ok_or(ERROR)?)
    }
}
