//! Движок показа экрана по своему протоколу поверх UDP (П2б), см. `proto.rs`
//! и docs/TRANSPORT.md. Им пользуются и приложение с окном, и команда
//! `window-share p2b-serve` для замеров.
//!
//! Сеанс начинает ноутбук: шлёт HELLO на адрес телефона. На ноутбуке включён ufw,
//! входящие подключения закрыты, а ответы на исходящие пакеты он пропускает.
//! Видео: Mutter → PipeWire (DMA-BUF) → vapostproc → vah264enc или vah265enc →
//! appsink → пакеты до 1200 байт с чётностью → UDP. Без буферов и без ожидания:
//! кадр уходит в сеть сразу, как сжат. Ввод с телефона идёт в Mutter RemoteDesktop
//! (текст и клавиши - через `keyboard.rs`).

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use zbus::blocking::Connection;

use crate::capture::mark_upstream_live;
use crate::crypto::{Identity, Initiator, Link};
use crate::keyboard::Keyboard;
use crate::mutter::{self, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, CursorMode, RemoteDesktop};
use crate::proto::{self, Input};

pub fn random_u32() -> Result<u32> {
    let mut b = [0u8; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}


#[derive(Clone, Debug)]
pub struct Options {
    pub phone: SocketAddr,
    /// Открытый ключ привязанного телефона. Без ключа - открытый протокол версии 1,
    /// только для проверок на этом же ноутбуке (адрес 127.0.0.1).
    pub phone_key: Option<[u8; 32]>,
    pub bitrate_kbps: u32,
    pub h265: bool,
    /// Доля пакетов чётности.
    pub fec: f32,
    /// Режим замера: окно на весь экран меняет цвет по сигналу с телефона.
    pub measure: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub fps: f64,
    pub mbps: f64,
    pub packets_per_s: f64,
    /// Замер: от сигнала с телефона до отправки кадра со сменой цвета, медиана.
    pub flip_ms: Option<f64>,
    pub phone_frames: u32,
    pub phone_recovered: u32,
    pub phone_dropped: u32,
    pub phone_decode_ms: f64,
    pub moves: u64,
    pub presses: u64,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// Зовём телефон, он пока не ответил.
    Calling,
    Connected,
    Stats(Stats),
    Log(String),
    /// Сеанс закончен, с причиной.
    Stopped(String),
}

#[derive(Default)]
struct Counters {
    frames: AtomicU64,
    bytes: AtomicU64,
    packets: AtomicU64,
    /// Номер последнего отправленного кадра и когда он ушёл (мс от начала сеанса).
    last_frame: AtomicU32,
    last_frame_ms: AtomicU64,
}

/// Окно замера отклика: меняет цвет середины экрана по команде с телефона.
struct ProbeWindow {
    child: Child,
    stdin: ChildStdin,
}

impl ProbeWindow {
    fn open() -> Result<Self> {
        let mut child = Command::new("python3")
            .arg(crate::p2::PROBE_WINDOW)
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("не запустилось окно замера")?;
        let stdin = child.stdin.take().context("нет stdin у окна замера")?;
        std::thread::sleep(Duration::from_millis(1500));
        Ok(Self { child, stdin })
    }

    fn flip(&mut self) {
        let _ = writeln!(self.stdin, "flip");
        let _ = self.stdin.flush();
    }
}

impl Drop for ProbeWindow {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Показывает экран телефону, пока тот на связи и `stop` не выставлен.
pub fn run(opts: &Options, stop: &AtomicBool, on_event: &(dyn Fn(Event) + Send + Sync)) -> Result<()> {
    gst::init()?;
    let session = random_u32()?;
    let socket = Arc::new(UdpSocket::bind("0.0.0.0:0")?);
    socket.connect(opts.phone)?;
    let conn = Connection::session().context("нет соединения с D-Bus")?;
    let (connector, width, height) = mutter::primary_monitor(&conn)?;
    on_event(Event::Log(format!(
        "Зову телефон {}: кодек {}, {width}x{height}, до {} кбит/с, чётность {:.0} %",
        opts.phone,
        if opts.h265 { "H.265" } else { "H.264" },
        opts.bitrate_kbps,
        opts.fec * 100.0
    )));
    on_event(Event::Calling);

    // Начало сеанса: HELLO, пока телефон не ответит. С ключом - рукопожатие Noise KK.
    let mut payload = Vec::new();
    payload.extend_from_slice(&(width as u16).to_le_bytes());
    payload.extend_from_slice(&(height as u16).to_le_bytes());
    payload.push(if opts.h265 { proto::CODEC_H265 } else { proto::CODEC_H264 });
    let mut initiator = None;
    let hello = match &opts.phone_key {
        Some(key) => {
            let me = Identity::load_or_create()?;
            let mut hs = Initiator::new(&me, key)?;
            let mut hello = proto::header(proto::T_HELLO, 0, session);
            hello.extend_from_slice(&me.id());
            hello.extend_from_slice(&hs.first(&payload)?);
            initiator = Some(hs);
            hello
        }
        None => {
            if !opts.phone.ip().is_loopback() {
                anyhow::bail!("без ключа телефона можно показывать только на 127.0.0.1 (проверки)");
            }
            let mut hello = proto::header_v(proto::VERSION_PLAIN, proto::T_HELLO, 0, session);
            hello.extend_from_slice(b"000000");
            hello.extend_from_slice(&payload);
            hello
        }
    };
    socket.set_read_timeout(Some(Duration::from_millis(300)))?;
    let mut buf = [0u8; 2048];
    let calling_since = Instant::now();
    let version = if initiator.is_some() { proto::VERSION } else { proto::VERSION_PLAIN };
    let reply = loop {
        if stop.load(Ordering::Relaxed) {
            on_event(Event::Stopped("отменено".into()));
            return Ok(());
        }
        // Телефон в списке, но не отвечает: например, экран показа на нём уже закрыт.
        if calling_since.elapsed() > Duration::from_secs(15) {
            on_event(Event::Stopped("телефон не ответил за 15 с, откройте на нём экран показа".into()));
            return Ok(());
        }
        let _ = socket.send(&hello);
        if let Ok(n) = socket.recv(&mut buf)
            && let Some((proto::T_HELLO_ACK, _, s, body)) = proto::parse(&buf[..n], version)
            && s == session
        {
            break body.to_vec();
        }
    };
    let wire = Arc::new(match initiator {
        Some(hs) => match hs.finish(&reply) {
            Ok(link) => Wire::Sealed(link),
            Err(_) => {
                on_event(Event::Stopped("телефон не подтвердил ключ: привяжите его заново".into()));
                return Ok(());
            }
        },
        None => Wire::Plain,
    });
    // Первый зашифрованный пакет: по нему телефон принимает новый сеанс.
    let _ = socket.send(&wire.seal(proto::T_ALIVE, 0, session, &u32::MAX.to_le_bytes()));
    on_event(Event::Connected);
    on_event(Event::Log("Телефон ответил, показываю экран".into()));
    let mut window = if opts.measure { Some(ProbeWindow::open()?) } else { None };
    let result = stream(opts, &conn, &connector, width, height, &socket, &wire, session, stop, &mut window, on_event);
    let _ = socket.send(&wire.seal(proto::T_BYE, 0, session, &[]));
    result
}

/// Как пакеты уходят в сеть и приходят из неё: зашифрованно (телефон) или открыто
/// (только проверки на этом же ноутбуке).
pub enum Wire {
    Sealed(Link),
    Plain,
}

impl Wire {
    pub fn seal(&self, kind: u8, flags: u8, session: u32, body: &[u8]) -> Vec<u8> {
        match self {
            Wire::Sealed(link) => link.seal(kind, flags, session, body),
            Wire::Plain => {
                let mut p = proto::header_v(proto::VERSION_PLAIN, kind, flags, session);
                p.extend_from_slice(body);
                p
            }
        }
    }

    pub fn open(&self, packet: &[u8]) -> Option<(u8, u8, u32, Vec<u8>)> {
        match self {
            Wire::Sealed(link) => link.open(packet),
            Wire::Plain => proto::parse(packet, proto::VERSION_PLAIN).map(|(k, f, s, b)| (k, f, s, b.to_vec())),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stream(
    opts: &Options,
    conn: &Connection,
    connector: &str,
    width: i32,
    height: i32,
    socket: &Arc<UdpSocket>,
    wire: &Arc<Wire>,
    session: u32,
    stop: &AtomicBool,
    window: &mut Option<ProbeWindow>,
    on_event: &(dyn Fn(Event) + Send + Sync),
) -> Result<()> {
    let rd = RemoteDesktop::record_monitor(conn, connector, CursorMode::Embedded)?;
    let node = rd.start()?;
    let (encoder, parse, caps) = if opts.h265 {
        ("vah265enc", "h265parse", "video/x-h265,stream-format=byte-stream,alignment=au")
    } else {
        ("vah264enc", "h264parse", "video/x-h264,stream-format=byte-stream,alignment=au")
    };
    let bitrate = opts.bitrate_kbps;
    let cpb = bitrate / 10;
    let desc = format!(
        "pipewiresrc path={node} do-timestamp=true ! video/x-raw(memory:DMABuf) ! vapostproc ! \
         video/x-raw(memory:VAMemory),format=NV12 ! \
         {encoder} name=enc rate-control=vbr bitrate={bitrate} cpb-size={cpb} key-int-max=600 \
         b-frames=0 ref-frames=1 target-usage=7 ! {parse} config-interval=-1 ! {caps} ! \
         appsink name=sink sync=false max-buffers=2"
    );
    let pipeline = gst::parse::launch(&desc)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow::anyhow!("не конвейер"))?;
    let enc = pipeline.by_name("enc").context("нет кодировщика")?;
    mark_upstream_live(&enc.static_pad("sink").context("нет входа кодировщика")?);
    let sink = pipeline
        .by_name("sink")
        .context("нет appsink")?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| anyhow::anyhow!("не appsink"))?;

    let counters = Arc::new(Counters::default());
    // Одни часы для потока кадров и для приёма: по ним считается тишина без кадров.
    let started = Instant::now();
    let flip_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let flip_ms: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let socket = socket.clone();
        let wire = wire.clone();
        let counters = counters.clone();
        let flip_at = flip_at.clone();
        let flip_ms = flip_ms.clone();
        let frame_id = AtomicU32::new(0);
        let fec = opts.fec;
        let sizes = Mutex::new(VecDeque::<usize>::new());
        let debug_flip = std::env::var_os("WS_DEBUG_FLIP").is_some();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    let keyframe = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
                    let id = frame_id.fetch_add(1, Ordering::Relaxed);
                    let ts = started.elapsed().as_micros() as u32;
                    let flags = if keyframe { proto::F_KEYFRAME } else { 0 };
                    for (kind, body) in proto::packetize(id, map.as_slice(), ts, fec) {
                        if socket.send(&wire.seal(kind, flags, session, &body)).is_ok() {
                            counters.packets.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    counters.frames.fetch_add(1, Ordering::Relaxed);
                    counters.last_frame.store(id, Ordering::Relaxed);
                    counters.last_frame_ms.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                    counters.bytes.fetch_add(map.size() as u64, Ordering::Relaxed);
                    // Замер: кадр со сменой цвета середины экрана заметно больше обычных.
                    let size = map.size();
                    let mut recent = sizes.lock().unwrap();
                    let mut sorted: Vec<usize> = recent.iter().copied().collect();
                    sorted.sort_unstable();
                    let median = sorted.get(sorted.len() / 2).copied().unwrap_or(size);
                    let mut flip = flip_at.lock().unwrap();
                    if debug_flip && let Some(t) = *flip {
                        eprintln!("после замера {:.0} мс: кадр {size} байт (медиана {median})", t.elapsed().as_secs_f64() * 1000.0);
                    }
                    if let Some(t) = *flip
                        && recent.len() >= 10
                        && size > median * 3 + 300
                    {
                        flip_ms.lock().unwrap().push(t.elapsed().as_secs_f64() * 1000.0);
                        *flip = None;
                    }
                    recent.push_back(size);
                    if recent.len() > 30 {
                        recent.pop_front();
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
    }
    pipeline.set_state(gst::State::Playing)?;
    // Первый кадр: на неподвижном экране Mutter ничего не присылает, пока что-то не изменится.
    std::thread::sleep(Duration::from_millis(300));
    let _ = rd.nudge();

    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    let mut buf = [0u8; 2048];
    let mut last_seen = Instant::now();
    let mut last_report = Instant::now();
    let mut last_alive = Instant::now();
    let mut stats = Stats::default();
    let mut ordered = Ordered::default();
    // Ввод выполняет отдельный поток: смена раскладки ждёт GNOME до полсекунды,
    // а приём пакетов и запросы ключевых кадров ждать не должны.
    let (input_tx, input_rx) = std::sync::mpsc::channel::<Input>();
    let rd_ref = &rd;
    let reason = std::thread::scope(|scope| {
        scope.spawn(move || run_input(rd_ref, width, height, input_rx));
        let reason = loop {
            if stop.load(Ordering::Relaxed) {
                break "отключено на ноутбуке".to_string();
            }
            if last_seen.elapsed() > Duration::from_secs(5) {
                break "телефон пропал больше чем на 5 с".to_string();
            }
            // Экран неподвижен, кадров нет: даём телефону знать, что ноутбук на связи.
            let since_frame = (started.elapsed().as_millis() as u64).saturating_sub(counters.last_frame_ms.load(Ordering::Relaxed));
            if since_frame >= 300 && last_alive.elapsed() >= Duration::from_millis(300) {
                let last = counters.last_frame.load(Ordering::Relaxed).to_le_bytes();
                let _ = socket.send(&wire.seal(proto::T_ALIVE, 0, session, &last));
                last_alive = Instant::now();
            }
            if last_report.elapsed() >= Duration::from_secs(1) {
                let secs = last_report.elapsed().as_secs_f64();
                stats.fps = counters.frames.swap(0, Ordering::Relaxed) as f64 / secs;
                stats.mbps = counters.bytes.swap(0, Ordering::Relaxed) as f64 * 8.0 / secs / 1e6;
                stats.packets_per_s = counters.packets.swap(0, Ordering::Relaxed) as f64 / secs;
                let mut flips = flip_ms.lock().unwrap().clone();
                flips.sort_by(f64::total_cmp);
                stats.flip_ms = flips.get(flips.len() / 2).copied();
                on_event(Event::Stats(stats.clone()));
                last_report = Instant::now();
            }
            let Ok(n) = socket.recv(&mut buf) else { continue };
            let Some((kind, _, s, body)) = wire.open(&buf[..n]) else { continue };
            let body = body.as_slice();
            if s != session {
                continue;
            }
            last_seen = Instant::now();
            match kind {
                proto::T_PROBE if body.len() >= 4 => {
                    let _ = socket.send(&wire.seal(proto::T_PONG, 0, session, &body[..4]));
                    if let Some(w) = window.as_mut() {
                        *flip_at.lock().unwrap() = Some(Instant::now());
                        w.flip();
                    }
                }
                proto::T_KEYFRAME => {
                    let event = gstreamer_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build();
                    sink.send_event(event);
                    // Ключевой кадр родится только с новым кадром экрана.
                    let _ = rd.nudge();
                }
                proto::T_FEEDBACK if body.len() >= 28 => {
                    let v = |i: usize| u32::from_le_bytes(body[i * 4..i * 4 + 4].try_into().unwrap());
                    stats.phone_frames = v(0);
                    stats.phone_recovered = v(3);
                    stats.phone_dropped = v(4);
                    stats.phone_decode_ms = v(5) as f64 / 10.0;
                }
                proto::T_INPUT => {
                    let Some(input) = Input::parse(body) else { continue };
                    if input.kind == proto::IN_MOVE {
                        stats.moves += 1;
                        let _ = input_tx.send(input);
                        continue;
                    }
                    // Надёжный ввод: подтверждаем всегда, выполняем один раз и по порядку.
                    let _ = socket.send(&wire.seal(proto::T_INPUT_ACK, 0, session, &input.seq.to_le_bytes()));
                    for ready in ordered.push(input) {
                        stats.presses += 1;
                        let _ = input_tx.send(ready);
                    }
                }
                proto::T_BYE => break "телефон закончил сеанс".to_string(),
                _ => {}
            }
        };
        // Поток ввода доделывает очередь, отпускает зажатые клавиши и заканчивается.
        drop(input_tx);
        reason
    });
    pipeline.set_state(gst::State::Null)?;
    let _ = rd.stop();
    on_event(Event::Stopped(reason));
    Ok(())
}

/// Надёжный ввод выполняется строго по порядку номеров, как в TCP: телефон повторяет
/// неподтверждённое, а пакеты UDP приходят и не по порядку (Alt отпущен раньше, чем нажат Tab).
#[derive(Default)]
struct Ordered {
    next: u32,
    waiting: BTreeMap<u32, Input>,
}

impl Ordered {
    fn push(&mut self, input: Input) -> Vec<Input> {
        if self.next == 0 {
            self.next = 1;
        }
        if input.seq < self.next {
            return Vec::new(); // повтор уже выполненного
        }
        self.waiting.entry(input.seq).or_insert(input);
        // Пропуск так и не заполнился (например, телефон начал счёт заново): не ждём вечно.
        if self.waiting.len() > 64
            && let Some(&first) = self.waiting.keys().next()
        {
            self.next = first;
        }
        let mut ready = Vec::new();
        while let Some(i) = self.waiting.remove(&self.next) {
            ready.push(i);
            self.next += 1;
        }
        ready
    }
}

/// Поток ввода: движения, кнопки, прокрутка, клавиши и текст по очереди.
fn run_input(rd: &RemoteDesktop, width: i32, height: i32, rx: std::sync::mpsc::Receiver<Input>) {
    let mut keyboard = Keyboard::new();
    let (w, h) = (width as f64, height as f64);
    while let Ok(first) = rx.recv() {
        let mut batch = vec![first];
        batch.extend(rx.try_iter());
        for (i, input) in batch.iter().enumerate() {
            // Из подряд идущих движений важно только последнее.
            if input.kind == proto::IN_MOVE && batch.get(i + 1).is_some_and(|n| n.kind == proto::IN_MOVE) {
                continue;
            }
            if let Err(e) = execute(rd, &mut keyboard, w, h, input) {
                eprintln!("ввод не выполнен: {e:#}");
            }
        }
    }
    keyboard.release_all(rd);
}

/// Место указателя в кнопке (0..1), если телефон его передал.
fn position(input: &Input) -> Option<(f64, f64)> {
    let (x, y) = (input.x, input.y);
    let inside = (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y);
    (inside && !(x == 0.0 && y == 0.0)).then_some((x as f64, y as f64))
}

fn execute(rd: &RemoteDesktop, keyboard: &mut Keyboard, w: f64, h: f64, input: &Input) -> Result<()> {
    match input.kind {
        proto::IN_MOVE => rd.pointer_to(input.x as f64 * w, input.y as f64 * h),
        proto::IN_BUTTON_DOWN | proto::IN_BUTTON_UP => {
            if let Some((x, y)) = position(input) {
                rd.pointer_to(x * w, y * h)?;
            }
            let button = match input.code {
                2 => BTN_RIGHT,
                3 => BTN_MIDDLE,
                _ => BTN_LEFT,
            };
            rd.button(button, input.kind == proto::IN_BUTTON_DOWN)
        }
        proto::IN_SCROLL => {
            if input.y as i32 != 0 {
                rd.scroll(0, input.y as i32)?;
            }
            if input.x as i32 != 0 {
                rd.scroll(1, input.x as i32)?;
            }
            Ok(())
        }
        proto::IN_KEY_DOWN => keyboard.key(rd, input.code, true),
        proto::IN_KEY_UP => keyboard.key(rd, input.code, false),
        proto::IN_TEXT => match char::from_u32(input.code) {
            Some(ch) => keyboard.type_char(rd, ch),
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

/// Команда `window-share p2b-serve`: один сеанс с печатью в терминал (для замеров).
pub fn serve(phone: SocketAddr, bitrate_kbps: u32) -> Result<()> {
    // Без ключа можно только на этом же ноутбуке (поддельный телефон для проверок);
    // с WS_PHONE_ID и там шифруется (поддельный телефон v2: window-share fake-phone).
    let phone_key = if phone.ip().is_loopback() && std::env::var_os("WS_PHONE_ID").is_none() {
        None
    } else {
        let peers = crate::crypto::load_peers();
        let peer = match std::env::var("WS_PHONE_ID") {
            Ok(id) => peers.into_iter().find(|p| p.id_hex() == id),
            Err(_) => peers.into_iter().next(),
        }
        .context("телефон не привязан: сначала window-share pair АДРЕС_ТЕЛЕФОНА")?;
        println!("Телефон {} ({})", peer.name, peer.id_hex());
        Some(peer.public)
    };
    let opts = Options {
        phone,
        phone_key,
        bitrate_kbps,
        h265: std::env::var("WS_CODEC").as_deref() == Ok("h265"),
        fec: std::env::var("WS_FEC").ok().and_then(|v| v.parse().ok()).unwrap_or(0.15),
        measure: std::env::var_os("WS_NO_MEASURE").is_none(),
    };
    let stop = AtomicBool::new(false);
    let tick = AtomicU32::new(0);
    let printer = move |event: Event| match event {
        Event::Calling => println!("Жду ответ телефона"),
        Event::Connected => println!("Телефон на связи"),
        Event::Log(text) => println!("{text}"),
        Event::Stopped(reason) => println!("Сеанс закончен: {reason}"),
        Event::Stats(s) => {
            if tick.fetch_add(1, Ordering::Relaxed) % 5 == 4 {
                println!(
                    "Ноутбук: {:.1} кадр/с, {:.2} Мбит/с, {:.0} пакетов/с, смена цвета отправлена через {}; \
                     телефон: кадров {}, восстановлено {}, выброшено {}, декодирование {:.1} мс; ввод: движений {}, нажатий {}",
                    s.fps,
                    s.mbps,
                    s.packets_per_s,
                    s.flip_ms.map(|v| format!("{v:.0} мс")).unwrap_or("-".into()),
                    s.phone_frames,
                    s.phone_recovered,
                    s.phone_dropped,
                    s.phone_decode_ms,
                    s.moves,
                    s.presses
                );
            }
        }
    };
    run(&opts, &stop, &printer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seq: u32) -> Input {
        Input { kind: proto::IN_KEY_DOWN, seq, x: f32::NAN, y: f32::NAN, code: seq }
    }

    #[test]
    fn ordered_runs_in_sequence() {
        let mut o = Ordered::default();
        // Пришли не по порядку и с повтором: выполняется 1, 2, 3, 4 ровно по разу.
        let mut done = Vec::new();
        for seq in [2, 1, 1, 4, 3, 2] {
            done.extend(o.push(key(seq)).into_iter().map(|i| i.seq));
        }
        assert_eq!(done, vec![1, 2, 3, 4]);
    }

    #[test]
    fn ordered_skips_a_gap_that_never_fills() {
        let mut o = Ordered::default();
        let mut done = Vec::new();
        for seq in 2..=70 {
            done.extend(o.push(key(seq)).into_iter().map(|i| i.seq));
        }
        assert_eq!(done.first(), Some(&2));
        assert_eq!(done.len(), 69);
    }
}
