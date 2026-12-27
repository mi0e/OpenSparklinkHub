//! Sparklink 键盘协议：64 字节报文、报告 ID 0、小端。键盘会自行保存改动，没有单独的保存命令。
use crate::i18n::{fill, tr};
use hidapi::{HidApi, HidDevice, HidError};
use std::time::{Duration, Instant};

const VENDORS: [u16; 3] = [0x1CA6, 0x38A6, 0x31E3];
const RATES: [&str; 7] = ["8000 Hz", "4000 Hz", "2000 Hz", "1000 Hz", "500 Hz", "250 Hz", "125 Hz"];

const DEVICE_INFO: &[u8] = &[1, 2];
const POLLING_RATE: &[u8] = &[2, 5, 1];
const PROFILE_COUNT: &[u8] = &[2, 3, 0];
const PROFILE: &[u8] = &[2, 3, 1];
const LIGHTING: &[u8] = &[5, 1, 0, 0];

#[derive(Debug, Default, PartialEq)]
pub struct Status {
    pub name: String,
    pub firmware: String,
    pub rate: String,
    pub profiles: Vec<String>,
    pub active: u8,
    pub light: String,
    pub keys: Vec<Key>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub row: u8,
    pub col: u8,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    /// 默认层的键码
    pub code: u16,
}

/// 发送命令并等待回显了整条命令的响应，读写都适用。
pub fn query(dev: &HidDevice, cmd: &[u8]) -> Result<[u8; 64], HidError> {
    exchange(dev, cmd, cmd.len())
}

/// 同 `query`，但只要求响应的前 `echo` 个字节与命令一致。
pub fn exchange(dev: &HidDevice, cmd: &[u8], echo: usize) -> Result<[u8; 64], HidError> {
    let mut out = [0u8; 65]; // 首字节是报告 ID
    out[1..=cmd.len()].copy_from_slice(cmd);
    let mut buf = [0u8; 64];
    while dev.read_timeout(&mut buf, 0)? > 0 {} // 丢弃上一次迟到的响应
    dev.write(&out)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let n = dev.read_timeout(&mut buf, left.as_millis() as i32)?;
        // 键盘会主动上报其他事件，只认回显了命令的响应
        if n == 64 && buf[..echo] == cmd[..echo] {
            return Ok(buf);
        }
        // 固件把回显的第 2 或第 3 字节换成 FF，表示不支持该命令
        if n == 64 && buf[0] == cmd[0] && (buf[1] == 0xFF || buf[1] == cmd[1] && buf[2] == 0xFF) {
            return Err(error(fill("键盘不支持命令 {}", &[&format!("{cmd:02X?}")])));
        }
    }
    Err(error(fill("键盘未响应命令 {}", &[&format!("{cmd:02X?}")])))
}

pub fn error(message: String) -> HidError {
    HidError::HidApiError { message }
}

fn firmware(r: &[u8; 64]) -> String {
    r[8..12].iter().map(u8::to_string).collect::<Vec<_>>().join(".")
}

fn rate(r: &[u8; 64]) -> String {
    RATES.get(r[3] as usize).map_or_else(|| fill("未知 ({})", &[&r[3]]), |s| s.to_string())
}

fn profile_name(index: u8, r: &[u8; 64]) -> String {
    let name: Vec<u8> = r[4..36].iter().copied().filter(|b| *b != 0).collect();
    match String::from_utf8(name) {
        Ok(s) if !s.trim().is_empty() => s,
        _ => fill("配置 {}", &[&(index as u32 + 1)]),
    }
}

fn light(r: &[u8; 64]) -> String {
    if r[4] == 0 { tr("关闭").into() } else { fill("亮度 {}", &[&r[6]]) }
}

/// 布局的每一项是 2 字节：高 5 位行、中 7 位列（都以 1/4 键为单位）、低 4 位键宽代码。
fn parse_keys(row: u8, style: &[u8; 64], codes: &[u8; 64]) -> Vec<Key> {
    const WIDTHS: [f32; 12] = [0.0, 1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 2.75, 6.25, 6.5, 7.0];
    (0..21)
        .filter_map(|col| {
            let v = u16::from_le_bytes([style[3 + col * 2], style[4 + col * 2]]);
            let w = *WIDTHS.get((v & 15) as usize).filter(|w| **w > 0.0)?; // 12 以上是旋钮和屏幕
            let (x, y) = ((v >> 4 & 127) as f32 / 4.0, (v >> 11) as f32 / 4.0);
            Some(Key { row, col: col as u8, x, y, w, code: u16::from_le_bytes([codes[4 + col * 2], codes[5 + col * 2]]) })
        })
        .collect()
}

fn read_keys(dev: &HidDevice) -> Result<Vec<Key>, HidError> {
    let mut keys = Vec::new();
    for row in 0..6 {
        keys.extend(parse_keys(row, &query(dev, &[3, 5, row])?, &query(dev, &[3, 1, 0, row])?));
    }
    // 没有 F 区的键盘从第 1 行开始，去掉上方空白
    let top = keys.iter().map(|k| k.y).fold(f32::INFINITY, f32::min);
    keys.iter_mut().for_each(|k| k.y -= top);
    Ok(keys)
}

