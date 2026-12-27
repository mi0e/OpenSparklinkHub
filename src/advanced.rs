//! 高级键页。
use crate::{AdvancedData, Param, Slot, Widget, hid, i18n::{fill, tr}, keycodes, keymap::{Io, commit}};
use hidapi::HidError;
use slint::{ComponentHandle, Model};
use std::cell::RefCell;

type Pos = (u8, u8);

const DKS: u8 = 1;
const MPT: u8 = 2;
const MT: u8 = 3;
const TGL: u8 = 4;
const END: u8 = 5;
const SOCD: u8 = 6;
const RS: u8 = 7;
const NAMES: [&str; 8] = ["", "DKS", "MPT", "MT", "TGL", "END", "SOCD", "RS"];
/// 动态键程 7 个触发点对应的位；“触底保持”占两位，网页驱动总是一起开关
const STEPS: [u8; 7] = [1, 2, 4, 8 | 16, 32, 64, 128];
const NO_PARTNER: Pos = (0xFF, 0xFF);
const NONE: Binding = Binding { mode: 0, codes: [0; 4], trps: [0; 4], values: [0; 3], partner: NO_PARTNER, priority: 0 };

/// 一个键的高级功能，各模式只用到其中一部分字段。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Binding {
    mode: u8,
    codes: [u16; 4],
    trps: [u8; 4],
    /// 行程（1/1000 毫米）或时间（毫秒）
    values: [u16; 3],
    partner: Pos,
    /// SOCD：0 后覆盖，1 本键优先，2 另一键优先，3 相抵消
    priority: u8,
}

fn is_pair(mode: u8) -> bool {
    matches!(mode, SOCD | RS)
}

/// 键码和数值的个数
fn shape(mode: u8) -> (usize, usize) {
    match mode {
        DKS => (4, 2),
        MPT => (3, 3),
        MT | END | SOCD | RS => (2, 1),
        TGL => (1, 1),
        _ => (0, 0),
    }
}

fn encode((row, col): Pos, b: &Binding) -> Vec<u8> {
    let (codes, values) = shape(b.mode);
    let mut p = vec![6, 2, row, col, b.mode];
    if is_pair(b.mode) { p.extend([b.partner.0, b.partner.1]) }
    p.extend(b.codes[..codes].iter().flat_map(|c| c.to_le_bytes()));
    if b.mode == DKS { p.extend(b.trps) }
    p.extend(b.values[..values].iter().flat_map(|v| v.to_le_bytes()));
    if b.mode == SOCD { p.push(b.priority) }
    p
}

fn decode(r: &[u8; 64]) -> Binding {
    let mut b = Binding { mode: r[4], ..NONE };
    let (codes, values) = shape(b.mode);
    let mut bytes = r[5..].iter().copied();
    let mut byte = || bytes.next().unwrap_or(0);
    if is_pair(b.mode) { b.partner = (byte(), byte()) }
    b.codes[..codes].fill_with(|| u16::from_le_bytes([byte(), byte()]));
    if b.mode == DKS { b.trps.fill_with(&mut byte) }
    b.values[..values].fill_with(|| u16::from_le_bytes([byte(), byte()]));
    if b.mode == SOCD { b.priority = byte() }
    b
}

/// 配对的另一个键要写入的内容
fn mirror(key: Pos, b: &Binding) -> Binding {
    let priority = match b.priority { 1 => 2, 2 => 1, p => p };
    Binding { codes: [b.codes[1], b.codes[0], 0, 0], partner: key, priority, ..*b }
}

/// 网页驱动的初始值。它没有让 TGL 的时间生效（总是写 0），这里也默认 0。
fn default_binding(mode: u8, own: u16) -> Binding {
    let values = match mode {
        DKS => [1500, 3000, 0],
        MPT => [500, 1000, 1500],
        MT => [200, 0, 0],
        _ => [0; 3],
    };
    Binding { mode, values, codes: [if is_pair(mode) { own } else { 0 }, 0, 0, 0], ..NONE }
}

