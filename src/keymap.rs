//! 改键页。
use crate::{KeymapData, Widget, hid, i18n::{fill, tr}, keycodes};
use hidapi::HidError;
use slint::ComponentHandle;
use std::{cell::RefCell, time::{Duration, Instant}};

type Pos = (u8, u8);
/// 向键盘发一条命令并取回响应；测试里换成假键盘。
pub type Io<'a> = dyn FnMut(&[u8]) -> Result<[u8; 64], HidError> + 'a;

const TRANSPARENT: u16 = 1;

struct Layer {
    codes: Vec<u16>,
    /// 读不到的默认键码是 `None`
    defaults: Vec<Option<u16>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Pending {
    Key(u16),
    Layer,
}

struct State {
    keys: Vec<Pos>,
    layer: u8,
    map: Layer,
    key: Option<usize>,
    pending: Option<Pending>,
    hint: String,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State {
        keys: Vec::new(),
        layer: 0,
        map: Layer { codes: Vec::new(), defaults: Vec::new() },
        key: None,
        pending: None,
        hint: String::new(),
    }) };
}

/// 等要写的键松开。按着时改掉它的功能，固件不会再发送原键码的“松开”，电脑上会一直显示按下。
fn wait_released(io: &mut Io, keys: &[Pos]) -> Result<(), HidError> {
    let start = Instant::now();
    for &(row, col) in keys {
        let at = 4 + col as usize * 2;
        while io(&[4, 3, 1, row])?[at..at + 2] != [0, 0] {
            if start.elapsed() > Duration::from_secs(1) {
                return Err(hid::error(tr("要修改的按键正被按着，请松开后重试").into()));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

/// 逐条写入并读回核对，内容相同的跳过；任何一条失败就把写过的恢复原值。
/// `prefix` 是命令里用来定位的字节数，读命令的子命令号总是写命令减一；`len` 是需要保存的原始响应长度。
pub fn commit(io: &mut Io, prefix: usize, len: usize, writes: &[Vec<u8>]) -> Result<(), HidError> {
    // 两种命令的行列号都是前缀的最后两个字节
    wait_released(io, &writes.iter().map(|w| (w[prefix - 2], w[prefix - 1])).collect::<Vec<_>>())?;
    let mut undo = Vec::new();
    let mut write_all = || {
        for w in writes {
            let mut read = w[..prefix].to_vec();
            read[1] -= 1;
            let mut old = io(&read)?;
            if old[prefix..w.len()] == w[prefix..] {
                continue;
            }
            old[1] = w[1];
            undo.push(old[..len].to_vec());
            io(w)?;
            if io(&read)?[prefix..w.len()] != w[prefix..] {
                return Err(hid::error(tr("键盘没有按原样保存改动").into()));
            }
        }
        Ok(())
    };
    let Err(e) = write_all() else { return Ok(()) };
    // 每一条都要尝试，不能因为前一条失败就停下
    let failed = undo.iter().rev().filter(|old| io(old).is_err()).count();
    Err(if failed == 0 { e } else { hid::error(fill("{}；有 {} 个键没能恢复原值，请刷新后检查", &[&e, &failed])) })
}

fn is_fn(code: u16) -> bool {
    (0xF100..=0xF103).contains(&code)
}

/// 改成 Fn 键时，更高层的同一位置必须是穿透，否则按住 Fn 后这个键会变成别的键（网页驱动同样处理）。
fn writes(layer: u8, (row, col): Pos, code: u16) -> Vec<Vec<u8>> {
    let write = |layer: u8, code: u16| [&[3, 4, layer, row, col][..], &code.to_le_bytes()].concat();
    let mut all = vec![write(layer, code)];
    if is_fn(code) {
        all.extend((layer + 1..4).map(|l| write(l, TRANSPARENT)));
    }
    all
}

fn code_at(row: &[u8; 64], col: u8) -> u16 {
    let i = 4 + col as usize * 2;
    u16::from_le_bytes([row[i], row[i + 1]])
}

fn read_layer(io: &mut Io, layer: u8, keys: &[Pos]) -> Result<Layer, HidError> {
    let rows = (0..6).map(|row| io(&[3, 1, layer, row])).collect::<Result<Vec<_>, _>>()?;
    let system = io(&[2, 4, 1])?[3];
    // 不支持读默认键码的键盘仍然可以改键
    let defaults = (0..6).map(|row| io(&[3, 6, (system & 15) << 4 | layer, row]).ok()).collect::<Option<Vec<_>>>();
    Ok(Layer {
        codes: keys.iter().map(|k| code_at(&rows[k.0 as usize], k.1)).collect(),
        defaults: keys
            .iter()
            .map(|k| Some(code_at(&defaults.as_ref()?[k.0 as usize], k.1)).filter(|c| *c != 0xFFFF && (layer > 0 || *c != 0)))
            .collect(),
    })
}

fn render(w: &Widget) {
    STATE.with_borrow(|s| {
        let data = w.global::<KeymapData>();
        let name = |c: u16| keycodes::name(c);
        let key = s.key.map(|i| (s.map.codes[i], s.map.defaults[i]));
        data.set_layer(s.layer.into());
        // 默认层的键名已经印在键帽上，不重复显示
        data.set_notes(crate::model(s.map.codes.iter().map(|c| if s.layer == 0 { "".into() } else { name(*c).into() })));
        data.set_selected(crate::model((0..s.map.codes.len()).map(|i| s.key == Some(i))));
        data.set_current(key.map_or(-1, |k| k.0.into()));
        data.set_title(match key {
            Some((code, Some(default))) => fill("当前：{}　默认：{}", &[&name(code), &name(default)]),
            Some((code, None)) => fill("当前：{}　默认：读不到", &[&name(code)]),
            None => String::new(),
        }.into());
        data.set_can_restore_key(key.is_some_and(|(code, default)| default.is_some_and(|d| d != code)));
        let known = !s.map.defaults.is_empty() && s.map.defaults.iter().all(Option::is_some);
        data.set_can_restore_layer(known && s.map.codes.iter().zip(&s.map.defaults).any(|(c, d)| Some(*c) != *d));
        let no_fn = s.layer == 0 && !s.map.codes.is_empty() && !s.map.codes.iter().any(|c| is_fn(*c));
        data.set_hint(if no_fn { tr("注意：默认层已没有 Fn 键，无法进入 Fn 层").into() } else { s.hint.as_str().into() });
        data.set_confirm(match s.pending {
            Some(Pending::Key(code)) => fill("改为 {} 会把更高层同一位置的键清为穿透，继续吗？", &[&name(code)]),
            Some(Pending::Layer) => {
                let layer = if s.layer == 0 { tr("默认层").to_string() } else { fill("Fn{} 层", &[&s.layer]) };
                let note = if s.layer < 3 { tr("恢复为 Fn 的键，更高层同一位置会清为穿透") } else { "" };
                fill("把{}全部恢复为默认？{}", &[&layer, &note])
            }
            None => String::new(),
        }.into());
    });
}

fn load_layer(layer: u8) {
    let keys: Vec<Pos> = crate::keys().iter().map(|k| (k.row, k.col)).collect();
    crate::run(
        move |dev| Ok((read_layer(&mut |cmd| hid::query(dev, cmd), layer, &keys)?, keys)),
        move |w, result| {
            if let Some((map, keys)) = result {
                STATE.with_borrow_mut(|s| {
                    s.key = s.key.filter(|i| *i < keys.len());
                    (s.layer, s.map, s.keys, s.pending) = (layer, map, keys, None);
                });
            }
            render(w);
        },
    );
}

pub fn load() {
    load_layer(STATE.with_borrow(|s| s.layer));
}

/// 写完重新读取；默认层的键名在公共布局里，要整体刷新。
fn finish(layer: u8, written: Option<()>) {
    if written.is_some() {
        if layer == 0 { crate::refresh() } else { load_layer(layer) }
    }
}

fn assign(code: u16) {
    let Some((layer, pos, old)) = STATE.with_borrow(|s| s.key.map(|i| (s.layer, s.keys[i], s.map.codes[i]))) else { return };
    crate::run(
        move |dev| {
            // 网页驱动同样不允许：已绑定高级键的键不再按普通键码工作
            if hid::query(dev, &[6, 1, pos.0, pos.1]).is_ok_and(|r| r[4] != 0) {
                return Err(hid::error(tr("该键已绑定高级键，请先到「高级键」页删除绑定").into()));
            }
            commit(&mut |cmd| hid::query(dev, cmd), 5, 7, &writes(layer, pos, code))
        },
        move |_, written| {
            if written.is_some() && layer == 0 && is_fn(old) && !is_fn(code) {
                STATE.with_borrow_mut(|s| {
                    let left = s.map.codes.iter().filter(|c| is_fn(**c)).count().saturating_sub(1);
                    s.hint = fill("已覆盖 {}，默认层还剩 {} 个 Fn 键", &[&keycodes::name(old), &left]);
                });
            }
            finish(layer, written);
        },
    );
}

fn restore_layer() {
    let (layer, keys) = STATE.with_borrow(|s| (s.layer, s.keys.clone()));
    crate::run(
        move |dev| {
            let mut io = |cmd: &[u8]| hid::query(dev, cmd);
            let map = read_layer(&mut io, layer, &keys)?;
            let mut all = Vec::new();
            for ((pos, code), default) in keys.iter().zip(map.codes).zip(map.defaults) {
                let default = default.ok_or_else(|| hid::error(tr("读不到默认键码").into()))?;
                if default != code {
                    all.extend(writes(layer, *pos, default));
                }
            }
            commit(&mut io, 5, 7, &all)
        },
        move |_, written| finish(layer, written),
    );
}

pub fn bind(w: &Widget) {
    let data = w.global::<KeymapData>();
    let weak = w.as_weak();
    // 改状态并重绘
    let update = move |f: &dyn Fn(&mut State)| {
        STATE.with_borrow_mut(f);
        if let Some(w) = weak.upgrade() { render(&w) }
    };
    data.on_set_layer({
        let update = update.clone();
        move |layer| {
            update(&|s| (s.hint, s.pending) = (String::new(), None));
            load_layer(layer.clamp(0, 3) as u8);
        }
    });
    data.on_pick({
        let update = update.clone();
        move |i| update(&|s| {
            s.key = Some(i as usize).filter(|i| *i < s.keys.len());
            (s.hint, s.pending) = (String::new(), None);
        })
    });
    // 改成 Fn 键会清掉更高层的映射，先问一句
    let request = {
        let update = update.clone();
        move |code: u16| {
            let ask = is_fn(code) && STATE.with_borrow(|s| s.layer < 3);
            update(&|s| (s.hint, s.pending) = (String::new(), ask.then_some(Pending::Key(code))));
            if !ask { assign(code) }
        }
    };
    data.on_assign({
        let request = request.clone();
        move |code| if let Ok(code) = u16::try_from(code) { request(code) }
    });
    data.on_restore_key(move || {
        let default = STATE.with_borrow(|s| s.key.and_then(|i| s.map.defaults[i]));
        if let Some(code) = default { request(code) }
    });
    data.on_restore_layer({
        let update = update.clone();
        move || update(&|s| s.pending = Some(Pending::Layer))
    });
    data.on_answer(move |yes| {
        let pending = STATE.with_borrow(|s| s.pending);
        update(&|s| s.pending = None);
        match pending {
            Some(Pending::Key(code)) if yes => assign(code),
            Some(Pending::Layer) if yes => restore_layer(),
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fn_key_clears_higher_layers() {
        assert_eq!(writes(0, (3, 1), 0x2A), [[3, 4, 0, 3, 1, 0x2A, 0]]);
        assert_eq!(writes(1, (3, 1), 0xF102), [[3, 4, 1, 3, 1, 2, 0xF1], [3, 4, 2, 3, 1, 1, 0], [3, 4, 3, 3, 1, 1, 0]]);
    }

    #[test]
    fn reads_layer_without_default_support() {
        let mut io = |cmd: &[u8]| {
            let mut r = [0; 64];
            r[..cmd.len()].copy_from_slice(cmd);
            match cmd {
                [3, 1, 0, 3] => r[4..8].copy_from_slice(&[0x39, 0, 4, 0]),
                [3, 6, ..] => return Err(hid::error("不支持".into())),
                _ => {}
            }
            Ok(r)
        };
        let map = read_layer(&mut io, 0, &[(3, 0), (3, 1)]).unwrap();
        assert_eq!((map.codes, map.defaults), (vec![0x39, 4], vec![None, None]));
    }

    #[test]
    fn waits_until_keys_are_released() {
        // 行 3 列 1 按下 `presses` 次读取后松开；写入必须在松开之后
        let run = |mut presses: u32| {
            let mut written = false;
            let result = commit(&mut |cmd| {
                let mut r = [0; 64];
                if cmd[0] == 4 {
                    assert_eq!(cmd, [4, 3, 1, 3]);
                    r[6] = (presses > 0) as u8;
                    presses = presses.saturating_sub(1);
                } else {
                    written |= cmd[1] == 4;
                    r[5] = if written { 8 } else { 4 };
                }
                Ok(r)
            }, 5, 7, &writes(3, (3, 1), 8));
            (result.is_ok(), written)
        };
        assert_eq!(run(0), (true, true));
        assert_eq!(run(2), (true, true));
        assert_eq!(run(u32::MAX), (false, false));
    }

    #[test]
    fn failed_write_rolls_back() {
        let mut memory = [[4u8, 0], [5, 0]];
        let mut io = |cmd: &[u8]| {
            if cmd[0] == 4 { return Ok([0; 64]) }
            let col = cmd[4] as usize;
            if cmd[1] == 4 {
                // 第二个键的新值写不进去
                if col == 1 && cmd[5] == 9 { return Err(hid::error("超时".into())) }
                memory[col].copy_from_slice(&cmd[5..7]);
            }
            let mut r = [0; 64];
            r[..5].copy_from_slice(&cmd[..5]);
            r[5..7].copy_from_slice(&memory[col]);
            Ok(r)
        };
        let all = [writes(3, (0, 0), 8), writes(3, (0, 1), 9)].concat();
        assert!(commit(&mut io, 5, 7, &all).is_err());
        assert_eq!(memory, [[4, 0], [5, 0]]);
    }

    /// 需要插着键盘。只动 Fn2、Fn3 层的最后一个键，结束后恢复。
    #[test]
    #[ignore]
    fn hw_keymap_roundtrip() {
        hid::with_device(|dev, _| {
            let mut io = |cmd: &[u8]| hid::query(dev, cmd);
            let mut key = None;
            for row in 0..6 {
                let r = io(&[3, 1, 0, row])?;
                key = (0..21).rev().find(|col| code_at(&r, *col) != 0).map(|col| (row, col)).or(key);
            }
            let (row, col) = key.expect("没有按键");
            let read = |io: &mut Io| Ok::<_, HidError>([io(&[3, 3, 2, row, col])?, io(&[3, 3, 3, row, col])?]);
            let old = read(&mut io)?;
            let plain = commit(&mut io, 5, 7, &writes(3, (row, col), 0x73)).and_then(|_| read(&mut io));
            let fn_key = commit(&mut io, 5, 7, &writes(2, (row, col), 0xF103)).and_then(|_| read(&mut io));
            for mut r in old {
                r[1] = 4;
                let _ = io(&r[..7]); // 失败由下面的断言发现，先保证每一条都恢复过
            }
            assert_eq!(read(&mut io)?.map(|r| [r[5], r[6]]), old.map(|r| [r[5], r[6]]), "没有恢复原值");
            assert_eq!(plain?[1][5..7], [0x73, 0]);
            assert_eq!(fn_key?.map(|r| [r[5], r[6]]), [[3, 0xF1], [1, 0]]);
            let map = read_layer(&mut io, 3, &[(row, col)])?;
            println!("行 {row} 列 {col}，Fn3 默认键码 {:?}", map.defaults);
            Ok(())
        }).unwrap().expect("未找到键盘");
    }
}
