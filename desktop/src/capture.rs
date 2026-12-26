//! Конвейер GStreamer: поток PipeWire от Mutter → сжатый H.264.
//!
//! Путь без копирования кадра в обычную память: Mutter отдаёт кадр в видеопамяти
//! (DMA-BUF), `vapostproc` переводит цвет на видеокарте, `vah264enc` сжимает с
//! постоянным битрейтом. Нужен несвободный драйвер intel-media-va-driver-non-free.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use gstreamer as gst;
use gstreamer::prelude::*;
use zbus::blocking::Connection;

use crate::mutter::{self, CursorMode, ScreenCast};

const ENCODER: &str = "vah264enc rate-control=cbr bitrate=12000 cpb-size=2000 key-int-max=600 \
                       b-frames=0 ref-frames=1 target-usage=7";

/// Кодировщики VA при настройке спрашивают у источника, живой ли он. Если нет,
/// они закладывают 3 кадра запаса (66 мс) и отдают кадр, только когда придут
/// следующие. `pipewiresrc` в этот момент ещё не запущен и отвечает `live=false`,
/// хотя на деле он живой. Поэтому в ответе отмечаем источник живым.
fn mark_upstream_live(pad: &gst::Pad) {
    pad.add_probe(gst::PadProbeType::QUERY_UPSTREAM | gst::PadProbeType::PULL, |_pad, info| {
        if let Some(gst::PadProbeData::Query(query)) = info.data.as_mut()
            && let gst::QueryViewMut::Latency(latency) = query.view_mut()
        {
            let (_live, min, max) = latency.result();
            latency.set(true, min, max);
        }
        gst::PadProbeReturn::Ok
    });
}

#[derive(Default)]
struct Stats {
    queued: VecDeque<Instant>,
    frames_in: u64,
    frames_out: u64,
    first_out: Option<Instant>,
    encode_ms: Vec<f64>,
}

fn cpu_seconds() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    tv(usage.ru_utime) + tv(usage.ru_stime)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 * p) as usize).min(sorted.len() - 1)]
}

/// Записывает основной монитор `seconds` секунд и печатает задержку сжатия.
pub fn run_test(seconds: f64) -> Result<()> {
    gst::init()?;
    let conn = Connection::session().context("нет соединения с D-Bus")?;
    let connector = mutter::primary_connector(&conn)?;
    let t_create = Instant::now();
    let cast = ScreenCast::record_monitor(&conn, &connector, CursorMode::Metadata)?;
    let node = cast.start()?;

    let desc = format!(
        "pipewiresrc path={node} do-timestamp=true ! video/x-raw(memory:DMABuf) ! \
         vapostproc ! video/x-raw(memory:VAMemory),format=NV12 ! {ENCODER} name=enc ! \
         h264parse ! fakesink sync=false"
    );
    let pipeline = gst::parse::launch(&desc)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow::anyhow!("не конвейер"))?;
    let enc = pipeline.by_name("enc").context("нет кодировщика")?;
    let enc_sink = enc.static_pad("sink").context("нет входа кодировщика")?;
    let enc_src = enc.static_pad("src").context("нет выхода кодировщика")?;
    // WS_KEEP_ENCODER_DELAY=1 отключает исправление: для сравнения в замерах.
    if std::env::var_os("WS_KEEP_ENCODER_DELAY").is_none() {
        mark_upstream_live(&enc_sink);
    }

    let stats = Arc::new(Mutex::new(Stats::default()));
    let s = stats.clone();
    enc_sink.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        let mut st = s.lock().unwrap();
        st.frames_in += 1;
        st.queued.push_back(Instant::now());
        gst::PadProbeReturn::Ok
    });
    let s = stats.clone();
    // Кадры сопоставляются по порядку: B-кадров нет, а метки времени кодировщик сдвигает.
    enc_src.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        let now = Instant::now();
        let mut st = s.lock().unwrap();
        st.frames_out += 1;
        st.first_out.get_or_insert(now);
        if let Some(t_in) = st.queued.pop_front() {
            st.encode_ms.push((now - t_in).as_secs_f64() * 1000.0);
        }
        gst::PadProbeReturn::Ok
    });

    pipeline.set_state(gst::State::Playing)?;
    let cpu0 = cpu_seconds();
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    let bus = pipeline.bus().context("нет шины")?;
    let mut error = None;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let timeout = gst::ClockTime::from_mseconds(left.as_millis() as u64);
        if let Some(msg) = bus.timed_pop_filtered(timeout, &[gst::MessageType::Error])
            && let gst::MessageView::Error(err) = msg.view()
        {
            error = Some(format!("{} ({:?})", err.error(), err.debug()));
            break;
        }
    }
    let wall = Instant::now();
    let cpu = cpu_seconds() - cpu0;
    let mut latency = gst::query::Latency::new();
    enc.query(&mut latency);
    let (_, declared, _) = latency.result();
    pipeline.set_state(gst::State::Null)?;
    cast.stop()?;
    if let Some(err) = error {
        bail!("ошибка конвейера: {err}");
    }

    let st = stats.lock().unwrap();
    println!("Монитор: {connector}, узел PipeWire: {node}");
    let Some(first) = st.first_out else {
        println!("Ни одного кадра не пришло: экран не менялся");
        return Ok(());
    };
    let active = (wall - first).as_secs_f64();
    println!("От создания сеанса до первого сжатого кадра: {} мс", (first - t_create).as_millis());
    println!(
        "Кадров: {} за {active:.1} с ({:.1} кадр/с), ЦП: {:.0} % одного ядра",
        st.frames_out,
        st.frames_out as f64 / active,
        cpu / active * 100.0
    );
    let mut ms = st.encode_ms.clone();
    ms.sort_by(f64::total_cmp);
    println!(
        "Сжатие кадра: медиана {:.1} мс, p95 {:.1} мс; внутри кодировщика при остановке: {}; \
         кодировщик объявил задержку {:.1} мс",
        percentile(&ms, 0.5),
        percentile(&ms, 0.95),
        st.frames_in - st.frames_out,
        declared.mseconds() as f64
    );
    Ok(())
}
