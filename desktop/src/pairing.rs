//! Привязка телефона: один раз, по шестизначному коду (как сравнение кодов при привязке Bluetooth).
//!
//! 1. Ноутбук шлёт свой открытый ключ и имя (PAIR_HELLO).
//! 2. Телефон отвечает своим ключом и обязательством - хешем своего случайного числа (PAIR_COMMIT).
//! 3. Ноутбук шлёт своё случайное число (PAIR_NONCE).
//! 4. Телефон раскрывает своё (PAIR_REVEAL), ноутбук сверяет его с обязательством.
//! 5. Обе стороны считают код из обоих ключей и чисел и показывают его. Кто подменит ключи
//!    в сети, получит на двух экранах разные коды: обязательство не даёт подобрать совпадение.
//! 6. Человек подтверждает код на ноутбуке и на телефоне (PAIR_CONFIRM). Ключ телефона
//!    сохраняется, только когда подтверждено на обоих.
//!
//! Начинает ноутбук: на нём ufw, входящие закрыты. Ноутбук повторяет свой пакет, пока не придёт ответ.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::crypto::{self, Identity, Peer};
use crate::proto;

pub const UNDECIDED: u8 = 0;
pub const ACCEPTED: u8 = 1;
pub const REJECTED: u8 = 2;

#[derive(Clone, Debug)]
pub enum PairEvent {
    /// Код для сверки и имя телефона.
    Code { code: String, phone: String },
    /// Человек на телефоне подтвердил код.
    PhoneAccepted,
    /// Привязано (или телефон уже был привязан).
    Done(Peer),
    Failed(String),
}

/// Имя ноутбука для экрана телефона.
pub fn laptop_name() -> String {
    std::fs::read_to_string("/etc/machine-info")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("PRETTY_HOSTNAME=").map(|v| v.trim_matches('"').to_string())))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| gtk4::glib::host_name().to_string())
}

