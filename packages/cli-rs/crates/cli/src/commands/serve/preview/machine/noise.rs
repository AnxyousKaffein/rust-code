//! Noise_XX_25519_AESGCM_SHA256 (TS `machine/noise.ts`, revision 34) subset:
//! XX handshake for both roles plus transport ciphers with rekeying. Every
//! failure is a bare refusal: callers close the carrier without saying why.

use ring::digest::SHA256;
use ring::hmac;
use ring::rand::SecureRandom as _;
use ring::rand::SystemRandom;

const PROTOCOL_NAME: &[u8] = b"Noise_XX_25519_AESGCM_SHA256";
const DHLEN: usize = 32;
const HASHLEN: usize = 32;
const TAGLEN: usize = 16;
const MAX_MESSAGE: usize = 65_535;
const MAX_NONCE: u64 = u64::MAX - 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    WrongStep,
    BadMessage,
    TooLong,
}

fn wrong() -> Failure {
    Failure::WrongStep
}

fn bad() -> Failure {
    Failure::BadMessage
}

pub(crate) type Res<T> = Result<T, Failure>;

pub(crate) struct KeyPair {
    pub(crate) public: [u8; DHLEN],
    pub(crate) private: [u8; DHLEN],
}

pub(crate) fn generate_key_pair() -> KeyPair {
    keypair_from_secret(random_secret())
}

fn random_secret() -> [u8; DHLEN] {
    let mut bytes = [0u8; DHLEN];
    SystemRandom::new().fill(&mut bytes).expect("random");
    bytes
}

/// X25519 key pair from a raw 32-byte private key (any 32 bytes are valid,
/// clamped internally by the ladder, RFC 7748 §5).
pub(super) fn keypair_from_secret(private: [u8; DHLEN]) -> KeyPair {
    // Public = X25519(private, basepoint 9), computed via raw agreement.
    let mut base = [0u8; 32];
    base[0] = 9;
    let public = dh_raw(&private, &base).unwrap_or([0u8; 32]);
    KeyPair { public, private }
}

