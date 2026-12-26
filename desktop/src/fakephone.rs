//! Поддельный телефон протокола v2 для проверок на этом ноутбуке (адрес 127.0.0.1):
//! принимает привязку (сам подтверждает код), рукопожатие Noise KK, расшифровывает кадры
//! и может напечатать текст на ноутбуке. Так проверяется вся цепочка ноутбука без телефона.
//!
//! Ключ поддельного телефона и привязанные к нему ноутбуки лежат рядом с настройками
//! (`fake-phone`, `fake-phone-laptops` в WS_CONFIG_DIR).

use std::collections::BTreeMap;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::crypto::{self, Identity, Link};
use crate::proto;

fn load_identity() -> Result<Identity> {
    let path = crypto::config_dir().join("fake-phone");
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Some(private) = crypto::unhex(&text).and_then(|v| <[u8; 32]>::try_from(v).ok())
    {
        return Ok(Identity { private, public: crypto::public_of(&private)? });
    }
    let private: [u8; 32] = crypto::random()?;
    std::fs::create_dir_all(crypto::config_dir())?;
    std::fs::write(&path, crypto::hex(&private))?;
    Ok(Identity { private, public: crypto::public_of(&private)? })
}

fn laptops_path() -> std::path::PathBuf {
    crypto::config_dir().join("fake-phone-laptops")
}

fn load_laptops() -> Vec<[u8; 32]> {
    std::fs::read_to_string(laptops_path())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| crypto::unhex(l).and_then(|v| v.try_into().ok()))
        .collect()
}

/// Сеанс с ноутбуком.
struct Session {
    id: u32,
    link: Link,
    laptop: SocketAddr,
    ack: Vec<u8>,
}

