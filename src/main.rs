#![windows_subsystem = "windows"]

mod advanced;
mod hid;
mod i18n;
mod keycodes;
mod keymap;
mod lighting;
mod macros;
mod performance;
mod settings;
mod update;
mod win;

use hidapi::{HidDevice, HidError};
use i18n::{fill, tr};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{CloseRequestResponse, ComponentHandle, LogicalSize, ModelRc, PhysicalPosition, SharedString, Timer, VecModel, invoke_from_event_loop};
use std::{cell::{Cell, RefCell}, sync::{OnceLock, mpsc}, time::{Duration, Instant}};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use windows_sys::Win32::Foundation::HWND;

slint::slint! {
    export { I18n } from "../ui/i18n.slint";
    export { Widget } from "../ui/widget.slint";
    export { Board, Key, KeycodeData, Keycode } from "../ui/keyboard.slint";
    export { PerformanceData } from "../ui/performance.slint";
    export { KeymapData } from "../ui/keymap.slint";
    export { AdvancedData } from "../ui/advanced.slint";
    export { LightingData } from "../ui/lighting.slint";
    export { MacrosData } from "../ui/macros.slint";
    export { SettingsData } from "../ui/settings.slint";
    export { UpdateData } from "../ui/update.slint";
}

const COMPACT: (i32, i32) = (300, 220);
const EXPANDED: (i32, i32) = (1000, 700);

enum Job {
    /// 有 HID 设备插拔；连续的通知会合并，且不打断正在编辑的页面
    Hotplug,
    /// 只更新状态，不打断正在编辑的页面
    Sync,
    Refresh,
    Switch(u8),
    Run(Box<dyn FnOnce() + Send>),
}

thread_local! {
    static WIDGET: RefCell<Option<Widget>> = const { RefCell::new(None) };
    static KEYS: RefCell<Vec<hid::Key>> = const { RefCell::new(Vec::new()) };
    static PROFILES: RefCell<Option<ProfileMenu>> = const { RefCell::new(None) };
    /// 小窗上次因失去焦点而关闭的时间
    static BLURRED: Cell<Option<Instant>> = const { Cell::new(None) };
}
static JOBS: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

/// 托盘菜单顶部的配置列表。
struct ProfileMenu {
    menu: Menu,
    names: Vec<String>,
    active: u8,
    items: Vec<CheckMenuItem>,
}

impl ProfileMenu {
    /// `names` 为空表示没有连接键盘。
    fn update(&mut self, names: &[String], active: u8) {
        if self.names != names || self.items.is_empty() {
            for item in self.items.drain(..) {
                let _ = self.menu.remove(&item);
            }
            self.items = names
                .iter()
                .enumerate()
                // 菜单文字里的单个 & 表示快捷键
                .map(|(i, name)| CheckMenuItem::with_id(format!("profile{i}"), name.replace('&', "&&"), true, false, None))
                .collect();
            if names.is_empty() {
                self.items.push(CheckMenuItem::new(tr("未连接键盘"), false, false, None));
            }
            for (i, item) in self.items.iter().enumerate() {
                let _ = self.menu.insert(item, i);
            }
            self.names = names.to_vec();
        }
        self.active = active;
        self.mark();
    }

    fn mark(&self) {
        for (i, item) in self.items.iter().enumerate() {
            item.set_checked(!self.names.is_empty() && i == self.active as usize);
        }
    }
}

fn hwnd(widget: &Widget) -> Option<HWND> {
    match widget.window().window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
        _ => None,
    }
}

fn with_widget(f: impl FnOnce(&Widget) + Send + 'static) {
    let _ = invoke_from_event_loop(move || WIDGET.with_borrow(|w| if let Some(w) = w { f(w) }));
}

/// 在独立线程读写键盘，避免设备无响应时卡住界面。
fn send(job: Job) {
    let tx = JOBS.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(mut job) = rx.recv() {
                if let Job::Hotplug = job {
                    std::thread::sleep(Duration::from_millis(300));
                    while let Job::Hotplug = job {
                        let Ok(next) = rx.try_recv() else { break };
                        job = next;
                    }
                }
                let quiet = matches!(job, Job::Hotplug | Job::Sync);
                let result = match job {
                    Job::Run(work) => {
                        work();
                        continue;
                    }
                    Job::Switch(index) => hid::switch_profile(index),
                    Job::Hotplug | Job::Sync | Job::Refresh => hid::read_status(),
                };
                let _ = invoke_from_event_loop(move || {
                    if let Ok(status) = &result {
                        let (names, active) = status.as_ref().map_or((&[][..], 0), |s| (&s.profiles, s.active));
                        PROFILES.with_borrow_mut(|p| if let Some(p) = p { p.update(names, active) });
                    }
                    WIDGET.with_borrow(|w| if let Some(w) = w { show_status(w, result.map_err(|e| e.to_string()), quiet) });
                });
            }
        });
        tx
    });
    let _ = tx.send(job);
}

