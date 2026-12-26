//! Захват экрана через D-Bus API Mutter (`org.gnome.Mutter.ScreenCast`).
//!
//! Этим же API пользуется gnome-remote-desktop: окна «Разрешить доступ к экрану»
//! нет. Сеанс живёт, пока открыто соединение с D-Bus.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SC_NAME: &str = "org.gnome.Mutter.ScreenCast";
const SC_PATH: &str = "/org/gnome/Mutter/ScreenCast";
const SC_SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const SC_STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";
const DC_NAME: &str = "org.gnome.Mutter.DisplayConfig";
const DC_PATH: &str = "/org/gnome/Mutter/DisplayConfig";

/// Как передавать курсор.
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub enum CursorMode {
    Hidden = 0,
    /// Курсор нарисован в самой картинке.
    Embedded = 1,
    /// Курсор передаётся отдельно, метаданными: телефон рисует его сам.
    Metadata = 2,
}

type MonitorId = (String, String, String, String);
type Mode = (String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedValue>);
type Monitor = (MonitorId, Vec<Mode>, HashMap<String, OwnedValue>);
type LogicalMonitor = (i32, i32, f64, u32, bool, Vec<MonitorId>, HashMap<String, OwnedValue>);
type DisplayState = (u32, Vec<Monitor>, Vec<LogicalMonitor>, HashMap<String, OwnedValue>);

/// Основной монитор: разъём (например, `eDP-1`) и размер текущего режима в пикселях.
pub fn primary_monitor(conn: &Connection) -> Result<(String, i32, i32)> {
    let connector = primary_connector(conn)?;
    let dc = Proxy::new(conn, DC_NAME, DC_PATH, DC_NAME)?;
    let (_serial, monitors, _logical, _props): DisplayState = dc.call("GetCurrentState", &())?;
    let size = monitors
        .iter()
        .filter(|m| m.0.0 == connector)
        .flat_map(|m| m.1.iter())
        .find(|mode| mode.6.get("is-current").and_then(|v| bool::try_from(v).ok()).unwrap_or(false))
        .map(|mode| (mode.1, mode.2))
        .unwrap_or((1920, 1080));
    Ok((connector, size.0, size.1))
}

/// Разъём основного монитора, например `eDP-1`.
pub fn primary_connector(conn: &Connection) -> Result<String> {
    let dc = Proxy::new(conn, DC_NAME, DC_PATH, DC_NAME)?;
    let (_serial, monitors, logical, _props): DisplayState = dc.call("GetCurrentState", &())?;
    if let Some(primary) = logical.iter().find(|lm| lm.4)
        && let Some(id) = primary.5.first()
    {
        return Ok(id.0.clone());
    }
    match monitors.first() {
        Some(m) => Ok(m.0.0.clone()),
        None => bail!("Mutter не сообщил ни одного монитора"),
    }
}

/// Сеанс записи одного монитора.
pub struct ScreenCast<'a> {
    conn: &'a Connection,
    session: OwnedObjectPath,
    stream: OwnedObjectPath,
}

impl<'a> ScreenCast<'a> {
    pub fn record_monitor(conn: &'a Connection, connector: &str, cursor: CursorMode) -> Result<Self> {
        let sc = Proxy::new(conn, SC_NAME, SC_PATH, SC_NAME)?;
        let no_props: HashMap<&str, Value> = HashMap::new();
        let session: OwnedObjectPath = sc.call("CreateSession", &(no_props,))?;
        let mut props: HashMap<&str, Value> = HashMap::new();
        props.insert("cursor-mode", Value::from(cursor as u32));
        let stream: OwnedObjectPath = {
            let sess = Proxy::new(conn, SC_NAME, session.as_str(), SC_SESSION)?;
            sess.call("RecordMonitor", &(connector, props))?
        };
        Ok(Self { conn, session, stream })
    }

    /// Запускает запись и возвращает номер узла PipeWire.
    pub fn start(&self) -> Result<u32> {
        let stream = Proxy::new(self.conn, SC_NAME, self.stream.as_str(), SC_STREAM)?;
        // Подписаться нужно до Start, иначе сигнал можно пропустить.
        let mut added = stream.receive_signal("PipeWireStreamAdded")?;
        let sess = Proxy::new(self.conn, SC_NAME, self.session.as_str(), SC_SESSION)?;
        sess.call_method("Start", &())?;
        let msg = added.next().context("Mutter не прислал поток PipeWire")?;
        let node: u32 = msg.body().deserialize()?;
        Ok(node)
    }

    pub fn stop(&self) -> Result<()> {
        let sess = Proxy::new(self.conn, SC_NAME, self.session.as_str(), SC_SESSION)?;
        sess.call_method("Stop", &())?;
        Ok(())
    }
}

const RD_NAME: &str = "org.gnome.Mutter.RemoteDesktop";
const RD_PATH: &str = "/org/gnome/Mutter/RemoteDesktop";
const RD_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";

/// Кнопки мыши (коды Linux input).
pub const BTN_LEFT: i32 = 0x110;
pub const BTN_RIGHT: i32 = 0x111;
pub const BTN_MIDDLE: i32 = 0x112;

