//! Поиск телефонов в домашней сети через Avahi (mDNS, служба `_windowshare._udp`).
//!
//! Телефон объявляет себя, пока открыт экран показа: адрес вписывать не нужно,
//! и смена адреса телефона (DHCP) ничего не ломает. Avahi уже работает в Ubuntu,
//! а ufw по умолчанию пропускает mDNS.

use std::net::SocketAddr;

use anyhow::Result;
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::OwnedObjectPath;

pub const SERVICE: &str = "_windowshare._udp";

#[derive(Clone, Debug)]
pub enum Found {
    /// `id` - отпечаток ключа телефона из записи mDNS (по нему узнаём привязанный телефон).
    Added { name: String, addr: SocketAddr, id: Option<String> },
    Removed { name: String },
}

/// Значение из записи TXT вида "id=0123abcd".
fn txt_value(txt: &[Vec<u8>], key: &str) -> Option<String> {
    txt.iter().find_map(|entry| {
        let text = String::from_utf8_lossy(entry);
        text.strip_prefix(key)?.strip_prefix('=').map(|v| v.to_string())
    })
}

type ItemArgs = (i32, i32, String, String, String, u32);
type Resolved = (i32, i32, String, String, String, String, i32, String, u16, Vec<Vec<u8>>, u32);

/// Следит за телефонами в сети. `on_found` возвращает `false`, чтобы закончить.
pub fn watch(on_found: impl Fn(Found) -> bool) -> Result<()> {
    let conn = Connection::system()?;
    // Подписка до создания обозревателя: иначе первые сигналы Avahi можно пропустить.
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.Avahi.ServiceBrowser")?
        .build();
    let mut signals = MessageIterator::for_match_rule(rule, &conn, Some(64))?;
    let server = Proxy::new(&conn, "org.freedesktop.Avahi", "/", "org.freedesktop.Avahi.Server")?;
    // Интерфейс -1 (все), протокол 0 (IPv4), домен по умолчанию.
    let _browser: OwnedObjectPath = server.call("ServiceBrowserNew", &(-1i32, 0i32, SERVICE, "", 0u32))?;
    for msg in signals.by_ref() {
        let Ok(msg) = msg else { continue };
        let member = msg.header().member().map(|m| m.to_string()).unwrap_or_default();
        let keep = match member.as_str() {
            "ItemNew" => {
                let Ok((iface, proto, name, stype, domain, _)) = msg.body().deserialize::<ItemArgs>() else { continue };
                let resolved: Result<Resolved, _> = server.call(
                    "ResolveService",
                    &(iface, proto, name.as_str(), stype.as_str(), domain.as_str(), 0i32, 0u32),
                );
                match resolved.ok().and_then(|r| Some((format!("{}:{}", r.7, r.8).parse().ok()?, txt_value(&r.9, "id")))) {
                    Some((addr, id)) => on_found(Found::Added { name, addr, id }),
                    None => true,
                }
            }
            "ItemRemove" => match msg.body().deserialize::<ItemArgs>() {
                Ok((_, _, name, ..)) => on_found(Found::Removed { name }),
                Err(_) => true,
            },
            _ => true,
        };
        if !keep {
            break;
        }
    }
    Ok(())
}

/// Команда `window-share discover`: печатает найденные телефоны.
pub fn print_for(seconds: f64) -> Result<()> {
    println!("Ищу телефоны ({SERVICE}) {seconds:.0} с");
    std::thread::spawn(|| {
        let _ = watch(|f| {
            match f {
                Found::Added { name, addr, id } => {
                    let paired = id.as_deref().and_then(crate::crypto::find_peer).is_some();
                    println!("Найден: {name} ({addr}), {}", if paired { "привязан" } else { "не привязан" })
                }
                Found::Removed { name } => println!("Пропал: {name}"),
            }
            true
        });
    });
    std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    Ok(())
}
