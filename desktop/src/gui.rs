//! Приложение на ноутбуке (GTK 4, libadwaita).
//!
//! Устроено по принципам Apple: на главном экране одно крупное состояние и найденные
//! телефоны (как выбор устройства в AirPlay), адрес вписывать не нужно. Настройки и журнал -
//! на отдельных страницах. Значок в верхней панели показывает состояние, меню у него:
//! «Открыть окно», «Отключить», «Выход». Закрытие окна не останавливает приложение.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adw::prelude::*;
use gtk::glib;
use gtk4 as gtk;
use ksni::blocking::TrayMethods;
use libadwaita as adw;

use crate::discovery::{self, Found};
use crate::p2b::{self, Event, Options};

const APP_ID: &str = "io.github.just05me.WindowShare";

const CSS: &str = "
.hero { border-radius: 999px; min-width: 104px; min-height: 104px; background-color: alpha(@window_fg_color, 0.07); }
.hero image { color: alpha(@window_fg_color, 0.5); }
.hero.busy { background-color: alpha(@accent_bg_color, 0.16); }
.hero.busy image { color: @accent_color; }
.hero.live { background-color: alpha(@success_bg_color, 0.18); }
.hero.live image { color: @success_color; }
.hero-title { font-size: 22pt; font-weight: 700; letter-spacing: -0.02em; }
";

// ---------- Настройки ----------

#[derive(Clone)]
struct Config {
    token: String,
    h265: bool,
    bitrate_kbps: u32,
}

fn config_path() -> PathBuf {
    glib::user_config_dir().join("window_share").join("config")
}

fn autostart_path() -> PathBuf {
    glib::user_config_dir().join("autostart").join("window-share.desktop")
}

impl Config {
    fn load() -> Self {
        let mut c = Config { token: String::new(), h265: false, bitrate_kbps: 12000 };
        if let Ok(text) = std::fs::read_to_string(config_path()) {
            for line in text.lines() {
                match line.split_once('=') {
                    Some(("token", v)) => c.token = v.trim().into(),
                    Some(("h265", v)) => c.h265 = v.trim() == "1",
                    Some(("bitrate_kbps", v)) => c.bitrate_kbps = v.trim().parse().unwrap_or(12000),
                    _ => {}
                }
            }
        }
        if c.token.len() != 6 {
            c.token = p2b::new_token().unwrap_or_else(|_| "000000".into());
        }
        c
    }

    fn save(&self) {
        let path = config_path();
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let text = format!("token={}\nh265={}\nbitrate_kbps={}\n", self.token, u8::from(self.h265), self.bitrate_kbps);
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
             Exec={}\nIcon={APP_ID}\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        ),
    )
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

// ---------- Окно ----------

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Idle,
    Busy,
    Live,
}

struct Device {
    addr: SocketAddr,
    row: adw::ActionRow,
    button: gtk::Button,
}

/// Всё, что меняется во время работы окна.
struct Ui {
    hero: gtk::Box,
    hero_icon: gtk::Image,
    title: gtk::Label,
    subtitle: gtk::Label,
    devices: gtk::ListBox,
    searching: adw::ActionRow,
    found: RefCell<BTreeMap<String, Device>>,
    /// Текущий сеанс: имя телефона и флаг остановки.
    active: RefCell<Option<(String, Arc<AtomicBool>)>>,
    look: RefCell<Look>,
    log: gtk::Label,
    lines: RefCell<VecDeque<String>>,
    config: RefCell<Config>,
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

    fn refresh_buttons(&self) {
        let active = self.active.borrow().as_ref().map(|(n, _)| n.clone());
        for (name, d) in self.found.borrow().iter() {
            let is_active = active.as_deref() == Some(name.as_str());
            d.button.set_label(if is_active { "Отключить" } else { "Показать" });
            d.button.set_css_classes(if is_active { &["destructive-action"] } else { &["suggested-action"] });
            d.button.set_sensitive(active.is_none() || is_active);
        }
        self.searching.set_visible(self.found.borrow().is_empty());
    }

