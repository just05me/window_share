//! П2б: свой протокол поверх UDP (прототип), см. `proto.rs` и docs/TRANSPORT.md.
//!
//! Сеанс начинает ноутбук: шлёт HELLO на адрес телефона. На ноутбуке включён ufw,
//! входящие подключения закрыты, а ответы на исходящие пакеты он пропускает.
//! Видео: Mutter → PipeWire (DMA-BUF) → vapostproc → vah264enc или vah265enc →
//! appsink → пакеты до 1200 байт с чётностью → UDP. Без буферов и без ожидания:
//! кадр уходит в сеть сразу, как сжат. Ввод с телефона идёт в Mutter RemoteDesktop.

use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use zbus::blocking::Connection;

use crate::capture::mark_upstream_live;
use crate::mutter::{self, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, CursorMode, RemoteDesktop};
use crate::proto::{self, Input};

fn random_u32() -> Result<u32> {
    let mut b = [0u8; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn env_f32(name: &str, default: f32) -> f32 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[derive(Default)]
struct Counters {
    frames: AtomicU64,
    bytes: AtomicU64,
    packets: AtomicU64,
}

/// Показывает экран телефону по адресу `phone`, пока тот на связи.
pub fn serve(phone: SocketAddr, bitrate_kbps: u32) -> Result<()> {
    gst::init()?;
    let token = match std::env::var("WS_TOKEN") {
        Ok(t) if t.len() == 6 => t,
        _ => format!("{:06}", random_u32()? % 1_000_000),
    };
    let h265 = std::env::var("WS_CODEC").as_deref() == Ok("h265");
    let fec = env_f32("WS_FEC", 0.15);
    let session = random_u32()?;
    let socket = Arc::new(UdpSocket::bind("0.0.0.0:0")?);
    socket.connect(phone)?;

    let conn = Connection::session().context("нет соединения с D-Bus")?;
    let (connector, width, height) = mutter::primary_monitor(&conn)?;
    println!(
        "П2б: зову телефон {phone}, ключ {token}, кодек {}, {width}x{height}, битрейт {bitrate_kbps} кбит/с, чётность {:.0} %",
        if h265 { "H.265" } else { "H.264" },
        fec * 100.0
    );

    // Начало сеанса: HELLO, пока телефон не ответит (до минуты).
    let mut hello = proto::header(proto::T_HELLO, 0, session);
    hello.extend_from_slice(token.as_bytes());
    hello.extend_from_slice(&(width as u16).to_le_bytes());
    hello.extend_from_slice(&(height as u16).to_le_bytes());
    hello.push(if h265 { proto::CODEC_H265 } else { proto::CODEC_H264 });
    socket.set_read_timeout(Some(Duration::from_millis(300)))?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut buf = [0u8; 2048];
    loop {
        if Instant::now() > deadline {
            bail!("телефон не ответил за минуту");
        }
        let _ = socket.send(&hello);
        if let Ok(n) = socket.recv(&mut buf)
            && let Some((proto::T_HELLO_ACK, _, s, body)) = proto::parse(&buf[..n])
            && s == session
            && body.starts_with(token.as_bytes())
        {
            break;
        }
    }
    println!("Телефон ответил, начинаю показ");

    // Окно замера отклика: меняет цвет середины экрана по команде с телефона.
    let mut window = Command::new("python3")
        .arg(crate::p2::PROBE_WINDOW)
        .stdin(Stdio::piped())
        .spawn()
        .context("не запустилось окно замера")?;
    let mut window_in = window.stdin.take().context("нет stdin у окна замера")?;
    std::thread::sleep(Duration::from_millis(1500));

    let result = stream(&conn, &connector, width, height, &socket, session, h265, fec, bitrate_kbps, &mut window_in);
    let _ = socket.send(&proto::header(proto::T_BYE, 0, session));
    let _ = window.kill();
    let _ = window.wait();
    result
}

#[allow(clippy::too_many_arguments)]
fn stream(
    conn: &Connection,
    connector: &str,
    width: i32,
    height: i32,
    socket: &Arc<UdpSocket>,
    session: u32,
    h265: bool,
    fec: f32,
    bitrate_kbps: u32,
    window_in: &mut std::process::ChildStdin,
) -> Result<()> {
    let rd = RemoteDesktop::record_monitor(conn, connector, CursorMode::Embedded)?;
    let node = rd.start()?;
    let (encoder, parse, caps) = if h265 {
        ("vah265enc", "h265parse", "video/x-h265,stream-format=byte-stream,alignment=au")
    } else {
        ("vah264enc", "h264parse", "video/x-h264,stream-format=byte-stream,alignment=au")
    };
    let cpb = bitrate_kbps / 10;
    let desc = format!(
        "pipewiresrc path={node} do-timestamp=true ! video/x-raw(memory:DMABuf) ! vapostproc ! \
         video/x-raw(memory:VAMemory),format=NV12 ! \
         {encoder} name=enc rate-control=vbr bitrate={bitrate_kbps} cpb-size={cpb} key-int-max=600 \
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
    let frame_id = Arc::new(AtomicU32::new(0));
    let flip_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let flip_ms: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    let started = Instant::now();
    {
        let socket = socket.clone();
        let counters = counters.clone();
        let flip_at = flip_at.clone();
        let flip_ms = flip_ms.clone();
        let sizes = Mutex::new(VecDeque::<usize>::new());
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
                    if std::env::var_os("WS_DEBUG_FLIP").is_some() && let Some(t) = *flip {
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

    // Приём от телефона: замеры, запросы ключевого кадра, статистика, ввод.
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let mut buf = [0u8; 2048];
    let mut last_seen = Instant::now();
    let mut last_report = Instant::now();
    let mut feedback: Option<[u32; 7]> = None;
    let mut seen_input: VecDeque<u32> = VecDeque::new();
    let mut seen_set: HashSet<u32> = HashSet::new();
    let (mut moves, mut presses) = (0u64, 0u64);
    loop {
        if last_seen.elapsed() > Duration::from_secs(5) {
            println!("Телефон пропал больше чем на 5 с, заканчиваю");
            break;
        }
        if last_report.elapsed() > Duration::from_secs(5) {
            let secs = last_report.elapsed().as_secs_f64();
            let frames = counters.frames.swap(0, Ordering::Relaxed);
            let bytes = counters.bytes.swap(0, Ordering::Relaxed);
            let packets = counters.packets.swap(0, Ordering::Relaxed);
            let mut flips = std::mem::take(&mut *flip_ms.lock().unwrap());
            flips.sort_by(f64::total_cmp);
            let flip = flips.get(flips.len() / 2).map(|v| format!("{v:.0} мс")).unwrap_or("-".into());
            println!(
                "Ноутбук за 5 с: {:.1} кадр/с, {:.2} Мбит/с, {:.0} пакетов/с; смена цвета сжата и отправлена через {flip} (медиана); \
                 ввод: движений {moves}, нажатий {presses}",
                frames as f64 / secs,
                bytes as f64 * 8.0 / secs / 1e6,
                packets as f64 / secs
            );
            if let Some([frames_rx, packets_rx, lost, recovered, dropped, decode_x10, fps_x10]) = feedback {
                println!(
                    "Телефон: кадров {frames_rx}, пакетов {packets_rx}, потеряно {lost}, восстановлено {recovered}, \
                     выброшено кадров {dropped}, декодирование {:.1} мс, показ {:.1} кадр/с",
                    decode_x10 as f64 / 10.0,
                    fps_x10 as f64 / 10.0
                );
            }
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
                *flip_at.lock().unwrap() = Some(Instant::now());
                let _ = writeln!(window_in, "flip");
                let _ = window_in.flush();
            }
            proto::T_KEYFRAME => {
                let event = gstreamer_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build();
                sink.send_event(event);
            }
            proto::T_FEEDBACK if body.len() >= 28 => {
                let v = |i: usize| u32::from_le_bytes(body[i * 4..i * 4 + 4].try_into().unwrap());
                feedback = Some([v(0), v(1), v(2), v(3), v(4), v(5), v(6)]);
            }
            proto::T_INPUT => {
                let Some(input) = Input::parse(body) else { continue };
                if input.kind == proto::IN_MOVE {
                    moves += 1;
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
                presses += 1;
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
            proto::T_BYE => {
                println!("Телефон закончил сеанс");
                break;
            }
            _ => {}
        }
    }
    pipeline.set_state(gst::State::Null)?;
    rd.stop()?;
    Ok(())
}
