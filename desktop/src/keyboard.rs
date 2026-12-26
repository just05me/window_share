//! Печать текста и сочетаний клавиш с телефона через Mutter RemoteDesktop.
//!
//! Mutter печатает keysym, только если он есть в текущей раскладке GNOME: при русской
//! раскладке латиница не печатается, при английской - кириллица (проверено 2026-12-26).
//! Поэтому:
//! - буква или знак (`type_char`): ищем раскладку, в которой он есть (по картам xkbcommon),
//!   при необходимости переключаем раскладку сочетанием GNOME (обычно Super+Space)
//!   и ждём, пока GNOME запишет новую текущую раскладку в `mru-sources`;
//! - клавиша сочетания (`key`, например C в Ctrl+C): если знака нет в текущей раскладке,
//!   нажимаем клавишу по её коду. Программы понимают Ctrl+С в русской раскладке как Ctrl+C,
//!   раскладку для этого переключать не нужно.
//!
//! `SetKeymap` не вызываем: с неожиданными параметрами он роняет GNOME Shell.

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int, c_void};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use gtk4::gio;
use gtk4::gio::prelude::*;
use gtk4::glib;
use zbus::blocking::Connection;

use crate::mutter::RemoteDesktop;

pub const XK_BACKSPACE: u32 = 0xff08;
pub const XK_TAB: u32 = 0xff09;
pub const XK_RETURN: u32 = 0xff0d;
pub const XK_ESCAPE: u32 = 0xff1b;
pub const XK_SHIFT_L: u32 = 0xffe1;
pub const XK_CONTROL_L: u32 = 0xffe3;
pub const XK_ALT_L: u32 = 0xffe9;
pub const XK_SUPER_L: u32 = 0xffeb;
pub const XK_SPACE: u32 = 0x20;

#[repr(C)]
struct RuleNames {
    rules: *const c_char,
    model: *const c_char,
    layout: *const c_char,
    variant: *const c_char,
    options: *const c_char,
}

#[link(name = "xkbcommon")]
unsafe extern "C" {
    fn xkb_context_new(flags: c_int) -> *mut c_void;
    fn xkb_context_unref(context: *mut c_void);
    fn xkb_keymap_new_from_names(context: *mut c_void, names: *const RuleNames, flags: c_int) -> *mut c_void;
    fn xkb_keymap_unref(keymap: *mut c_void);
    fn xkb_keymap_min_keycode(keymap: *mut c_void) -> u32;
    fn xkb_keymap_max_keycode(keymap: *mut c_void) -> u32;
    fn xkb_keymap_num_levels_for_key(keymap: *mut c_void, key: u32, layout: u32) -> u32;
    fn xkb_keymap_key_get_syms_by_level(keymap: *mut c_void, key: u32, layout: u32, level: u32, syms: *mut *const u32) -> c_int;
    fn xkb_utf32_to_keysym(ucs: u32) -> u32;
    fn xkb_keysym_from_name(name: *const c_char, flags: c_int) -> u32;
}

/// keysym знака Unicode (0, если такого нет).
pub fn char_keysym(ch: char) -> u32 {
    match ch {
        '\n' | '\r' => XK_RETURN,
        '\t' => XK_TAB,
        _ => unsafe { xkb_utf32_to_keysym(ch as u32) },
    }
}

/// keysym по имени из xkbcommon, без учёта регистра: "Return", "a", "F5".
pub fn keysym_from_name(name: &str) -> u32 {
    let Ok(c) = CString::new(name) else { return 0 };
    // 1 = XKB_KEYSYM_CASE_INSENSITIVE
    unsafe { xkb_keysym_from_name(c.as_ptr(), 1) }
}

/// Служебные клавиши (Enter, стрелки, F1-F12, модификаторы, XF86) есть в любой раскладке.
fn is_special(keysym: u32) -> bool {
    (0xfd00..=0xffff).contains(&keysym) || keysym >= 0x1008_0000
}