/// Привязывает телефон по адресу. `decision` - решение человека на ноутбуке
/// (UNDECIDED, ACCEPTED, REJECTED), его меняет окно.
pub fn pair(phone: SocketAddr, decision: &AtomicU8, on_event: &dyn Fn(PairEvent)) -> Result<()> {
    let me = Identity::load_or_create()?;
    let attempt = u32::from_le_bytes(crypto::random::<4>()?);
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.connect(phone)?;
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
    let send = |kind: u8, body: &[u8]| {
        let mut p = proto::header(kind, 0, attempt);
        p.extend_from_slice(body);
        let _ = socket.send(&p);
    };
    let recv = |want: u8| -> Option<Vec<u8>> {
        let mut buf = [0u8; 2048];
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            let n = socket.recv(&mut buf).ok()?;
            if let Some((kind, _, s, body)) = proto::parse(&buf[..n], proto::VERSION)
                && kind == want
                && s == attempt
            {
                return Some(body.to_vec());
            }
        }
        None
    };
    let cancelled = || decision.load(Ordering::Relaxed) == REJECTED;
    let fail = |reason: &str| {
        on_event(PairEvent::Failed(reason.to_string()));
        Ok(())
    };

    // 1-2. Ключ ноутбука → ключ телефона и обязательство.
    let mut hello = me.public.to_vec();
    hello.extend_from_slice(laptop_name().as_bytes());
    let started = Instant::now();
    let commit = loop {
        if cancelled() {
            return Ok(());
        }
        if started.elapsed() > Duration::from_secs(20) {
            return fail("телефон не ответил: откройте на нём экран показа");
        }
        send(proto::T_PAIR_HELLO, &hello);
        if let Some(b) = recv(proto::T_PAIR_COMMIT)
            && b.len() >= 64
        {
            break b;
        }
    };
    let phone_key: [u8; 32] = commit[..32].try_into()?;
    let promise: [u8; 32] = commit[32..64].try_into()?;
    let phone_name = String::from_utf8_lossy(&commit[64..]).trim().to_string();
    let phone_name = if phone_name.is_empty() { "Телефон".to_string() } else { phone_name };
    if let Some(peer) = crypto::load_peers().into_iter().find(|p| p.public == phone_key) {
        // Уже привязан: код не нужен, сразу показ.
        on_event(PairEvent::Done(peer));
        return Ok(());
    }

    // 3-4. Случайные числа, проверка обязательства.
    let laptop_nonce: [u8; 16] = crypto::random()?;
    let phone_nonce = loop {
        if cancelled() {
            return Ok(());
        }
        if started.elapsed() > Duration::from_secs(30) {
            return fail("телефон перестал отвечать");
        }
        send(proto::T_PAIR_NONCE, &laptop_nonce);
        if let Some(b) = recv(proto::T_PAIR_REVEAL)
            && b.len() >= 16
        {
            break b[..16].to_vec();
        }
    };
    if crypto::pair_commit(&phone_key, &me.public, &phone_nonce) != promise {
        return fail("ответ телефона не сходится: возможна подмена в сети, привязка остановлена");
    }
    let code = crypto::pair_code(&me.public, &phone_key, &laptop_nonce, &phone_nonce);
    on_event(PairEvent::Code { code, phone: phone_name.clone() });

    // 5-6. Решения людей.
    let asked = Instant::now();
    let mut phone_decision = UNDECIDED;
    loop {
        let mine = decision.load(Ordering::Relaxed);
        send(proto::T_PAIR_CONFIRM, &[mine]);
        if mine == REJECTED {
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(100));
                send(proto::T_PAIR_CONFIRM, &[REJECTED]);
            }
            return Ok(());
        }
        if let Some(b) = recv(proto::T_PAIR_CONFIRM)
            && let Some(&theirs) = b.first()
            && theirs != phone_decision
        {
            phone_decision = theirs;
            match theirs {
                ACCEPTED => on_event(PairEvent::PhoneAccepted),
                REJECTED => return fail("на телефоне нажали «Отмена»"),
                _ => {}
            }
        }
        if mine == ACCEPTED && phone_decision == ACCEPTED {
            let peer = Peer { public: phone_key, name: phone_name };
            crypto::add_peer(&peer)?;
            // Телефон сохраняет ключ ноутбука, когда видит наше «да»: повторяем его.
            for _ in 0..5 {
                send(proto::T_PAIR_CONFIRM, &[ACCEPTED]);
                std::thread::sleep(Duration::from_millis(80));
            }
            on_event(PairEvent::Done(peer));
            return Ok(());
        }
        if asked.elapsed() > Duration::from_secs(180) {
            return fail("время на подтверждение вышло");
        }
    }
}

/// Команда `window-share pair АДРЕС`: привязка из терминала (код подтверждается вводом «да»).
pub fn pair_cli(phone: SocketAddr) -> Result<()> {
    let decision = AtomicU8::new(UNDECIDED);
    let auto = std::env::var_os("WS_PAIR_AUTO_CONFIRM").is_some();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            pair(phone, &decision, &|event| match event {
                PairEvent::Code { code, phone } => {
                    println!("Телефон «{phone}», код: {code}");
                    if auto {
                        decision.store(ACCEPTED, Ordering::Relaxed);
                    } else {
                        println!("Код на телефоне такой же? Введите «да» и Enter:");
                        let mut line = String::new();
                        let _ = std::io::stdin().read_line(&mut line);
                        let yes = matches!(line.trim().to_lowercase().as_str(), "да" | "y" | "yes");
                        decision.store(if yes { ACCEPTED } else { REJECTED }, Ordering::Relaxed);
                    }
                }
                PairEvent::PhoneAccepted => println!("На телефоне подтвердили"),
                PairEvent::Done(peer) => println!("Привязан: {} ({})", peer.name, peer.id_hex()),
                PairEvent::Failed(reason) => println!("Не привязан: {reason}"),
            })
        });
        worker.join().unwrap()
    })
}
