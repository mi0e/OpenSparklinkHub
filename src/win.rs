//! Slint 没有覆盖的 Win32 部分：窗口外观、开机自启、单实例、HID 热插拔。
use std::{ffi::c_void, mem::size_of_val, ptr::{null, null_mut}};
use windows_sys::{
    Win32::{
        Devices::DeviceAndDriverInstallation::*, Foundation::*, Graphics::{Dwm::*, Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow}}, System::{Registry::*, Threading::*},
        UI::{HiDpi::{GetDpiForSystem, GetDpiForWindow}, Input::KeyboardAndMouse::ReleaseCapture, WindowsAndMessaging::*},
    },
    core::{GUID, PCWSTR, w},
};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("Sparklink");
const HID_INTERFACE: GUID = GUID::from_u128(0x4d1e55b2_f16f_11cf_88cb_001111000030);

/// 主屏工作区右下角，给定窗口的逻辑尺寸，返回物理坐标。
pub fn corner_position(width: i32, height: i32) -> (i32, i32) {
    let mut area = RECT::default();
    let dpi = unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut area as *mut _ as _, 0);
        GetDpiForSystem() as i32
    };
    (area.right - (width + 16) * dpi / 96, area.bottom - (height + 16) * dpi / 96)
}

/// 改变窗口的逻辑尺寸，右下角不动，并保证不超出所在显示器。
pub fn resize_anchored(hwnd: HWND, width: i32, height: i32) {
    unsafe {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
        let (area, dpi, mut rect) = (info.rcWork, GetDpiForWindow(hwnd) as i32, RECT::default());
        GetWindowRect(hwnd, &mut rect);
        let w = (width * dpi / 96).min(area.right - area.left);
        let h = (height * dpi / 96).min(area.bottom - area.top);
        let x = (rect.right - w).clamp(area.left, area.right - w);
        let y = (rect.bottom - h).clamp(area.top, area.bottom - h);
        SetWindowPos(hwnd, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// 圆角、不占任务栏、不可吸附最大化，并置于前台。
pub fn style_widget(hwnd: HWND) {
    unsafe {
        let corner = DWMWCP_ROUND;
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &corner as *const _ as _, size_of_val(&corner) as u32);
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (style | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize));
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !((WS_THICKFRAME | WS_MAXIMIZEBOX) as isize));
        SetForegroundWindow(hwnd);
    }
}

pub fn bring_to_front(hwnd: HWND) {
    unsafe { SetForegroundWindow(hwnd) };
}

pub fn drag(hwnd: HWND) {
    unsafe {
        ReleaseCapture();
        // 系统的拖动循环会吃掉松开事件，不补发的话 Slint 以为鼠标一直按着，所有按钮都会失灵
        PostMessageW(hwnd, WM_LBUTTONUP, 0, 0);
        PostMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
    }
}

pub fn autostart_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut()) == ERROR_SUCCESS }
}

pub fn set_autostart(on: bool) -> std::io::Result<()> {
    let code = if on {
        let cmd = format!("\"{}\" --tray\0", std::env::current_exe()?.display());
        let cmd: Vec<u16> = cmd.encode_utf16().collect();
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, REG_SZ, cmd.as_ptr() as _, (cmd.len() * 2) as u32) }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME) }
    };
    if code == ERROR_SUCCESS { Ok(()) } else { Err(std::io::Error::from_raw_os_error(code as i32)) }
}

/// 等待进程完全退出，最多 30 秒；进程不存在时立即返回。
pub fn wait_for_exit(pid: u32) {
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !process.is_null() {
            WaitForSingleObject(process, 30_000);
            CloseHandle(process);
        }
    }
}

/// 首个实例返回 true，之后每次有新实例启动都会调用 `on_launch`；后来的实例唤醒前者并返回 false。
pub fn single_instance(on_launch: impl Fn() + Send + 'static) -> bool {
    unsafe {
        // 调试版可以和正在使用的正式版并存
        let name = if cfg!(debug_assertions) { w!("Local\\Sparklink.Show.Debug") } else { w!("Local\\Sparklink.Show") };
        let event = CreateEventW(null(), 0, 0, name);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            AllowSetForegroundWindow(ASFW_ANY); // 本进程由用户启动，有前台权限，转让给首个实例
            SetEvent(event);
            return false;
        }
        let event = event as usize; // 裸句柄不是 Send
        std::thread::spawn(move || while WaitForSingleObject(event as HANDLE, INFINITE) == WAIT_OBJECT_0 { on_launch() });
    }
    true
}

/// HID 设备插拔时由系统回调，进程存续期间一直有效。
pub fn on_hid_change(callback: fn()) {
    unsafe extern "system" fn thunk(_: HCMNOTIFICATION, ctx: *const c_void, _: CM_NOTIFY_ACTION, _: *const CM_NOTIFY_EVENT_DATA, _: u32) -> u32 {
        let callback: fn() = unsafe { std::mem::transmute(ctx) };
        callback();
        ERROR_SUCCESS
    }
    unsafe {
        let mut filter: CM_NOTIFY_FILTER = std::mem::zeroed();
        filter.cbSize = size_of_val(&filter) as u32;
        filter.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE;
        filter.u.DeviceInterface.ClassGuid = HID_INTERFACE;
        let mut handle = Default::default();
        let code = CM_Register_Notification(&filter, callback as *const c_void, Some(thunk), &mut handle);
        debug_assert_eq!(code, CR_SUCCESS, "热插拔通知注册失败");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn registers_hid_notification() {
        super::on_hid_change(|| {});
    }
}