fn dh_raw(private: &[u8; DHLEN], public: &[u8; DHLEN]) -> Option<[u8; DHLEN]> {
    // TweetNaCl-form X25519 ladder (RFC 7748 §5), 16 signed 16-bit limbs.
    type Fe = [i64; 16];
    fn carry(o: &mut Fe) {
        let mut c: i64 = 1;
        for i in 0..16 {
            let v = o[i] + c + 65535;
            c = v.div_euclid(65536);
            o[i] = v - c * 65536;
        }
        o[0] += c - 1 + 37 * (c - 1);
    }
    fn select(p: &mut Fe, q: &mut Fe, bit: i64) {
        let mask = !(bit - 1);
        for i in 0..16 {
            let t = mask & (p[i] ^ q[i]);
            p[i] ^= t;
            q[i] ^= t;
        }
    }
    fn add(a: &Fe, b: &Fe) -> Fe {
        let mut o = [0i64; 16];
        for i in 0..16 {
            o[i] = a[i] + b[i];
        }
        o
    }
    fn sub(a: &Fe, b: &Fe) -> Fe {
        let mut o = [0i64; 16];
        for i in 0..16 {
            o[i] = a[i] - b[i];
        }
        o
    }
    fn mul(a: &Fe, b: &Fe) -> Fe {
        // Accumulate the full product in i128 (TS Float64 never wraps), fold
        // 38x, then carry in i128 down to i64 limbs.
        let mut product = [0i128; 31];
        for i in 0..16 {
            for j in 0..16 {
                product[i + j] += (a[i] as i128) * (b[j] as i128);
            }
        }
        for i in 0..15 {
            product[i] += 38 * product[i + 16];
        }
        let mut wide: Vec<i128> = product[..16].to_vec();
        for _ in 0..3 {
            let mut c: i128 = 1;
            for i in 0..16 {
                let v = wide[i] + c + 65535;
                c = v.div_euclid(65536);
                wide[i] = v - c * 65536;
            }
            wide[0] += c - 1 + 37 * (c - 1);
        }
        let mut o = [0i64; 16];
        for i in 0..16 {
            o[i] = wide[i] as i64;
        }
        o
    }
    fn sqr(a: &Fe) -> Fe {
        mul(a, a)
    }
    fn invert(a: &Fe) -> Fe {
        let mut c = *a;
        for i in (0..=253).rev() {
            c = sqr(&c);
            if i != 2 && i != 4 {
                c = mul(&c, a);
            }
        }
        c
    }
    fn unpack(bytes: &[u8; 32]) -> Fe {
        let mut o = [0i64; 16];
        for i in 0..16 {
            o[i] = bytes[2 * i] as i64 + ((bytes[2 * i + 1] as i64) << 8);
        }
        o[15] &= 0x7fff;
        o
    }
    fn pack(input: &Fe) -> [u8; 32] {
        let mut t = *input;
        let mut m = [0i64; 16];
        carry(&mut t);
        carry(&mut t);
        carry(&mut t);
        for _ in 0..2 {
            m[0] = t[0] - 0xffed;
            for i in 1..15 {
                m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
                m[i - 1] &= 0xffff;
            }
            m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
            let borrow = (m[15] >> 16) & 1;
            m[14] &= 0xffff;
            select(&mut t, &mut m, 1 - borrow);
        }
        let mut out = [0u8; 32];
        for i in 0..16 {
            out[2 * i] = (t[i] & 0xff) as u8;
            out[2 * i + 1] = (t[i] >> 8) as u8;
        }
        out
    }
    // A24 = (A - 2) / 4 for A = 486662, as limbs [0xdb41, 1].
    const A24: Fe = [0xdb41, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut scalar = *private;
    scalar[0] &= 248;
    scalar[31] = (scalar[31] & 127) | 64;
    let x1 = unpack(public);
    let mut x2: Fe = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut z2: Fe = [0; 16];
    let mut x3 = x1;
    let mut z3: Fe = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut swap: i64 = 0;
    for t in (0..=254).rev() {
        let bit = ((scalar[t / 8] >> (t % 8)) & 1) as i64;
        swap ^= bit;
        select(&mut x2, &mut x3, swap);
        select(&mut z2, &mut z3, swap);
        swap = bit;
        let a = add(&x2, &z2);
        let aa = sqr(&a);
        let b = sub(&x2, &z2);
        let bb = sqr(&b);
        let e = sub(&aa, &bb);
        let c = add(&x3, &z3);
        let d = sub(&x3, &z3);
        let da = mul(&d, &a);
        let cb = mul(&c, &b);
        x3 = sqr(&add(&da, &cb));
        z3 = sqr(&sub(&da, &cb));
        z3 = mul(&z3, &x1);
        x2 = mul(&aa, &bb);
        z2 = mul(&A24, &e);
        z2 = add(&z2, &aa);
        z2 = mul(&z2, &e);
    }
    select(&mut x2, &mut x3, swap);
    select(&mut z2, &mut z3, swap);
    z2 = invert(&z2);
    x2 = mul(&x2, &z2);
    Some(pack(&x2))
}

fn dh(pair: &KeyPair, public: &[u8]) -> Res<[u8; DHLEN]> {
    if public.len() != DHLEN {
        return Err(bad());
    }
    let peer_arr: [u8; DHLEN] = public.try_into().map_err(|_| bad())?;
    let shared = dh_raw(&pair.private, &peer_arr).ok_or_else(bad)?;
    if shared.iter().all(|byte| *byte == 0) {
        return Err(bad());
    }
    Ok(shared)
}

fn sha256(data: &[u8]) -> [u8; HASHLEN] {
    ring::digest::digest(&SHA256, data).as_ref().try_into().expect("sha256")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; HASHLEN] {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data).as_ref().try_into().expect("hmac")
}

fn hkdf2(chaining: &[u8; HASHLEN], ikm: &[u8]) -> ([u8; HASHLEN], [u8; HASHLEN]) {
    let temp = hmac_sha256(chaining, ikm);
    let out1 = hmac_sha256(&temp, &[1]);
    let mut buf = out1.to_vec();
    buf.push(2);
    let out2 = hmac_sha256(&temp, &buf);
    (out1, out2)
}

