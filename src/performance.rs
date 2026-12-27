//! 触发性能页：每键的触发行程、RT、死区，以及磁轴校准。
use crate::{PerfField, PerformanceData, WIDGET, Widget, hid, i18n::{fill, tr}, macros::sync};
use hidapi::{HidDevice, HidError};
use slint::{Color, Global, SharedString};
use std::{
    cell::RefCell,
    sync::{Once, atomic::{AtomicBool, Ordering::SeqCst}},
    time::{Duration, Instant},
};

type Packet = [u8; 64];

// 各字段在性能报文里的位置，除模式外都是 u16，单位 0.001 mm
const MODE: usize = 4;
const PRESS: usize = 5;
const RELEASE: usize = 7;
const RT_FIRST: usize = 9;
const RT_PRESS: usize = 11;
const RT_RELEASE: usize = 13;
const DEAD_PRESS: usize = 15;
const DEAD_RELEASE: usize = 17;
const CALIBRATED: usize = 20;
const RANGE: usize = 23;

const PRESETS: [&str; 5] = ["全选", "清空", "WASD", "字母", "数字"];

#[derive(Default)]
struct Page {
    keys: Vec<(u8, u8)>,
    data: Vec<Packet>,
    /// 按点选顺序排列，编辑区显示最后一个的值
    selected: Vec<usize>,
    precision: u16,
}

thread_local!(static PAGE: RefCell<Page> = RefCell::default());

fn get(r: &Packet, at: usize) -> u16 {
    if at == MODE { r[MODE].into() } else { u16::from_le_bytes([r[at], r[at + 1]]) }
}