/// 在设备线程执行 `work`，再回到界面线程执行 `done`。失败时已显示原因，`done` 收到 `None`，应把界面恢复成改动前的值。
pub fn run<T: Send + 'static>(
    work: impl FnOnce(&HidDevice) -> Result<T, HidError> + Send + 'static,
    done: impl FnOnce(&Widget, Option<T>) + Send + 'static,
) {
    send(Job::Run(Box::new(move || {
        let result = hid::with_device(|dev, _| work(dev));
        with_widget(move |w| {
            let (value, error) = match result {
                Ok(Some(v)) => (Some(v), String::new()),
                Ok(None) => (None, tr("键盘已断开").into()),
                Err(e) => (None, e.to_string()),
            };
            w.set_error(error.into());
            done(w, value);
        });
    })));
}

fn switch_profile(index: u8) {
    with_widget(move |w| w.set_pending(index.into()));
    send(Job::Switch(index));
}

/// 重新读取标题栏、键盘布局和当前页。
pub fn refresh() {
    send(Job::Refresh);
}

/// 当前键盘的按键，下标与界面上的 `Board.keys` 一致。只能在界面线程调用。
pub fn keys() -> Vec<hid::Key> {
    KEYS.with_borrow(Vec::clone)
}

pub fn model<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from_iter(items))
}

fn load_page(w: &Widget) {
    if !w.get_expanded() || !w.get_connected() {
        return;
    }
    match w.get_page() {
        1 => performance::load(),
        2 => keymap::load(),
        3 => advanced::load(),
        4 => lighting::load(),
        5 => macros::load(),
        6 => settings::load(),
        _ => {}
    }
}

fn show_status(w: &Widget, result: Result<Option<hid::Status>, String>, quiet: bool) {
    let blank = || hid::Status { firmware: "—".into(), rate: "—".into(), light: "—".into(), ..Default::default() };
    let (connected, detail, s) = match result {
        Ok(Some(s)) => (true, fill("固件 {}", &[&s.firmware]), s),
        Ok(None) => (false, tr("插入后自动识别").into(), hid::Status { name: tr("未连接键盘").into(), ..blank() }),
        Err(e) => (false, e, hid::Status { name: tr("通信失败").into(), ..blank() }),
    };
    let reload = !quiet || !w.get_connected();
    w.set_connected(connected);
    w.set_name(s.name.into());
    w.set_detail(detail.into());
    w.set_profiles(model(s.profiles.into_iter().map(SharedString::from)));
    w.set_active(s.active.into());
    w.set_pending(-1);
    w.set_firmware(s.firmware.into());
    w.set_rate(s.rate.into());
    w.set_light(s.light.into());
    if reload || !connected {
        w.set_error("".into());
        w.global::<Board>().set_keys(model(s.keys.iter().map(|k| Key {
            row: k.row.into(),
            col: k.col.into(),
            x: k.x,
            y: k.y,
            w: k.w,
            label: keycodes::name(k.code).into(),
        })));
        KEYS.set(s.keys);
        load_page(w);
    }
}

