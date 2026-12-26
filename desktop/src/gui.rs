//! Приложение на ноутбуке (GTK 4, libadwaita).
//!
//! Устроено по принципам Apple: на главном экране одно крупное состояние и найденные
//! телефоны (как выбор устройства в AirPlay), адрес вписывать не нужно. Новый телефон
//! один раз привязывается по коду, дальше ноутбук сам подключается к нему, как только
//! на телефоне открыт экран показа. Настройки и журнал - на отдельной странице.
//! Значок в верхней панели показывает состояние, меню у него: «Открыть окно», «Отключить»,
//! «Выход». Закрытие окна не останавливает приложение. Когда программу пересобрали,
//! она сама перезапускается между сеансами.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use gtk4 as gtk;
use ksni::blocking::TrayMethods;
use libadwaita as adw;

use crate::crypto::{self, Peer};
use crate::discovery::{self, Found};
use crate::p2b::{self, Event, Options};
use crate::pairing::{self, ACCEPTED, PairEvent, REJECTED, UNDECIDED};

const APP_ID: &str = "io.github.just05me.WindowShare";

const CSS: &str = "
.hero { border-radius: 999px; min-width: 104px; min-height: 104px; background-color: alpha(@window_fg_color, 0.07); }
.hero image { color: alpha(@window_fg_color, 0.5); }
.hero.busy { background-color: alpha(@accent_bg_color, 0.16); }
.hero.busy image { color: @accent_color; }
.hero.live { background-color: alpha(@success_bg_color, 0.18); }
.hero.live image { color: @success_color; }
.hero-title { font-size: 22pt; font-weight: 700; letter-spacing: -0.02em; }
.pair-hero { border-radius: 999px; min-width: 72px; min-height: 72px; background-color: alpha(@accent_bg_color, 0.16); }
.pair-hero image { color: @accent_color; }
.pair-code { font-size: 34pt; font-weight: 700; letter-spacing: 0.12em; font-feature-settings: 'tnum'; }
";

// ---------- Настройки ----------

#[derive(Clone)]
struct Config {
    h265: bool,
    bitrate_kbps: u32,
    /// Подключаться к привязанному телефону самому, как только он открыл экран показа.
    autoconnect: bool,
}

fn config_path() -> PathBuf {
    glib::user_config_dir().join("window_share").join("config")
}

fn autostart_path() -> PathBuf {
    glib::user_config_dir().join("autostart").join("window-share.desktop")
}

impl Config {
    fn load() -> Self {
        let mut c = Config { h265: false, bitrate_kbps: 12000, autoconnect: true };
        if let Ok(text) = std::fs::read_to_string(config_path()) {
            for line in text.lines() {
                match line.split_once('=') {
                    Some(("h265", v)) => c.h265 = v.trim() == "1",
                    Some(("bitrate_kbps", v)) => c.bitrate_kbps = v.trim().parse().unwrap_or(12000),
                    Some(("autoconnect", v)) => c.autoconnect = v.trim() != "0",
                    _ => {}
                }
            }
        }
        c
    }

    fn save(&self) {
        let path = config_path();
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let text = format!(
            "h265={}\nbitrate_kbps={}\nautoconnect={}\n",
            u8::from(self.h265),
            self.bitrate_kbps,
            u8::from(self.autoconnect)
        );
        let _ = std::fs::write(path, text);
    }
}

