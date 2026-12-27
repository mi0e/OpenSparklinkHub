//! 灯光页。
use crate::{Board, LightingData, Widget, hid, i18n::{fill, tr}};
use hidapi::{HidDevice, HidError};
use slint::{Color, ComponentHandle, Model};
use std::cell::{Cell, RefCell};

/// 自定义灯光每个报文装 15 颗灯，每颗 4 字节：B、G、R、标志（FF 表示自定义）
const BLOCK: usize = 15;
/// 主键盘的灯按矩阵编号：行 × 21 + 列。区域信息里的“行/列”是外观尺寸，网页也不用它来编号。
const COLUMNS: usize = 21;
const MAIN: u8 = 0;

const BASE: u8 = 0;
const PALETTE: u8 = 1;
const CORRECTION: u8 = 2;

#[derive(Clone, Debug, PartialEq)]
struct Area {
    index: u8,
    effects: u8,
    leds: usize,
}

struct State {
    areas: Vec<Area>,
    area: Area,
    /// 主键盘的上灯和下灯可以分别开关
    double: bool,
    /// 空格键下的灯数
    space_leds: u8,
    /// 开关、模式、亮度、速度、方向、颜色预设
    base: [u8; 6],
    palette: [u8; 32],
    correction: [u8; 3],
    custom: Vec<u8>,
}

thread_local! {
    static AREA: Cell<u8> = const { Cell::new(MAIN) };
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn parse_areas(r: &[u8; 64]) -> Vec<Area> {
    r[4..].as_chunks::<4>().0.iter().take(r[3] as usize).map(|&[index, effects, ..]| Area {
        index,
        effects,
        // 装饰灯会应答逐灯上色命令，但真机上并不保存，所以不提供
        leds: if index == MAIN { 6 * COLUMNS } else { 0 },
    }).collect()
}

/// 界面上每个可选格子对应的灯：先是全部按键，再是空格键下的各颗灯。空格键有多颗灯时，它自己不直接对应灯。
fn cells(keys: &[hid::Key], space_leds: u8) -> (Vec<Option<usize>>, Option<usize>) {
    let led = |row: u8, col: u8| row as usize * COLUMNS + col as usize;
    let space = if space_leds > 1 { keys.iter().position(|k| k.row == 5 && k.col > 2) } else { None };
    let mut cells: Vec<_> = keys.iter().map(|k| Some(led(k.row, k.col))).collect();
    if let Some(i) = space {
        let (col, half) = (keys[i].col, space_leds / 2);
        cells[i] = None;
        cells.extend((col.saturating_sub(half)..=(col + half).min(COLUMNS as u8 - 1)).map(|c| Some(led(5, c))));
    }
    (cells, space)
}

fn paint(custom: &mut [u8], leds: &[usize], color: Option<[u8; 3]>) {
    for i in leds {
        let Some(led) = custom.get_mut(i * 4..i * 4 + 4) else { continue };
        match color {
            Some([r, g, b]) => led.copy_from_slice(&[b, g, r, 0xFF]),
            None => led[3] = 0,
        }
    }
}

fn parse_hex(text: &str) -> Option<Color> {
    let hex = text.trim().trim_start_matches('#');
    let digits = hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    let v = u32::from_str_radix(hex, 16).ok().filter(|_| digits)?;
    Some(Color::from_argb_encoded(0xFF00_0000 | v))
}

fn part<const N: usize>(dev: &HidDevice, area: u8, part: u8) -> Result<[u8; N], HidError> {
    Ok(hid::query(dev, &[5, 1, area, part])?[4..4 + N].try_into().unwrap())
}

fn read_custom(dev: &HidDevice, area: &Area) -> Result<Vec<u8>, HidError> {
    let mut custom = Vec::new();
    for i in 0..area.leds.div_ceil(BLOCK) {
        custom.extend(&hid::query(dev, &[5, 3, area.index, i as u8])?[4..]);
    }
    Ok(custom)
}

fn read(dev: &HidDevice, area: u8) -> Result<State, HidError> {
    let areas = parse_areas(&hid::query(dev, &[2, 8, 0])?);
    let area = areas.iter().find(|a| a.index == area).or(areas.first()).cloned().ok_or_else(|| hid::error(tr("键盘没有灯光").into()))?;
    Ok(State {
        // 较老的固件没有这两个查询，等同于普通单灯
        double: hid::query(dev, &[2, 0x0A, 0]).is_ok_and(|r| r[3] == 1),
        space_leds: hid::query(dev, &[2, 0x0B, 0]).map_or(1, |r| *[1, 3, 5].get(r[3] as usize).unwrap_or(&1)),
        base: part(dev, area.index, BASE)?,
        palette: part(dev, area.index, PALETTE)?,
        correction: part(dev, MAIN, CORRECTION)?,
        custom: read_custom(dev, &area)?,
        areas,
        area,
    })
}

/// 读出一段设置，修改后写回，再读一次确认。
fn edit<const N: usize>(dev: &HidDevice, area: u8, kind: u8, f: impl FnOnce(&mut [u8; N])) -> Result<(), HidError> {
    let old = part::<N>(dev, area, kind)?;
    let mut new = old;
    f(&mut new);
    if new == old {
        return Ok(());
    }
    hid::query(dev, &[&[5, 2, area, kind], &new[..]].concat())?;
    if part::<N>(dev, area, kind)? == new { Ok(()) } else { Err(hid::error(tr("键盘没有接受这次灯光改动").into())) }
}

fn write_custom(dev: &HidDevice, area: &Area, leds: &[usize], color: Option<[u8; 3]>) -> Result<(), HidError> {
    let mut custom = read_custom(dev, area)?;
    paint(&mut custom, leds, color);
    // 与网页一致，每次都写完整的一轮，不确定固件是否等最后一块才保存
    for (i, block) in custom.chunks(BLOCK * 4).enumerate() {
        hid::query(dev, &[&[5, 4, area.index, i as u8], block].concat())?;
    }
    // 未自定义的灯读到的是正在变化的灯效颜色，所以只核对标志
    let flag = if color.is_some() { 0xFF } else { 0 };
    // 真机上写完约 5 毫秒后才能读到新值
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let now = read_custom(dev, area)?;
        if leds.iter().all(|i| now.get(i * 4 + 3) == Some(&flag)) {
            return Ok(());
        }
    }
    Err(hid::error(tr("键盘没有接受自定义灯光").into()))
}