fn is_basic(code: u16) -> bool {
    matches!(code, 0x04..=0x73 | 0xE0..=0xE7)
}

/// 每个数值的名称、范围；行程为 true
fn params(mode: u8) -> &'static [(&'static str, u16, u16, bool)] {
    match mode {
        DKS => &[("最小行程", 100, 3300, true), ("最大行程", 100, 3300, true)],
        MPT => &[("第 1 段", 100, 3300, true), ("第 2 段", 100, 3300, true), ("第 3 段", 100, 3300, true)],
        MT => &[("长按时间", 0, 1000, false)],
        TGL => &[("触发延迟", 0, 1000, false)],
        END => &[("触发延迟", 0, 50, false)],
        SOCD | RS => &[("延迟时间", 0, 50, false)],
        _ => &[],
    }
}

/// 不能应用的原因，没有问题就是空串。
fn problem(b: &Binding) -> &'static str {
    let used = &b.codes[..shape(b.mode).0];
    let ascending = b.values[..shape(b.mode).1].is_sorted_by(|a, b| a < b);
    let in_range = params(b.mode).iter().zip(b.values).all(|(p, v)| (p.1..=p.2).contains(&v));
    match b.mode {
        _ if !in_range => "行程或时间超出范围",
        DKS if !used.iter().zip(b.trps).any(|(c, t)| *c != 0 && t != 0) => "至少选择一个按键并点亮触发点",
        DKS if !ascending => "最大行程要大于最小行程",
        MPT if !ascending => "三段行程必须从小到大",
        SOCD | RS if b.partner == NO_PARTNER => "在上方键盘点选第二个键",
        SOCD | RS if used.contains(&0) => "两个触发按键都不能为空",
        MPT | MT | TGL | END if used.iter().all(|c| *c == 0) => "至少选择一个触发按键",
        _ => "",
    }
}

fn paired(b: &Binding, key: Pos) -> bool {
    is_pair(b.mode) && b.partner == key
}

/// 把 `key` 改成 `new` 需要写的全部内容，包括配对键，以及不再配对的旧键。
fn plan(key: Pos, new: Binding, read: &mut dyn FnMut(Pos) -> Result<Binding, HidError>) -> Result<Vec<(Pos, Binding)>, HidError> {
    let old = read(key)?;
    let mut writes = vec![(key, new)];
    if is_pair(new.mode) {
        let other = read(new.partner)?;
        if other.mode != 0 && !paired(&other, key) {
            return Err(hid::error(tr("第二个键已绑定高级键，请重新选择").into()));
        }
        writes.push((new.partner, mirror(key, &new)));
    }
    let gone = old.partner;
    if is_pair(old.mode) && !paired(&new, gone) && gone != key && gone.0 < 6 && gone.1 < 21 && paired(&read(gone)?, key) {
        writes.push((gone, NONE));
    }
    Ok(writes)
}

fn read_binding(io: &mut Io, (row, col): Pos) -> Result<Binding, HidError> {
    Ok(decode(&io(&[6, 1, row, col])?))
}

/// 写入并返回每个相关键读回的内容。
fn write_binding(io: &mut Io, key: Pos, new: Binding) -> Result<Vec<(Pos, Binding)>, HidError> {
    let writes = plan(key, new, &mut |p| read_binding(io, p))?;
    commit(io, 4, 21, &writes.iter().map(|(p, b)| encode(*p, b)).collect::<Vec<_>>())?;
    writes.iter().map(|(p, _)| Ok((*p, read_binding(io, *p)?))).collect()
}

struct State {
    keys: Vec<(Pos, u16)>,
    /// 键盘上的内容，下标与 `keys` 一致
    saved: Vec<Binding>,
    key: Option<usize>,
    draft: Binding,
    /// 下一次点选键盘是在选第二个键
    picking: bool,
    hint: String,
}

