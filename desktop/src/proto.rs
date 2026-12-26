//! Протокол window_share поверх UDP, версия 2.
//!
//! Все числа в порядке little-endian. Каждый пакет начинается с общего
//! заголовка (8 байт): магия 0x57, версия, тип, флаги, номер сеанса (u32).
//! Пакет целиком не больше 1200 байт: проходит через любую мобильную сеть.
//!
//! Видео: кадр (единица доступа H.264/H.265) режется на пакеты данных
//! одинаковой длины (последний короче). К ним добавляются пакеты чётности:
//! пакет чётности j = XOR пакетов данных i, у которых i % P == j (P - число
//! пакетов чётности). Так восстанавливается по одной потере в каждом столбце,
//! в том числе подряд идущие потери длиной до P. Код Рида-Соломона - следующий шаг.
//!
//! Версия 2 зашифрована (`crypto.rs`): после рукопожатия Noise KK каждый пакет -
//! заголовок, номер пакета u64 и тело, зашифрованное ChaCha20-Poly1305. Открыто
//! идут только рукопожатие (HELLO, HELLO_ACK) и привязка (PAIR_*).
//! Версия 1 - без шифрования, только для проверок на этом же ноутбуке (адрес 127.0.0.1).

pub const MAGIC: u8 = 0x57;
pub const VERSION: u8 = 2;
pub const VERSION_PLAIN: u8 = 1;
pub const MAX_PACKET: usize = 1200;
pub const HEADER: usize = 8;

/// Ноутбук → телефон: начало сеанса. Тело: отпечаток ключа ноутбука (8 байт) и первое
/// сообщение Noise KK; в нём зашифровано: ширина u16, высота u16, кодек u8.
/// В версии 1: ключ (6 байт ASCII), ширина, высота, кодек.
pub const T_HELLO: u8 = 0x01;
/// Телефон → ноутбук: сеанс принят. Тело: второе сообщение Noise KK.
pub const T_HELLO_ACK: u8 = 0x02;
/// Ноутбук → телефон: пакет данных кадра.
pub const T_VIDEO: u8 = 0x10;
/// Ноутбук → телефон: пакет чётности кадра.
pub const T_PARITY: u8 = 0x11;
/// Телефон → ноутбук: статистика приёма (раз в 100 мс), заодно знак, что телефон на связи.
pub const T_FEEDBACK: u8 = 0x20;
/// Телефон → ноутбук: кадр не восстановился, нужен ключевой кадр.
pub const T_KEYFRAME: u8 = 0x21;
/// Ноутбук → телефон: «на связи». На неподвижном экране кадров нет, поэтому раз в 300 мс
/// без кадров. Тело: номер последнего отправленного кадра u32 - по нему телефон замечает,
/// что потерял последний кадр, и просит ключевой.
pub const T_ALIVE: u8 = 0x22;
/// Телефон → ноутбук: замер отклика. Тело: номер u32.
pub const T_PROBE: u8 = 0x30;
/// Ноутбук → телефон: ответ на замер. Тело: номер u32.
pub const T_PONG: u8 = 0x31;
/// Телефон → ноутбук: ввод. Тело: см. `Input`.
pub const T_INPUT: u8 = 0x40;
/// Ноутбук → телефон: подтверждение надёжного ввода. Тело: номер u32.
pub const T_INPUT_ACK: u8 = 0x41;
/// Любая сторона: конец сеанса.
pub const T_BYE: u8 = 0x50;

/// Привязка (`pairing.rs`), в поле сеанса - номер попытки.
/// Ноутбук → телефон: открытый ключ ноутбука (32 байта) и имя.
pub const T_PAIR_HELLO: u8 = 0x60;
/// Телефон → ноутбук: открытый ключ телефона (32), обязательство на его случайное число (32), имя.
pub const T_PAIR_COMMIT: u8 = 0x61;
/// Ноутбук → телефон: случайное число ноутбука (16 байт).
pub const T_PAIR_NONCE: u8 = 0x62;
/// Телефон → ноутбук: случайное число телефона (16 байт). Теперь обе стороны знают код.
pub const T_PAIR_REVEAL: u8 = 0x63;
/// Обе стороны: решение человека (0 - ждём, 1 - код совпал, 2 - отмена).
pub const T_PAIR_CONFIRM: u8 = 0x64;