fn show(w: &Widget, s: State) {
    let data = w.global::<LightingData>();
    let [power, mode, brightness, speed, direction, preset] = s.base;
    let main = s.area.index == MAIN;
    if main {
        w.set_light(if power == 0 { tr("关闭").into() } else { fill("亮度 {}", &[&brightness]).into() });
    }
    let (cells, space) = if main { cells(&crate::keys(), s.space_leds) } else { (vec![], None) };
    let color = |c: &[u8]| Color::from_rgb_u8(c[2], c[1], c[0]);
    let same_area = STATE.with_borrow(|old| old.as_ref().is_some_and(|o| o.area == s.area));
    if !same_area || data.get_selected().row_count() != cells.len() {
        data.set_selected(crate::model(vec![false; cells.len()]));
    }
    data.set_tints(crate::model(cells.iter().map(|led| {
        led.and_then(|i| s.custom.get(i * 4..i * 4 + 4)).filter(|c| c[3] == 0xFF).map_or(Color::default(), color)
    })));
    data.set_main(main);
    data.set_space(space.map_or(-1, |i| i as i32));
    data.set_key_cells(if main { crate::keys().len() } else { 0 } as i32);
    data.set_cells(cells.len() as i32);
    data.set_areas(crate::model(s.areas.iter().map(|a| if a.index == MAIN { tr("主键盘").into() } else { fill("装饰灯 {}", &[&a.index]).into() })));
    data.set_area(s.areas.iter().position(|a| *a == s.area).unwrap_or(0) as i32);
    data.set_double(main && s.double);
    // 网页把未知的开关值当作全开
    data.set_power(if main && s.double { power.min(3) } else { power.min(1) } as i32);
    data.set_effects(crate::model((1..=s.area.effects).map(|i| slint::format!("L{i}"))));
    data.set_mode(mode.into());
    data.set_brightness(brightness.into());
    data.set_speed(speed.into());
    data.set_direction(direction.into());
    data.set_preset(preset.into());
    let palette = s.palette.as_chunks::<4>().0;
    data.set_palette(crate::model(palette.iter().map(|c| color(c))));
    data.set_preset_color(palette.get(preset as usize).map_or(Color::default(), |c| color(c)));
    data.set_red(s.correction[0].into());
    data.set_green(s.correction[1].into());
    data.set_blue(s.correction[2].into());
    STATE.set(Some(s));
}