impl State {
    fn select(&mut self, key: Option<usize>, hint: &str) {
        self.key = key.filter(|i| *i < self.saved.len());
        self.draft = self.key.map_or(NONE, |i| self.saved[i]);
        self.picking = false;
        self.hint = hint.into();
    }

    fn index(&self, pos: Pos) -> Option<usize> {
        self.keys.iter().position(|k| k.0 == pos)
    }

    fn pick(&mut self, i: usize) {
        let (Some(key), true) = (self.key, self.picking) else { return self.select(Some(i), "") };
        let Some(&(pos, code)) = self.keys.get(i) else { return };
        self.hint = if i == key {
            tr("第二个键不能是它自己").into()
        } else if !is_basic(code) {
            tr("第二个键只能是基础按键").into()
        } else if self.saved[i].mode != 0 && !paired(&self.saved[i], self.keys[key].0) {
            tr("该键已绑定高级键，请重新选择").into()
        } else {
            self.draft.partner = pos;
            self.draft.codes[1] = code;
            self.picking = false;
            String::new()
        };
    }

    fn set_mode(&mut self, mode: u8) {
        let Some(i) = self.key.filter(|_| mode != self.draft.mode && mode <= RS) else { return };
        self.draft = if self.saved[i].mode == mode { self.saved[i] } else { default_binding(mode, self.keys[i].1) };
        self.picking = is_pair(mode) && self.draft.partner == NO_PARTNER;
        self.hint.clear();
    }

    /// 返回这个键码能不能用
    fn set_code(&mut self, slot: usize, code: u16) -> bool {
        if slot >= shape(self.draft.mode).0 {
            return false;
        }
        self.hint = match code {
            0 => String::new(),
            _ if !is_basic(code) => tr("高级键只能触发「基础」分类里的按键").into(),
            0xE0.. if self.draft.mode == END => tr("松开触发不支持 Ctrl、Shift、Alt、Win").into(),
            _ => String::new(),
        };
        if self.hint.is_empty() {
            self.draft.codes[slot] = code;
            if code == 0 { self.draft.trps[slot] = 0 }
        }
        self.hint.is_empty()
    }
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { keys: Vec::new(), saved: Vec::new(), key: None, draft: NONE, picking: false, hint: String::new() }) };
}

fn slot_labels(s: &State) -> Vec<String> {
    let key_name = |pos: Pos| s.index(pos).map_or("？".into(), |i| keycodes::name(s.keys[i].1));
    match s.draft.mode {
        DKS => (1..=4).map(|i| fill("键 {}", &[&i])).collect(),
        MPT => (1..=3).map(|i| fill("第 {} 段触发", &[&i])).collect(),
        MT => vec![tr("单击触发").into(), tr("长按触发").into()],
        TGL => vec![tr("持续触发").into()],
        END => vec![tr("按下触发").into(), tr("松开触发").into()],
        SOCD | RS => {
            let other = if s.draft.partner == NO_PARTNER { tr("第二个键").into() } else { key_name(s.draft.partner) };
            vec![fill("{} 触发", &[&s.key.map_or(String::new(), |i| keycodes::name(s.keys[i].1))]), fill("{} 触发", &[&other])]
        }
        _ => Vec::new(),
    }
}

/// 只更新提示和按钮；拖动滑块时不能重建滑块。
fn render_status(w: &Widget, s: &State) {
    let data = w.global::<AdvancedData>();
    let changed = s.key.is_some_and(|i| s.draft != s.saved[i]);
    let bindable = s.key.is_some_and(|i| is_basic(s.keys[i].1));
    let problem = tr(if s.picking { "在上方键盘点选第二个键" } else { problem(&s.draft) });
    let hint = if !s.hint.is_empty() { &s.hint } else if (changed || s.picking) && bindable { problem } else { "" };
    data.set_hint(hint.into());
    data.set_can_apply(changed && bindable && problem.is_empty());
    data.set_can_revert(changed || s.picking);
    data.set_can_remove(s.key.is_some_and(|i| s.saved[i].mode != 0));
}