fn set_autostart(enabled: bool) -> std::io::Result<()> {
    let path = autostart_path();
    if !enabled {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    let exe = std::env::current_exe()?;
    std::fs::write(
        path,
        format!(
            "[Desktop Entry]\nType=Application\nName=Window Share\nComment=Экран ноутбука на телефоне\n\
             Exec={} --background\nIcon={APP_ID}\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        ),
    )
}

/// Программу пересобрали, а работает ещё старая: путь к новой.
fn updated_binary() -> Option<PathBuf> {
    let link = std::fs::read_link("/proc/self/exe").ok()?;
    let text = link.to_string_lossy();
    let path = text.strip_suffix(" (deleted)")?;
    std::path::Path::new(path).exists().then(|| PathBuf::from(path))
}

// ---------- Значок в панели ----------

enum TrayAction {
    Show,
    Disconnect,
    Quit,
}

struct AppTray {
    status: String,
    connected: bool,
    tx: async_channel::Sender<TrayAction>,
}

impl ksni::Tray for AppTray {
    fn id(&self) -> String {
        "window-share".into()
    }
    fn title(&self) -> String {
        format!("Window Share: {}", self.status)
    }
    fn icon_name(&self) -> String {
        if self.connected { "network-transmit-receive-symbolic" } else { "video-display-symbolic" }.into()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "Window Share".into(), description: self.status.clone(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32, _token: Option<String>) {
        let _ = self.tx.send_blocking(TrayAction::Show);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem { label: self.status.clone(), enabled: false, ..Default::default() }.into(),
            MenuItem::Separator,
            StandardItem {
                label: "Открыть окно".into(),
                activate: Box::new(|t: &mut Self, _| {
                    let _ = t.tx.send_blocking(TrayAction::Show);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Отключить".into(),
                enabled: self.connected,
                activate: Box::new(|t: &mut Self, _| {
                    let _ = t.tx.send_blocking(TrayAction::Disconnect);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Выход".into(),
                activate: Box::new(|t: &mut Self, _| {
                    let _ = t.tx.send_blocking(TrayAction::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

// ---------- Окно привязки ----------

/// Окно привязки: телефон, код для сверки, «Отмена» и «Привязать».
struct PairDialog {
    dialog: adw::Dialog,
    status: gtk::Label,
    code: gtk::Label,
    note: gtk::Label,
    accept: gtk::Button,
    cancel: gtk::Button,
}

impl PairDialog {
    fn new(name: &str) -> Self {
        let icon = gtk::Image::builder().icon_name("phone-symbolic").pixel_size(32).hexpand(true).vexpand(true).build();
        let circle = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .width_request(72)
            .height_request(72)
            .css_classes(["pair-hero"])
            .build();
        circle.append(&icon);
        let heading = gtk::Label::builder().label(format!("«{name}»")).css_classes(["title-2"]).build();
        let status = gtk::Label::builder()
            .label("Жду ответ телефона")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["dim-label"])
            .build();
        let code = gtk::Label::builder().css_classes(["pair-code"]).visible(false).build();
        let note = gtk::Label::builder().css_classes(["caption", "success"]).visible(false).build();
        let cancel = gtk::Button::builder().label("Отмена").css_classes(["pill"]).hexpand(true).build();
        let accept = gtk::Button::builder()
            .label("Привязать")
            .css_classes(["pill", "suggested-action"])
            .hexpand(true)
            .sensitive(false)
            .build();
        let buttons = gtk::Box::builder().spacing(12).homogeneous(true).margin_top(12).build();
        buttons.append(&cancel);
        buttons.append(&accept);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(6)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .build();
        for w in [circle.upcast_ref::<gtk::Widget>(), heading.upcast_ref(), status.upcast_ref(), code.upcast_ref(), note.upcast_ref(), buttons.upcast_ref()] {
            content.append(w);
        }
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&content));
        let dialog = adw::Dialog::builder().title("Привязка телефона").content_width(380).child(&view).build();
        Self { dialog, status, code, note, accept, cancel }
    }

    fn show_code(&self, code: &str) {
        self.code.set_label(code);
        self.code.set_visible(true);
        self.status.set_label("Сравните с кодом на телефоне. Если совпадает, нажмите «Привязать» здесь и на телефоне");
        self.accept.set_sensitive(true);
    }

    fn show_error(&self, text: &str) {
        self.status.set_label(text);
        self.status.remove_css_class("dim-label");
        self.status.add_css_class("error");
        self.code.set_visible(false);
        self.accept.set_visible(false);
        self.cancel.set_label("Закрыть");
    }
}

// ---------- Главное окно ----------

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Idle,
    Busy,
    Live,
}

struct Device {
    addr: SocketAddr,
    /// Отпечаток ключа телефона из mDNS.
    id: Option<String>,
    row: adw::ActionRow,
    button: gtk::Button,
}

/// Всё, что меняется во время работы окна.
struct Ui {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    hero: gtk::Box,
    hero_icon: gtk::Image,
    title: gtk::Label,
    subtitle: gtk::Label,
    devices: gtk::ListBox,
    searching: adw::ActionRow,
    found: RefCell<BTreeMap<String, Device>>,
    /// Текущий сеанс: имя телефона и флаг остановки.
    active: RefCell<Option<(String, Arc<AtomicBool>)>>,
    /// Человек сам отключил телефон: снова не подключаемся, пока телефон не закроет и не откроет показ.
    paused: RefCell<HashSet<String>>,
    /// Сеанс остановлен на ноутбуке (кнопкой или из меню значка).
    stopped_here: Cell<bool>,
    /// Через сколько секунд повторить подключение после обрыва (растёт при неудачах).
    retry_secs: Cell<u32>,
    pairing: RefCell<Option<Arc<AtomicU8>>>,
    look: RefCell<Look>,
    log: gtk::Label,
    lines: RefCell<VecDeque<String>>,
    config: RefCell<Config>,
    peers_group: adw::PreferencesGroup,
    peer_rows: RefCell<Vec<gtk::Widget>>,
    tray: Option<ksni::blocking::Handle<AppTray>>,
    events: async_channel::Sender<Event>,
}

impl Ui {
    fn add_log(&self, text: &str) {
        let mut l = self.lines.borrow_mut();
        let time = glib::DateTime::now_local().ok().and_then(|t| t.format("%H:%M:%S").ok()).map(|s| s.to_string()).unwrap_or_default();
        l.push_front(format!("{time}  {text}"));
        l.truncate(60);
        self.log.set_label(&l.iter().cloned().collect::<Vec<_>>().join("\n"));
    }

    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(text));
    }

    /// Состояние окна: крупный значок, заголовок, подпись. Значок мягко «вырастает» при смене состояния.
    fn show_state(&self, look: Look, title: &str, subtitle: &str) {
        self.title.set_label(title);
        self.subtitle.set_label(subtitle);
        if *self.look.borrow() != look {
            *self.look.borrow_mut() = look;
            for c in ["busy", "live"] {
                self.hero.remove_css_class(c);
            }
            match look {
                Look::Busy => self.hero.add_css_class("busy"),
                Look::Live => self.hero.add_css_class("live"),
                Look::Idle => {}
            }
            self.hero_icon.set_icon_name(Some(if look == Look::Live {
                "network-transmit-receive-symbolic"
            } else {
                "video-display-symbolic"
            }));
            // Пружина без перелёта (затухание 1, отклик около 0,35 с): спокойно, без отскока.
            let icon = self.hero_icon.clone();
            let target = adw::CallbackAnimationTarget::new(move |v| icon.set_pixel_size(v as i32));
            adw::SpringAnimation::builder()
                .widget(&self.hero_icon)
                .value_from(38.0)
                .value_to(48.0)
                .spring_params(&adw::SpringParams::new(1.0, 1.0, 320.0))
                .target(&target)
                .build()
                .play();
        }
        if let Some(t) = &self.tray {
            let status = title.to_string();
            let connected = look != Look::Idle;
            t.update(move |tray: &mut AppTray| {
                tray.status = status;
                tray.connected = connected;
            });
        }
    }

    fn peer_of(id: &Option<String>) -> Option<Peer> {
        id.as_deref().and_then(crypto::find_peer)
    }

    fn refresh_buttons(&self) {
        let active = self.active.borrow().as_ref().map(|(n, _)| n.clone());
        let busy = active.is_some() || self.pairing.borrow().is_some();
        for (name, d) in self.found.borrow().iter() {
            let paired = Self::peer_of(&d.id).is_some();
            let is_active = active.as_deref() == Some(name.as_str());
            d.row.set_subtitle(&format!("{} · {}", if paired { "Привязан" } else { "Не привязан" }, d.addr.ip()));
            let (label, class) = match (paired, is_active) {
                (_, true) => ("Отключить", "destructive-action"),
                (true, false) => ("Показать", "suggested-action"),
                (false, false) => ("Привязать", "suggested-action"),
            };
            d.button.set_label(label);
            d.button.set_css_classes(&[class]);
            d.button.set_sensitive(is_active || !busy);
        }
        self.searching.set_visible(self.found.borrow().is_empty());
    }

    fn start(self: &Rc<Self>, name: &str, addr: SocketAddr, key: [u8; 32]) {
        if self.active.borrow().is_some() || self.pairing.borrow().is_some() {
            return;
        }
        let c = self.config.borrow().clone();
        let opts = Options {
            phone: addr,
            phone_key: Some(key),
            bitrate_kbps: c.bitrate_kbps,
            h265: c.h265,
            fec: 0.15,
            measure: std::env::var_os("WS_MEASURE").is_some(),
        };
        let flag = Arc::new(AtomicBool::new(false));
        *self.active.borrow_mut() = Some((name.to_string(), flag.clone()));
        self.stopped_here.set(false);
        self.refresh_buttons();
        self.show_state(Look::Busy, "Подключаюсь", name);
        let tx = self.events.clone();
        std::thread::spawn(move || {
            let sink = {
                let tx = tx.clone();
                move |e: Event| {
                    let _ = tx.send_blocking(e);
                }
            };
            if let Err(err) = p2b::run(&opts, &flag, &sink) {
                let _ = tx.send_blocking(Event::Stopped(format!("ошибка: {err:#}")));
            }
        });
    }

    /// Остановить сеанс по воле человека на ноутбуке.
    fn stop(&self) {
        if let Some((name, flag)) = self.active.borrow().as_ref() {
            self.stopped_here.set(true);
            self.paused.borrow_mut().insert(name.clone());
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Привязанный телефон открыл показ: подключиться самим.
    fn maybe_autoconnect(self: &Rc<Self>, name: &str) {
        if !self.config.borrow().autoconnect || self.paused.borrow().contains(name) {
            return;
        }
        let Some((addr, peer)) = self.found.borrow().get(name).and_then(|d| Some((d.addr, Self::peer_of(&d.id)?))) else {
            return;
        };
        self.add_log(&format!("Привязанный телефон {name} на связи, подключаюсь сам"));
        self.start(name, addr, peer.public);
    }

    fn on_button(self: &Rc<Self>, name: &str) {
        let active = self.active.borrow().as_ref().map(|(a, _)| a.clone());
        if active.as_deref() == Some(name) {
            self.stop();
            return;
        }
        let Some((addr, peer)) = self.found.borrow().get(name).map(|d| (d.addr, Self::peer_of(&d.id))) else { return };
        self.paused.borrow_mut().remove(name);
        match peer {
            Some(peer) => self.start(name, addr, peer.public),
            None => self.pair(name, addr),
        }
    }

    /// Привязка телефона по коду.
    fn pair(self: &Rc<Self>, name: &str, addr: SocketAddr) {
        if self.active.borrow().is_some() || self.pairing.borrow().is_some() {
            return;
        }
        let decision = Arc::new(AtomicU8::new(UNDECIDED));
        *self.pairing.borrow_mut() = Some(decision.clone());
        self.refresh_buttons();
        self.add_log(&format!("Привязываю {name} ({addr})"));
        let d = Rc::new(PairDialog::new(name));
        d.accept.connect_clicked({
            let decision = decision.clone();
            let d = d.clone();
            move |_| {
                decision.store(ACCEPTED, Ordering::Relaxed);
                d.accept.set_sensitive(false);
                d.accept.set_label("Жду телефон");
            }
        });
        d.cancel.connect_clicked({
            let decision = decision.clone();
            let d = d.clone();
            move |_| {
                if decision.load(Ordering::Relaxed) != ACCEPTED {
                    decision.store(REJECTED, Ordering::Relaxed);
                }
                d.dialog.close();
            }
        });
        d.dialog.connect_closed({
            let decision = decision.clone();
            let ui = Rc::downgrade(self);
            move |_| {
                if decision.load(Ordering::Relaxed) == UNDECIDED {
                    decision.store(REJECTED, Ordering::Relaxed);
                }
                if let Some(ui) = ui.upgrade()
                    && ui.pairing.borrow().as_ref().is_some_and(|p| Arc::ptr_eq(p, &decision))
                {
                    *ui.pairing.borrow_mut() = None;
                    ui.refresh_buttons();
                }
            }
        });
        d.dialog.present(Some(&self.window));

        let (tx, rx) = async_channel::unbounded::<PairEvent>();
        std::thread::spawn(move || {
            let sink = |e: PairEvent| {
                let _ = tx.send_blocking(e);
            };
            if let Err(e) = pairing::pair(addr, &decision, &sink) {
                sink(PairEvent::Failed(format!("ошибка: {e:#}")));
            }
        });
        let ui = self.clone();
        let name = name.to_string();
        glib::spawn_future_local(async move {
            while let Ok(event) = rx.recv().await {
                match event {
                    PairEvent::Code { code, phone } => {
                        d.show_code(&code);
                        ui.add_log(&format!("Код привязки для {phone}: {code}"));
                    }
                    PairEvent::PhoneAccepted => {
                        d.note.set_label("На телефоне подтвердили");
                        d.note.set_visible(true);
                    }
                    PairEvent::Done(peer) => {
                        *ui.pairing.borrow_mut() = None;
                        ui.add_log(&format!("Привязан {} ({})", peer.name, peer.id_hex()));
                        ui.toast(&format!("«{}» привязан", peer.name));
                        ui.refresh_peers();
                        // mDNS мог прийти без отпечатка или со старым: запоминаем ключ у строки.
                        if let Some(dev) = ui.found.borrow_mut().get_mut(&name) {
                            dev.id = Some(peer.id_hex());
                        }
                        ui.refresh_buttons();
                        d.dialog.close();
                        ui.start(&name, addr, peer.public);
                    }
                    PairEvent::Failed(reason) => {
                        ui.add_log(&format!("Привязка не удалась: {reason}"));
                        d.show_error(&reason);
                    }
                }
            }
        });
    }

    /// Список привязанных телефонов на странице настроек.
    fn refresh_peers(self: &Rc<Self>) {
        for w in self.peer_rows.borrow_mut().drain(..) {
            self.peers_group.remove(&w);
        }
        let peers = crypto::load_peers();
        if peers.is_empty() {
            let row = adw::ActionRow::builder()
                .title("Пока нет")
                .subtitle("Нажмите «Привязать» рядом с телефоном на главной странице")
                .build();
            self.peers_group.add(&row);
            self.peer_rows.borrow_mut().push(row.upcast());
            return;
        }
        for peer in peers {
            let row = adw::ActionRow::builder().title(&peer.name).subtitle(format!("Ключ {}", peer.id_hex())).build();
            row.add_prefix(&gtk::Image::from_icon_name("phone-symbolic"));
            let unpair = gtk::Button::builder().label("Отвязать").valign(gtk::Align::Center).css_classes(["destructive-action"]).build();
            let ui = Rc::downgrade(self);
            unpair.connect_clicked(move |_| {
                let Some(ui) = ui.upgrade() else { return };
                if let Err(e) = crypto::remove_peer(&peer.public) {
                    ui.add_log(&format!("Не отвязан: {e}"));
                    return;
                }
                ui.add_log(&format!("Отвязан {}", peer.name));
                ui.toast(&format!("«{}» отвязан", peer.name));
                ui.refresh_peers();
                ui.refresh_buttons();
            });
            row.add_suffix(&unpair);
            self.peers_group.add(&row);
            self.peer_rows.borrow_mut().push(row.upcast());
        }
    }

    fn on_found(self: &Rc<Self>, found: Found) {
        match found {
            Found::Added { name, addr, id } => {
                let known = self.found.borrow().contains_key(&name);
                if known {
                    if let Some(d) = self.found.borrow_mut().get_mut(&name) {
                        d.addr = addr;
                        if id.is_some() {
                            d.id = id;
                        }
                    }
                    self.refresh_buttons();
                    if self.active.borrow().is_none() {
                        self.maybe_autoconnect(&name);
                    }
                    return;
                }
                let row = adw::ActionRow::builder().title(&name).build();
                row.add_prefix(&gtk::Image::from_icon_name("phone-symbolic"));
                let button = gtk::Button::builder().valign(gtk::Align::Center).build();
                row.add_suffix(&button);
                let ui = Rc::downgrade(self);
                let n = name.clone();
                button.connect_clicked(move |_| {
                    if let Some(ui) = ui.upgrade() {
                        ui.on_button(&n);
                    }
                });
                self.devices.append(&row);
                self.add_log(&format!("Найден телефон {name} ({addr})"));
                self.found.borrow_mut().insert(name.clone(), Device { addr, id, row, button });
                self.refresh_buttons();
                if std::env::var_os("WS_AUTOCONNECT").is_some() || self.active.borrow().is_none() {
                    self.maybe_autoconnect(&name);
                }
            }
            Found::Removed { name } => {
                // Телефон закрыл показ: в следующий раз снова подключаемся сами.
                self.paused.borrow_mut().remove(&name);
                let is_active = self.active.borrow().as_ref().is_some_and(|(a, _)| *a == name);
                if is_active {
                    return;
                }
                if let Some(d) = self.found.borrow_mut().remove(&name) {
                    self.devices.remove(&d.row);
                }
                self.refresh_buttons();
            }
        }
    }

    fn on_event(self: &Rc<Self>, event: Event) {
        let name = self.active.borrow().as_ref().map(|(n, _)| n.clone()).unwrap_or_default();
        match event {
            Event::Calling => self.show_state(Look::Busy, "Подключаюсь", &name),
            Event::Connected => {
                self.retry_secs.set(3);
                self.show_state(Look::Live, "Показываю экран", &name);
            }
            Event::Log(text) => self.add_log(&text),
            Event::Stats(s) => {
                self.subtitle.set_label(&format!("{name} · {:.0} кадр/с · {:.2} Мбит/с", s.fps, s.mbps));
            }
            Event::Stopped(reason) => {
                *self.active.borrow_mut() = None;
                self.refresh_buttons();
                self.add_log(&format!("Сеанс закончен: {reason}"));
                self.show_state(Look::Idle, "Готов к показу", &format!("Последний сеанс: {reason}"));
                if self.stopped_here.get() || reason.contains("закончил") {
                    // Отключили здесь или на телефоне: ждём, пока телефон снова откроет показ.
                    self.paused.borrow_mut().insert(name);
                } else if !name.is_empty() {
                    // Обрыв: телефон, возможно, ещё ждёт. Повторяем, с каждой неудачей реже.
                    let secs = self.retry_secs.get().clamp(3, 60);
                    self.retry_secs.set((secs * 2).min(60));
                    let ui = Rc::downgrade(self);
                    glib::timeout_add_local_once(Duration::from_secs(secs as u64), move || {
                        if let Some(ui) = ui.upgrade()
                            && ui.active.borrow().is_none()
                        {
                            ui.maybe_autoconnect(&name);
                        }
                    });
                }
            }
        }
    }
}

pub fn run() -> glib::ExitCode {
    // Снимок окна для проверки - отдельным экземпляром, даже если приложение уже запущено.
    let flags = if std::env::var_os("WS_GUI_SNAPSHOT").is_some() { gtk::gio::ApplicationFlags::NON_UNIQUE } else { Default::default() };
    let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
    app.connect_activate(|app| {
        // Повторный запуск просто показывает уже открытое окно.
        if let Some(window) = app.active_window() {
            window.present();
            return;
        }
        build(app);
    });
    app.run_with_args::<&str>(&[])
}

fn build(app: &adw::Application) {
    // Приложение живёт и без окна: в панели.
    std::mem::forget(app.hold());
    gtk::Window::set_default_icon_name(APP_ID);
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    // Главная страница: состояние и телефоны.
    let hero_icon = gtk::Image::builder().icon_name("video-display-symbolic").pixel_size(48).hexpand(true).vexpand(true).build();
    // Круг постоянного размера: не растягивается вслед за значком внутри.
    let hero = gtk::Box::builder()
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .vexpand(false)
        .width_request(104)
        .height_request(104)
        .css_classes(["hero"])
        .build();
    hero.append(&hero_icon);
    let title = gtk::Label::builder().label("Готов к показу").css_classes(["hero-title"]).build();
    let subtitle = gtk::Label::builder()
        .label("Откройте Window Share на телефоне и нажмите «Подключиться»")
        .wrap(true)
        .justify(gtk::Justification::Center)
        .css_classes(["dim-label"])
        .build();
    let devices = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    let searching = adw::ActionRow::builder()
        .title("Ищу телефоны в сети")
        .subtitle("Телефон появится здесь, когда на нём открыт экран показа")
        .build();
    searching.add_prefix(&adw::Spinner::new());
    devices.append(&searching);
    let manual = adw::EntryRow::builder().title("Адрес телефона вручную").show_apply_button(true).build();
    let manual_list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    manual_list.append(&manual);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(28)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();
    content.append(&hero);
    content.append(&title);
    content.append(&subtitle);
    let heading = gtk::Label::builder().label("Телефоны").xalign(0.0).margin_top(18).css_classes(["heading"]).build();
    content.append(&heading);
    content.append(&devices);
    content.append(&manual_list);
    let clamp = adw::Clamp::builder().maximum_size(460).child(&content).build();
    let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build();
    let settings_button = gtk::Button::builder().icon_name("emblem-system-symbolic").tooltip_text("Настройки").build();
    let header = adw::HeaderBar::new();
    header.pack_end(&settings_button);
    let main_view = adw::ToolbarView::new();
    main_view.add_top_bar(&header);
    main_view.set_content(Some(&scroller));
    let main_page = adw::NavigationPage::builder().title("Window Share").child(&main_view).build();

    // Страница настроек и журнал.
    let config = Config::load();
    let autoconnect = adw::SwitchRow::builder()
        .title("Подключаться самому")
        .subtitle("Как только привязанный телефон откроет экран показа")
        .active(config.autoconnect)
        .build();
    let peers_group = adw::PreferencesGroup::builder()
        .title("Привязанные телефоны")
        .description("Ноутбук пускает только их: каждый сеанс начинается с проверки ключей и шифруется")
        .build();
    let connect_group = adw::PreferencesGroup::builder().title("Подключение").build();
    connect_group.add(&autoconnect);
    let h265 = adw::SwitchRow::builder().title("H.265").subtitle("На треть меньше трафика при той же чёткости").active(config.h265).build();
    let bitrates = [4000u32, 8000, 12000, 20000];
    let bitrate = adw::ComboRow::builder()
        .title("Наибольший битрейт")
        .model(&gtk::StringList::new(&["4 Мбит/с", "8 Мбит/с", "12 Мбит/с", "20 Мбит/с"]))
        .selected(bitrates.iter().position(|&b| b == config.bitrate_kbps).unwrap_or(2) as u32)
        .build();
    let autostart = adw::SwitchRow::builder().title("Запускать при входе в систему").active(autostart_path().exists()).build();
    let show_group = adw::PreferencesGroup::builder().title("Показ").build();
    show_group.add(&h265);
    show_group.add(&bitrate);
    let system_group = adw::PreferencesGroup::builder().title("Система").build();
    system_group.add(&autostart);
    let log = gtk::Label::builder().xalign(0.0).wrap(true).selectable(true).css_classes(["caption", "monospace"]).build();
    let log_group = adw::PreferencesGroup::builder().title("Журнал").build();
    log_group.add(&log);
    let prefs = adw::PreferencesPage::new();
    prefs.add(&peers_group);
    prefs.add(&connect_group);
    prefs.add(&show_group);
    prefs.add(&system_group);
    prefs.add(&log_group);
    let settings_view = adw::ToolbarView::new();
    settings_view.add_top_bar(&adw::HeaderBar::new());
    settings_view.set_content(Some(&prefs));
    let settings_page = adw::NavigationPage::builder().title("Настройки").child(&settings_view).build();

    let nav = adw::NavigationView::new();
    nav.add(&main_page);
    settings_button.connect_clicked({
        let nav = nav.clone();
        let settings_page = settings_page.clone();
        move |_| nav.push(&settings_page)
    });
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&nav));
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Window Share")
        .default_width(440)
        .default_height(640)
        .hide_on_close(true)
        .content(&toasts)
        .build();

    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayAction>();
    let tray = AppTray { status: "Готов к показу".into(), connected: false, tx: tray_tx }.spawn().ok();
    let (event_tx, event_rx) = async_channel::unbounded::<Event>();
    let ui = Rc::new(Ui {
        window: window.clone(),
        toasts,
        hero,
        hero_icon,
        title,
        subtitle,
        devices,
        searching,
        found: RefCell::new(BTreeMap::new()),
        active: RefCell::new(None),
        paused: RefCell::new(HashSet::new()),
        stopped_here: Cell::new(false),
        retry_secs: Cell::new(3),
        pairing: RefCell::new(None),
        look: RefCell::new(Look::Idle),
        log,
        lines: RefCell::new(VecDeque::new()),
        config: RefCell::new(config),
        peers_group,
        peer_rows: RefCell::new(Vec::new()),
        tray,
        events: event_tx,
    });
    ui.add_log("Приложение запущено");
    match crypto::Identity::load_or_create() {
        Ok(me) => ui.add_log(&format!("Ключ ноутбука {}", crypto::hex(&me.id()))),
        Err(e) => ui.add_log(&format!("Нет ключа ноутбука: {e:#}")),
    }
    ui.refresh_peers();
    // Автозапуск уже включён: обновить запись (путь к программе, запуск свёрнутым в панель).
    if autostart_path().exists() && std::env::var_os("WS_GUI_SNAPSHOT").is_none() {
        let _ = set_autostart(true);
    }

    autoconnect.connect_active_notify({
        let ui = ui.clone();
        move |row| {
            ui.config.borrow_mut().autoconnect = row.is_active();
            ui.config.borrow().save();
        }
    });
    h265.connect_active_notify({
        let ui = ui.clone();
        move |row| {
            ui.config.borrow_mut().h265 = row.is_active();
            ui.config.borrow().save();
        }
    });
    bitrate.connect_selected_notify({
        let ui = ui.clone();
        move |row| {
            ui.config.borrow_mut().bitrate_kbps = bitrates[row.selected() as usize % bitrates.len()];
            ui.config.borrow().save();
        }
    });
    autostart.connect_active_notify({
        let ui = ui.clone();
        move |row| match set_autostart(row.is_active()) {
            Ok(()) => ui.add_log(if row.is_active() { "Автозапуск включён" } else { "Автозапуск выключен" }),
            Err(e) => ui.add_log(&format!("Автозапуск не изменился: {e}")),
        }
    });
    manual.connect_apply({
        let ui = ui.clone();
        move |row| {
            let text = row.text().trim().to_string();
            let addr = if text.contains(':') { text.clone() } else { format!("{text}:8791") };
            match addr.parse::<SocketAddr>() {
                // Привязка сама узнаёт уже привязанный телефон и сразу начинает показ.
                Ok(addr) => ui.pair(&text, addr),
                Err(_) => ui.add_log(&format!("Не понял адрес «{text}»")),
            }
        }
    });

    // Поиск телефонов в сети (Avahi) - в отдельном потоке.
    let (found_tx, found_rx) = async_channel::unbounded::<Found>();
    std::thread::spawn(move || {
        if let Err(e) = discovery::watch(|f| found_tx.send_blocking(f).is_ok()) {
            eprintln!("Поиск телефонов не работает: {e:#}");
        }
    });
    glib::spawn_future_local({
        let ui = ui.clone();
        async move {
            while let Ok(f) = found_rx.recv().await {
                ui.on_found(f);
            }
        }
    });
    glib::spawn_future_local({
        let ui = ui.clone();
        async move {
            while let Ok(e) = event_rx.recv().await {
                ui.on_event(e);
            }
        }
    });
    glib::spawn_future_local({
        let ui = ui.clone();
        let window = window.clone();
        let app = app.clone();
        async move {
            while let Ok(action) = tray_rx.recv().await {
                match action {
                    TrayAction::Show => window.present(),
                    TrayAction::Disconnect => ui.stop(),
                    TrayAction::Quit => {
                        ui.stop();
                        app.quit();
                    }
                }
            }
        }
    });

    // Программу пересобрали (`install.sh`): перезапускаемся сами, когда нет сеанса и привязки.
    glib::timeout_add_seconds_local(5, {
        let ui = ui.clone();
        let window = window.clone();
        move || {
            if ui.active.borrow().is_some() || ui.pairing.borrow().is_some() {
                return glib::ControlFlow::Continue;
            }
            if let Some(path) = updated_binary() {
                use std::os::unix::process::CommandExt;
                let mut cmd = std::process::Command::new(&path);
                if !window.is_visible() {
                    cmd.arg("--background");
                }
                let err = cmd.exec();
                ui.add_log(&format!("Не перезапустился после обновления: {err}"));
            }
            glib::ControlFlow::Continue
        }
    });

    if !std::env::args().any(|a| a == "--background") {
        window.present();
    }

    // WS_GUI_SNAPSHOT=путь.png: через WS_GUI_SNAPSHOT_MS (по умолчанию 1500) рисует окно в картинку
    // и закрывает приложение. Для проверки вида окна без снимка всего экрана.
    // WS_GUI_SNAPSHOT_PAGE=settings - страница настроек, pairing - окно привязки с примером кода.
    if let Ok(path) = std::env::var("WS_GUI_SNAPSHOT") {
        let page = std::env::var("WS_GUI_SNAPSHOT_PAGE").unwrap_or_default();
        let mut target: gtk::Widget = window.clone().upcast();
        if page == "settings" {
            nav.push(&settings_page);
        } else if page == "pairing" {
            let d = PairDialog::new("Rizo");
            d.show_code("123 456");
            d.note.set_label("На телефоне подтвердили");
            d.note.set_visible(true);
            d.dialog.present(Some(&window));
            target = d.dialog.clone().upcast();
            std::mem::forget(d);
        }
        let delay = std::env::var("WS_GUI_SNAPSHOT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
        let window = window.clone();
        let app = app.clone();
        let ui = ui.clone();
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let (w, h) = (target.width() as f64, target.height() as f64);
            let paintable = gtk::WidgetPaintable::new(Some(&target));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, w, h);
            if let (Some(node), Some(native)) = (snapshot.to_node(), window.native())
                && let Some(renderer) = native.renderer()
            {
                let _ = renderer.render_texture(&node, None).save_to_png(&path);
            }
            ui.stop();
            glib::timeout_add_local_once(Duration::from_millis(600), move || app.quit());
        });
    }
}