/// Раскладка: на какой клавише (код evdev) и уровне (0 - без Shift, 1 - с Shift, 2 - AltGr) какой знак.
struct Layout {
    id: String,
    keys: HashMap<u32, (u32, u32)>,
}

impl Layout {
    /// `id` как в настройках GNOME: "us", "ru", "us+intl".
    fn load(id: &str) -> Option<Self> {
        let (layout, variant) = id.split_once('+').unwrap_or((id, ""));
        let layout = CString::new(layout).ok()?;
        let variant = CString::new(variant).ok()?;
        let names = RuleNames {
            rules: std::ptr::null(),
            model: std::ptr::null(),
            layout: layout.as_ptr(),
            variant: variant.as_ptr(),
            options: std::ptr::null(),
        };
        let mut keys = HashMap::new();
        unsafe {
            let ctx = xkb_context_new(0);
            if ctx.is_null() {
                return None;
            }
            let keymap = xkb_keymap_new_from_names(ctx, &names, 0);
            xkb_context_unref(ctx);
            if keymap.is_null() {
                return None;
            }
            // Тот же порядок, что у Mutter: коды по возрастанию, в коде уровни по возрастанию;
            // уровни выше AltGr Mutter нажимать не умеет.
            for code in xkb_keymap_min_keycode(keymap)..=xkb_keymap_max_keycode(keymap) {
                let levels = xkb_keymap_num_levels_for_key(keymap, code, 0).min(3);
                for level in 0..levels {
                    let mut syms: *const u32 = std::ptr::null();
                    let n = xkb_keymap_key_get_syms_by_level(keymap, code, 0, level, &mut syms);
                    for i in 0..n.max(0) as usize {
                        keys.entry(*syms.add(i)).or_insert((code.saturating_sub(8), level));
                    }
                }
            }
            xkb_keymap_unref(keymap);
        }
        Some(Self { id: id.to_string(), keys })
    }
}

/// Как нажата клавиша: отпускать надо тем же способом.
#[derive(Clone, Copy)]
enum Pressed {
    Keysym,
    Keycode { code: u32, shift: bool },
}

/// Сочетание GNOME для смены раскладки: модификаторы и клавиша.
struct SwitchKey {
    mods: Vec<u32>,
    key: u32,
}

pub struct Keyboard {
    layouts: Vec<Layout>,
    switch: SwitchKey,
    context: glib::MainContext,
    sources: Option<gio::Settings>,
    held: HashMap<u32, Pressed>,
}

fn settings(schema: &str) -> Option<gio::Settings> {
    gio::SettingsSchemaSource::default()?.lookup(schema, true)?;
    Some(gio::Settings::new(schema))
}

impl Keyboard {
    /// Создавать в том потоке, где будет печать: настройки GNOME читаются через цикл событий этого потока.
    pub fn new() -> Self {
        let context = glib::MainContext::new();
        let (sources, keybindings) = context
            .with_thread_default(|| (settings("org.gnome.desktop.input-sources"), settings("org.gnome.desktop.wm.keybindings")))
            .unwrap_or((None, None));
        let switch = keybindings
            .and_then(|k| k.strv("switch-input-source").first().and_then(|a| parse_accel(a)))
            .unwrap_or(SwitchKey { mods: vec![XK_SUPER_L], key: XK_SPACE });
        let mut kb = Self { layouts: Vec::new(), switch, context, sources, held: HashMap::new() };
        kb.layouts = kb.list("sources").iter().filter_map(|id| Layout::load(id)).collect();
        kb
    }

    /// Раскладки xkb из настроек GNOME: "sources" (все) или "mru-sources" (первая - текущая).
    fn list(&self, key: &str) -> Vec<String> {
        let Some(s) = &self.sources else { return Vec::new() };
        while self.context.iteration(false) {}
        s.value(key)
            .get::<Vec<(String, String)>>()
            .unwrap_or_default()
            .into_iter()
            .filter(|(kind, _)| kind == "xkb")
            .map(|(_, id)| id)
            .collect()
    }