fn render(w: &Widget) {
    STATE.with_borrow(|s| {
        let data = w.global::<AdvancedData>();
        let partner = s.index(s.draft.partner);
        data.set_notes(crate::model(s.saved.iter().map(|b| NAMES.get(b.mode as usize).copied().unwrap_or(tr("未知")).into())));
        data.set_selected(crate::model((0..s.keys.len()).map(|i| s.key == Some(i) || s.key.is_some() && partner == Some(i))));
        let name = |i: usize| keycodes::name(s.keys[i].1);
        let title = match (s.key, partner) {
            (Some(a), Some(b)) => fill("{} 与 {}", &[&name(a), &name(b)]),
            (Some(a), None) => name(a),
            _ => String::new(),
        };
        data.set_title(title.into());
        data.set_has_key(s.key.is_some());
        data.set_bindable(s.key.is_some_and(|i| is_basic(s.keys[i].1)));
        data.set_mode(s.draft.mode.into());
        data.set_slots(crate::model(slot_labels(s).into_iter().enumerate().map(|(i, label)| {
            let code = s.draft.codes[i];
            Slot {
                label: label.into(),
                code: code.into(),
                name: if code == 0 { tr("点击选择").into() } else { keycodes::name(code).into() },
                steps: crate::model(STEPS.iter().filter(|_| s.draft.mode == DKS).map(|m| s.draft.trps[i] & m == *m).collect::<Vec<_>>()),
            }
        })));
        data.set_params(crate::model(params(s.draft.mode).iter().zip(s.draft.values).map(|(p, v)| Param {
            label: tr(p.0).into(),
            value: v.into(),
            minimum: p.1.into(),
            maximum: p.2.into(),
            travel: p.3,
        }).collect::<Vec<_>>()));
        data.set_priorities(crate::model(match (s.draft.mode, s.key, partner) {
            (SOCD, Some(a), Some(b)) => vec![tr("后覆盖").into(), fill("{} 优先", &[&name(a)]).into(), fill("{} 优先", &[&name(b)]).into(), tr("相抵消").into()],
            _ => Vec::new(),
        }));
        data.set_priority(s.draft.priority.into());
        data.set_has_partner(is_pair(s.draft.mode) && s.draft.partner != NO_PARTNER);
        render_status(w, s);
    });
}

pub fn load() {
    let keys: Vec<(Pos, u16)> = crate::keys().iter().map(|k| ((k.row, k.col), k.code)).collect();
    crate::run(
        move |dev| {
            let mut io = |cmd: &[u8]| hid::query(dev, cmd);
            let saved = keys.iter().map(|k| read_binding(&mut io, k.0)).collect::<Result<Vec<_>, _>>()?;
            Ok((keys, saved))
        },
        |w, result| {
            if let Some((keys, saved)) = result {
                STATE.with_borrow_mut(|s| {
                    (s.keys, s.saved) = (keys, saved);
                    s.select(s.key, "");
                });
            }
            render(w);
        },
    );
}

fn write(new: Binding, message: &'static str) {
    let Some(key) = STATE.with_borrow(|s| s.key.map(|i| s.keys[i].0)) else { return };
    crate::run(
        move |dev| write_binding(&mut |cmd| hid::query(dev, cmd), key, new),
        move |w, result| {
            STATE.with_borrow_mut(|s| {
                let message = if result.is_some() { message } else { "没有写入，已恢复为键盘上的内容" };
                for (pos, b) in result.into_iter().flatten() {
                    if let Some(i) = s.index(pos) { s.saved[i] = b }
                }
                // 写入期间可能已经点选了别的键
                if s.key.is_some_and(|i| s.keys[i].0 == key) { s.select(s.key, tr(message)) }
            });
            render(w);
        },
    );
}

