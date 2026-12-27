//! 宏页。编辑只留在内存里，点“保存到键盘”才写入；切换宏、离开页面都不会丢。
use crate::{MacroAction, MacroEntry, MacrosData, WIDGET, Widget, hid, i18n::{fill, tr}, keycodes};
use hidapi::{HidDevice, HidError};
use slint::{Global, Model, ModelRc, VecModel};
use std::cell::RefCell;

/// 一条 07 03/04 报文最多带的动作数
const BLOCK: usize = 15;
const DOWN: u32 = 1 << 31;
const MAX_DELAY: i32 = 0x7FFF;
/// 重复次数的特殊值，表示无限循环
const ENDLESS: u16 = 0xFFFF;

#[derive(Clone, Debug, Default, PartialEq)]
struct Macro {
    mode: u8,
    repeat: u16,
    /// 键盘的原始格式：bit31 按下，bit16..30 之后的延迟 ms，低 16 位键码
    actions: Vec<u32>,
}

#[derive(Default)]
struct State {
    total: usize,
    saved: Vec<Macro>,
    edits: Vec<Macro>,
    current: usize,
    selected: usize,
}

thread_local!(static STATE: RefCell<State> = RefCell::default());

/// 让模型的内容变成 `items`，只改动不同的行，这样滚动位置和键盘焦点不会丢。
pub fn sync<T: Clone + PartialEq + 'static>(model: &ModelRc<T>, items: Vec<T>) {
    let Some(rows) = model.as_any().downcast_ref::<VecModel<T>>() else { return };
    while rows.row_count() > items.len() {
        rows.remove(rows.row_count() - 1);
    }
    for (i, item) in items.into_iter().enumerate() {
        if i == rows.row_count() {
            rows.push(item);
        } else if rows.row_data(i).as_ref() != Some(&item) {
            rows.set_row_data(i, item);
        }
    }
}

/// 模式 4、5 按住循环，次数固定为无限；其余为 1..=9999，未设置过的宏按 1 次。
/// 只有模式 2、3 再按一次能停下，可以选无限；模式 0、1 无限循环就停不下来了。
fn normalize(mode: u8, repeat: u16) -> (u8, u16) {
    match mode {
        4 | 5 => (mode, ENDLESS),
        2 | 3 if repeat == ENDLESS => (mode, ENDLESS),
        0..=3 if (1..=9999).contains(&repeat) => (mode, repeat),
        0..=3 => (mode, 1),
        _ => (0, 1),
    }
}

