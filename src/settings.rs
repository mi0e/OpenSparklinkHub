//! 设备设置页。
use crate::{SettingsData, Widget, hid, i18n::tr};
use hidapi::{HidDevice, HidError};
use slint::{ComponentHandle, Model};
use std::{cell::RefCell, thread::sleep, time::{Duration, Instant}};

const RATES: [&str; 7] = ["8000 Hz", "4000 Hz", "2000 Hz", "1000 Hz", "500 Hz", "250 Hz", "125 Hz"];
/// 网页提供的休眠分钟数，0 是永不
const SLEEP: [u16; 13] = [1, 2, 3, 5, 10, 15, 20, 25, 30, 45, 60, 120, 0];
const NAME_LEN: usize = 32;

struct State {
    firmware: String,
    serial: String,
    rates: Vec<u8>,
    rate: u8,
    system: u8,
    /// 较老的固件没有休眠和防自显设置
    sleep: Option<u16>,
    shake: Option<u8>,
}

thread_local!(static RATE_LIST: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });

fn device_info(r: &[u8; 64]) -> (String, String) {
    let join = |bytes: &[u8], sep| bytes.iter().map(u8::to_string).collect::<Vec<_>>().join(sep);
    (join(&r[8..12], "."), join(&r[17..29], ""))
}

fn rate_list(r: &[u8; 64]) -> Vec<u8> {
    r[4..].iter().take(r[3] as usize).copied().filter(|v| (*v as usize) < RATES.len()).collect()
}

/// 与网页相同，只留汉字、字母和数字；最多 32 字节，不截断半个字。
fn clean_name(text: &str) -> String {
    let mut name: String = text.chars().filter(|c| c.is_ascii_alphanumeric() || ('\u{4e00}'..='\u{9fa5}').contains(c)).collect();
    while name.len() > NAME_LEN {
        name.pop();
    }
    name
}

fn rename_command(index: u8, name: &str) -> [u8; 4 + NAME_LEN] {
    let mut cmd = [0; 4 + NAME_LEN];
    cmd[..4].copy_from_slice(&[2, 3, 4, index]);
    cmd[4..4 + name.len()].copy_from_slice(name.as_bytes());
    cmd
}

fn read(dev: &HidDevice) -> Result<State, HidError> {
    let (firmware, serial) = device_info(&hid::query(dev, &[1, 2])?);
    Ok(State {
        firmware,
        serial,
        rates: rate_list(&hid::query(dev, &[2, 5, 0])?),
        rate: hid::query(dev, &[2, 5, 1])?[3],
        system: hid::query(dev, &[2, 4, 1])?[3],
        sleep: hid::query(dev, &[2, 0x0D, 1]).ok().map(|r| u16::from_le_bytes([r[3], r[4]])),
        shake: hid::query(dev, &[2, 0x10, 1]).ok().map(|r| r[3]),
    })
}

fn verify(ok: bool) -> Result<(), HidError> {
    if ok { Ok(()) } else { Err(hid::error(tr("键盘没有接受这次改动").into())) }
}

/// 切换回报率时键盘可能重新枚举，原来的句柄随之失效，所以反复重新打开，直到读回新值。
fn set_rate(dev: &HidDevice, value: u8) -> Result<(), HidError> {
    let sent = hid::query(dev, &[2, 5, 2, value]);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        sleep(Duration::from_millis(300));
        if let Ok(Some(true)) = hid::with_device(|dev, _| Ok(hid::query(dev, &[2, 5, 1])?[3] == value)) {
            return Ok(());
        }
    }
    sent.and(verify(false))
}

fn set_system(dev: &HidDevice, value: u8) -> Result<(), HidError> {
    hid::query(dev, &[2, 4, 2, value])?;
    verify(hid::query(dev, &[2, 4, 1])?[3] == value)
}

fn set_sleep(dev: &HidDevice, minutes: u16) -> Result<(), HidError> {
    let [lo, hi] = minutes.to_le_bytes();
    hid::query(dev, &[2, 0x0D, 0, lo, hi])?;
    verify(hid::query(dev, &[2, 0x0D, 1])?[3..5] == [lo, hi])
}