/// 由读到的报文生成只改一个字段的写命令。
fn patch(r: &Packet, at: usize, value: u16) -> [u8; 27] {
    let mut cmd = [0; 27];
    cmd.copy_from_slice(&r[..27]);
    cmd[1] = 2;
    cmd[CALIBRATED] = 0; // 键盘自己维护
    if at == MODE {
        cmd[MODE] = value as u8;
    } else {
        cmd[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    if at == PRESS {
        cmd[RELEASE..RELEASE + 2].fill(0); // 网页始终写 0，由键盘决定；保留旧值可能比新的触发点还深
    }
    cmd
}

/// 释放行程和校准标志由键盘决定，不参与比较。
fn accepted(cmd: &[u8; 27], r: &Packet) -> bool {
    [MODE..RELEASE, RT_FIRST..CALIBRATED, CALIBRATED + 1..27].into_iter().all(|part| cmd[part.clone()] == r[part])
}

fn limits(at: usize, range: u16, precision: u16) -> (u16, u16) {
    match at {
        MODE => (0, 1),
        DEAD_PRESS | DEAD_RELEASE => (0, range.min(1000)),
        _ => (precision.max(1).min(range), range),
    }
}

/// 所选按键共同允许的最大行程；没有记录时与网页一样按 3.4 mm。
fn range<'a>(selected: impl IntoIterator<Item = &'a Packet>) -> u16 {
    selected.into_iter().map(|r| get(r, RANGE)).map(|v| if v == 0 { 3400 } else { v }).min().unwrap_or(3400)
}

/// 编辑区的内容：模式、行程、死区。
fn fields(selected: &[Packet], precision: u16) -> (i32, Vec<PerfField>, Vec<PerfField>) {
    let Some(last) = selected.last() else { return (-1, vec![], vec![]) };
    let mixed = |at| selected.iter().any(|r| get(r, at) != get(last, at));
    let range = range(selected);
    let field = |(at, label): (usize, &str)| {
        let (min, max) = limits(at, range, precision);
        PerfField { offset: at as i32, label: tr(label).into(), value: get(last, at).into(), min: min.into(), max: max.into(), mixed: mixed(at) }
    };
    let mode = if mixed(MODE) || last[MODE] > 1 { -1 } else { last[MODE].into() };
    let travel: &[(usize, &str)] = match mode {
        0 => &[(PRESS, "触发行程")],
        1 => &[(RT_FIRST, "首次触发行程"), (RT_PRESS, "按下灵敏度"), (RT_RELEASE, "抬起灵敏度")],
        _ => &[],
    };
    let dead = [(DEAD_PRESS, "初始按下死区"), (DEAD_RELEASE, "触底抬起死区")];
    (mode, travel.iter().copied().map(field).collect(), dead.map(field).to_vec())
}

fn note(r: &Packet) -> SharedString {
    let mm = |at| f32::from(get(r, at)) / 1000.0;
    if r[MODE] == 1 { format!("RT {}", mm(RT_FIRST)) } else { mm(PRESS).to_string() }.into()
}

fn show(w: &Widget) {
    PAGE.with_borrow(|p| {
        let ui = PerformanceData::get(w);
        let (mode, travel, dead) = fields(&p.selected.iter().map(|&i| p.data[i]).collect::<Vec<_>>(), p.precision);
        ui.set_total(p.keys.len() as i32);
        ui.set_count(p.selected.len() as i32);
        ui.set_mode(mode);
        // 原地更新，否则写入后滑块会丢失键盘焦点
        sync(&ui.get_travel(), travel);
        sync(&ui.get_dead(), dead);
        if !ui.get_calibrating() {
            sync(&ui.get_notes(), p.data.iter().map(note).collect());
            sync(&ui.get_tints(), vec![]);
        }
        sync(&ui.get_selected(), (0..p.keys.len()).map(|i| p.selected.contains(&i)).collect());
    });
}

/// 重建编辑区，让滑块和输入框丢掉没写成功的值。
fn reset(w: &Widget) {
    let ui = PerformanceData::get(w);
    ui.set_travel(crate::model([]));
    ui.set_dead(crate::model([]));
    show(w);
}

fn select(change: impl FnOnce(&mut Vec<usize>)) {
    PAGE.with_borrow_mut(|p| change(&mut p.selected));
    WIDGET.with_borrow(|w| if let Some(w) = w {
        PerformanceData::get(w).set_calibration_error("".into());
        show(w);
    });
}

fn preset(index: i32) {
    let wanted = |code: u16| match index {
        0 => true,
        2 => [0x1A, 0x04, 0x16, 0x07].contains(&code),
        3 => (0x04..=0x1D).contains(&code),
        4 => (0x1E..=0x27).contains(&code),
        _ => false,
    };
    let keys = crate::keys();
    let count = PAGE.with_borrow(|p| p.keys.len());
    select(|s| *s = (0..keys.len().min(count)).filter(|&i| wanted(keys[i].code)).collect());
}

fn write_key(dev: &HidDevice, (row, col): (u8, u8), at: usize, value: u16) -> Result<Packet, HidError> {
    let before = hid::query(dev, &[4, 1, row, col])?;
    if get(&before, at) == value {
        return Ok(before);
    }
    let cmd = patch(&before, at, value);
    hid::exchange(dev, &cmd, 4)?;
    hid::query(dev, &[4, 1, row, col]).and_then(|r| {
        if accepted(&cmd, &r) { Ok(r) } else { Err(hid::error(tr("键盘没有接受改动，请刷新后重试").into())) }
    })
}

fn edit(at: i32, value: i32) {
    let at = at as usize;
    if ![MODE, PRESS, RT_FIRST, RT_PRESS, RT_RELEASE, DEAD_PRESS, DEAD_RELEASE].contains(&at) {
        return;
    }
    let (keys, value) = PAGE.with_borrow(|p| {
        let (min, max) = limits(at, range(p.selected.iter().map(|&i| &p.data[i])), p.precision);
        (p.selected.iter().map(|&i| (i, p.keys[i])).collect::<Vec<_>>(), value.clamp(min.into(), max.into()) as u16)
    });
    crate::run(
        move |dev| {
            // 中途失败时前面的键已经写入，所以把已写的结果和错误一起带回
            let mut written = Vec::new();
            for (i, key) in keys {
                match write_key(dev, key, at, value) {
                    Ok(r) => written.push((i, key, r)),
                    Err(e) => return Ok((written, Some(e.to_string()))),
                }
            }
            Ok((written, None))
        },
        |w, result| {
            let (written, error) = result.unwrap_or_default();
            let failed = written.is_empty() || error.is_some();
            PAGE.with_borrow_mut(|p| for (i, key, r) in written {
                if p.keys.get(i) == Some(&key) { p.data[i] = r }
            });
            if let Some(e) = error { w.set_error(e.into()) }
            if failed { reset(w) } else { show(w) }
        },
    );
}

/// 通知校准循环结束
static STOP: AtomicBool = AtomicBool::new(false);
/// 键盘可能处于校准状态
static RUNNING: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> i32;
}