fn decode_actions(r: &[u8; 64]) -> impl Iterator<Item = u32> {
    r[4..].chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn mode_packet(id: u8, m: &Macro) -> [u8; 9] {
    let ([n0, n1], [r0, r1]) = ((m.actions.len() as u16).to_le_bytes(), m.repeat.to_le_bytes());
    [7, 2, id, 1, n0, n1, r0, r1, m.mode]
}

fn action_packets(id: u8, m: &Macro) -> Vec<Vec<u8>> {
    let block = |(i, a): (usize, &[u32])| [7, 4, id, i as u8].into_iter().chain(a.iter().flat_map(|a| a.to_le_bytes())).collect();
    m.actions.chunks(BLOCK).enumerate().map(block).collect()
}

fn read_macro(dev: &HidDevice, id: u8, total: usize) -> Result<Macro, HidError> {
    let r = hid::query(dev, &[7, 1, id])?;
    let count = u16::from_le_bytes([r[4], r[5]]) as usize;
    let count = if count > total { 0 } else { count }; // 从未写过的宏可能是 FFFF
    let (mode, repeat) = normalize(r[8], u16::from_le_bytes([r[6], r[7]]));
    let mut actions = Vec::new();
    for block in 0..count.div_ceil(BLOCK) {
        actions.extend(decode_actions(&hid::query(dev, &[7, 3, id, block as u8])?));
    }
    actions.truncate(count);
    actions.retain(|a| *a != 0); // 与网页一样忽略空动作
    Ok(Macro { mode, repeat, actions })
}

fn read_all(dev: &HidDevice) -> Result<(usize, Vec<Macro>), HidError> {
    let r = hid::query(dev, &[2, 14, 0])?;
    let total = u16::from_le_bytes([r[4], r[5]]) as usize;
    Ok((total, (0..r[3]).map(|id| read_macro(dev, id, total)).collect::<Result<_, _>>()?))
}

fn write_macro(dev: &HidDevice, id: u8, m: &Macro) -> Result<(usize, Vec<Macro>), HidError> {
    let (total, all) = read_all(dev)?;
    let others: usize = all.iter().enumerate().filter(|(i, _)| *i != id as usize).map(|(_, m)| m.actions.len()).sum();
    if others + m.actions.len() > total {
        return Err(hid::error(fill("所有宏合计最多 {} 个动作，请先删减", &[&total])));
    }
    // 与网页一致：先写动作数，再写数据
    hid::query(dev, &mode_packet(id, m))?;
    for packet in action_packets(id, m) {
        hid::query(dev, &packet)?;
    }
    let after = read_all(dev)?;
    if after.1.get(id as usize) == Some(m) { Ok(after) } else { Err(hid::error(tr("宏写入后读回不一致，请重试").into())) }
}

impl State {
    /// 换上键盘里的最新内容，保留还没保存的编辑。
    fn merge(&mut self, total: usize, fresh: Vec<Macro>) {
        self.edits = fresh.iter().enumerate().map(|(i, m)| match (self.edits.get(i), self.saved.get(i)) {
            (Some(edit), Some(saved)) if edit != saved => edit.clone(),
            _ => m.clone(),
        }).collect();
        self.total = total;
        self.saved = fresh;
        self.current = self.current.min(self.saved.len().saturating_sub(1));
    }

    /// 在选中动作之后插入一次敲击，并选中新加的抬起动作。
    fn insert(&mut self, code: u16) {
        let Some(m) = self.edits.get_mut(self.current) else { return };
        let at = if m.actions.is_empty() { 0 } else { self.selected + 1 };
        let up = 10 << 16 | u32::from(code); // 默认延迟与网页相同
        m.actions.splice(at..at, [DOWN | up, up]);
        self.selected = at + 1;
    }

    /// 修改选中的动作。
    fn alter(&mut self, f: impl FnOnce(u32) -> u32) {
        if let Some(a) = self.edits.get_mut(self.current).and_then(|m| m.actions.get_mut(self.selected)) { *a = f(*a) }
    }

    fn shift(&mut self, delta: i32) {
        let Some(m) = self.edits.get_mut(self.current) else { return };
        let to = self.selected.wrapping_add_signed(delta as isize);
        if self.selected < m.actions.len() && to < m.actions.len() {
            m.actions.swap(self.selected, to);
            self.selected = to;
        }
    }
}

fn show(w: &Widget) {
    STATE.with_borrow_mut(|s| {
        let ui = MacrosData::get(w);
        let empty = Macro { repeat: 1, ..Default::default() };
        let m = s.edits.get(s.current).unwrap_or(&empty);
        s.selected = s.selected.min(m.actions.len().saturating_sub(1));
        sync(&ui.get_macros(), s.edits.iter().enumerate().map(|(i, m)| MacroEntry {
            name: fill("宏 {}", &[&(i + 1)]).into(),
            count: m.actions.len() as i32,
            dirty: s.saved.get(i) != Some(m),
        }).collect());
        sync(&ui.get_actions(), m.actions.iter().map(|&a| MacroAction {
            name: keycodes::name(a as u16).into(),
            code: (a as u16).into(),
            down: a & DOWN != 0,
            delay: (a >> 16) as i32 & MAX_DELAY,
        }).collect());
        let others: usize = s.saved.iter().enumerate().filter(|(i, _)| *i != s.current).map(|(_, m)| m.actions.len()).sum();
        ui.set_current(s.current as i32);
        ui.set_selected(if m.actions.is_empty() { -1 } else { s.selected as i32 });
        ui.set_delay(m.actions.get(s.selected).map_or(1, |a| (a >> 16) as i32 & MAX_DELAY));
        ui.set_mode(m.mode.into());
        ui.set_repeat(m.repeat.into());
        ui.set_used((others + m.actions.len()) as i32);
        ui.set_total(s.total as i32);
        ui.set_dirty(s.saved.get(s.current).is_some_and(|saved| saved != m));
    });
}

fn update(f: impl FnOnce(&mut State)) {
    STATE.with_borrow_mut(f);
    WIDGET.with_borrow(|w| if let Some(w) = w { show(w) });
}

fn edit(f: impl FnOnce(&mut Macro)) {
    update(|s| if let Some(m) = s.edits.get_mut(s.current) { f(m) });
}

fn finish(w: &Widget, result: Option<(usize, Vec<Macro>)>) {
    if let Some((total, all)) = result {
        STATE.with_borrow_mut(|s| s.merge(total, all));
        show(w);
    }
}

pub fn bind(w: &Widget) {
    let ui = MacrosData::get(w);
    ui.set_macros(crate::model([]));
    ui.set_actions(crate::model([]));
    ui.on_choose(|i| update(|s| if (i as usize) < s.edits.len() {
        s.current = i as usize;
        s.selected = 0;
    }));
    ui.on_choose_action(|i| update(|s| s.selected = i as usize));
    ui.on_set_mode(|mode| edit(|m| {
        // 按住循环的无限是固定的，换成点击模式时不能沿用
        let repeat = if m.mode > 3 { 1 } else { m.repeat };
        (m.mode, m.repeat) = normalize(mode as u8, repeat);
    }));
    ui.on_toggle_endless(|| edit(|m| (m.mode, m.repeat) = normalize(m.mode, if m.repeat == ENDLESS { 1 } else { ENDLESS })));
    ui.on_set_repeat(|n| edit(|m| (m.mode, m.repeat) = normalize(m.mode, n.clamp(1, 9999) as u16)));
    ui.on_set_delay(|ms| update(|s| s.alter(|a| a & !(0x7FFF << 16) | (ms.clamp(1, MAX_DELAY) as u32) << 16)));
    ui.on_set_key(|code, replace| {
        let Ok(code) = u16::try_from(code) else { return };
        update(|s| if replace { s.alter(|a| a & 0xFFFF_0000 | u32::from(code)) } else { s.insert(code) });
    });
    ui.on_flip(|| update(|s| s.alter(|a| a ^ DOWN)));
    ui.on_move(|delta| update(|s| s.shift(delta)));
    ui.on_remove(|| update(|s| {
        let at = s.selected;
        if let Some(m) = s.edits.get_mut(s.current) && at < m.actions.len() { m.actions.remove(at); }
    }));
    ui.on_clear(|| edit(|m| m.actions.clear()));
    ui.on_revert(|| update(|s| if let Some(m) = s.saved.get(s.current) { s.edits[s.current] = m.clone() }));
    ui.on_save(|| {
        let Some((id, m)) = STATE.with_borrow(|s| s.edits.get(s.current).map(|m| (s.current as u8, m.clone()))) else { return };
        crate::run(move |dev| write_macro(dev, id, &m), finish);
    });
}

pub fn load() {
    crate::run(read_all, finish);
}

#[cfg(test)]
mod tests {
    use super::*;

    const A_DOWN: u32 = 0x800A_0004;
    const A_UP: u32 = 0x000A_0004;

    fn of(actions: Vec<u32>) -> Macro {
        Macro { mode: 1, repeat: 3, actions }
    }

    #[test]
    fn packs_blocks_of_fifteen() {
        let m = of((0..17).map(|i| A_DOWN + i).collect());
        assert_eq!(mode_packet(15, &m), [7, 2, 15, 1, 17, 0, 3, 0, 1]);
        let packets = action_packets(15, &m);
        assert_eq!(packets.iter().map(|p| (p[3], p.len())).collect::<Vec<_>>(), [(0, 64), (1, 12)]);
        assert_eq!(packets[0][..8], [7, 4, 15, 0, 4, 0, 0x0A, 0x80]);
        let mut r = [0; 64];
        r.copy_from_slice(&packets[0]);
        assert_eq!(decode_actions(&r).collect::<Vec<_>>(), m.actions[..15]);
        assert!(action_packets(0, &of(vec![])).is_empty());
    }

    #[test]
    fn normalizes_repeat() {
        assert_eq!([(0, 0), (3, 9999), (3, 10000), (5, 7), (0xFF, ENDLESS)].map(|(m, r)| normalize(m, r)), [(0, 1), (3, 9999), (3, 1), (5, ENDLESS), (0, 1)]);
        // 再按一次停不下来的模式不能无限循环
        assert_eq!([0, 1, 2, 3].map(|m| normalize(m, ENDLESS).1), [1, 1, ENDLESS, ENDLESS]);
    }

    #[test]
    fn edits_and_keeps_unsaved_changes() {
        let mut s = State::default();
        s.merge(960, vec![of(vec![]), of(vec![A_DOWN])]);
        s.insert(4);
        assert_eq!((s.edits[0].actions.clone(), s.selected), (vec![A_DOWN, A_UP], 1));
        s.shift(1); // 已在末尾，不动
        s.shift(-1);
        assert_eq!((s.edits[0].actions.clone(), s.selected), (vec![A_UP, A_DOWN], 0));
        s.shift(-1);
        assert_eq!(s.selected, 0);
        s.merge(960, vec![of(vec![]), of(vec![A_UP])]);
        assert_eq!(s.edits[0].actions, [A_UP, A_DOWN]); // 未保存的保留
        assert_eq!(s.edits[1].actions, [A_UP]); // 未编辑的跟随键盘
        s.merge(960, vec![s.edits[0].clone(), of(vec![])]);
        assert_eq!(s.edits, s.saved);
    }

    /// 先写最后一个宏，再写它前面的宏（都跨两块），确认互不覆盖，最后清空。需要插着键盘，且这两个宏是空的。
    #[test]
    #[ignore]
    fn hw_macro_round_trip() {
        hid::with_device(|dev, _| {
            let last = hid::query(dev, &[2, 14, 0])?[3] - 1;
            let before = read_all(dev)?.1;
            assert!(before[last as usize - 1..].iter().all(|m| m.actions.is_empty()), "最后两个宏不是空的，不测试");
            let raw = |id| Ok::<_, HidError>([hid::query(dev, &[7, 1, id])?, hid::query(dev, &[7, 3, id, 0])?, hid::query(dev, &[7, 3, id, 1])?]);
            let original = (raw(last - 1)?, raw(last)?);
            let of_code = |code| of((0..17).map(|i| if i % 2 == 0 { DOWN } else { 0 } | 10 << 16 | code).collect());
            let (a, b) = (of_code(4), of_code(5));
            let changed = write_macro(dev, last, &b).and_then(|_| write_macro(dev, last - 1, &a));
            // 动作数还没清零时先抹掉数据，再恢复模式
            let blank = of(vec![0; 17]);
            let mut restored = Ok([0; 64]);
            for (id, r) in [(last, &original.1), (last - 1, &original.0)] {
                let mut mode = r[0][..9].to_vec();
                mode[1] = 2;
                for packet in action_packets(id, &blank).into_iter().chain([mode]) {
                    restored = restored.and_then(|_| hid::query(dev, &packet));
                }
            }
            restored?;
            assert_eq!((raw(last - 1)?, raw(last)?), original);
            let changed = changed?.1;
            assert_eq!((&changed[last as usize - 1], &changed[last as usize]), (&a, &b));
            assert_eq!(changed[..last as usize - 1], before[..last as usize - 1]);
            Ok(())
        })
        .unwrap()
        .expect("未找到键盘");
    }
}
