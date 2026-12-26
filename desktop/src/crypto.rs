//! Ключи и шифрование протокола v2.
//!
//! У ноутбука и у телефона по ключу X25519. Один раз устройства привязываются
//! (`pairing.rs`): обмениваются открытыми ключами и сверяют шестизначный код.
//! Каждый сеанс начинается рукопожатием Noise KK (Noise_KK_25519_ChaChaPoly_SHA256,
//! начинает ноутбук): обе стороны доказывают, что у них ключи привязки, и получают
//! свежие ключи сеанса. Дальше каждый пакет шифруется ChaCha20-Poly1305: заголовок
//! и номер пакета идут открыто, но защищены от подмены, повторы старых пакетов
//! отбрасываются. Чужое устройство в той же сети не увидит экран и не сможет управлять.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use sha2::{Digest, Sha256};

use crate::proto;

pub const NOISE: &str = "Noise_KK_25519_ChaChaPoly_SHA256";
pub const PROLOGUE: &[u8] = b"window_share v2";
/// Сколько байт шифрование добавляет к пакету: номер пакета (8) и метка подлинности (16).
pub const OVERHEAD: usize = 8 + 16;

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// Короткий отпечаток открытого ключа: первые 8 байт SHA-256. По нему устройства узнают друг друга.
pub fn key_id(public: &[u8; 32]) -> [u8; 8] {
    sha256(&[public])[..8].try_into().unwrap()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

/// Папка ключей и привязанных телефонов: ~/.config/window_share (WS_CONFIG_DIR - для проверок).
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("WS_CONFIG_DIR") {
        return dir.into();
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
    });
    base.join("window_share")
}

/// Записать файл, который может читать только владелец (права задаются при создании).
fn write_private(path: &std::path::Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("new");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Ключ этого ноутбука.
pub struct Identity {
    pub private: [u8; 32],
    pub public: [u8; 32],
}

impl Identity {
    /// Читает ключ из ~/.config/window_share/identity или создаёт новый при первом запуске.
    pub fn load_or_create() -> Result<Self> {
        let path = config_dir().join("identity");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let mut lines = text.lines().map(unhex);
            if let (Some(Some(private)), Some(Some(public))) = (lines.next(), lines.next())
                && let (Ok(private), Ok(public)) = (private.try_into(), public.try_into())
            {
                return Ok(Self { private, public });
            }
        }
        let pair = snow::Builder::new(NOISE.parse()?).generate_keypair()?;
        let id = Self {
            private: pair.private.as_slice().try_into().map_err(|_| anyhow!("ключ не 32 байта"))?,
            public: pair.public.as_slice().try_into().map_err(|_| anyhow!("ключ не 32 байта"))?,
        };
        write_private(&path, &format!("{}\n{}\n", hex(&id.private), hex(&id.public)))?;
        Ok(id)
    }

    pub fn id(&self) -> [u8; 8] {
        key_id(&self.public)
    }
}

/// Привязанный телефон.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub public: [u8; 32],
    pub name: String,
}

impl Peer {
    pub fn id_hex(&self) -> String {
        hex(&key_id(&self.public))
    }
}

fn peers_path() -> PathBuf {
    config_dir().join("phones")
}

/// Привязанные телефоны: строки «ключ имя» в ~/.config/window_share/phones.
pub fn load_peers() -> Vec<Peer> {
    let Ok(text) = std::fs::read_to_string(peers_path()) else { return Vec::new() };
    text.lines()
        .filter_map(|line| {
            let (key, name) = line.split_once(' ').unwrap_or((line, ""));
            let public: [u8; 32] = unhex(key)?.try_into().ok()?;
            Some(Peer { public, name: name.trim().to_string() })
        })
        .collect()
}

fn save_peers(peers: &[Peer]) -> Result<()> {
    let text: String = peers.iter().map(|p| format!("{} {}\n", hex(&p.public), p.name.replace('\n', " "))).collect();
    write_private(&peers_path(), &text)
}

pub fn add_peer(peer: &Peer) -> Result<()> {
    let mut peers = load_peers();
    peers.retain(|p| p.public != peer.public);
    peers.push(peer.clone());
    save_peers(&peers)
}

