//! window_share: приложение на ноутбуке.
//!
//! Пока здесь только проверка захвата экрана (П1 на Rust): Mutter → PipeWire →
//! кадр в видеопамяти (DMA-BUF) → перевод цвета и сжатие H.264 на видеокарте.

mod capture;
mod mutter;
mod p2;
mod p2b;
mod proto;

use anyhow::{Context, Result};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("capture-test") => {
            let seconds = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5.0);
            capture::run_test(seconds)
        }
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
            eprintln!("  window-share capture-test [секунды]");
            eprintln!("  window-share p2-serve [порт 8790] [битрейт, кбит/с, 12000]");
            eprintln!("  window-share p2b-serve АДРЕС_ТЕЛЕФОНА[:8791] [битрейт, кбит/с, 12000]");
            Ok(())
        }
    }
}