pub fn bind(w: &Widget) {
    let data = w.global::<AdvancedData>();
    let weak = w.as_weak();
    let update = move |f: &mut dyn FnMut(&mut State)| {
        STATE.with_borrow_mut(f);
        if let Some(w) = weak.upgrade() { render(&w) }
    };
    data.on_pick({
        let update = update.clone();
        move |i| update(&mut |s| s.pick(i as usize))
    });
    data.on_set_mode({
        let update = update.clone();
        move |mode| update(&mut |s| s.set_mode(mode as u8))
    });
    data.on_set_code({
        let update = update.clone();
        move |slot, code| {
            let mut accepted = false;
            update(&mut |s| accepted = u16::try_from(code).is_ok_and(|c| s.set_code(slot as usize, c)));
            accepted
        }
    });
    data.on_toggle({
        let update = update.clone();
        move |slot, step| update(&mut |s| {
            let (Some(trp), Some(mask)) = (s.draft.trps.get_mut(slot as usize), STEPS.get(step as usize)) else { return };
            *trp = if *trp & mask == *mask { *trp & !mask } else { *trp | mask };
            s.hint.clear();
        })
    });
    data.on_set_priority({
        let update = update.clone();
        move |p| update(&mut |s| {
            s.draft.priority = p.clamp(0, 3) as u8;
            s.hint.clear();
        })
    });
    data.on_pick_partner({
        let update = update.clone();
        move || update(&mut |s| {
            s.picking = true;
            s.hint.clear();
        })
    });
    data.on_revert(move || update(&mut |s| s.select(s.key, "")));
    let weak = w.as_weak();
    data.on_set_param(move |i, value| {
        let Some(w) = weak.upgrade() else { return };
        let rows = w.global::<AdvancedData>().get_params();
        let Some(mut row) = rows.row_data(i as usize) else { return };
        // 滑块拖动时不会按步长取整
        let step = if row.travel { 100.0 } else { 1.0 };
        row.value = ((value / step).round() * step) as i32;
        STATE.with_borrow_mut(|s| {
            s.draft.values[i as usize] = row.value as u16;
            s.hint.clear();
            render_status(&w, s);
        });
        rows.set_row_data(i as usize, row);
    });
    data.on_apply(|| {
        let draft = STATE.with_borrow(|s| s.draft);
        if problem(&draft).is_empty() { write(draft, "已应用") }
    });
    data.on_remove(|| write(NONE, "已删除"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const A: Pos = (3, 1);
    const D: Pos = (3, 3);

    fn samples() -> [Binding; 7] {
        let pair = Binding { codes: [4, 7, 0, 0], values: [5, 0, 0], partner: D, ..NONE };
        [
            Binding { mode: DKS, codes: [4, 5, 0, 0xE1], trps: [1, 24, 0, 128], values: [1500, 3000, 0], ..NONE },
            Binding { mode: MPT, codes: [4, 5, 6, 0], values: [500, 1000, 1500], ..NONE },
            Binding { mode: MT, codes: [4, 0xE0, 0, 0], values: [200, 0, 0], ..NONE },
            Binding { mode: TGL, codes: [4, 0, 0, 0], values: [300, 0, 0], ..NONE },
            Binding { mode: END, codes: [4, 5, 0, 0], values: [50, 0, 0], ..NONE },
            Binding { mode: SOCD, priority: 1, ..pair },
            Binding { mode: RS, ..pair },
        ]
    }

    /// 只认 06 01 / 06 02 的假键盘；写 `broken` 的非空内容会失败。
    fn fake(memory: &mut HashMap<Pos, Vec<u8>>, broken: Option<Pos>) -> impl FnMut(&[u8]) -> Result<[u8; 64], HidError> {
        move |cmd| {
            let key = (cmd[2], cmd[3]);
            if cmd[1] == 2 {
                if broken == Some(key) && cmd[4] != 0 { return Err(hid::error("超时".into())) }
                memory.insert(key, cmd[4..].to_vec());
            }
            let mut r = [0; 64];
            r[..4].copy_from_slice(&cmd[..4]);
            let data = memory.get(&key).cloned().unwrap_or_default();
            r[4..4 + data.len()].copy_from_slice(&data);
            Ok(r)
        }
    }

    #[test]
    fn packs_like_the_web_driver() {
        let expected: [&[u8]; 7] = [
            &[1, 4, 0, 5, 0, 0, 0, 0xE1, 0, 1, 24, 0, 128, 0xDC, 5, 0xB8, 11],
            &[2, 4, 0, 5, 0, 6, 0, 0xF4, 1, 0xE8, 3, 0xDC, 5],
            &[3, 4, 0, 0xE0, 0, 200, 0],
            &[4, 4, 0, 0x2C, 1],
            &[5, 4, 0, 5, 0, 50, 0],
            &[6, 3, 3, 4, 0, 7, 0, 5, 0, 1],
            &[7, 3, 3, 4, 0, 7, 0, 5, 0],
        ];
        for (b, bytes) in samples().iter().zip(expected) {
            let packet = encode(A, b);
            assert_eq!(packet, [&[6, 2, 3, 1], bytes].concat());
            let mut r = [0; 64];
            r[..packet.len()].copy_from_slice(&packet);
            assert_eq!(decode(&r), *b);
            assert_eq!(problem(b), "");
        }
        assert_eq!(encode(D, &mirror(A, &samples()[5])), [6, 2, 3, 3, 6, 3, 1, 7, 0, 4, 0, 5, 0, 2]);
        assert_eq!(encode(A, &NONE), [6, 2, 3, 1, 0]);
    }

    #[test]
    fn rejects_incomplete_settings() {
        for mode in DKS..=RS {
            assert_ne!(problem(&default_binding(mode, 4)), "", "模式 {mode}");
        }
        let [dks, mpt, ..] = samples();
        assert_ne!(problem(&Binding { values: [3000, 1500, 0], ..dks }), "");
        assert_ne!(problem(&Binding { values: [500, 500, 1500], ..mpt }), "");
        assert_ne!(problem(&Binding { values: [500, 1000, 3400], ..mpt }), "");
    }

    #[test]
    fn pairs_are_written_and_cleared_together() {
        let mut memory = HashMap::new();
        let [.., mt, _, _, socd, _] = samples();
        write_binding(&mut fake(&mut memory, None), A, socd).unwrap();
        assert_eq!((memory[&A][0], memory[&D][0]), (SOCD, SOCD));
        // 从另一个键删除也要清除两边
        let mut other = memory.clone();
        write_binding(&mut fake(&mut other, None), D, NONE).unwrap();
        assert_eq!((other[&A][0], other[&D][0]), (0, 0));
        // 改成单键模式时，原来的配对键不能留下
        write_binding(&mut fake(&mut memory, None), A, mt).unwrap();
        assert_eq!((memory[&A][0], memory[&D][0]), (MT, 0));
        // 已有其他绑定的键不能当第二个键
        assert!(write_binding(&mut fake(&mut memory, None), D, Binding { partner: A, ..socd }).is_err());
    }

    #[test]
    fn failed_pair_restores_first_key() {
        let [.., mt, _, _, socd, _] = samples();
        let mut memory = HashMap::from([(A, encode(A, &mt)[4..].to_vec())]);
        assert!(write_binding(&mut fake(&mut memory, Some(D)), A, socd).is_err());
        let mut io = fake(&mut memory, None);
        assert_eq!(read_binding(&mut io, A).unwrap(), mt);
        assert_eq!(read_binding(&mut io, D).unwrap(), NONE);
    }

    /// Windows 认为正按着的键，13 表示 F13
    fn held() -> Vec<i32> {
        std::thread::sleep(std::time::Duration::from_millis(200));
        (0x7C..=0x7F).filter(|k| unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(*k) } < 0).map(|k| k - 0x7C + 13).collect()
    }

    /// 按住 → 时不能从 MPT 切走，否则键码会卡住。需要有人反复按住再松开 → 键。
    #[test]
    #[ignore]
    fn hw_held_switch() {
        use std::time::{Duration, Instant};
        let key = hid::read_status().unwrap().unwrap().keys.iter().find(|k| k.code == 0x4F).map(|k| (k.row, k.col)).unwrap();
        hid::with_device(|dev, _| {
            let mut io = |cmd: &[u8]| hid::query(dev, cmd);
            let mut old = io(&[6, 1, key.0, key.1])?;
            assert_eq!(old[4], 0, "→ 键已有高级功能，不测试");
            // 第一次按下之前不写任何东西；之后要在 60 秒内完成
            let deadline = std::cell::Cell::new(Instant::now() + Duration::from_secs(900));
            let wait = |pressed: bool| {
                while Instant::now() < deadline.get() {
                    let r = hid::query(dev, &[4, 3, 1, key.0])?;
                    let at = 4 + key.1 as usize * 2;
                    let travel = u16::from_le_bytes([r[at], r[at + 1]]);
                    if if pressed { travel > 2500 } else { travel == 0 } { return Ok(()) }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(hid::error("没有等到按键".into()))
            };
            let mpt = Binding { mode: MPT, codes: [0x68, 0x69, 0x6A, 0], values: [500, 1000, 1500], ..NONE };
            let result = (|| {
                wait(true)?;
                deadline.set(Instant::now() + Duration::from_secs(60));
                wait(false)?;
                write_binding(&mut io, key, mpt)?;
                wait(true)?;
                let pressed = held();
                let refused = write_binding(&mut io, key, NONE).is_err();
                wait(false)?;
                let released = held();
                write_binding(&mut io, key, NONE)?;
                Ok::<_, HidError>((pressed, refused, released, held()))
            })();
            old[1] = 2;
            let restored = io(&old[..21]);
            restored?;
            assert_eq!(result?, (vec![13, 14, 15], true, vec![], vec![]));
            Ok(())
        }).unwrap();
    }

    /// 需要插着键盘。对最后两个没有高级键的基础按键依次试七种模式，结束后恢复；几十毫秒内完成。
    #[test]
    #[ignore]
    fn hw_advanced_roundtrip() {
        assert!(held().is_empty(), "开始前已有键卡住");
        let keys = hid::read_status().unwrap().expect("未找到键盘").keys;
        hid::with_device(|dev, _| {
            let mut io = |cmd: &[u8]| hid::query(dev, cmd);
            let mut free = Vec::new();
            for k in keys.iter().rev().filter(|k| is_basic(k.code)) {
                let raw = io(&[6, 1, k.row, k.col])?;
                if free.len() < 2 && raw[4] == 0 { free.push(((k.row, k.col), raw)) }
            }
            let [(a, _), (b, _)] = free[..] else { panic!("没有两个空闲的键") };
            let results = samples().map(|s| {
                // 只用 F13..F16，万一卡住也不影响打字
                let s = Binding { codes: std::array::from_fn(|i| if s.codes[i] == 0 { 0 } else { 0x68 + i as u16 }), ..s };
                let new = if is_pair(s.mode) { Binding { partner: b, ..s } } else { s };
                (new, write_binding(&mut io, a, new))
            });
            for (_, mut raw) in free.iter().copied() {
                raw[1] = 2;
                let _ = io(&raw[..21]); // 失败由下面的断言发现，先保证两个键都恢复过
            }
            for (pos, raw) in &free {
                assert_eq!(read_binding(&mut io, *pos)?, decode(raw), "没有恢复原值");
            }
            assert!(held().is_empty(), "有键卡住");
            for (new, result) in results {
                let written = result.unwrap_or_else(|e| panic!("{}：{e}", NAMES[new.mode as usize]));
                assert_eq!(written[0], (a, new));
                if is_pair(new.mode) { assert_eq!(written[1], (b, mirror(a, &new))) }
            }
            Ok(())
        }).unwrap();
    }
}