fn open() {
    if WIDGET.with_borrow(|w| w.as_ref().and_then(hwnd).map(win::bring_to_front).is_some()) {
        return send(Job::Hotplug); // 不打断正在编辑的内容
    }
    let widget = Widget::new().expect("无法创建窗口");
    i18n::bind(&widget);
    widget.on_refresh(refresh);
    widget.on_page_opened(|| with_widget(load_page));
    keycodes::bind(&widget);
    performance::bind(&widget);
    keymap::bind(&widget);
    advanced::bind(&widget);
    lighting::bind(&widget);
    macros::bind(&widget);
    settings::bind(&widget);
    update::bind(&widget);
    widget.on_dismiss(close);
    widget.on_drag(|| with_widget(|w| if let Some(h) = hwnd(w) { win::drag(h) }));
    widget.window().on_close_requested(|| { close(); CloseRequestResponse::KeepWindowShown });
    widget.window().on_winit_window_event(|_, event| {
        if let WindowEvent::Focused(false) = event {
            with_widget(|w| if !w.get_expanded() {
                BLURRED.set(Some(Instant::now()));
                close();
            });
        }
        EventResult::Propagate
    });
    widget.on_switch_profile(|index| switch_profile(index as u8));
    widget.on_toggle_size(|| with_widget(|w| {
        let expanded = !w.get_expanded();
        w.set_expanded(expanded);
        load_page(w);
        let (width, height) = if expanded { EXPANDED } else { COMPACT };
        if let Some(h) = hwnd(w) { win::resize_anchored(h, width, height) }
    }));
    let (x, y) = win::corner_position(COMPACT.0, COMPACT.1);
    widget.window().set_size(LogicalSize::new(COMPACT.0 as f32, COMPACT.1 as f32));
    widget.window().set_position(PhysicalPosition::new(x, y));
    widget.show().expect("无法显示窗口");
    WIDGET.set(Some(widget));
    style_when_ready();
    refresh();
}

/// 原生窗口在事件循环空闲时才创建，句柄就绪前每毫秒重试。
fn style_when_ready() {
    Timer::single_shot(Duration::from_millis(1), || {
        WIDGET.with_borrow(|w| match w.as_ref().map(hwnd) {
            Some(Some(h)) => win::style_widget(h),
            Some(None) => style_when_ready(),
            None => {}
        })
    });
}

/// 销毁窗口以释放界面内存。延后执行，因为调用方就在窗口自己的回调里。
fn close() {
    let _ = invoke_from_event_loop(|| if let Some(w) = WIDGET.take() { let _ = w.hide(); });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    update::finish();
    if !win::single_instance(|| { let _ = invoke_from_event_loop(open); }) {
        return Ok(());
    }
    let autostart = CheckMenuItem::with_id("autostart", tr("开机自启"), true, win::autostart_enabled(), None);
    let menu = Menu::with_items(&[
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("open", tr("打开"), true, None),
        &autostart,
        &MenuItem::with_id("quit", tr("退出"), true, None),
    ])?;
    thread_local!(static AUTOSTART: RefCell<Option<CheckMenuItem>> = const { RefCell::new(None) });
    AUTOSTART.set(Some(autostart));
    let mut profiles = ProfileMenu { menu: menu.clone(), names: Vec::new(), active: 0, items: Vec::new() };
    profiles.update(&[], 0);
    PROFILES.set(Some(profiles));
    MenuEvent::set_event_handler(Some(|e: MenuEvent| {
        let _ = invoke_from_event_loop(move || match e.id.as_ref() {
            "open" => open(),
            "quit" => { let _ = slint::quit_event_loop(); }
            id if id.starts_with("profile") => {
                // 点击时系统会自动翻转勾选，先恢复，切换成功后再更新
                PROFILES.with_borrow(|p| if let Some(p) = p { p.mark() });
                if let Ok(index) = id["profile".len()..].parse() { switch_profile(index) }
            }
            _ => {
                let _ = win::set_autostart(!win::autostart_enabled());
                // 以注册表为准，写入失败时勾选状态不会骗人
                AUTOSTART.with_borrow(|i| if let Some(i) = i { i.set_checked(win::autostart_enabled()) });
            }
        });
    }));
    TrayIconEvent::set_event_handler(Some(|e| match e {
        TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } => {
            let _ = invoke_from_event_loop(|| {
                // 按下图标已让小窗失去焦点而关闭，这次点击就是要关掉它
                if BLURRED.take().is_none_or(|t| t.elapsed() > Duration::from_millis(400)) { open() }
            });
        }
        // 配置可能在键盘上切换过，赶在菜单弹出前更新勾选
        TrayIconEvent::Enter { .. } | TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Down, .. } => send(Job::Sync),
        _ => {}
    }));
    let _tray = TrayIconBuilder::new()
        .with_icon(Icon::from_resource(1, Some((32, 32)))?)
        .with_tooltip("Sparklink")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()?;
    win::on_hid_change(|| send(Job::Hotplug));
    if !std::env::args().any(|a| a == "--tray") {
        open();
    } else {
        send(Job::Sync);
    }
    slint::run_event_loop_until_quit()?;
    WIDGET.take();
    Ok(())
}