    fn start(self: &Rc<Self>, name: &str, addr: SocketAddr) {
        if self.active.borrow().is_some() {
            return;
        }
        let c = self.config.borrow().clone();
        let opts = Options {
            phone: addr,
            token: c.token,
            bitrate_kbps: c.bitrate_kbps,
            h265: c.h265,
            fec: 0.15,
            measure: std::env::var_os("WS_MEASURE").is_some(),
        };
        let flag = Arc::new(AtomicBool::new(false));
        *self.active.borrow_mut() = Some((name.to_string(), flag.clone()));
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

    fn stop(&self) {
        if let Some((_, flag)) = self.active.borrow().as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn on_found(self: &Rc<Self>, found: Found) {
        match found {
            Found::Added { name, addr } => {
                if let Some(d) = self.found.borrow().get(&name) {
                    d.row.set_subtitle(&addr.ip().to_string());
                }
                if let Some(d) = self.found.borrow_mut().get_mut(&name) {
                    d.addr = addr;
                    return;
                }
                let row = adw::ActionRow::builder().title(&name).subtitle(addr.ip().to_string()).build();
                row.add_prefix(&gtk::Image::from_icon_name("phone-symbolic"));
                let button = gtk::Button::builder().label("Показать").valign(gtk::Align::Center).css_classes(["suggested-action"]).build();
                row.add_suffix(&button);
                let ui = Rc::downgrade(self);
                let n = name.clone();
                button.connect_clicked(move |_| {
                    let Some(ui) = ui.upgrade() else { return };
                    let active = ui.active.borrow().as_ref().map(|(a, _)| a.clone());
                    if active.as_deref() == Some(n.as_str()) {
                        ui.stop();
                    } else if let Some(addr) = ui.found.borrow().get(&n).map(|d| d.addr) {
                        ui.start(&n, addr);
                    }
                });
                self.devices.append(&row);
                self.add_log(&format!("Найден телефон {name} ({addr})"));
                self.found.borrow_mut().insert(name.clone(), Device { addr, row, button });
                self.refresh_buttons();
                if std::env::var_os("WS_AUTOCONNECT").is_some() {
                    self.start(&name, addr);
                }
            }
            Found::Removed { name } => {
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

    fn on_event(&self, event: Event) {
        let name = self.active.borrow().as_ref().map(|(n, _)| n.clone()).unwrap_or_default();
        match event {
            Event::Calling => self.show_state(Look::Busy, "Подключаюсь", &name),
            Event::Connected => self.show_state(Look::Live, "Показываю экран", &name),
            Event::Log(text) => self.add_log(&text),
            Event::Stats(s) => {
                self.subtitle.set_label(&format!("{name} · {:.0} кадр/с · {:.2} Мбит/с", s.fps, s.mbps));
            }
            Event::Stopped(reason) => {
                *self.active.borrow_mut() = None;
                self.refresh_buttons();
                self.add_log(&format!("Сеанс закончен: {reason}"));
                self.show_state(Look::Idle, "Готов к показу", &format!("Последний сеанс: {reason}"));
            }
        }
    }
}

pub fn run() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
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
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Window Share")
        .default_width(440)
        .default_height(640)
        .hide_on_close(true)
        .content(&nav)
        .build();

    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayAction>();
    let tray = AppTray { status: "Готов к показу".into(), connected: false, tx: tray_tx }.spawn().ok();
    let (event_tx, event_rx) = async_channel::unbounded::<Event>();
    let ui = Rc::new(Ui {
        hero,
        hero_icon,
        title,
        subtitle,
        devices,
        searching,
        found: RefCell::new(BTreeMap::new()),
        active: RefCell::new(None),
        look: RefCell::new(Look::Idle),
        log,
        lines: RefCell::new(VecDeque::new()),
        config: RefCell::new(config),
        tray,
        events: event_tx,
    });
    ui.add_log("Приложение запущено");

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
                Ok(addr) => ui.start(&text, addr),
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

    window.present();

    // WS_GUI_SNAPSHOT=путь.png: через WS_GUI_SNAPSHOT_MS (по умолчанию 1500) рисует окно в картинку
    // и закрывает приложение. Для проверки вида окна без снимка всего экрана.
    // WS_GUI_SNAPSHOT_PAGE=settings - снимок страницы настроек.
    if let Ok(path) = std::env::var("WS_GUI_SNAPSHOT") {
        if std::env::var("WS_GUI_SNAPSHOT_PAGE").as_deref() == Ok("settings") {
            nav.push(&settings_page);
        }
        let delay = std::env::var("WS_GUI_SNAPSHOT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
        let window = window.clone();
        let app = app.clone();
        let ui = ui.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(delay), move || {
            let (w, h) = (window.width() as f64, window.height() as f64);
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, w, h);
            if let (Some(node), Some(native)) = (snapshot.to_node(), window.native())
                && let Some(renderer) = native.renderer()
            {
                let _ = renderer.render_texture(&node, None).save_to_png(&path);
            }
            ui.stop();
            glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || app.quit());
        });
    }
}