fn nonce_bytes(n: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&n.to_be_bytes());
    nonce
}

struct CipherState {
    key: Option<[u8; 32]>,
    n: u64,
    failed: bool,
}

impl CipherState {
    fn new(key: Option<[u8; 32]>) -> Self {
        Self { key, n: 0, failed: false }
    }
    fn has_key(&self) -> bool {
        self.key.is_some()
    }
    fn encrypt_with_ad(&mut self, ad: &[u8], plaintext: &[u8]) -> Res<Vec<u8>> {
        let Some(key) = self.key else { return Ok(plaintext.to_vec()) };
        if self.failed || self.n > MAX_NONCE {
            return Err(wrong());
        }
        if plaintext.len() + TAGLEN > MAX_MESSAGE {
            self.failed = true;
            self.n += 1;
            return Err(Failure::TooLong);
        }
        let result = aes_gcm_encrypt(&key, self.n, ad, plaintext);
        self.n += 1;
        match result {
            Ok(bytes) => Ok(bytes),
            Err(_) => {
                self.failed = true;
                Err(bad())
            }
        }
    }
    fn decrypt_with_ad(&mut self, ad: &[u8], ciphertext: &[u8]) -> Res<Vec<u8>> {
        let Some(key) = self.key else { return Ok(ciphertext.to_vec()) };
        if self.failed || self.n > MAX_NONCE {
            return Err(wrong());
        }
        if ciphertext.len() > MAX_MESSAGE {
            self.failed = true;
            self.n += 1;
            return Err(Failure::TooLong);
        }
        let result = aes_gcm_decrypt(&key, self.n, ad, ciphertext);
        self.n += 1;
        match result {
            Ok(bytes) => Ok(bytes),
            Err(_) => {
                self.failed = true;
                Err(bad())
            }
        }
    }
    fn rekey(&mut self) {
        if let Some(key) = self.key {
            if let Ok(encrypted) = aes_gcm_encrypt(&key, MAX_NONCE, b"", &[0u8; 32]) {
                self.key = Some(encrypted[..32].try_into().expect("rekey"));
            }
        }
    }
}

fn aes_gcm_encrypt(key: &[u8; 32], n: u64, ad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, ()> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let unbound = UnboundKey::new(&AES_256_GCM, key).map_err(|_| ())?;
    let aead = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes(n));
    let mut buffer = plaintext.to_vec();
    aead.seal_in_place_append_tag(nonce, Aad::from(ad), &mut buffer).map_err(|_| ())?;
    Ok(buffer)
}

fn aes_gcm_decrypt(key: &[u8; 32], n: u64, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, ()> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    if ciphertext.len() < TAGLEN {
        return Err(());
    }
    let unbound = UnboundKey::new(&AES_256_GCM, key).map_err(|_| ())?;
    let aead = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes(n));
    let mut buffer = ciphertext.to_vec();
    let plaintext_len = aead.open_in_place(nonce, Aad::from(ad), &mut buffer).map_err(|_| ())?.len();
    buffer.truncate(plaintext_len);
    Ok(buffer)
}

/// One transport direction after Split, with periodic rekeying every
/// `interval` messages (TS `Frames.rekeying`).
pub(crate) struct TransportCipher {
    state: CipherState,
    count: u64,
    interval: u64,
}

impl TransportCipher {
    fn new(key: [u8; 32], interval: u64) -> Self {
        Self { state: CipherState::new(Some(key)), count: 0, interval }
    }
    pub(crate) fn encrypt(&mut self, plaintext: &[u8]) -> Res<Vec<u8>> {
        if self.count >= self.interval {
            self.state.rekey();
            self.count = 0;
        }
        let result = self.state.encrypt_with_ad(b"", plaintext)?;
        self.count += 1;
        Ok(result)
    }
    pub(crate) fn decrypt(&mut self, ciphertext: &[u8]) -> Res<Vec<u8>> {
        if self.count >= self.interval {
            self.state.rekey();
            self.count = 0;
        }
        let result = self.state.decrypt_with_ad(b"", ciphertext)?;
        self.count += 1;
        Ok(result)
    }
}