/// Сеанс удалённого рабочего стола: захват монитора и ввод в одном сеансе.
/// Окна-разрешения нет, как и у `ScreenCast`.
pub struct RemoteDesktop<'a> {
    rd: Proxy<'a>,
    /// Поток захвата: нужен для указателя по координатам. Без него - только клавиатура.
    stream: Option<OwnedObjectPath>,
}

impl<'a> RemoteDesktop<'a> {
    pub fn record_monitor(conn: &'a Connection, connector: &str, cursor: CursorMode) -> Result<Self> {
        let manager = Proxy::new(conn, RD_NAME, RD_PATH, RD_NAME)?;
        let rd_session: OwnedObjectPath = manager.call("CreateSession", &())?;
        let rd = Proxy::new(conn, RD_NAME, rd_session, RD_SESSION)?;
        let session_id: String = rd.get_property("SessionId")?;
        let sc = Proxy::new(conn, SC_NAME, SC_PATH, SC_NAME)?;
        let mut props: HashMap<&str, Value> = HashMap::new();
        props.insert("remote-desktop-session-id", Value::from(session_id.as_str()));
        let sc_session: OwnedObjectPath = sc.call("CreateSession", &(props,))?;
        let mut record: HashMap<&str, Value> = HashMap::new();
        record.insert("cursor-mode", Value::from(cursor as u32));
        let stream: OwnedObjectPath = {
            let sess = Proxy::new(conn, SC_NAME, sc_session.as_str(), SC_SESSION)?;
            sess.call("RecordMonitor", &(connector, record))?
        };
        let _ = conn;
        Ok(Self { rd, stream: Some(stream) })
    }

    /// Сеанс только для клавиатуры, без захвата экрана (проверки ввода).
    pub fn input_only(conn: &'a Connection) -> Result<Self> {
        let manager = Proxy::new(conn, RD_NAME, RD_PATH, RD_NAME)?;
        let rd_session: OwnedObjectPath = manager.call("CreateSession", &())?;
        let rd = Proxy::new(conn, RD_NAME, rd_session, RD_SESSION)?;
        Ok(Self { rd, stream: None })
    }

    pub fn start_input(&self) -> Result<()> {
        self.rd.call_method("Start", &())?;
        self.warm_up();
        Ok(())
    }

    /// Первое нажатие в новом сеансе Mutter часто теряет (проверено 2026-12-26 в отдельном
    /// сеансе: первая буква или Ctrl из Ctrl+A пропадали). Поэтому сначала нажимаем
    /// и отпускаем Shift: само по себе это ничего не делает.
    fn warm_up(&self) {
        let _ = self.keysym(0xffe1, true);
        let _ = self.keysym(0xffe1, false);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    /// Запускает захват и ввод, возвращает номер узла PipeWire.
    pub fn start(&self) -> Result<u32> {
        let path = self.stream.as_ref().context("сеанс без захвата экрана")?;
        let stream = Proxy::new(self.rd.connection(), SC_NAME, path.as_str(), SC_STREAM)?;
        let mut added = stream.receive_signal("PipeWireStreamAdded")?;
        self.rd.call_method("Start", &())?;
        let msg = added.next().context("Mutter не прислал поток PipeWire")?;
        self.warm_up();
        Ok(msg.body().deserialize()?)
    }

    pub fn stop(&self) -> Result<()> {
        self.rd.call_method("Stop", &())?;
        Ok(())
    }

    /// Указатель в точку (x, y) в пикселях монитора. Без ожидания ответа: движений много.
    pub fn pointer_to(&self, x: f64, y: f64) -> Result<()> {
        let path = self.stream.as_ref().context("сеанс без захвата экрана")?;
        self.rd.call_noreply("NotifyPointerMotionAbsolute", &(path.as_str(), x, y))?;
        Ok(())
    }

    pub fn button(&self, button: i32, pressed: bool) -> Result<()> {
        self.rd.call_method("NotifyPointerButton", &(button, pressed))?;
        Ok(())
    }

    /// Прокрутка колёсиком: ось 0 - вертикаль, 1 - горизонталь.
    pub fn scroll(&self, axis: u32, steps: i32) -> Result<()> {
        self.rd.call_method("NotifyPointerAxisDiscrete", &(axis, steps))?;
        Ok(())
    }

    /// Клавиша по keysym: Mutter ищет её только в текущей раскладке.
    pub fn keysym(&self, keysym: u32, pressed: bool) -> Result<()> {
        self.rd.call_method("NotifyKeyboardKeysym", &(keysym, pressed))?;
        Ok(())
    }

    /// Клавиша по коду evdev (KEY_C = 46): знак зависит от текущей раскладки.
    pub fn keycode(&self, keycode: u32, pressed: bool) -> Result<()> {
        self.rd.call_method("NotifyKeyboardKeycode", &(keycode, pressed))?;
        Ok(())
    }
}

impl RemoteDesktop<'_> {
    /// Сдвигает указатель на пиксель и обратно. На неподвижном экране Mutter не присылает
    /// кадров, а движение курсора (он нарисован в картинке) даёт свежий кадр.
    pub fn nudge(&self) -> Result<()> {
        self.rd.call_method("NotifyPointerMotionRelative", &(1.0f64, 0.0f64))?;
        self.rd.call_method("NotifyPointerMotionRelative", &(-1.0f64, 0.0f64))?;
        Ok(())
    }
}