/// Флаг кадра: ключевой (с ним можно начать декодирование).
pub const F_KEYFRAME: u8 = 0x01;

pub const CODEC_H264: u8 = 1;
pub const CODEC_H265: u8 = 2;

/// Заголовок видео после общего: кадр u32, номер пакета u16, пакетов данных u16,
/// пакетов чётности u16, длина кадра u32, время отправки u32 (мкс, по часам ноутбука).
pub const VIDEO_HEADER: usize = HEADER + 18;
/// Полезная нагрузка видеопакета: место под шифрование оставлено всегда.
pub const PAYLOAD: usize = MAX_PACKET - VIDEO_HEADER - crate::crypto::OVERHEAD;

pub fn header(kind: u8, flags: u8, session: u32) -> Vec<u8> {
    header_v(VERSION, kind, flags, session)
}

pub fn header_v(version: u8, kind: u8, flags: u8, session: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(MAX_PACKET);
    p.extend_from_slice(&[MAGIC, version, kind, flags]);
    p.extend_from_slice(&session.to_le_bytes());
    p
}

/// Разбирает общий заголовок: (тип, флаги, сеанс, тело).
pub fn parse(packet: &[u8], version: u8) -> Option<(u8, u8, u32, &[u8])> {
    if packet.len() < HEADER || packet[0] != MAGIC || packet[1] != version {
        return None;
    }
    let session = u32::from_le_bytes(packet[4..8].try_into().ok()?);
    Some((packet[2], packet[3], session, &packet[HEADER..]))
}

/// Режет кадр на тела пакетов данных и пакетов чётности: (тип, тело = заголовок видео и данные).
/// Общий заголовок и шифрование добавляет вызывающий.
/// `parity_ratio`: доля пакетов чётности (0,1 = один на десять пакетов данных, но не меньше одного).
pub fn packetize(frame: u32, au: &[u8], ts_us: u32, parity_ratio: f32) -> Vec<(u8, Vec<u8>)> {
    let data_count = au.len().div_ceil(PAYLOAD).max(1);
    let parity_count = ((data_count as f32 * parity_ratio).ceil() as usize).clamp(1, data_count);
    let mut parity = vec![vec![0u8; PAYLOAD]; parity_count];
    let mut packets = Vec::with_capacity(data_count + parity_count);
    let video_header = |_kind: u8, index: usize| {
        let mut p = Vec::with_capacity(MAX_PACKET);
        p.extend_from_slice(&frame.to_le_bytes());
        p.extend_from_slice(&(index as u16).to_le_bytes());
        p.extend_from_slice(&(data_count as u16).to_le_bytes());
        p.extend_from_slice(&(parity_count as u16).to_le_bytes());
        p.extend_from_slice(&(au.len() as u32).to_le_bytes());
        p.extend_from_slice(&ts_us.to_le_bytes());
        p
    };
    for (i, chunk) in au.chunks(PAYLOAD).enumerate() {
        for (acc, byte) in parity[i % parity_count].iter_mut().zip(chunk) {
            *acc ^= byte;
        }
        let mut p = video_header(T_VIDEO, i);
        p.extend_from_slice(chunk);
        packets.push((T_VIDEO, p));
    }
    for (j, bytes) in parity.iter().enumerate() {
        let mut p = video_header(T_PARITY, data_count + j);
        p.extend_from_slice(bytes);
        packets.push((T_PARITY, p));
    }
    packets
}

/// Ввод с телефона (тело пакета T_INPUT, 17 байт):
/// вид u8, номер u32, x f32, y f32 (0..1 от размера экрана), кнопка или клавиша u32.
/// Вид: 1 - движение указателя, 2 - кнопка нажата, 3 - кнопка отпущена,
/// 4 - прокрутка (x, y - шаги), 5 - клавиша нажата, 6 - клавиша отпущена (код = keysym),
/// 7 - знак текста (код = Unicode; ноутбук сам выбирает раскладку).
/// У кнопок x, y - место указателя (NaN - не двигать): щелчок попадёт куда надо,
/// даже если движение потерялось.
/// Движение не подтверждается (следующее заменит потерянное), номер у него 0.
/// Остальное подтверждается T_INPUT_ACK и выполняется строго по порядку номеров 1, 2, 3...
/// (номера свои в каждом сеансе).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Input {
    pub kind: u8,
    pub seq: u32,
    pub x: f32,
    pub y: f32,
    pub code: u32,
}