pub(crate) struct Transport {
    pub(crate) send: TransportCipher,
    pub(crate) receive: TransportCipher,
}

/// Noise XX handshake state (pattern `[["e"], ["e","ee","s","es"], ["s","se"]]`).
pub(crate) struct Handshake {
    initiator: bool,
    local_static: KeyPair,
    local_ephemeral: KeyPair,
    h: [u8; HASHLEN],
    chaining: [u8; HASHLEN],
    cipher: CipherState,
    remote_ephemeral: Option<[u8; DHLEN]>,
    remote_static: Option<[u8; DHLEN]>,
    step: usize,
    failed: bool,
    taken: bool,
}

const PATTERN: [[&str; 4]; 3] = [["e", "", "", ""], ["e", "ee", "s", "es"], ["s", "se", "", ""]];

impl Handshake {
    pub(crate) fn new(initiator: bool, prologue: &[u8], static_pair: KeyPair, ephemeral: Option<KeyPair>) -> Self {
        let mut h = [0u8; HASHLEN];
        h[..PROTOCOL_NAME.len()].copy_from_slice(PROTOCOL_NAME);
        let mut hs = Self {
            initiator,
            local_static: static_pair,
            local_ephemeral: ephemeral.unwrap_or_else(generate_key_pair),
            h,
            chaining: h,
            cipher: CipherState::new(None),
            remote_ephemeral: None,
            remote_static: None,
            step: 0,
            failed: false,
            taken: false,
        };
        hs.mix_hash(prologue);
        hs
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut buf = Vec::with_capacity(HASHLEN + data.len());
        buf.extend_from_slice(&self.h);
        buf.extend_from_slice(data);
        self.h = sha256(&buf);
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (ck, temp) = hkdf2(&self.chaining, ikm);
        self.chaining = ck;
        self.cipher = CipherState::new(Some(temp));
    }

    fn encrypt_and_hash(&mut self, plaintext: &[u8]) -> Res<Vec<u8>> {
        let ciphertext = self.cipher.encrypt_with_ad(&self.h, plaintext)?;
        self.mix_hash(&ciphertext);
        Ok(ciphertext)
    }

    fn decrypt_and_hash(&mut self, ciphertext: &[u8]) -> Res<Vec<u8>> {
        let plaintext = self.cipher.decrypt_with_ad(&self.h, ciphertext)?;
        self.mix_hash(ciphertext);
        Ok(plaintext)
    }

    fn mix_dh(&mut self, token: &str) -> Res<()> {
        let local_is_first = (token.as_bytes()[0] as char) == (if self.initiator { 'e' } else { 's' });
        let _ = local_is_first;
        let first = token.chars().next().unwrap_or('e');
        let second = token.chars().nth(1).unwrap_or('e');
        let (local_pair, remote_key) = if self.initiator {
            let local = if first == 'e' { &self.local_ephemeral } else { &self.local_static };
            let remote = if second == 'e' { self.remote_ephemeral } else { self.remote_static };
            (local, remote)
        } else {
            let local = if second == 'e' { &self.local_ephemeral } else { &self.local_static };
            let remote = if first == 'e' { self.remote_ephemeral } else { self.remote_static };
            (local, remote)
        };
        let remote = remote_key.ok_or_else(bad)?;
        let shared = dh(local_pair, &remote)?;
        self.mix_key(&shared);
        Ok(())
    }

    fn turn(&self, writing: bool) -> bool {
        !self.failed && self.step < PATTERN.len() && (self.step % 2 == 0) == (self.initiator == writing)
    }

    pub(crate) fn hash(&self) -> Option<[u8; HASHLEN]> {
        if self.failed { None } else { Some(self.h) }
    }

    pub(crate) fn remote_static(&self) -> Option<[u8; DHLEN]> {
        if self.failed { None } else { self.remote_static }
    }

