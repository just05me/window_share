//! window_share: приложение на ноутбуке.
//!
//! Пока здесь только проверка захвата экрана (П1 на Rust): Mutter → PipeWire →
//! кадр в видеопамяти (DMA-BUF) → перевод цвета и сжатие H.264 на видеокарте.

mod capture;
mod mutter;
mod p2;

use anyhow::Result;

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
        _ => {
            eprintln!("Использование:");
            eprintln!("  window-share capture-test [секунды]");
            eprintln!("  window-share p2-serve [порт 8790] [битрейт, кбит/с, 12000]");
            Ok(())
        }
    }
}