pub fn run(port: u16, seconds: f64, text: Option<String>) -> Result<()> {
    let me = load_identity()?;
    println!("поддельный телефон {}, порт {port}", crypto::hex(&me.id()));
    let socket = UdpSocket::bind(("127.0.0.1", port))?;
    socket.set_read_timeout(Some(Duration::from_millis(20)))?;
    let started = Instant::now();
    let mut buf = [0u8; 2048];
    // Привязка: номер попытки, ключ ноутбука, своё число, код.
    let mut pairing: Option<(u32, [u8; 32], [u8; 16], Option<String>)> = None;
    let mut session: Option<Session> = None;
    let (mut packets, mut frames_seen, mut rejected) = (0u64, 0u64, 0u64);
    let mut last_feedback = Instant::now();
    let mut connected_at: Option<Instant> = None;
    let mut seq = 0u32;
    let mut pending: BTreeMap<u32, (Vec<u8>, Instant)> = BTreeMap::new();
    let mut typed = false;
    while started.elapsed().as_secs_f64() < seconds {
        if let Some(s) = &session {
            if last_feedback.elapsed() >= Duration::from_millis(100) {
                let body = [0u8; 28];
                let _ = socket.send_to(&s.link.seal(proto::T_FEEDBACK, 0, s.id, &body), s.laptop);
                last_feedback = Instant::now();
            }
            // Текст - через 2 с после начала сеанса, знак за знаком, как телефон.
            if let (Some(t), Some(at)) = (&text, connected_at)
                && !typed
                && at.elapsed() > Duration::from_secs(2)
            {
                for ch in t.chars() {
                    seq += 1;
                    let mut body = vec![proto::IN_TEXT];
                    body.extend_from_slice(&seq.to_le_bytes());
                    body.extend_from_slice(&f32::NAN.to_le_bytes());
                    body.extend_from_slice(&f32::NAN.to_le_bytes());
                    body.extend_from_slice(&(ch as u32).to_le_bytes());
                    let _ = socket.send_to(&s.link.seal(proto::T_INPUT, 0, s.id, &body), s.laptop);
                    pending.insert(seq, (body, Instant::now()));
                }
                typed = true;
            }
            // Повтор неподтверждённого - с новым номером пакета (старый ноутбук отбросит как повтор).
            for (body, sent) in pending.values_mut() {
                if sent.elapsed() >= Duration::from_millis(60) {
                    let _ = socket.send_to(&s.link.seal(proto::T_INPUT, 0, s.id, body), s.laptop);
                    *sent = Instant::now();
                }
            }
        }
        let Ok((n, from)) = socket.recv_from(&mut buf) else { continue };
        let packet = &buf[..n];
        let Some((kind, _, id, body)) = proto::parse(packet, proto::VERSION) else { continue };
        let reply = |kind: u8, body: &[u8]| {
            let mut p = proto::header(kind, 0, id);
            p.extend_from_slice(body);
            let _ = socket.send_to(&p, from);
        };
        match kind {
            proto::T_PAIR_HELLO if body.len() >= 32 => {
                let laptop: [u8; 32] = body[..32].try_into()?;
                if pairing.as_ref().is_none_or(|p| p.0 != id) {
                    let nonce: [u8; 16] = crypto::random()?;
                    println!("ноутбук «{}» просит привязку", String::from_utf8_lossy(&body[32..]));
                    pairing = Some((id, laptop, nonce, None));
                }
                let (_, _, nonce, _) = pairing.as_ref().unwrap();
                let mut answer = me.public.to_vec();
                answer.extend_from_slice(&crypto::pair_commit(&me.public, &laptop, nonce));
                answer.extend_from_slice("Поддельный телефон".as_bytes());
                reply(proto::T_PAIR_COMMIT, &answer);
            }
            proto::T_PAIR_NONCE if body.len() >= 16 => {
                if let Some((attempt, laptop, nonce, code)) = pairing.as_mut()
                    && *attempt == id
                {
                    if code.is_none() {
                        let c = crypto::pair_code(laptop, &me.public, &body[..16], nonce);
                        println!("код на «телефоне»: {c}");
                        *code = Some(c);
                    }
                    reply(proto::T_PAIR_REVEAL, nonce);
                }
            }
            proto::T_PAIR_CONFIRM => {
                if let Some((attempt, laptop, _, Some(_))) = pairing.as_ref()
                    && *attempt == id
                {
                    reply(proto::T_PAIR_CONFIRM, &[1]);
                    if body.first() == Some(&1) && !load_laptops().contains(laptop) {
                        let mut all = load_laptops();
                        all.push(*laptop);
                        let text: String = all.iter().map(|k| crypto::hex(k) + "\n").collect();
                        std::fs::write(laptops_path(), text)?;
                        println!("привязан ноутбук {}", crypto::hex(&crypto::key_id(laptop)));
                    }
                }
            }
            proto::T_HELLO if body.len() >= 8 + 48 => {
                if let Some(s) = session.as_ref().filter(|s| s.id == id) {
                    let _ = socket.send_to(&s.ack, from);
                    continue;
                }
                let Some(laptop) = load_laptops().into_iter().find(|k| crypto::key_id(k) == body[..8]) else {
                    println!("HELLO от непривязанного ноутбука");
                    continue;
                };
                let mut hs = snow::Builder::new(crypto::NOISE.parse()?)
                    .prologue(crypto::PROLOGUE)?
                    .local_private_key(&me.private)?
                    .remote_public_key(&laptop)?
                    .build_responder()?;
                let mut payload = [0u8; 64];
                let Ok(len) = hs.read_message(&body[8..], &mut payload) else {
                    rejected += 1;
                    continue;
                };
                let mut msg2 = [0u8; 128];
                let n2 = hs.write_message(&[], &mut msg2)?;
                let (to_phone, to_laptop) = hs.dangerously_get_raw_split();
                let mut ack = proto::header(proto::T_HELLO_ACK, 0, id);
                ack.extend_from_slice(&msg2[..n2]);
                let _ = socket.send_to(&ack, from);
                let (w, h) = (u16::from_le_bytes([payload[0], payload[1]]), u16::from_le_bytes([payload[2], payload[3]]));
                println!("сеанс {id:08x}: {w}x{h}, полезная нагрузка {len} байт, зашифрован");
                session = Some(Session { id, link: Link::new(to_laptop, to_phone), laptop: from, ack });
                connected_at = Some(Instant::now());
            }
            _ => {
                let Some(s) = session.as_ref().filter(|s| s.id == id) else { continue };
                let Some((kind, flags, _, body)) = s.link.open(packet) else {
                    rejected += 1;
                    continue;
                };
                match kind {
                    proto::T_VIDEO | proto::T_PARITY => {
                        packets += 1;
                        if kind == proto::T_VIDEO && body.len() >= 6 && body[4] == 0 && body[5] == 0 {
                            frames_seen += 1;
                        }
                        let _ = flags;
                    }
                    proto::T_INPUT_ACK if body.len() >= 4 => {
                        pending.remove(&u32::from_le_bytes(body[..4].try_into()?));
                    }
                    proto::T_BYE => {
                        println!("ноутбук закончил сеанс");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(s) = &session {
        let _ = socket.send_to(&s.link.seal(proto::T_BYE, 0, s.id, &[]), s.laptop);
    }
    println!(
        "итог: пакетов видео {packets}, кадров начато {frames_seen}, отброшено подделок {rejected}, \
         неподтверждённого ввода {}",
        pending.len()
    );
    session.map(|_| ()).context("сеанса не было")
}
