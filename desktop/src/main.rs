//! window_share: приложение на ноутбуке.
//!
//! Без аргументов запускается приложение: значок в верхней панели и окно.
//! Подкоманды - поиск телефонов (discover), прототипы и замеры (capture-test, p2-serve, p2b-serve).

mod capture;
mod crypto;
mod discovery;
mod fakephone;
mod gui;
mod keyboard;
mod mutter;
mod pairing;
mod p2;
mod p2b;
mod proto;

use anyhow::{Context, Result};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        // Без аргументов: приложение со значком в панели и окном.
        None | Some("--background") => {
            gui::run();
            Ok(())
        }
        Some("capture-test") => {
            let seconds = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5.0);
            capture::run_test(seconds)
        }
        Some("type-test") => keyboard::type_test(&args[2..].join(" ")),
        Some("noise-vector") => crypto::print_vector(),
        Some("fake-phone") => {
            let seconds = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(20.0);
            fakephone::run(8791, seconds, args.get(3).cloned())
        }
        Some("pair") => {
            let text = args.get(2).context("укажите адрес телефона, например 192.168.1.104")?;
            let addr = if text.contains(':') { text.clone() } else { format!("{text}:8791") };
            pairing::pair_cli(addr.parse().context("адрес телефона вида 192.168.1.104")?)
        }
        Some("discover") => discovery::print_for(args.get(2).and_then(|s| s.parse().ok()).unwrap_or(8.0)),
        Some("p2-serve") => {
            let port = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(8790);
            let bitrate_kbps = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(12000);
            p2::serve(port, bitrate_kbps)
        }
        Some("p2b-serve") => {
            let phone: std::net::SocketAddr = args
                .get(2)
                .map(|a| if a.contains(':') { a.clone() } else { format!("{a}:8791") })
                .context("укажите адрес телефона, например 192.168.1.104")?
                .parse()
                .context("адрес телефона вида 192.168.1.104 или 192.168.1.104:8791")?;
            let bitrate_kbps = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(12000);
            p2b::serve(phone, bitrate_kbps)
        }
        _ => {
            eprintln!("Использование:");
            eprintln!("  window-share                    приложение со значком в панели и окном");
            eprintln!("  window-share discover [секунды]  найти телефоны в домашней сети");
            eprintln!("  window-share pair АДРЕС_ТЕЛЕФОНА  привязать телефон по коду");
            eprintln!("  window-share capture-test [секунды]");
            eprintln!("  window-share p2-serve [порт 8790] [битрейт, кбит/с, 12000]");
            eprintln!("  window-share p2b-serve АДРЕС_ТЕЛЕФОНА[:8791] [битрейт, кбит/с, 12000]");
            Ok(())
        }
    }
}