    fn guard<T>(&mut self, result: Res<T>) -> Res<T> {
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    pub(crate) fn write(&mut self, payload: &[u8]) -> Res<Vec<u8>> {
        let result = self.write_inner(payload);
        self.guard(result)
    }

    fn write_inner(&mut self, payload: &[u8]) -> Res<Vec<u8>> {
        if !self.turn(true) {
            return Err(wrong());
        }
        let mut parts: Vec<u8> = Vec::new();
        for token in PATTERN[self.step].iter().filter(|token| !token.is_empty()) {
            match *token {
                "e" => {
                    parts.extend_from_slice(&self.local_ephemeral.public);
                    let public = self.local_ephemeral.public;
                    self.mix_hash(&public);
                }
                "s" => {
                    let public = self.local_static.public;
                    let encrypted = self.encrypt_and_hash(&public)?;
                    parts.extend_from_slice(&encrypted);
                }
                other => self.mix_dh(other)?,
            }
        }
        let encrypted = self.encrypt_and_hash(payload)?;
        parts.extend_from_slice(&encrypted);
        if parts.len() > MAX_MESSAGE {
            return Err(Failure::TooLong);
        }
        self.step += 1;
        Ok(parts)
    }

    pub(crate) fn read(&mut self, message: &[u8]) -> Res<Vec<u8>> {
        let result = self.read_inner(message);
        self.guard(result)
    }

    fn read_inner(&mut self, message: &[u8]) -> Res<Vec<u8>> {
        if !self.turn(false) {
            return Err(wrong());
        }
        if message.len() > MAX_MESSAGE {
            return Err(Failure::TooLong);
        }
        let mut offset = 0usize;
        for token in PATTERN[self.step].iter().filter(|token| !token.is_empty()) {
            match *token {
                "e" => {
                    if message.len() - offset < DHLEN {
                        return Err(bad());
                    }
                    let mut re = [0u8; DHLEN];
                    re.copy_from_slice(&message[offset..offset + DHLEN]);
                    offset += DHLEN;
                    self.remote_ephemeral = Some(re);
                    self.mix_hash(&re);
                }
                "s" => {
                    let length = DHLEN + if self.cipher.has_key() { TAGLEN } else { 0 };
                    if message.len() - offset < length {
                        return Err(bad());
                    }
                    let plain = self.decrypt_and_hash(&message[offset..offset + length])?;
                    offset += length;
                    self.remote_static = Some(plain.as_slice().try_into().map_err(|_| bad())?);
                }
                other => self.mix_dh(other)?,
            }
        }
        let payload = self.decrypt_and_hash(&message[offset..])?;
        self.step += 1;
        Ok(payload)
    }

    pub(crate) fn split(&mut self, rekey_interval: u64) -> Res<Transport> {
        if self.failed || self.taken || self.step < PATTERN.len() {
            self.failed = true;
            return Err(wrong());
        }
        self.taken = true;
        let (first, second) = hkdf2(&self.chaining, b"");
        let (send_key, receive_key) = if self.initiator { (first, second) } else { (second, first) };
        Ok(Transport {
            send: TransportCipher::new(send_key, rekey_interval),
            receive: TransportCipher::new(receive_key, rekey_interval),
        })
    }
}

pub(super) fn local_static_pair() -> KeyPair {
    keypair_from_secret(random_secret())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn rfc7748_vectors() {
        // RFC 7748 §5.2 first vector + DH agreement vector.
        let scalar: [u8; 32] =
            unhex("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4").try_into().unwrap();
        let point: [u8; 32] =
            unhex("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c").try_into().unwrap();
        let expect = "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552";
        assert_eq!(hex(&dh_raw(&scalar, &point).unwrap()), expect);
        // Alice/Bob agreement (§6.1).
        let a_priv: [u8; 32] =
            unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a").try_into().unwrap();
        let a_pub: [u8; 32] =
            unhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a").try_into().unwrap();
        let b_priv: [u8; 32] =
            unhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb").try_into().unwrap();
        let b_pub: [u8; 32] =
            unhex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f").try_into().unwrap();
        assert_eq!(keypair_from_secret(a_priv).public, a_pub);
        assert_eq!(keypair_from_secret(b_priv).public, b_pub);
        let shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
        assert_eq!(hex(&dh_raw(&a_priv, &b_pub).unwrap()), shared);
        assert_eq!(hex(&dh_raw(&b_priv, &a_pub).unwrap()), shared);
    }
}