/// 执行一次写入，然后不论成败都显示键盘里的真实值。
fn change(work: impl FnOnce(&HidDevice, &Area) -> Result<(), HidError> + Send + 'static) {
    let Some(area) = STATE.with_borrow(|s| s.as_ref().map(|s| s.area.clone())) else { return };
    crate::run(
        move |dev| {
            let error = work(dev, &area).err();
            Ok((read(dev, area.index)?, error.map(|e| e.to_string())))
        },
        |w, result| match result {
            Some((state, error)) => {
                show(w, state);
                if let Some(e) = error { w.set_error(e.into()) }
            }
            None => if let Some(old) = STATE.take() { show(w, old) },
        },
    );
}

fn paint_selected(w: &Widget, color: Option<[u8; 3]>) {
    let selected = w.global::<LightingData>().get_selected();
    let leds: Vec<_> = STATE.with_borrow(|s| {
        let Some(s) = s else { return vec![] };
        cells(&crate::keys(), s.space_leds).0.into_iter().zip(selected.iter()).filter_map(|(led, on)| led.filter(|_| on)).collect()
    });
    if !leds.is_empty() {
        change(move |dev, area| write_custom(dev, area, &leds, color));
    }
}

pub fn bind(w: &Widget) {
    let data = w.global::<LightingData>();
    data.on_hex(|c| slint::format!("#{:02X}{:02X}{:02X}", c.red(), c.green(), c.blue()));
    data.on_parse_hex(|text| parse_hex(&text).unwrap_or_default());
    data.on_set_area(|i| {
        let index = STATE.with_borrow(|s| s.as_ref().and_then(|s| Some(s.areas.get(i as usize)?.index)));
        if let Some(index) = index {
            AREA.set(index);
            load();
        }
    });
    data.on_set_base(|field, value| {
        let Some((effects, double)) = STATE.with_borrow(|s| s.as_ref().map(|s| (s.area.effects, s.double && s.area.index == MAIN))) else { return };
        let max = [if double { 3 } else { 1 }, effects as i32 - 1, 100, 100, 1, 7];
        let field = field as usize;
        if max.get(field).is_some_and(|max| (0..=*max).contains(&value)) {
            change(move |dev, area| edit::<6>(dev, area.index, BASE, |b| b[field] = value as u8));
        }
    });
    data.on_set_preset_color(|c| {
        let preset = STATE.with_borrow(|s| s.as_ref().map_or(0, |s| s.base[5] as usize));
        if (1..8).contains(&preset) {
            change(move |dev, area| edit::<32>(dev, area.index, PALETTE, |p| {
                p[preset * 4..preset * 4 + 3].copy_from_slice(&[c.blue(), c.green(), c.red()]);
            }));
        }
    });
    data.on_set_correction(|r, g, b| {
        let rgb = [r, g, b].map(|v| v.clamp(0, 100) as u8);
        change(move |dev, _| edit::<3>(dev, MAIN, CORRECTION, |c| *c = rgb));
    });
    let weak = w.as_weak();
    data.on_pick(move |i| {
        let Some(w) = weak.upgrade() else { return };
        let (data, i) = (w.global::<LightingData>(), i as usize);
        let selected = data.get_selected();
        if data.get_space() == i as i32 {
            // 键盘焦点可以落到被灯格盖住的空格键上，此时整条一起选
            let leds = w.global::<Board>().get_keys().row_count()..selected.row_count();
            let on = !leds.clone().all(|j| selected.row_data(j) == Some(true));
            leds.for_each(|j| selected.set_row_data(j, on));
        } else if let Some(on) = selected.row_data(i) {
            selected.set_row_data(i, !on);
        }
    });
    let weak = w.as_weak();
    data.on_select_all(move |on| {
        let Some(w) = weak.upgrade() else { return };
        let data = w.global::<LightingData>();
        let (count, space) = (data.get_selected().row_count(), data.get_space());
        data.set_selected(crate::model((0..count as i32).map(|i| on && i != space)));
    });
    let weak = w.as_weak();
    data.on_paint(move |c| if let Some(w) = weak.upgrade() { paint_selected(&w, Some([c.red(), c.green(), c.blue()])) });
    let weak = w.as_weak();
    data.on_clear(move || if let Some(w) = weak.upgrade() { paint_selected(&w, None) });
}

