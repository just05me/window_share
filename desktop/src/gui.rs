//! Приложение на ноутбуке: значок в верхней панели и окно (GTK 4, libadwaita).
//!
//! Значок показывает состояние, по щелчку открывает окно. Меню: «Открыть окно»,
//! «Отключить», «Выход». Закрытие окна не останавливает приложение: оно ждёт в панели.
//! Показ экрана ведёт движок `p2b` в отдельном потоке.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adw::prelude::*;
use gtk4 as gtk;
use gtk::glib;
use ksni::blocking::TrayMethods;
use libadwaita as adw;

use crate::p2b::{self, Event, Options};

const APP_ID: &str = "io.github.just05me.WindowShare";

// ---------- Настройки ----------

#[derive(Clone)]
struct Config {
    phone: String,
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
        let mut c = Config { phone: String::new(), token: String::new(), h265: false, bitrate_kbps: 12000 };
        if let Ok(text) = std::fs::read_to_string(config_path()) {
            for line in text.lines() {
                match line.split_once('=') {
                    Some(("phone", v)) => c.phone = v.trim().into(),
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
        let text = format!(
            "phone={}\ntoken={}\nh265={}\nbitrate_kbps={}\n",
            self.phone,
            self.token,
            if self.h265 { 1 } else { 0 },
            self.bitrate_kbps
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
             Exec={}\nIcon=video-display\nX-GNOME-Autostart-enabled=true\n",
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
            StandardItem {
                label: format!("Состояние: {}", self.status),
                enabled: false,
                ..Default::default()
            }
            .into(),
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

pub fn run() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(|app| {
        // Повторный запуск приложения просто показывает уже открытое окно.
        if let Some(window) = app.active_window() {
            window.present();
            return;
        }
        build(app);
    });
    app.run_with_args::<&str>(&[])
}

fn row(title: &str, subtitle: &str) -> adw::ActionRow {
    adw::ActionRow::builder().title(title).subtitle(subtitle).subtitle_selectable(true).build()
}

fn build(app: &adw::Application) {
    // Приложение живёт и без окна: в панели.
    std::mem::forget(app.hold());
    let config = std::rc::Rc::new(std::cell::RefCell::new(Config::load()));

    let status_row = row("Телефон", "не подключён");
    let disconnect = gtk::Button::builder()
        .label("Отключить")
        .valign(gtk::Align::Center)
        .css_classes(["destructive-action"])
        .visible(false)
        .build();
    status_row.add_suffix(&disconnect);
    let state = adw::PreferencesGroup::builder().title("Состояние").build();
    state.add(&status_row);

    let phone = adw::EntryRow::builder().title("Адрес телефона в домашней сети").text(&config.borrow().phone).build();
    let token_row = row("Ключ сеанса", &config.borrow().token);
    let new_token = gtk::Button::builder().label("Новый").valign(gtk::Align::Center).build();
    token_row.add_suffix(&new_token);
    let start = gtk::Button::builder()
        .label("Показать экран")
        .halign(gtk::Align::End)
        .margin_top(12)
        .css_classes(["suggested-action", "pill"])
        .build();
    let connect = adw::PreferencesGroup::builder()
        .title("Подключение")
        .description(
            "На телефоне откройте Window Share и нажмите «Подключиться»: телефон покажет свой адрес. \
             Впишите его сюда и нажмите «Показать экран». Сеанс начинает ноутбук.",
        )
        .build();
    connect.add(&phone);
    connect.add(&token_row);
    connect.add(&start);

    let fps_row = row("Ноутбук отдаёт", "-");
    let phone_row = row("Телефон принял", "-");
    let input_row = row("Ввод с телефона", "-");
    let show = adw::PreferencesGroup::builder().title("Показ").build();
    show.add(&fps_row);
    show.add(&phone_row);
    show.add(&input_row);

    let autostart = adw::SwitchRow::builder()
        .title("Запускать при входе в систему")
        .active(autostart_path().exists())
        .build();
    let h265 = adw::SwitchRow::builder()
        .title("H.265")
        .subtitle("На треть меньше трафика при той же чёткости")
        .active(config.borrow().h265)
        .build();
    let bitrates = [4000u32, 8000, 12000, 20000];
    let bitrate = adw::ComboRow::builder()
        .title("Наибольший битрейт")
        .model(&gtk::StringList::new(&["4 Мбит/с", "8 Мбит/с", "12 Мбит/с", "20 Мбит/с"]))
        .selected(bitrates.iter().position(|&b| b == config.borrow().bitrate_kbps).unwrap_or(2) as u32)
        .build();
    let settings = adw::PreferencesGroup::builder().title("Настройки").build();
    settings.add(&autostart);
    settings.add(&h265);
    settings.add(&bitrate);

    let log = gtk::Label::builder().xalign(0.0).wrap(true).selectable(true).css_classes(["caption", "monospace"]).build();
    let log_group = adw::PreferencesGroup::builder().title("Журнал").build();
    log_group.add(&log);

    let page = adw::PreferencesPage::new();
    for g in [&state, &connect, &show, &settings, &log_group] {
        page.add(g);
    }
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Window Share")
        .default_width(480)
        .default_height(760)
        .hide_on_close(true)
        .content(&toolbar)
        .build();

    // Значок в панели.
    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayAction>();
    let tray = AppTray { status: "не подключён".into(), connected: false, tx: tray_tx }.spawn().ok();

    let lines = std::rc::Rc::new(std::cell::RefCell::new(std::collections::VecDeque::<String>::new()));
    let add_log = {
        let log = log.clone();
        let lines = lines.clone();
        move |text: &str| {
            let mut l = lines.borrow_mut();
            l.push_front(format!("{}  {text}", glib::DateTime::now_local().map(|t| t.format("%H:%M:%S").unwrap().to_string()).unwrap_or_default()));
            l.truncate(40);
            log.set_label(&l.iter().cloned().collect::<Vec<_>>().join("\n"));
        }
    };
    add_log("Приложение запущено");

    let stop: std::rc::Rc<std::cell::RefCell<Option<Arc<AtomicBool>>>> = Default::default();
    let (event_tx, event_rx) = async_channel::unbounded::<Event>();

    let set_status = {
        let status_row = status_row.clone();
        let disconnect = disconnect.clone();
        let start = start.clone();
        move |text: &str, active: bool| {
            status_row.set_subtitle(text);
            disconnect.set_visible(active);
            start.set_sensitive(!active);
            if let Some(t) = &tray {
                let text = text.to_string();
                t.update(move |tray: &mut AppTray| {
                    tray.status = text;
                    tray.connected = active;
                });
            }
        }
    };

    start.connect_clicked({
        let phone = phone.clone();
        let config = config.clone();
        let stop = stop.clone();
        let event_tx = event_tx.clone();
        let add_log = add_log.clone();
        let set_status = set_status.clone();
        let h265 = h265.clone();
        let bitrate = bitrate.clone();
        move |_| {
            let text = phone.text().trim().to_string();
            let addr = if text.contains(':') { text.clone() } else { format!("{text}:8791") };
            let Ok(addr) = addr.parse() else {
                add_log(&format!("Не понял адрес телефона: «{text}»"));
                return;
            };
            {
                let mut c = config.borrow_mut();
                c.phone = text;
                c.h265 = h265.is_active();
                c.bitrate_kbps = bitrates[bitrate.selected() as usize % bitrates.len()];
                c.save();
            }
            let c = config.borrow().clone();
            let opts = Options { phone: addr, token: c.token, bitrate_kbps: c.bitrate_kbps, h265: c.h265, fec: 0.15, measure: false };
            let flag = Arc::new(AtomicBool::new(false));
            *stop.borrow_mut() = Some(flag.clone());
            let tx = event_tx.clone();
            set_status("зову телефон", true);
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
    });

    let request_stop = {
        let stop = stop.clone();
        move || {
            if let Some(flag) = stop.borrow().as_ref() {
                flag.store(true, Ordering::Relaxed);
            }
        }
    };
    disconnect.connect_clicked({
        let request_stop = request_stop.clone();
        move |_| request_stop()
    });

    new_token.connect_clicked({
        let config = config.clone();
        let token_row = token_row.clone();
        move |_| {
            let mut c = config.borrow_mut();
            c.token = p2b::new_token().unwrap_or(c.token.clone());
            token_row.set_subtitle(&c.token);
            c.save();
        }
    });

    autostart.connect_active_notify({
        let add_log = add_log.clone();
        move |row| match set_autostart(row.is_active()) {
            Ok(()) => add_log(if row.is_active() { "Автозапуск включён" } else { "Автозапуск выключен" }),
            Err(e) => add_log(&format!("Автозапуск не изменился: {e}")),
        }
    });

    // События движка показа.
    glib::spawn_future_local({
        let add_log = add_log.clone();
        let set_status = set_status.clone();
        async move {
            while let Ok(event) = event_rx.recv().await {
                match event {
                    Event::Calling => set_status("зову телефон", true),
                    Event::Connected => set_status("показываю экран", true),
                    Event::Log(text) => add_log(&text),
                    Event::Stats(s) => {
                        fps_row.set_subtitle(&format!("{:.0} кадр/с, {:.2} Мбит/с, {:.0} пакетов/с", s.fps, s.mbps, s.packets_per_s));
                        phone_row.set_subtitle(&format!(
                            "кадров {}, восстановлено пакетов {}, потеряно кадров {}, декодирование {:.1} мс",
                            s.phone_frames, s.phone_recovered, s.phone_dropped, s.phone_decode_ms
                        ));
                        input_row.set_subtitle(&format!("движений {}, нажатий {}", s.moves, s.presses));
                    }
                    Event::Stopped(reason) => {
                        set_status(&format!("не подключён ({reason})"), false);
                        add_log(&format!("Сеанс закончен: {reason}"));
                    }
                }
            }
        }
    });

    // Команды из меню значка.
    glib::spawn_future_local({
        let window = window.clone();
        let app = app.clone();
        async move {
            while let Ok(action) = tray_rx.recv().await {
                match action {
                    TrayAction::Show => window.present(),
                    TrayAction::Disconnect => request_stop(),
                    TrayAction::Quit => {
                        request_stop();
                        app.quit();
                    }
                }
            }
        }
    });

    window.present();

    // WS_GUI_SNAPSHOT=путь.png: через секунду рисует окно в картинку и закрывает приложение.
    // Нужно для проверки вида окна без снимка всего экрана.
    if let Ok(path) = std::env::var("WS_GUI_SNAPSHOT") {
        let window = window.clone();
        let app = app.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            let (w, h) = (window.width() as f64, window.height() as f64);
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, w, h);
            if let (Some(node), Some(native)) = (snapshot.to_node(), window.native())
                && let Some(renderer) = native.renderer()
            {
                let _ = renderer.render_texture(&node, None).save_to_png(&path);
            }
            app.quit();
        });
    }
}
