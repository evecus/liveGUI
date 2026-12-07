//! `MpvHost`：拥有一个原生子窗口（HWND）+ 一个 mpv 实例，用 `wid` 把 mpv 的渲染
//! 表面直接嵌入这个子窗口。mpv 自己创建 D3D/OpenGL 交换链、自己拉流解码贴图，
//! 完全不经过 GPUI 的 wgpu 渲染树——这是目前 Windows 下最省力、最少未知数的嵌入方式
//! （对应落地计划里"libmpv 嵌入 GPUI"这个最大风险点的具体实现）。
//!
//! 子窗口是 `WS_CHILD`，坐标系以父窗口客户区左上角为原点；布局跟随交给
//! `video_surface::VideoSurfaceElement`，每次 paint 时把计算出的矩形同步到这里。

use super::mpv_sys::{self, MpvApi, MpvHandle};
use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Receiver, Sender};

#[cfg(windows)]
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SetWindowPos,
    CS_HREDRAW, CS_VREDRAW, HWND_TOP, SWP_NOACTIVATE, SWP_NOZORDER, WNDCLASSEXW, WS_CHILD,
    WS_VISIBLE,
};
#[cfg(windows)]
use windows::core::PCWSTR;

/// 播放器状态变化，播放页用来更新"加载中/播放中/出错"等 UI 文案
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    FileLoaded,
    EndOfFile,
    Error(String),
    Shutdown,
}

pub struct MpvHost {
    handle: *mut MpvHandle,
    api: &'static MpvApi,
    #[cfg(windows)]
    child_hwnd: HWND,
    events: Receiver<PlayerEvent>,
    // 持有 Sender 只是为了在 Drop 时还能通知事件线程退出；事件线程读取 handle 后自行结束。
    _event_tx_keepalive: Sender<PlayerEvent>,
}

// mpv_handle 指针跨线程使用是 libmpv 官方支持的用法（client API 本身线程安全），
// 这里的裸指针包装标记 Send，仅限 MpvHost 内部按本文件的方式调用。
unsafe impl Send for MpvHost {}

impl MpvHost {
    /// `parent_hwnd`：GPUI 主窗口的原生句柄；`initial_bounds`：子窗口初始矩形
    /// （x, y, width, height，像素，父窗口客户区坐标系）。
    #[cfg(windows)]
    pub fn new(parent_hwnd: HWND, initial_bounds: (i32, i32, i32, i32)) -> anyhow::Result<Self> {
        let api = match mpv_sys::load() {
            Ok(api) => api,
            Err(e) => anyhow::bail!("{e}"),
        };

        let child_hwnd = create_child_window(parent_hwnd, initial_bounds)?;

        unsafe {
            let handle = (api.create)();
            if handle.is_null() {
                anyhow::bail!("mpv_create 失败");
            }

            // 必须在 mpv_initialize 之前设置 wid，否则 mpv 会自己弹一个独立窗口。
            let wid_value = child_hwnd.0 as i64;
            set_option(api, handle, "wid", &wid_value.to_string())?;
            // 硬解优先；失败时 mpv 自动回退软解，不需要我们手动判断显卡能力。
            set_option(api, handle, "hwdec", "auto")?;
            // 和原 Android/Web 版一致：网络请求走自定义 Referer/UA/Cookie（见 `load_url`）。
            set_option(api, handle, "vo", "gpu")?;

            let ret = (api.initialize)(handle);
            if ret < 0 {
                anyhow::bail!("mpv_initialize 失败，错误码 {ret}");
            }

            let (tx, rx) = channel::<PlayerEvent>();
            spawn_event_loop(api, handle, tx.clone());

            Ok(Self {
                handle,
                api,
                child_hwnd,
                events: rx,
                _event_tx_keepalive: tx,
            })
        }
    }

    /// 非 Windows 平台编译占位（当前方案只做 Windows，但保留符号避免其它 crate 条件编译报错）
    #[cfg(not(windows))]
    pub fn new(_parent_hwnd: usize, _initial_bounds: (i32, i32, i32, i32)) -> anyhow::Result<Self> {
        anyhow::bail!("MpvHost 目前只实现了 Windows 的 wid 嵌入方式")
    }

    /// 加载并播放一个地址，`headers` 来自 `silm_core` 站点逆向结果里的
    /// `PlayQuality.headers`（referer / user-agent / cookie，小写 key）。
    pub fn load_url(&self, url: &str, headers: &BTreeMap<String, String>) -> anyhow::Result<()> {
        unsafe {
            // mpv 用 `http-header-fields` 选项接收一组 "Key: Value" 字符串（逗号分隔）
            if !headers.is_empty() {
                let joined = headers
                    .iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .collect::<Vec<_>>()
                    .join(",");
                set_option(self.api, self.handle, "http-header-fields", &joined)?;
            }
            self.command(&["loadfile", url, "replace"])
        }
    }