fn set_shake(dev: &HidDevice, value: u8) -> Result<(), HidError> {
    hid::query(dev, &[2, 0x10, 0, value])?;
    verify(hid::query(dev, &[2, 0x10, 1])?[3] == value)
}

fn rename(dev: &HidDevice, index: u8, name: &str) -> Result<(), HidError> {
    let cmd = rename_command(index, name);
    hid::query(dev, &cmd)?;
    verify(hid::query(dev, &[2, 3, 3, index])?[4..4 + NAME_LEN] == cmd[4..])
}

fn show(w: &Widget, s: State) {
    let data = w.global::<SettingsData>();
    data.set_model(w.get_name());
    data.set_firmware(s.firmware.into());
    data.set_serial(s.serial.into());
    data.set_profiles(w.get_profiles());
    data.set_rates(crate::model(s.rates.iter().map(|r| RATES[*r as usize].into())));
    data.set_rate(s.rates.iter().position(|r| *r == s.rate).map_or(-1, |i| i as i32));
    data.set_system(s.system.into());
    data.set_has_sleep(s.sleep.is_some());
    data.set_sleep(s.sleep.and_then(|v| SLEEP.iter().position(|m| *m == v)).map_or(-1, |i| i as i32));
    data.set_has_shake(s.shake.is_some());
    data.set_shake(s.shake.unwrap_or(0).into());
    RATE_LIST.set(s.rates);
}

/// 执行一次写入，然后不论成败都显示键盘里的真实值。`reload` 表示改动会影响标题栏或其他页面。
fn change(w: &slint::Weak<Widget>, reload: bool, work: impl FnOnce(&HidDevice) -> Result<(), HidError> + Send + 'static) {
    let Some(w) = w.upgrade() else { return };
    w.global::<SettingsData>().set_busy(true);
    crate::run(
        move |dev| {
            let error = work(dev).err();
            // 键盘可能已重新枚举，重新打开再读
            let state = hid::with_device(|dev, _| read(dev))?.ok_or_else(|| hid::error(tr("键盘已断开").into()))?;
            Ok((state, error.map(|e| e.to_string())))
        },
        move |w, result| {
            w.global::<SettingsData>().set_busy(false);
            let Some((state, error)) = result else { return };
            show(w, state);
            match error {
                Some(e) => w.set_error(e.into()),
                None if reload => crate::refresh(),
                None => {}
            }
        },
    );
}

pub fn bind(w: &Widget) {
    let data = w.global::<SettingsData>();
    data.set_sleeps(crate::model(SLEEP.map(|m| if m == 0 { tr("永不").into() } else { slint::format!("{m}") })));
    data.on_clean_name(|text| clean_name(&text).into());
    let weak = w.as_weak();
    data.on_set_rate(move |i| {
        if let Some(value) = RATE_LIST.with_borrow(|r| r.get(i as usize).copied()) {
            change(&weak, true, move |dev| set_rate(dev, value));
        }
    });
    let weak = w.as_weak();
    data.on_set_system(move |v| change(&weak, true, move |dev| set_system(dev, (v == 1) as u8)));
    let weak = w.as_weak();
    data.on_set_sleep(move |i| {
        if let Some(&minutes) = SLEEP.get(i as usize) {
            change(&weak, false, move |dev| set_sleep(dev, minutes));
        }
    });
    let weak = w.as_weak();
    data.on_set_shake(move |v| change(&weak, false, move |dev| set_shake(dev, (v == 1) as u8)));
    let weak = w.as_weak();
    data.on_rename(move |i, text| {
        let name = clean_name(&text);
        let count = weak.upgrade().map_or(0, |w| w.get_profiles().row_count());
        if !name.is_empty() && (i as usize) < count {
            change(&weak, true, move |dev| rename(dev, i as u8, &name));
        }
    });
    let weak = w.as_weak();
    data.on_factory_reset(move || change(&weak, true, |dev| {
        hid::query(dev, &[2, 1, 0])?;
        sleep(Duration::from_secs(3)); // 键盘重建设置需要时间，网页也等这么久
        Ok(())
    }));
}

