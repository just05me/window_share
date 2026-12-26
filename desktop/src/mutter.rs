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