    pub fn set_pause(&self, paused: bool) -> anyhow::Result<()> {
        unsafe {
            set_property_str(self.api, self.handle, "pause", if paused { "yes" } else { "no" })
        }
    }

    pub fn stop(&self) -> anyhow::Result<()> {
        unsafe { self.command(&["stop"]) }
    }

    /// 轮询一次事件（非阻塞），播放页在 GPUI 的定时/notify 循环里调用
    pub fn try_recv_event(&self) -> Option<PlayerEvent> {
        self.events.try_recv().ok()
    }

    #[cfg(not(windows))]
    pub fn set_bounds(&self, _x: i32, _y: i32, _width: i32, _height: i32) {}

    #[cfg(windows)]
    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.child_hwnd,
                HWND_TOP,
                x,
                y,
                width.max(1),
                height.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    unsafe fn command(&self, args: &[&str]) -> anyhow::Result<()> {
        let cstrs: Vec<_> = args.iter().map(|a| mpv_sys::cstr(a)).collect();
        let mut ptrs: Vec<*const i8> = cstrs.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let ret = (self.api.command)(self.handle, ptrs.as_ptr());
        if ret < 0 {
            anyhow::bail!("mpv 命令 {args:?} 失败，错误码 {ret}");
        }
        Ok(())
    }
}

impl Drop for MpvHost {
    fn drop(&mut self) {
        unsafe {
            (self.api.terminate_destroy)(self.handle);
        }
        #[cfg(windows)]
        unsafe {
            let _ = DestroyWindow(self.child_hwnd);
        }
    }
}

unsafe fn set_option(api: &MpvApi, handle: *mut MpvHandle, name: &str, value: &str) -> anyhow::Result<()> {
    let n = mpv_sys::cstr(name);
    let v = mpv_sys::cstr(value);
    let ret = (api.set_option_string)(handle, n.as_ptr(), v.as_ptr());
    if ret < 0 {
        anyhow::bail!("设置 mpv 选项 {name}={value} 失败，错误码 {ret}");
    }
    Ok(())
}

unsafe fn set_property_str(api: &MpvApi, handle: *mut MpvHandle, name: &str, value: &str) -> anyhow::Result<()> {
    let n = mpv_sys::cstr(name);
    let v = mpv_sys::cstr(value);
    let ret = (api.set_property_string)(handle, n.as_ptr(), v.as_ptr());
    if ret < 0 {
        anyhow::bail!("设置 mpv 属性 {name}={value} 失败，错误码 {ret}");
    }
    Ok(())
}

/// 后台线程反复调用 `mpv_wait_event`（阻塞型 API），把关心的事件转发到 channel。
/// 用独立线程而不是在 GPUI 主循环里轮询，避免给 UI 线程增加阻塞调用。
fn spawn_event_loop(api: &'static MpvApi, handle: *mut MpvHandle, tx: Sender<PlayerEvent>) {
    let handle_addr = handle as usize;
    std::thread::Builder::new()
        .name("mpv-events".into())
        .spawn(move || {
            let handle = handle_addr as *mut MpvHandle;
            loop {
                let ev = unsafe { (api.wait_event)(handle, 1.0) };
                let id = unsafe { mpv_sys::event_id(ev) };
                let mapped = match id {
                    mpv_sys::MPV_EVENT_FILE_LOADED => Some(PlayerEvent::FileLoaded),
                    mpv_sys::MPV_EVENT_END_FILE => Some(PlayerEvent::EndOfFile),
                    mpv_sys::MPV_EVENT_SHUTDOWN => Some(PlayerEvent::Shutdown),
                    _ => None,
                };
                let should_stop = matches!(id, mpv_sys::MPV_EVENT_SHUTDOWN);
                if let Some(ev) = mapped {
                    if tx.send(ev).is_err() {
                        break; // MpvHost 已经被 drop，接收端没了
                    }
                }
                if should_stop {
                    break;
                }
            }
        })
        .expect("启动 mpv 事件线程失败");
}

#[cfg(windows)]
fn create_child_window(parent: HWND, bounds: (i32, i32, i32, i32)) -> anyhow::Result<HWND> {
    use windows::core::w;
    unsafe {
        // 窗口类只需要注册一次；重复注册 RegisterClassExW 会返回错误，这里忽略即可。
        let class_name = w!("SlivePlayerSurface");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(child_wnd_proc),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc); // 已注册时返回 0，忽略

        let (x, y, w, h) = bounds;
        let hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            x,
            y,
            w.max(1),
            h.max(1),
            parent,
            None,
            None,
            None,
        )?;
        Ok(hwnd)
    }
}

#[cfg(windows)]
unsafe extern "system" fn child_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // mpv 自己接管这个子窗口的绘制（WM_PAINT 等），这里只做默认处理，
    // 不拦截任何消息——避免干扰 mpv 内部的事件处理。
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
