//! 从 GitHub Release 更新程序自身：检查版本、下载并校验、替换 exe、重新启动。
use crate::{UpdateData, Widget, i18n::{fill, tr}, with_widget};
use slint::{Global, invoke_from_event_loop};
use std::{cell::{Cell, RefCell}, fs, path::Path, process::Command, ptr::{null, null_mut}, thread, time::{Duration, Instant}};
use windows_sys::Win32::{Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash}, System::Com::Urlmon::URLDownloadToFileW};

const RELEASES: &str = "https://github.com/mi0e/OpenSparklinkHub/releases";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// 发布流程生成的 version.txt：版本号和 sparklink.exe 的 SHA-256，以空格分隔。
#[derive(Clone, Debug, PartialEq)]
struct Release {
    version: [u32; 3],
    sha256: String,
}

#[derive(Clone)]
enum State {
    Idle,
    Checking,
    Latest,
    Ready(Release),
    Installing,
    Failed,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State::Idle) };
    static CHECKED: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn parse_version(text: &str) -> Option<[u32; 3]> {
    text.split('.').map(|n| n.parse().ok()).collect::<Option<Vec<_>>>()?.try_into().ok()
}

fn parse_release(text: &str) -> Option<Release> {
    let (version, sha256) = text.trim().split_once(' ')?;
    Some(Release { version: parse_version(version)?, sha256: sha256.to_lowercase() })
}

fn name([a, b, c]: [u32; 3]) -> String {
    format!("v{a}.{b}.{c}")
}

/// 使用系统的代理和证书设置，会一直阻塞到下载结束。
fn download(url: &str, to: &Path) -> Result<(), String> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (url, to) = (wide(url), wide(to.to_str().ok_or(tr("程序所在路径包含无法识别的字符"))?));
    let code = unsafe { URLDownloadToFileW(null_mut(), url.as_ptr(), to.as_ptr(), 0, null_mut()) };
    if code >= 0 { Ok(()) } else { Err(fill("无法从 GitHub 获取更新（{}）", &[&format!("{code:08X}")])) }
}

fn sha256(data: &[u8]) -> String {
    let mut hash = [0u8; 32];
    // 失败时保持全零，校验自然不通过
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, data.as_ptr(), data.len() as u32, hash.as_mut_ptr(), 32) };
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

fn latest() -> Result<Release, String> {
    let file = std::env::temp_dir().join(format!("sparklink-{}.txt", std::process::id()));
    download(&format!("{RELEASES}/latest/download/version.txt"), &file)?;
    let text = fs::read_to_string(&file);
    let _ = fs::remove_file(&file);
    text.ok().as_deref().and_then(parse_release).ok_or_else(|| tr("无法识别版本信息").into())
}

/// 运行中的 exe 不能覆盖但可以改名；新版本启动不了就换回旧版本。
fn install(release: &Release) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let (new, old) = (exe.with_extension("new"), exe.with_extension("old"));
    let result = download(&format!("{RELEASES}/download/{}/sparklink.exe", name(release.version)), &new).and_then(|_| {
        if sha256(&fs::read(&new).map_err(|e| e.to_string())?) != release.sha256 {
            return Err(tr("下载的文件不完整，请重试").into());
        }
        fs::rename(&exe, &old).map_err(|e| fill("无法替换程序：{}", &[&e]))?;
        fs::rename(&new, &exe)
            .and_then(|_| Command::new(&exe).args(["--updated", &std::process::id().to_string()]).spawn())
            .map(drop)
            .map_err(|e| {
                let _ = fs::rename(&old, &exe);
                fill("无法启动新版本：{}", &[&e])
            })
    });
    let _ = fs::remove_file(&new);
    result
}

/// 由更新前的版本启动时，等它退出后再继续，并删除旧文件。
pub fn finish() {
    let mut args = std::env::args().skip_while(|a| a != "--updated").skip(1);
    if let Some(pid) = args.next().and_then(|p| p.parse().ok()) {
        crate::win::wait_for_exit(pid);
        if let Ok(exe) = std::env::current_exe() {
            let _ = fs::remove_file(exe.with_extension("old"));
        }
    }
}

fn set(state: State) {
    STATE.set(state);
    with_widget(show);
}

fn show(w: &Widget) {
    let (label, busy, ready) = STATE.with_borrow(|s| match s {
        State::Idle => (tr("检查更新").into(), false, false),
        State::Checking => (tr("正在检查…").into(), true, false),
        State::Latest => (tr("已是最新版本").into(), false, false),
        State::Ready(r) => (fill("更新到 {}", &[&name(r.version)]), false, true),
        State::Installing => (tr("正在更新…").into(), true, false),
        State::Failed => (tr("更新失败，重试").into(), false, false),
    });
    let ui = UpdateData::get(w);
    ui.set_label(label.into());
    ui.set_busy(busy);
    ui.set_ready(ready);
}

fn fail(error: String) {
    set(State::Failed);
    with_widget(|w| w.set_error(error.into()));
}

fn check(manual: bool) {
    set(State::Checking);
    thread::spawn(move || {
        let result = latest();
        let _ = invoke_from_event_loop(move || {
            if result.is_ok() {
                CHECKED.set(Some(Instant::now()));
            }
            match result {
                Ok(r) if Some(r.version) > parse_version(CURRENT) => set(State::Ready(r)),
                Ok(_) => set(State::Latest),
                Err(e) if manual => fail(e),
                Err(_) => set(State::Idle),
            }
        });
    });
}

fn clicked() {
    match STATE.with_borrow(State::clone) {
        State::Checking | State::Installing => {}
        State::Ready(release) => {
            set(State::Installing);
            thread::spawn(move || {
                let result = install(&release);
                let _ = invoke_from_event_loop(move || match result {
                    Ok(()) => { let _ = slint::quit_event_loop(); }
                    Err(e) => fail(e),
                });
            });
        }
        _ => check(true),
    }
}

/// 只在打开窗口时自动检查，且每天最多成功一次；常驻托盘时没有任何活动。
pub fn bind(w: &Widget) {
    let ui = UpdateData::get(w);
    ui.set_version(format!("v{CURRENT}").into());
    ui.on_clicked(clicked);
    show(w);
    let due = CHECKED.get().is_none_or(|t| t.elapsed() > Duration::from_secs(24 * 3600));
    if due && !STATE.with_borrow(|s| matches!(s, State::Checking | State::Ready(_) | State::Installing)) {
        check(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_release_info() {
        let r = parse_release("0.10.2 ABCD\r\n").unwrap();
        assert_eq!(r, Release { version: [0, 10, 2], sha256: "abcd".into() });
        assert!(r.version > parse_version("0.9.9").unwrap());
        assert_eq!(name(r.version), "v0.10.2");
        for bad in ["", "0.1.0", "0.1 abcd", "0.1.x abcd", "<html> 404"] {
            assert_eq!(parse_release(bad), None);
        }
        assert!(parse_version(CURRENT).is_some());
    }

    #[test]
    fn hashes_with_sha256() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