/// 没有插键盘时返回 `None`。每次用完即关闭设备，不与网页驱动长期争用。
pub fn read_status() -> Result<Option<Status>, HidError> {
    with_device(status)
}

/// 切换键盘的当前配置，返回切换后重新读到的状态。
pub fn switch_profile(index: u8) -> Result<Option<Status>, HidError> {
    with_device(|dev, name| {
        query(dev, &[2, 3, 2, index])?;
        std::thread::sleep(Duration::from_millis(500)); // 键盘载入配置需要时间，网页驱动也等这么久
        let s = status(dev, name)?;
        if s.active == index { Ok(s) } else { Err(error(fill("键盘仍在使用配置 {}", &[&(s.active as u32 + 1)]))) }
    })
}

/// 打开键盘并执行 `work`；没有插键盘时返回 `None`。
pub fn with_device<T>(work: impl FnOnce(&HidDevice, &str) -> Result<T, HidError>) -> Result<Option<T>, HidError> {
    let api = HidApi::new()?;
    let Some(info) = api
        .device_list()
        .find(|d| d.usage_page() == 0xFFB0 && d.usage() == 1 && VENDORS.contains(&d.vendor_id()))
    else {
        return Ok(None);
    };
    let dev = info.open_device(&api)?;
    work(&dev, info.product_string().unwrap_or(tr("Sparklink 键盘"))).map(Some)
}

fn status(dev: &HidDevice, name: &str) -> Result<Status, HidError> {
    let count = query(dev, PROFILE_COUNT)?[3].min(4); // 协议最多 4 个配置
    let profiles = (0..count).map(|i| Ok(profile_name(i, &query(dev, &[2, 3, 3, i])?))).collect::<Result<_, HidError>>()?;
    Ok(Status {
        name: name.to_string(),
        firmware: firmware(&query(dev, DEVICE_INFO)?),
        rate: rate(&query(dev, POLLING_RATE)?),
        profiles,
        active: query(dev, PROFILE)?[3],
        light: light(&query(dev, LIGHTING)?),
        keys: read_keys(dev)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(at: usize, bytes: &[u8]) -> [u8; 64] {
        let mut p = [0; 64];
        p[at..at + bytes.len()].copy_from_slice(bytes);
        p
    }

    #[test]
    fn decodes_responses() {
        assert_eq!(firmware(&packet(8, &[1, 0, 2, 13])), "1.0.2.13");
        assert_eq!(rate(&packet(3, &[0])), "8000 Hz");
        assert_eq!(rate(&packet(3, &[99])), "未知 (99)");
        assert_eq!(profile_name(1, &packet(4, "游戏".as_bytes())), "游戏");
        assert_eq!(profile_name(1, &packet(4, &[0xFF; 32])), "配置 2");
        assert_eq!(light(&packet(4, &[0, 1, 4])), "关闭");
        assert_eq!(light(&packet(4, &[1, 1, 4])), "亮度 4");
    }

    #[test]
    fn parses_layout() {
        // AE64-MAX 的 CapsLock、A 和其后的空位
        let keys = parse_keys(3, &packet(3, &[0x04, 0x60, 0x71, 0x60, 0, 0]), &packet(4, &[0x39, 0, 0x04, 0, 0, 0]));
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], Key { row: 3, col: 0, x: 0.0, y: 3.0, w: 1.75, code: 0x39 });
        assert_eq!(keys[1], Key { row: 3, col: 1, x: 1.75, y: 3.0, w: 1.0, code: 4 });
    }

    /// 需要插着键盘：cargo test -- --ignored --nocapture
    #[test]
    #[ignore]
    fn reads_real_keyboard() {
        let api = HidApi::new().unwrap();
        let info = api.device_list().find(|d| d.usage_page() == 0xFFB0).expect("未找到键盘");
        let dev = info.open_device(&api).unwrap();
        for cmd in [DEVICE_INFO, POLLING_RATE, PROFILE_COUNT, PROFILE, &[2, 3, 3, 0], LIGHTING] {
            let t = Instant::now();
            let r = query(&dev, cmd).unwrap();
            println!("{cmd:02X?} {:?} -> {:02X?}", t.elapsed(), &r[..44]);
        }
        drop(dev);
        let t = Instant::now();
        println!("{:#?} {:?}", read_status().unwrap(), t.elapsed());
    }

    /// 真的切到另一个配置再切回来。
    #[test]
    #[ignore]
    fn hw_switch_profile_roundtrip() {
        let before = read_status().unwrap().expect("未找到键盘");
        let other = (before.active + 1) % before.profiles.len() as u8;
        let switched = switch_profile(other);
        let restored = switch_profile(before.active);
        assert_eq!(switched.unwrap().unwrap().active, other);
        assert_eq!(restored.unwrap(), Some(before));
    }
}
