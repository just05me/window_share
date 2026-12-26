//! Движок показа экрана по своему протоколу поверх UDP (П2б), см. `proto.rs`
//! и docs/TRANSPORT.md. Им пользуются и приложение с окном, и команда
//! `window-share p2b-serve` для замеров.
//!
//! Сеанс начинает ноутбук: шлёт HELLO на адрес телефона. На ноутбуке включён ufw,
//! входящие подключения закрыты, а ответы на исходящие пакеты он пропускает.
//! Видео: Mutter → PipeWire (DMA-BUF) → vapostproc → vah264enc или vah265enc →
//! appsink → пакеты до 1200 байт с чётностью → UDP. Без буферов и без ожидания:
//! кадр уходит в сеть сразу, как сжат. Ввод с телефона идёт в Mutter RemoteDesktop.

use std::collections::{HashSet, VecDeque};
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
use crate::mutter::{self, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, CursorMode, RemoteDesktop};
use crate::proto::{self, Input};

pub fn random_u32() -> Result<u32> {
    let mut b = [0u8; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

/// Новый ключ из 6 цифр.
pub fn new_token() -> Result<String> {
    Ok(format!("{:06}", random_u32()? % 1_000_000))
}

#[derive(Clone, Debug)]
pub struct Options {
    pub phone: SocketAddr,
    pub token: String,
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

    // Начало сеанса: HELLO, пока телефон не ответит.
    let mut hello = proto::header(proto::T_HELLO, 0, session);
    hello.extend_from_slice(opts.token.as_bytes());
    hello.extend_from_slice(&(width as u16).to_le_bytes());
    hello.extend_from_slice(&(height as u16).to_le_bytes());
    hello.push(if opts.h265 { proto::CODEC_H265 } else { proto::CODEC_H264 });
    socket.set_read_timeout(Some(Duration::from_millis(300)))?;
    let mut buf = [0u8; 2048];
    let calling_since = Instant::now();
    loop {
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
            && let Some((proto::T_HELLO_ACK, _, s, body)) = proto::parse(&buf[..n])
            && s == session
            && body.starts_with(opts.token.as_bytes())
        {
            break;
        }
    }
    on_event(Event::Connected);
    on_event(Event::Log("Телефон ответил, показываю экран".into()));
    let mut window = if opts.measure { Some(ProbeWindow::open()?) } else { None };
    let result = stream(opts, &conn, &connector, width, height, &socket, session, stop, &mut window, on_event);
    let _ = socket.send(&proto::header(proto::T_BYE, 0, session));
    result
}

#[allow(clippy::too_many_arguments)]
fn stream(
    opts: &Options,
    conn: &Connection,
    connector: &str,
    width: i32,
    height: i32,
    socket: &Arc<UdpSocket>,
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
    let flip_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let flip_ms: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let socket = socket.clone();
        let counters = counters.clone();
        let flip_at = flip_at.clone();
        let flip_ms = flip_ms.clone();
        let frame_id = AtomicU32::new(0);
        let started = Instant::now();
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
                    for packet in proto::packetize(session, id, map.as_slice(), keyframe, ts, fec) {
                        if socket.send(&packet).is_ok() {
                            counters.packets.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    counters.frames.fetch_add(1, Ordering::Relaxed);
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
    let mut stats = Stats::default();
    let mut seen_input: VecDeque<u32> = VecDeque::new();
    let mut seen_set: HashSet<u32> = HashSet::new();
    let reason = loop {
        if stop.load(Ordering::Relaxed) {
            break "отключено на ноутбуке".to_string();
        }
        if last_seen.elapsed() > Duration::from_secs(5) {
            break "телефон пропал больше чем на 5 с".to_string();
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
        let Some((kind, _, s, body)) = proto::parse(&buf[..n]) else { continue };
        if s != session {
            continue;
        }
        last_seen = Instant::now();
        match kind {
            proto::T_PROBE if body.len() >= 4 => {
                let mut pong = proto::header(proto::T_PONG, 0, session);
                pong.extend_from_slice(&body[..4]);
                let _ = socket.send(&pong);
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
                    let _ = rd.pointer_to(input.x as f64 * width as f64, input.y as f64 * height as f64);
                    continue;
                }
                // Надёжный ввод: подтверждаем всегда, выполняем один раз (телефон повторяет без подтверждения).
                let mut ack = proto::header(proto::T_INPUT_ACK, 0, session);
                ack.extend_from_slice(&input.seq.to_le_bytes());
                let _ = socket.send(&ack);
                if !seen_set.insert(input.seq) {
                    continue;
                }
                seen_input.push_back(input.seq);
                if seen_input.len() > 256
                    && let Some(old) = seen_input.pop_front()
                {
                    seen_set.remove(&old);
                }
                stats.presses += 1;
                let button = match input.code {
                    2 => BTN_RIGHT,
                    3 => BTN_MIDDLE,
                    _ => BTN_LEFT,
                };
                let _ = match input.kind {
                    proto::IN_BUTTON_DOWN => rd.button(button, true),
                    proto::IN_BUTTON_UP => rd.button(button, false),
                    proto::IN_SCROLL => rd.scroll(0, input.y as i32).and_then(|_| rd.scroll(1, input.x as i32)),
                    proto::IN_KEY_DOWN => rd.keysym(input.code, true),
                    proto::IN_KEY_UP => rd.keysym(input.code, false),
                    _ => Ok(()),
                };
            }
            proto::T_BYE => break "телефон закончил сеанс".to_string(),
            _ => {}
        }
    };
    pipeline.set_state(gst::State::Null)?;
    let _ = rd.stop();
    on_event(Event::Stopped(reason));
    Ok(())
}

/// Команда `window-share p2b-serve`: один сеанс с печатью в терминал (для замеров).
pub fn serve(phone: SocketAddr, bitrate_kbps: u32) -> Result<()> {
    let opts = Options {
        phone,
        token: match std::env::var("WS_TOKEN") {
            Ok(t) if t.len() == 6 => t,
            _ => new_token()?,
        },
        bitrate_kbps,
        h265: std::env::var("WS_CODEC").as_deref() == Ok("h265"),
        fec: std::env::var("WS_FEC").ok().and_then(|v| v.parse().ok()).unwrap_or(0.15),
        measure: std::env::var_os("WS_NO_MEASURE").is_none(),
    };
    println!("П2б: ключ {}", opts.token);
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