pub fn load() {
    crate::run(read, |w, state| if let Some(s) = state { show(w, s) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_responses() {
        let mut r = [0; 64];
        r[8..12].copy_from_slice(&[1, 0, 2, 13]);
        r[17..29].copy_from_slice(&[1, 2, 3, 40, 50, 60, 7, 8, 9, 100, 0, 255]);
        assert_eq!(device_info(&r), ("1.0.2.13".into(), "1234050607891000255".into()));
        let mut r = [0; 64];
        r[..9].copy_from_slice(&[2, 5, 0, 4, 0, 3, 4, 9, 5]); // 9 不是已知档位，5 超出数量
        assert_eq!(rate_list(&r), [0, 3, 4]);
    }

    #[test]
    fn cleans_profile_names() {
        assert_eq!(clean_name(" 游戏-A 1!😀"), "游戏A1");
        assert_eq!(clean_name(&"键".repeat(20)), "键".repeat(10)); // 30 字节，第 11 个字放不下
        assert_eq!(clean_name(&"a".repeat(40)).len(), 32);
        let cmd = rename_command(2, "游戏");
        assert_eq!(cmd[..10], [2, 3, 4, 2, 0xE6, 0xB8, 0xB8, 0xE6, 0x88, 0x8F]);
        assert!(cmd[10..].iter().all(|b| *b == 0));
    }

    fn roundtrip<T: Copy + PartialEq + std::fmt::Debug>(
        get: impl Fn(&HidDevice) -> Result<T, HidError>,
        set: impl Fn(&HidDevice, T) -> Result<(), HidError>,
        other: impl Fn(T) -> T,
    ) {
        // 每一步都重新打开，切换回报率后旧句柄可能失效
        let open = |f: &dyn Fn(&HidDevice) -> Result<T, HidError>| hid::with_device(|dev, _| f(dev)).map(|v| v.expect("未找到键盘"));
        let old = open(&get).unwrap();
        let new = other(old);
        let wrote = open(&|dev| set(dev, new).map(|_| new));
        let got = open(&get);
        let restored = open(&|dev| set(dev, old).map(|_| old));
        wrote.unwrap();
        assert_ne!(new, old);
        assert_eq!(got.unwrap(), new);
        restored.unwrap();
        assert_eq!(open(&get).unwrap(), old);
    }

    #[test]
    #[ignore]
    fn hw_sleep_and_shake_roundtrip() {
        roundtrip(|dev| Ok(read(dev)?.sleep.unwrap()), set_sleep, |m| if m == 30 { 45 } else { 30 });
        roundtrip(|dev| Ok(read(dev)?.shake.unwrap()), set_shake, |v| 1 - v);
    }

    #[test]
    #[ignore]
    fn hw_rate_roundtrip() {
        roundtrip(|dev| Ok(read(dev)?.rate), set_rate, |v| if v == 3 { 2 } else { 3 });
    }

    #[test]
    #[ignore]
    fn hw_system_roundtrip() {
        roundtrip(|dev| Ok(read(dev)?.system), set_system, |v| 1 - v);
    }

    #[test]
    #[ignore]
    fn hw_rename_roundtrip() {
        let name = |dev: &HidDevice| Ok(<[u8; NAME_LEN]>::try_from(&hid::query(dev, &[2, 3, 3, 3])?[4..4 + NAME_LEN]).unwrap());
        // 原名可能不是合法 UTF-8（例如全 FF），所以按字节写回
        roundtrip(
            name,
            |dev, bytes| hid::query(dev, &[&[2, 3, 4, 3], &bytes[..]].concat()).map(|_| ()),
            |_| rename_command(3, "测试A1")[4..].try_into().unwrap(),
        );
    }
}
