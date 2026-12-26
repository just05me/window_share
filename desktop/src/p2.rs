//! П2: видео с ноутбука на телефон по WebRTC (прототип).
//!
//! Служебные сообщения (SDP, ICE) идут по TCP, по одной строке JSON. Сервер
//! слушает только 127.0.0.1: телефон подключается через
//! `adb reverse tcp:8790 tcp:8790`, поэтому файрвол ноутбука трогать не нужно.
//! Само видео идёт по Wi-Fi напрямую. Для замера отклика на весь экран
//! открывается окно, которое меняет цвет середины по сообщению «probe» из
//! канала данных.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_sdp as gst_sdp;
use gstreamer_webrtc as gst_webrtc;
use serde_json::{Value, json};
use zbus::blocking::Connection;

use crate::capture::mark_upstream_live;
use crate::mutter::{self, CursorMode, ScreenCast};

pub const PROBE_WINDOW: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../prototypes/p2_webrtc/probe_window.py");

type Out = Arc<Mutex<TcpStream>>;
type WindowIn = Arc<Mutex<ChildStdin>>;

fn send(out: &Out, msg: &Value) {
    let mut stream = out.lock().unwrap();
    if writeln!(stream, "{msg}").is_err() {
        eprintln!("Не удалось отправить сообщение телефону");
    }
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:06}", u32::from_le_bytes(bytes) % 1_000_000))
}

/// Ждёт один телефон, проверяет ключ и показывает ему экран, пока он не отключится.
pub fn serve(port: u16, bitrate_kbps: u32) -> Result<()> {
    gst::init()?;
    let token = match std::env::var("WS_TOKEN") {
        Ok(t) if !t.is_empty() => t,
        _ => random_token()?,
    };
    let listener = TcpListener::bind(("127.0.0.1", port)).with_context(|| format!("порт {port} занят"))?;
    println!("П2: жду телефон на 127.0.0.1:{port} (нужен adb reverse tcp:{port} tcp:{port}), ключ {token}");
    let (stream, _) = listener.accept()?;
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let out: Out = Arc::new(Mutex::new(stream));

    let mut line = String::new();
    reader.read_line(&mut line)?;
    let hello: Value = serde_json::from_str(line.trim()).context("телефон прислал не JSON")?;
    if hello["type"] != "hello" || hello["token"] != token.as_str() {
        send(&out, &json!({"type": "error", "message": "неверный ключ"}));
        bail!("телефон прислал неверный ключ");
    }
    println!("Телефон подключился");

    // Окно замера должно появиться до начала захвата: Mutter присылает кадры только при изменениях экрана.
    let mut window = Command::new("python3")
        .arg(PROBE_WINDOW)
        .stdin(Stdio::piped())
        .spawn()
        .context("не запустилось окно замера")?;
    let window_in: WindowIn = Arc::new(Mutex::new(window.stdin.take().context("нет stdin у окна замера")?));
    std::thread::sleep(Duration::from_millis(1500));

    let result = stream_session(&out, &mut reader, &window_in, bitrate_kbps);
    let _ = window.kill();
    let _ = window.wait();
    result
}

/// Время последнего «касания» с телефона: по нему ищем сжатый кадр со сменой цвета.
type FlipAt = Arc<Mutex<Option<Instant>>>;

fn create_probe_channel(webrtc: &gst::Element, window_in: &WindowIn, flip_at: &FlipAt) -> Option<gst_webrtc::WebRTCDataChannel> {
    let channel = webrtc
        .emit_by_name::<Option<gst_webrtc::WebRTCDataChannel>>("create-data-channel", &[&"probe", &None::<gst::Structure>])?;
    let w = window_in.clone();
    let f = flip_at.clone();
    channel.connect_on_message_string(move |dc, msg| {
        if msg == Some("probe") {
            // Сразу отвечаем: телефон по этому ответу мерит время пути по каналу данных.
            let _ = dc.send_string_full(Some("pong"));
            *f.lock().unwrap() = Some(Instant::now());
            let mut w = w.lock().unwrap();
            let _ = writeln!(w, "flip");
            let _ = w.flush();
        }
    });
    Some(channel)
}