    pub fn layout_ids(&self) -> Vec<String> {
        self.layouts.iter().map(|l| l.id.clone()).collect()
    }

    /// Текущая раскладка GNOME.
    pub fn current(&self) -> Option<String> {
        self.list("mru-sources").into_iter().next().or_else(|| self.layouts.first().map(|l| l.id.clone()))
    }

    fn in_current(&self, keysym: u32) -> bool {
        let Some(current) = self.current() else { return true };
        self.layouts.iter().find(|l| l.id == current).is_none_or(|l| l.keys.contains_key(&keysym))
    }

    /// Переключает раскладку GNOME на `target` его же сочетанием и ждёт, пока GNOME это запишет.
    fn switch_to(&self, rd: &RemoteDesktop, target: &str) -> Result<bool> {
        let mru = self.list("mru-sources");
        let Some(steps) = mru.iter().position(|s| s == target) else { return Ok(false) };
        if steps == 0 {
            return Ok(true);
        }
        for &m in &self.switch.mods {
            rd.keysym(m, true)?;
        }
        for _ in 0..steps {
            rd.keysym(self.switch.key, true)?;
            rd.keysym(self.switch.key, false)?;
        }
        for &m in self.switch.mods.iter().rev() {
            rd.keysym(m, false)?;
        }
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            if self.current().as_deref() == Some(target) {
                // Новая раскладка доходит до клавиатуры Mutter чуть позже записи в настройки.
                let settle = std::env::var("WS_SWITCH_SETTLE_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
                std::thread::sleep(Duration::from_millis(settle));
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(false)
    }

    /// Печатает букву или знак в любой из раскладок GNOME.
    pub fn type_char(&mut self, rd: &RemoteDesktop, ch: char) -> Result<()> {
        let keysym = char_keysym(ch);
        if keysym == 0 {
            return Ok(());
        }
        if !is_special(keysym) && !self.layouts.is_empty() && !self.in_current(keysym) {
            let Some(target) = self.layouts.iter().find(|l| l.keys.contains_key(&keysym)).map(|l| l.id.clone()) else {
                // Знака нет ни в одной раскладке (например, эмодзи): Mutter его не напечатает.
                eprintln!("знак {ch:?} не печатается: его нет в раскладках {:?}", self.layout_ids());
                return Ok(());
            };
            if !self.switch_to(rd, &target)? {
                eprintln!("раскладка не переключилась на {target}");
            }
        }
        rd.keysym(keysym, true)?;
        rd.keysym(keysym, false)?;
        Ok(())
    }

    /// Нажимает или отпускает клавишу по keysym: служебные клавиши и клавиши сочетаний.
    pub fn key(&mut self, rd: &RemoteDesktop, keysym: u32, pressed: bool) -> Result<()> {
        let how = if pressed {
            let how = if is_special(keysym) || self.layouts.is_empty() || self.in_current(keysym) {
                Pressed::Keysym
            } else if let Some(&(code, level)) = self.layouts.iter().find_map(|l| l.keys.get(&keysym)) {
                // Знак другой раскладки, например C в Ctrl+C при русской: та же клавиша по коду.
                Pressed::Keycode { code, shift: level == 1 }
            } else {
                Pressed::Keysym
            };
            self.held.insert(keysym, how);
            how
        } else {
            self.held.remove(&keysym).unwrap_or(Pressed::Keysym)
        };
        match how {
            Pressed::Keysym => rd.keysym(keysym, pressed),
            Pressed::Keycode { code, shift } => {
                if shift && pressed {
                    rd.keysym(XK_SHIFT_L, true)?;
                }
                rd.keycode(code, pressed)?;
                if shift && !pressed {
                    rd.keysym(XK_SHIFT_L, false)?;
                }
                Ok(())
            }
        }
    }

    /// Отпускает всё, что осталось нажатым (конец сеанса).
    pub fn release_all(&mut self, rd: &RemoteDesktop) {
        let held: Vec<u32> = self.held.keys().copied().collect();
        for keysym in held {
            let _ = self.key(rd, keysym, false);
        }
    }
}

/// Сочетание GTK вида "<Super>space" или "<Shift>Alt_L".
fn parse_accel(accel: &str) -> Option<SwitchKey> {
    let mut mods = Vec::new();
    let mut rest = accel;
    while let Some(stripped) = rest.strip_prefix('<') {
        let (name, tail) = stripped.split_once('>')?;
        mods.push(match name.to_ascii_lowercase().as_str() {
            "super" => XK_SUPER_L,
            "control" | "ctrl" | "primary" => XK_CONTROL_L,
            "alt" => XK_ALT_L,
            "shift" => XK_SHIFT_L,
            _ => return None,
        });
        rest = tail;
    }
    let key = keysym_from_name(rest);
    (key != 0).then_some(SwitchKey { mods, key })
}

/// Сочетание из строки вида "ctrl+a", "alt+tab", "enter": модификаторы и keysym клавиши.
pub fn parse_combo(text: &str) -> Option<(Vec<u32>, u32)> {
    let mut mods = Vec::new();
    let mut key = 0;
    for part in text.split('+') {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.push(XK_CONTROL_L),
            "alt" => mods.push(XK_ALT_L),
            "super" | "win" => mods.push(XK_SUPER_L),
            "shift" => mods.push(XK_SHIFT_L),
            "enter" => key = XK_RETURN,
            "esc" => key = XK_ESCAPE,
            "backspace" => key = XK_BACKSPACE,
            "space" => key = XK_SPACE,
            other => key = keysym_from_name(other),
        }
    }
    (key != 0).then_some((mods, key))
}

/// Команда `window-share type-test ТЕКСТ`: печатает текст через Mutter, как с телефона.
/// В фигурных скобках - сочетания: "{ctrl+a}", "{enter}". Только в проверочном сеансе
/// (`prototypes/p3_input/session.sh`), чтобы не печатать в окна рабочего сеанса.
pub fn type_test(text: &str) -> Result<()> {
    if std::env::var("WAYLAND_DISPLAY").as_deref() != Ok("wayland-wstest") && std::env::var_os("WS_TYPE_TEST_ANYWHERE").is_none() {
        bail!("запускайте в проверочном сеансе: prototypes/p3_input/session.sh run window-share type-test ...");
    }
    let conn = Connection::session()?;
    let rd = RemoteDesktop::input_only(&conn)?;
    rd.start_input()?;
    let mut kb = Keyboard::new();
    println!("раскладки {:?}, текущая {:?}", kb.layout_ids(), kb.current());
    let delay = std::env::var("WS_TYPE_TEST_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    std::thread::sleep(Duration::from_millis(delay));
    let started = Instant::now();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(inner) = rest.strip_prefix('{')
            && let Some((combo, tail)) = inner.split_once('}')
        {
            let (mods, key) = parse_combo(combo).ok_or_else(|| anyhow::anyhow!("не понял сочетание {combo}"))?;
            for &m in &mods {
                kb.key(&rd, m, true)?;
            }
            kb.key(&rd, key, true)?;
            kb.key(&rd, key, false)?;
            for &m in mods.iter().rev() {
                kb.key(&rd, m, false)?;
            }
            rest = tail;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        kb.type_char(&rd, ch)?;
        rest = &rest[ch.len_utf8()..];
    }
    println!("напечатано за {:.0} мс, раскладка теперь {:?}", started.elapsed().as_secs_f64() * 1000.0, kb.current());
    std::thread::sleep(Duration::from_millis(300));
    kb.release_all(&rd);
    rd.stop()?;
    Ok(())
}