pub fn remove_peer(public: &[u8; 32]) -> Result<()> {
    let mut peers = load_peers();
    peers.retain(|p| &p.public != public);
    save_peers(&peers)
}

pub fn find_peer(id_hex: &str) -> Option<Peer> {
    load_peers().into_iter().find(|p| p.id_hex() == id_hex)
}

/// Обязательство телефона на его случайное число при привязке.
pub fn pair_commit(phone: &[u8; 32], laptop: &[u8; 32], phone_nonce: &[u8]) -> [u8; 32] {
    sha256(&[b"WS-PAIR-COMMIT", phone, laptop, phone_nonce])
}

/// Шестизначный код привязки, одинаковый на обоих экранах, если ключи никто не подменил.
pub fn pair_code(laptop: &[u8; 32], phone: &[u8; 32], laptop_nonce: &[u8], phone_nonce: &[u8]) -> String {
    let h = sha256(&[b"WS-PAIR-CODE", laptop, phone, laptop_nonce, phone_nonce]);
    let n = u32::from_be_bytes(h[..4].try_into().unwrap()) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

/// Окно для отбрасывания повторов: принятые номера пакетов за последние 2048.
struct Replay {
    max: u64,
    seen_any: bool,
    bits: [u64; 32],
}

impl Replay {
    const WINDOW: u64 = 2048;

    fn new() -> Self {
        Self { max: 0, seen_any: false, bits: [0; 32] }
    }

    fn bit(n: u64) -> (usize, u64) {
        let i = (n % Self::WINDOW) as usize;
        (i / 64, 1u64 << (i % 64))
    }

    /// Номер ещё не встречался и не слишком старый (ничего не запоминает).
    fn fresh(&self, n: u64) -> bool {
        !self.seen_any || n > self.max || (self.max - n < Self::WINDOW && {
            let (w, b) = Self::bit(n);
            self.bits[w] & b == 0
        })
    }

    /// true, если номер новый; запоминает его.
    fn accept(&mut self, n: u64) -> bool {
        if !self.seen_any || n > self.max {
            let from = if self.seen_any { self.max + 1 } else { n };
            if n - from >= Self::WINDOW || !self.seen_any {
                self.bits = [0; 32];
            } else {
                for m in from..n {
                    let (w, b) = Self::bit(m);
                    self.bits[w] &= !b;
                }
            }
            self.max = n;
            self.seen_any = true;
            let (w, b) = Self::bit(n);
            self.bits[w] |= b;
            return true;
        }
        if self.max - n >= Self::WINDOW {
            return false;
        }
        let (w, b) = Self::bit(n);
        if self.bits[w] & b != 0 {
            return false;
        }
        self.bits[w] |= b;
        true
    }
}

fn nonce(n: u64) -> Nonce {
    // Как в Noise: 4 нулевых байта и номер little-endian.
    let mut b = [0u8; 12];
    b[4..].copy_from_slice(&n.to_le_bytes());
    Nonce::from(b)
}

/// Ключи сеанса: шифрование своих пакетов и проверка чужих.
pub struct Link {
    send: ChaCha20Poly1305,
    recv: ChaCha20Poly1305,
    next: AtomicU64,
    replay: Mutex<Replay>,
}

impl Link {
    pub fn new(send_key: [u8; 32], recv_key: [u8; 32]) -> Self {
        Self {
            send: ChaCha20Poly1305::new(&send_key.into()),
            recv: ChaCha20Poly1305::new(&recv_key.into()),
            next: AtomicU64::new(0),
            replay: Mutex::new(Replay::new()),
        }
    }

    /// Пакет: заголовок, номер u64, зашифрованное тело с меткой. Заголовок и номер защищены (AD).
    pub fn seal(&self, kind: u8, flags: u8, session: u32, body: &[u8]) -> Vec<u8> {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let mut packet = proto::header(kind, flags, session);
        packet.extend_from_slice(&n.to_le_bytes());
        let sealed = self.send.encrypt(&nonce(n), Payload { msg: body, aad: &packet }).expect("шифрование пакета");
        packet.extend_from_slice(&sealed);
        packet
    }

    /// Тип, флаги, сеанс и тело пакета; None - подделка, чужой ключ или повтор.
    pub fn open(&self, packet: &[u8]) -> Option<(u8, u8, u32, Vec<u8>)> {
        if packet.len() < proto::HEADER + OVERHEAD {
            return None;
        }
        let (kind, flags, session, _) = proto::parse(packet, proto::VERSION)?;
        let n = u64::from_le_bytes(packet[proto::HEADER..proto::HEADER + 8].try_into().ok()?);
        // Повтор отбрасываем до расшифровки; запоминаем номер только у подлинного пакета.
        if !self.replay.lock().unwrap().fresh(n) {
            return None;
        }
        let (aad, sealed) = packet.split_at(proto::HEADER + 8);
        let body = self.recv.decrypt(&nonce(n), Payload { msg: sealed, aad }).ok()?;
        if !self.replay.lock().unwrap().accept(n) {
            return None;
        }
        Some((kind, flags, session, body))
    }
}

/// Рукопожатие со стороны ноутбука.
pub struct Initiator {
    hs: snow::HandshakeState,
}

impl Initiator {
    pub fn new(me: &Identity, phone: &[u8; 32]) -> Result<Self> {
        let hs = snow::Builder::new(NOISE.parse()?)
            .prologue(PROLOGUE)?
            .local_private_key(&me.private)?
            .remote_public_key(phone)?
            .build_initiator()?;
        Ok(Self { hs })
    }

    /// Первое сообщение (едет в HELLO) с полезной нагрузкой.
    pub fn first(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; 256];
        let n = self.hs.write_message(payload, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Разбирает ответ телефона (HELLO_ACK) и выдаёт ключи сеанса.
    pub fn finish(mut self, reply: &[u8]) -> Result<Link> {
        let mut buf = vec![0u8; 256];
        self.hs.read_message(reply, &mut buf).context("телефон не подтвердил ключ")?;
        let (to_phone, from_phone) = self.hs.dangerously_get_raw_split();
        Ok(Link::new(to_phone, from_phone))
    }
}

/// Команда `window-share noise-vector`: рукопожатие с постоянными ключами для проверки
/// телефона (тот же вывод должен получиться у android/.../NoiseTest).
pub fn print_vector() -> Result<()> {
    let key = |b: u8| -> [u8; 32] { core::array::from_fn(|i| b.wrapping_add(i as u8)) };
    let (laptop_s, phone_s, laptop_e, phone_e) = (key(1), key(65), key(129), key(193));
    let laptop_pub = public_of(&laptop_s)?;
    let phone_pub = public_of(&phone_s)?;
    let mut init = snow::Builder::new(NOISE.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(&laptop_s)?
        .remote_public_key(&phone_pub)?
        .fixed_ephemeral_key_for_testing_only(&laptop_e)
        .build_initiator()?;
    let mut resp = snow::Builder::new(NOISE.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(&phone_s)?
        .remote_public_key(&laptop_pub)?
        .fixed_ephemeral_key_for_testing_only(&phone_e)
        .build_responder()?;
    let (mut m1, mut m2, mut tmp) = (vec![0u8; 256], vec![0u8; 256], vec![0u8; 256]);
    let n1 = init.write_message(&[7, 0, 5, 0, 1], &mut m1)?;
    resp.read_message(&m1[..n1], &mut tmp)?;
    let n2 = resp.write_message(&[], &mut m2)?;
    init.read_message(&m2[..n2], &mut tmp)?;
    let (k1, k2) = init.dangerously_get_raw_split();
    println!("laptop_pub {}", hex(&laptop_pub));
    println!("phone_pub {}", hex(&phone_pub));
    println!("msg1 {}", hex(&m1[..n1]));
    println!("msg2 {}", hex(&m2[..n2]));
    println!("k1 {}", hex(&k1));
    println!("k2 {}", hex(&k2));
    let link = Link::new(k1, k2);
    println!("sealed {}", hex(&link.seal(proto::T_VIDEO, 1, 0x0102_0304, b"hello")));
    println!("paircode {}", pair_code(&[1; 32], &[2; 32], &[3; 16], &[4; 16]).replace(' ', "_"));
    println!("paircommit {}", hex(&pair_commit(&[5; 32], &[6; 32], &[7; 16])));
    Ok(())
}

/// Открытый ключ X25519 по закрытому.
pub fn public_of(private: &[u8; 32]) -> Result<[u8; 32]> {
    Ok(curve25519_dalek::montgomery::MontgomeryPoint::mul_base_clamped(*private).to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(seed: u8) -> Identity {
        let private: [u8; 32] = core::array::from_fn(|i| seed.wrapping_add(i as u8));
        Identity { private, public: public_of(&private).unwrap() }
    }

    #[test]
    fn handshake_and_packets() {
        let (laptop, phone) = (identity(3), identity(99));
        let mut init = Initiator::new(&laptop, &phone.public).unwrap();
        let mut resp = snow::Builder::new(NOISE.parse().unwrap())
            .prologue(PROLOGUE)
            .unwrap()
            .local_private_key(&phone.private)
            .unwrap()
            .remote_public_key(&laptop.public)
            .unwrap()
            .build_responder()
            .unwrap();
        let m1 = init.first(&[1, 2, 3]).unwrap();
        let mut buf = vec![0u8; 256];
        let n = resp.read_message(&m1, &mut buf).unwrap();
        assert_eq!(&buf[..n], &[1, 2, 3]);
        let mut m2 = vec![0u8; 256];
        let n2 = resp.write_message(&[], &mut m2).unwrap();
        let laptop_link = init.finish(&m2[..n2]).unwrap();
        let (to_phone, from_phone) = resp.dangerously_get_raw_split();
        let phone_link = Link::new(from_phone, to_phone);

        let packet = laptop_link.seal(proto::T_VIDEO, 1, 77, b"frame");
        assert!(packet.len() <= proto::HEADER + OVERHEAD + 5);
        assert_eq!(phone_link.open(&packet), Some((proto::T_VIDEO, 1, 77, b"frame".to_vec())));
        // Повтор того же пакета отброшен.
        assert_eq!(phone_link.open(&packet), None);
        // Подмена типа в заголовке ломает метку.
        let mut forged = laptop_link.seal(proto::T_VIDEO, 0, 77, b"x");
        forged[2] = proto::T_PARITY;
        assert_eq!(phone_link.open(&forged), None);
        // Обратное направление.
        let back = phone_link.seal(proto::T_INPUT, 0, 77, b"tap");
        assert_eq!(laptop_link.open(&back).map(|p| p.3), Some(b"tap".to_vec()));
    }

    #[test]
    fn wrong_phone_key_fails() {
        let (laptop, phone, stranger) = (identity(3), identity(99), identity(150));
        let mut init = Initiator::new(&laptop, &phone.public).unwrap();
        let mut resp = snow::Builder::new(NOISE.parse().unwrap())
            .prologue(PROLOGUE)
            .unwrap()
            .local_private_key(&stranger.private)
            .unwrap()
            .remote_public_key(&laptop.public)
            .unwrap()
            .build_responder()
            .unwrap();
        let m1 = init.first(&[]).unwrap();
        let mut buf = vec![0u8; 256];
        assert!(resp.read_message(&m1, &mut buf).is_err());
    }

    #[test]
    fn replay_window() {
        let mut r = Replay::new();
        assert!(r.accept(5));
        assert!(r.accept(3));
        assert!(!r.accept(3));
        assert!(r.accept(4000));
        assert!(!r.accept(5)); // слишком старый
        assert!(r.accept(3999));
        assert!(!r.accept(4000));
    }

    #[test]
    fn pairing_code_is_six_digits() {
        let code = pair_code(&[1; 32], &[2; 32], &[3; 16], &[4; 16]);
        assert_eq!(code.len(), 7);
        assert_eq!(code, pair_code(&[1; 32], &[2; 32], &[3; 16], &[4; 16]));
        assert_ne!(code, pair_code(&[1; 32], &[2; 32], &[3; 16], &[5; 16]));
    }
}