pub fn load() {
    let area = AREA.get();
    crate::run(move |dev| read(dev, area), |w, state| if let Some(s) = state { show(w, s) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_areas() {
        let mut r = [0; 64];
        r[..12].copy_from_slice(&[2, 8, 0, 2, 0, 0x14, 6, 0x0F, 1, 5, 1, 0x26]);
        assert_eq!(parse_areas(&r), [Area { index: 0, effects: 20, leds: 126 }, Area { index: 1, effects: 5, leds: 0 }]);
        r[3] = 0xFF; // 数量异常时不越界
        assert_eq!(parse_areas(&r).len(), 15);
    }

    #[test]
    fn maps_cells_to_leds() {
        let key = |row, col| hid::Key { row, col, x: 0.0, y: 0.0, w: 1.0, code: 4 };
        let keys = [key(1, 0), key(5, 2), key(5, 6), key(5, 10)];
        assert_eq!(cells(&keys, 1), (vec![Some(21), Some(107), Some(111), Some(115)], None));
        let (split, space) = cells(&keys, 5);
        assert_eq!(space, Some(2));
        assert_eq!(split, [Some(21), Some(107), None, Some(115), Some(109), Some(110), Some(111), Some(112), Some(113)]);
    }

    #[test]
    fn paints_only_chosen_leds() {
        let mut custom = vec![7; 12];
        paint(&mut custom, &[1, 9], Some([1, 2, 3]));
        assert_eq!(custom, [7, 7, 7, 7, 3, 2, 1, 0xFF, 7, 7, 7, 7]);
        paint(&mut custom, &[1], None);
        assert_eq!(custom[4..8], [3, 2, 1, 0]);
    }

    #[test]
    fn parses_hex_colors() {
        assert_eq!(parse_hex("#0a141E"), Some(Color::from_rgb_u8(10, 20, 30)));
        for bad in ["", "#12345", "+12345", "红红"] {
            assert_eq!(parse_hex(bad), None, "{bad}");
        }
    }

    /// 改一段设置再恢复；恢复动作先于断言执行。
    fn roundtrip<const N: usize>(area: u8, kind: u8, f: impl FnOnce(&mut [u8; N])) {
        hid::with_device(|dev, _| {
            let old = part::<N>(dev, area, kind)?;
            let mut want = old;
            f(&mut want);
            let wrote = edit::<N>(dev, area, kind, |v| *v = want);
            let got = part::<N>(dev, area, kind);
            let restored = edit::<N>(dev, area, kind, |v| *v = old);
            wrote?;
            assert_ne!(want, old);
            assert_eq!(got?, want);
            restored?;
            assert_eq!(part::<N>(dev, area, kind)?, old);
            Ok(())
        }).unwrap().expect("未找到键盘");
    }

    #[test]
    #[ignore]
    fn hw_lighting_settings_roundtrip() {
        for area in [0, 1] {
            roundtrip::<6>(area, BASE, |b| {
                b[1] = if b[1] == 1 { 2 } else { 1 };
                b[2] = if b[2] == 50 { 51 } else { 50 };
                b[3] = if b[3] == 50 { 51 } else { 50 };
                b[4] ^= 1;
                b[5] = if b[5] == 1 { 2 } else { 1 };
            });
            roundtrip::<32>(area, PALETTE, |p| p[7 * 4] ^= 0x55);
        }
        roundtrip::<3>(MAIN, CORRECTION, |c| c[0] = if c[0] == 20 { 21 } else { 20 });
    }

    #[test]
    #[ignore]
    fn hw_custom_light_roundtrip() {
        hid::with_device(|dev, _| {
            {
                let area = parse_areas(&hid::query(dev, &[2, 8, 0])?).swap_remove(0);
                let led = 3 * COLUMNS; // CapsLock
                let old = read_custom(dev, &area)?;
                let flags = |c: &[u8]| c.iter().skip(3).step_by(4).copied().collect::<Vec<_>>();
                let was = &old[led * 4..led * 4 + 4];
                let wrote = write_custom(dev, &area, &[led], Some([10, 200, 30]));
                let got = read_custom(dev, &area);
                let restored = write_custom(dev, &area, &[led], (was[3] == 0xFF).then_some([was[2], was[1], was[0]]));
                wrote?;
                assert_eq!(got?[led * 4..led * 4 + 4], [30, 200, 10, 0xFF]);
                restored?;
                assert_eq!(flags(&read_custom(dev, &area)?), flags(&old));
            }
            Ok(())
        }).unwrap().expect("未找到键盘");
    }
}