/// 从托盘退出时设备线程会被直接终止，先等它结束校准。
extern "C" fn finish_before_exit() {
    STOP.store(true, SeqCst);
    let start = Instant::now();
    while RUNNING.load(SeqCst) && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 占用设备线程直到 STOP；无论怎样退出循环，都会发送结束命令。
fn calibrate(dev: &HidDevice, keys: &[(u8, u8)]) -> Result<(), HidError> {
    RUNNING.store(true, SeqCst);
    let result = if STOP.load(SeqCst) { Ok(()) } else {
        let polled = poll(dev, keys);
        let ended = (0..3).any(|_| hid::query(dev, &[2, 6, 1]).is_ok());
        if ended { polled } else { Err(hid::error(tr("未能确认校准已结束。如果键盘无法打字，请重新插拔键盘。").into())) }
    };
    RUNNING.store(false, SeqCst);
    result
}

fn poll(dev: &HidDevice, keys: &[(u8, u8)]) -> Result<(), HidError> {
    hid::query(dev, &[2, 6, 0])?;
    let mut rows: Vec<u8> = keys.iter().map(|k| k.0).collect();
    rows.dedup();
    while !STOP.load(SeqCst) {
        let mut state = vec![(0, 0); keys.len()]; // 校准状态（2 为本次已校准）、当前行程
        for &row in &rows {
            let status = hid::query(dev, &[4, 3, 2, row])?;
            let travel = hid::query(dev, &[4, 3, 1, row])?;
            for (key, out) in keys.iter().zip(&mut state).filter(|(k, _)| k.0 == row) {
                let at = 4 + key.1 as usize * 2;
                *out = (get(&status, at), get(&travel, at));
            }
        }
        // 离开页面、缩小或关闭窗口后结束；界面线程已退出时也结束
        let sent = slint::invoke_from_event_loop(move || WIDGET.with_borrow(|w| match w {
            Some(w) if w.get_page() == 1 && w.get_expanded() => show_progress(w, &state),
            _ => STOP.store(true, SeqCst),
        }));
        if sent.is_err() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn show_progress(w: &Widget, state: &[(u16, u16)]) {
    let ui = PerformanceData::get(w);
    if !ui.get_calibrating() {
        return;
    }
    let done = |s: &(u16, u16)| s.0 == 2;
    ui.set_calibrated(state.iter().filter(|s| done(s)).count() as i32);
    sync(&ui.get_tints(), state.iter().map(|s| if done(s) { Color::from_argb_u8(120, 46, 204, 113) } else { Color::default() }).collect());
    sync(&ui.get_notes(), state.iter().map(|s| format!("{:.2}", f32::from(s.1) / 1000.0).into()).collect());
}

fn start_calibration() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| unsafe { atexit(finish_before_exit); });
    let keys = PAGE.with_borrow_mut(|p| {
        p.selected.clear();
        p.keys.clone()
    });
    WIDGET.with_borrow(|w| if let Some(w) = w {
        let ui = PerformanceData::get(w);
        ui.set_calibrated(0);
        ui.set_calibration_error("".into());
        ui.set_calibrating(true);
        show(w);
    });
    STOP.store(false, SeqCst);
    crate::run(move |dev| calibrate(dev, &keys), |w, result| {
        let ui = PerformanceData::get(w);
        ui.set_calibrating(false);
        show(w);
        match result {
            Some(()) => load(),
            // 右上角的错误会被下一次成功的读写清掉，这里要一直显示
            None => ui.set_calibration_error(fill("校准中断：{}", &[&w.get_error()]).into()),
        }
    });
}

pub fn bind(w: &Widget) {
    let ui = PerformanceData::get(w);
    ui.set_presets(crate::model(PRESETS.map(|p| tr(p).into())));
    ui.set_notes(crate::model([]));
    ui.set_selected(crate::model([]));
    ui.set_tints(crate::model([]));
    ui.set_travel(crate::model([]));
    ui.set_dead(crate::model([]));
    ui.on_toggle(|i| {
        let i = i as usize;
        if i < PAGE.with_borrow(|p| p.keys.len()) {
            select(|s| if let Some(at) = s.iter().position(|&x| x == i) { s.remove(at); } else { s.push(i) });
        }
    });
    ui.on_preset(preset);
    ui.on_edit(edit);
    ui.on_calibrate(start_calibration);
    ui.on_stop(|| STOP.store(true, SeqCst));
}

pub fn load() {
    let keys: Vec<_> = crate::keys().iter().map(|k| (k.row, k.col)).collect();
    crate::run(
        move |dev| {
            let precision = hid::query(dev, &[2, 12, 0]).map_or(1, |r| r[3].into());
            let data = keys.iter().map(|k| hid::query(dev, &[4, 1, k.0, k.1])).collect::<Result<Vec<_>, _>>()?;
            Ok((keys, data, precision))
        },
        |w, result| {
            let Some((keys, data, precision)) = result else { return };
            PAGE.with_borrow_mut(|p| {
                let selected = if p.keys == keys { std::mem::take(&mut p.selected) } else { vec![] };
                *p = Page { keys, data, selected, precision };
            });
            show(w);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: [u8; 27] = [
        4, 1, 2, 1, 0, 0xDC, 5, 0xDC, 5, 0xF4, 1, 0x2C, 1, 0x2C, 1, 0xC8, 0, 0xC8, 0, 0, 1, 0xB0, 0x31, 0xDE, 0x0D, 0xA8, 0x48,
    ];

    fn sample() -> Packet {
        let mut p = [0; 64];
        p[..27].copy_from_slice(&SAMPLE);
        p
    }

    #[test]
    fn patches_only_the_edited_field() {
        let expect = |changes: &[(usize, u8)]| {
            let mut e = SAMPLE;
            e[1] = 2;
            e[CALIBRATED] = 0;
            changes.iter().for_each(|&(i, v)| e[i] = v);
            e
        };
        assert_eq!(patch(&sample(), MODE, 1), expect(&[(4, 1)]));
        assert_eq!(patch(&sample(), DEAD_RELEASE, 300), expect(&[(17, 0x2C), (18, 1)]));
        assert_eq!(patch(&sample(), PRESS, 1200), expect(&[(5, 0xB0), (6, 4), (7, 0), (8, 0)]));
    }

    #[test]
    fn verifies_the_read_back() {
        let cmd = patch(&sample(), PRESS, 1200);
        let mut r = sample();
        assert!(!accepted(&cmd, &r));
        r[5..9].copy_from_slice(&[0xB0, 4, 0xB0, 4]);
        assert!(accepted(&cmd, &r));
        r[22] ^= 1;
        assert!(!accepted(&cmd, &r));
    }

    #[test]
    fn describes_the_selection() {
        assert_eq!(note(&sample()), "1.5");
        let (mode, travel, dead) = fields(&[sample()], 1);
        assert_eq!((mode, travel.len(), dead.len()), (0, 1, 2));
        assert_eq!((travel[0].value, travel[0].min, travel[0].max, travel[0].mixed), (1500, 1, 3550, false));
        assert_eq!((dead[0].value, dead[0].min, dead[0].max), (200, 0, 1000));

        let mut rt = sample();
        rt[MODE] = 1;
        rt[RANGE..RANGE + 2].copy_from_slice(&3400u16.to_le_bytes());
        rt[RT_FIRST] = 0;
        assert_eq!(fields(&[sample(), rt], 1).0, -1);
        let mut other = rt;
        other[RANGE..RANGE + 2].fill(0);
        other[RT_FIRST] = 1;
        let (mode, travel, _) = fields(&[rt, other], 5);
        assert_eq!((mode, travel.len()), (1, 3));
        assert_eq!((travel[0].value, travel[0].min, travel[0].max, travel[0].mixed), (257, 5, 3400, true));
        assert_eq!(fields(&[], 1).0, -1);
    }

    /// 改最后一个键的触发行程和死区，再恢复。需要插着键盘。
    #[test]
    #[ignore]
    fn hw_performance_round_trip() {
        let status = hid::read_status().unwrap().expect("未找到键盘");
        let key = status.keys.last().map(|k| (k.row, k.col)).unwrap();
        hid::with_device(|dev, _| {
            let read = || hid::query(dev, &[4, 1, key.0, key.1]);
            let before = read()?;
            let press = if get(&before, PRESS) == 1200 { 1300 } else { 1200 };
            let dead = if get(&before, DEAD_PRESS) == 150 { 160 } else { 150 };
            let changed = write_key(dev, key, PRESS, press).and_then(|_| write_key(dev, key, DEAD_PRESS, dead));
            let mut restore = [0; 27];
            restore.copy_from_slice(&before[..27]);
            restore[1] = 2;
            restore[CALIBRATED] = 0;
            let restored = hid::exchange(dev, &restore, 4).and_then(|_| read());
            println!("前 {:02X?}\n改 {:02X?}\n后 {:02X?}", &before[..27], changed.as_ref().map(|r| r[..27].to_vec()), restored.as_ref().map(|r| r[..27].to_vec()));
            assert_eq!(restored?, before);
            let changed = changed?;
            assert_eq!((get(&changed, PRESS), get(&changed, DEAD_PRESS)), (press, dead));
            Ok(())
        })
        .unwrap()
        .expect("未找到键盘");
    }
}