pub const IN_MOVE: u8 = 1;
pub const IN_BUTTON_DOWN: u8 = 2;
pub const IN_BUTTON_UP: u8 = 3;
pub const IN_SCROLL: u8 = 4;
pub const IN_KEY_DOWN: u8 = 5;
pub const IN_KEY_UP: u8 = 6;
pub const IN_TEXT: u8 = 7;

impl Input {
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < 17 {
            return None;
        }
        let f = |i: usize| f32::from_le_bytes(body[i..i + 4].try_into().unwrap());
        Some(Self {
            kind: body[0],
            seq: u32::from_le_bytes(body[1..5].try_into().ok()?),
            x: f(5),
            y: f(9),
            code: u32::from_le_bytes(body[13..17].try_into().ok()?),
        })
    }

    #[cfg(test)]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![self.kind];
        b.extend_from_slice(&self.seq.to_le_bytes());
        b.extend_from_slice(&self.x.to_le_bytes());
        b.extend_from_slice(&self.y.to_le_bytes());
        b.extend_from_slice(&self.code.to_le_bytes());
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Сборка кадра так же, как на телефоне: с восстановлением по чётности.
    fn reassemble(packets: &[(u8, Vec<u8>)]) -> Option<Vec<u8>> {
        let first = &packets[0].1;
        let data_count = u16::from_le_bytes([first[6], first[7]]) as usize;
        let parity_count = u16::from_le_bytes([first[8], first[9]]) as usize;
        let len = u32::from_le_bytes(first[10..14].try_into().ok()?) as usize;
        let mut data: Vec<Option<Vec<u8>>> = vec![None; data_count];
        let mut parity: Vec<Option<Vec<u8>>> = vec![None; parity_count];
        for (kind, body) in packets {
            let kind = *kind;
            let index = u16::from_le_bytes([body[4], body[5]]) as usize;
            let payload = body[18..].to_vec();
            if kind == T_VIDEO { data[index] = Some(payload) } else { parity[index - data_count] = Some(payload) }
        }
        let size = |i: usize| if i + 1 == data_count { len - i * PAYLOAD } else { PAYLOAD };
        for j in 0..parity_count {
            let missing: Vec<usize> = (j..data_count).step_by(parity_count).filter(|&i| data[i].is_none()).collect();
            if missing.len() == 1 && let Some(par) = &parity[j] {
                let mut rec = par.clone();
                for i in (j..data_count).step_by(parity_count).filter(|&i| i != missing[0]) {
                    for (a, b) in rec.iter_mut().zip(data[i].as_ref().unwrap()) { *a ^= b; }
                }
                rec.truncate(size(missing[0]));
                data[missing[0]] = Some(rec);
            }
        }
        let mut out = Vec::with_capacity(len);
        for d in data { out.extend(d?); }
        Some(out)
    }

    #[test]
    fn frame_survives_loss_of_one_packet_per_column() {
        let au: Vec<u8> = (0..30_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let packets = packetize(3, &au, 0, 0.2);
        let data_count = au.len().div_ceil(PAYLOAD);
        assert_eq!(packets.len(), data_count + 6);
        // С заголовком и шифрованием пакет не больше 1200 байт.
        assert!(packets.iter().all(|(_, b)| HEADER + b.len() + crate::crypto::OVERHEAD <= MAX_PACKET));
        // Теряем подряд пять пакетов: по одному в пяти столбцах из шести.
        let kept: Vec<(u8, Vec<u8>)> = packets.iter().enumerate().filter(|(i, _)| !(10..15).contains(i)).map(|(_, p)| p.clone()).collect();
        assert_eq!(reassemble(&kept).unwrap(), au);
    }

    #[test]
    fn small_frame_has_one_parity_copy() {
        let au = b"tiny frame".to_vec();
        let packets = packetize(1, &au, 0, 0.1);
        assert_eq!(packets.len(), 2);
        assert_eq!(reassemble(&packets[1..]).unwrap(), au);
    }

    #[test]
    fn input_roundtrip() {
        let input = Input { kind: IN_MOVE, seq: 42, x: 0.25, y: 0.75, code: 0 };
        assert_eq!(Input::parse(&input.encode()).unwrap(), input);
    }
}