fn stream_session(out: &Out, reader: &mut BufReader<TcpStream>, window_in: &WindowIn, bitrate_kbps: u32) -> Result<()> {
    let conn = Connection::session()?;
    let connector = mutter::primary_connector(&conn)?;
    let cast = ScreenCast::record_monitor(&conn, &connector, CursorMode::Embedded)?;
    let node = cast.start()?;

    // WS_PWTS=1: метки времени кадров берутся у Mutter, а не по приходу в конвейер (для замеров «возраста» кадра).
    let do_ts = std::env::var_os("WS_PWTS").is_none();
    // Буфер кодировщика на 100 мс: кадры примерно одного размера, без всплесков в сети.
    let cpb = bitrate_kbps / 10;
    // WS_RC: режим битрейта (cbr, vbr, vcm). В cbr кодировщик добивает кадры наполнителем
    // до заданного битрейта, и почти неподвижный экран превращается в поток пустых пакетов.
    let rc = std::env::var("WS_RC").unwrap_or_else(|_| "cbr".to_string());
    // WS_SENDQ=1: очередь перед webrtcbin, чтобы отправка не тормозила поток захвата (для замеров).
    let sendq = if std::env::var_os("WS_SENDQ").is_some() {
        "queue name=sendq max-size-buffers=0 max-size-bytes=0 max-size-time=2000000000 leaky=downstream ! "
    } else {
        ""
    };
    let desc = format!(
        "pipewiresrc name=pwsrc path={node} do-timestamp={do_ts} ! video/x-raw(memory:DMABuf) ! vapostproc ! \
         video/x-raw(memory:VAMemory),format=NV12 ! \
         vah264enc name=enc rate-control={rc} bitrate={bitrate_kbps} cpb-size={cpb} key-int-max=300 \
         b-frames=0 ref-frames=1 target-usage=7 ! video/x-h264,profile=constrained-baseline ! \
         h264parse config-interval=-1 ! \
         rtph264pay name=pay config-interval=-1 aggregate-mode=zero-latency mtu=1200 ! \
         application/x-rtp,media=video,encoding-name=H264,payload=102,clock-rate=90000 ! \
         {sendq}webrtcbin name=webrtc bundle-policy=max-bundle"
    );
    let pipeline = gst::parse::launch(&desc)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow::anyhow!("не конвейер"))?;
    let enc = pipeline.by_name("enc").context("нет кодировщика")?;
    mark_upstream_live(&enc.static_pad("sink").context("нет входа кодировщика")?);
    let flip_at: FlipAt = Arc::new(Mutex::new(None));
    let webrtc = pipeline.by_name("webrtc").context("нет webrtcbin")?;
    let pay_src = pipeline
        .by_name("pay")
        .and_then(|p| p.static_pad("src"))
        .context("нет выхода rtph264pay")?;

    // webrtcbin создаёт внутри nicesink с sync=true: каждый пакет ждёт расчётного
    // времени (время кадра плюс задержка конвейера), а поток захвата в это время стоит.
    // Для живой картинки это лишнее ожидание. WS_KEEP_SYNC=1 оставляет как было, для сравнения.
    let keep_sync = std::env::var_os("WS_KEEP_SYNC").is_some();
    pipeline.connect_deep_element_added(move |_, _, element| {
        if element.factory().is_some_and(|f| f.name() == "nicesink") {
            let sync: bool = element.property("sync");
            println!("nicesink {}: sync={sync}{}", element.name(), if keep_sync { "" } else { ", ставлю false" });
            if !keep_sync {
                element.set_property("sync", false);
            }
        }
    });

    // Счётчики для замеров: кадры на входе и выходе кодировщика, время сжатия,
    // запросы ключевого кадра от телефона.
    #[derive(Default)]
    struct EncStats {
        upstream_events: std::collections::BTreeMap<String, u64>,
        frames_src: u64,
        src_queued: std::collections::VecDeque<Instant>,
        convert_ms: Vec<f64>,
        age_ms: Vec<f64>,
        frames_in: u64,
        frames_out: u64,
        queued: std::collections::VecDeque<Instant>,
        encode_ms: Vec<f64>,
        key_requests: u64,
    }
    let stats = Arc::new(Mutex::new(EncStats::default()));
    let s = stats.clone();
    pipeline
        .by_name("pwsrc")
        .and_then(|e| e.static_pad("src"))
        .context("нет выхода pipewiresrc")?
        .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            let mut st = s.lock().unwrap();
            st.frames_src += 1;
            st.src_queued.push_back(Instant::now());
            gst::PadProbeReturn::Ok
        });
    // Служебные события, идущие против потока к pipewiresrc. WS_DROP_UPSTREAM=1 отбрасывает
    // переговоры о формате (reconfigure), чтобы проверить, не они ли тормозят захват.
    let drop_reconfigure = std::env::var_os("WS_DROP_UPSTREAM").is_some();
    let s = stats.clone();
    pipeline
        .by_name("pwsrc")
        .and_then(|e| e.static_pad("src"))
        .context("нет выхода pipewiresrc")?
        .add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
            if let Some(gst::PadProbeData::Event(ev)) = &info.data {
                let name = ev.type_().name().to_string();
                *s.lock().unwrap().upstream_events.entry(name).or_default() += 1;
                if drop_reconfigure && ev.type_() == gst::EventType::Reconfigure {
                    return gst::PadProbeReturn::Drop;
                }
            }
            gst::PadProbeReturn::Ok
        });
    let s = stats.clone();
    let p_age = pipeline.clone();
    enc.static_pad("sink").context("нет входа кодировщика")?.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let mut st = s.lock().unwrap();
        st.frames_in += 1;
        let now = Instant::now();
        st.queued.push_back(now);
        if let Some(t) = st.src_queued.pop_front() {
            st.convert_ms.push((now - t).as_secs_f64() * 1000.0);
        }
        // «Возраст» кадра: текущее время конвейера минус метка времени кадра.
        if let (Some(pts), Some(clock), Some(base)) = (info.buffer().and_then(|b| b.pts()), p_age.clock(), p_age.base_time()) {
            if let Some(running) = clock.time().checked_sub(base) {
                st.age_ms.push(running.nseconds() as f64 / 1e6 - pts.nseconds() as f64 / 1e6);
            }
        }
        gst::PadProbeReturn::Ok
    });
    let s = stats.clone();
    let enc_src = enc.static_pad("src").context("нет выхода кодировщика")?;
    enc_src.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        let mut st = s.lock().unwrap();
        st.frames_out += 1;
        if let Some(t) = st.queued.pop_front() {
            st.encode_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        gst::PadProbeReturn::Ok
    });
    let sizes = Arc::new(Mutex::new(std::collections::VecDeque::<usize>::with_capacity(32)));
    let f = flip_at.clone();
    enc_src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let Some(size) = info.buffer().map(|b| b.size()) else { return gst::PadProbeReturn::Ok };
        let mut recent = sizes.lock().unwrap();
        let mut sorted: Vec<usize> = recent.iter().copied().collect();
        sorted.sort_unstable();
        let median = sorted.get(sorted.len() / 2).copied().unwrap_or(size);
        let mut flip = f.lock().unwrap();
        if let Some(t) = *flip
            && recent.len() >= 10
            && size > median * 3 + 2000
        {
            println!("Ноутбук: кадр со сменой цвета сжат через {:.0} мс после касания ({size} байт, обычно {median})",
                     t.elapsed().as_secs_f64() * 1000.0);
            *flip = None;
        }
        recent.push_back(size);
        if recent.len() > 30 {
            recent.pop_front();
        }
        gst::PadProbeReturn::Ok
    });
    let s = stats.clone();
    enc_src.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
        if let Some(gst::PadProbeData::Event(ev)) = &info.data
            && ev.type_() == gst::EventType::CustomUpstream
        {
            s.lock().unwrap().key_requests += 1;
        }
        gst::PadProbeReturn::Ok
    });
    let p = pipeline.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(5));
            if p.current_state() == gst::State::Null {
                break;
            }
            let mut st = stats.lock().unwrap();
            let mut ms = std::mem::take(&mut st.encode_ms);
            ms.sort_by(f64::total_cmp);
            let median = ms.get(ms.len() / 2).copied().unwrap_or(0.0);
            let med = |v: &mut Vec<f64>| {
                v.sort_by(f64::total_cmp);
                v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
            };
            let mut conv = std::mem::take(&mut st.convert_ms);
            let mut age = std::mem::take(&mut st.age_ms);
            println!(
                "Ноутбук за 5 с: из PipeWire {:.1} кадр/с, в кодировщик {:.1}, из него {:.1}; перевод цвета {:.1} мс, \
                 сжатие {median:.1} мс, возраст кадра на входе кодировщика {:.0} мс; запросов ключевого кадра {}",
                st.frames_src as f64 / 5.0,
                st.frames_in as f64 / 5.0,
                st.frames_out as f64 / 5.0,
                med(&mut conv),
                med(&mut age),
                st.key_requests
            );
            st.frames_src = 0;
            if !st.upstream_events.is_empty() {
                println!("Ноутбук: события к pipewiresrc за 5 с: {:?}", st.upstream_events);
                st.upstream_events.clear();
            }
            st.frames_in = 0;
            st.frames_out = 0;
            st.key_requests = 0;
            if let Some(q) = p.by_name("sendq") {
                let buffers: u32 = q.property("current-level-buffers");
                let time: u64 = q.property("current-level-time");
                println!("Ноутбук: в очереди перед webrtcbin {buffers} пакетов, {:.0} мс", time as f64 / 1e6);
            }
        }
    });

    let o = out.clone();
    webrtc.connect("on-ice-candidate", false, move |values| {
        let mline = values[1].get::<u32>().unwrap_or(0);
        let candidate = values[2].get::<String>().unwrap_or_default();
        send(&o, &json!({"type": "ice", "sdpMLineIndex": mline, "candidate": candidate}));
        None
    });

    // Канал данных создаём до предложения (offer), чтобы он вошёл в него сразу.
    pipeline.set_state(gst::State::Ready)?;
    let mut channel = create_probe_channel(&webrtc, window_in, &flip_at);
    pipeline.set_state(gst::State::Playing)?;
    if channel.is_none() {
        channel = create_probe_channel(&webrtc, window_in, &flip_at);
    }
    let _channel = channel.context("не создался канал данных")?;

    // Предложение создаём, когда rtph264pay узнал параметры потока (SPS и PPS),
    // иначе в нём не будет профиля H.264.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !pay_src
        .current_caps()
        .map(|c| c.to_string().contains("sprop-parameter-sets"))
        .unwrap_or(false)
    {
        if Instant::now() > deadline {
            bail!("за 10 с не пришло ни одного кадра");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = out.clone();
    let wb = webrtc.clone();
    let promise = gst::Promise::with_change_func(move |reply| {
        let offer = match reply {
            Ok(Some(s)) => s.get::<gst_webrtc::WebRTCSessionDescription>("offer").ok(),
            _ => None,
        };
        let Some(offer) = offer else {
            eprintln!("webrtcbin не создал предложение");
            return;
        };
        wb.emit_by_name::<()>("set-local-description", &[&offer, &None::<gst::Promise>]);
        let sdp = offer.sdp().as_text().unwrap_or_default();
        send(&o, &json!({"type": "offer", "sdp": sdp}));
    });
    webrtc.emit_by_name::<()>("create-offer", &[&None::<gst::Structure>, &promise]);

    let bus = pipeline.bus().context("нет шины")?;
    std::thread::spawn(move || {
        for msg in bus.iter_timed(gst::ClockTime::NONE) {
            match msg.view() {
                gst::MessageView::Error(e) => eprintln!("Ошибка конвейера: {} ({:?})", e.error(), e.debug()),
                gst::MessageView::Warning(w) => eprintln!("Предупреждение конвейера: {}", w.error()),
                _ => {}
            }
        }
    });

    println!("Предложение отправлено, жду ответ телефона");
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            println!("Телефон отключился");
            break;
        }
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match msg["type"].as_str() {
            Some("answer") => {
                let text = msg["sdp"].as_str().unwrap_or_default();
                let sdp = gst_sdp::SDPMessage::parse_buffer(text.as_bytes())?;
                let answer = gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Answer, sdp);
                webrtc.emit_by_name::<()>("set-remote-description", &[&answer, &None::<gst::Promise>]);
                println!("Ответ телефона принят");
            }
            Some("ice") => {
                let mline = msg["sdpMLineIndex"].as_u64().unwrap_or(0) as u32;
                let candidate = msg["candidate"].as_str().unwrap_or_default();
                webrtc.emit_by_name::<()>("add-ice-candidate", &[&mline, &candidate]);
            }
            Some("log") => println!("Телефон: {}", msg["text"].as_str().unwrap_or_default()),
            _ => {}
        }
    }
    pipeline.set_state(gst::State::Null)?;
    cast.stop()?;
    Ok(())
}
