//! libmpv C API 的最小 FFI 绑定，运行时通过 `libloading` 动态加载 `mpv-2.dll`
//! （Windows 下 mpv 官方发行版/mpv-winbuild 产物自带这个文件名）。
//!
//! 为什么手写这几个函数而不是直接依赖现成的 wrapper crate（libmpv2-rs 等）：
//! 这几个 wrapper 在"编译期链接 libmpv.lib"还是"运行时动态加载"上的默认行为不完全一致，
//! 而我们明确要的是后者（不要求用户在构建机上准备 mpv 的开发库）。只搬运播放这个场景
//! 真正用到的函数，比引入一整个 wrapper 更容易确认行为符合预期。
//!
//! 对应的 C 签名见 mpv `client.h`（libmpv 公开 API，十年没有破坏性变更）。

use libloading::Library;
use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
use std::sync::OnceLock;

#[repr(C)]
pub struct MpvHandle(c_void);

#[repr(C)]
pub struct MpvEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

// 常用事件 id（client.h 里的 mpv_event_id，数值十年未变）
pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_LOG_MESSAGE: c_int = 2;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;

type FnCreate = unsafe extern "C" fn() -> *mut MpvHandle;
type FnInitialize = unsafe extern "C" fn(*mut MpvHandle) -> c_int;
type FnTerminateDestroy = unsafe extern "C" fn(*mut MpvHandle);
type FnSetOptionString = unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnSetPropertyString = unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnCommand = unsafe extern "C" fn(*mut MpvHandle, *const *const c_char) -> c_int;
type FnWaitEvent = unsafe extern "C" fn(*mut MpvHandle, c_double) -> *mut MpvEvent;

/// 延迟加载的函数表。只保存裸函数指针（Copy，不借用 `Library`），
/// `_lib` 和进程生命周期绑定（存成 'static Box::leak，永不卸载），
/// 这样函数指针在整个进程运行期间都保证有效，不需要处理自引用生命周期问题。
pub struct MpvApi {
    pub create: FnCreate,
    pub initialize: FnInitialize,
    pub terminate_destroy: FnTerminateDestroy,
    pub set_option_string: FnSetOptionString,
    pub set_property_string: FnSetPropertyString,
    pub command: FnCommand,
    pub wait_event: FnWaitEvent,
}

pub fn load() -> &'static Result<MpvApi, String> {
    static API: OnceLock<Result<MpvApi, String>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        // Windows 下常见命名：mpv-2.dll（mpv 官方 dev 包）/ libmpv-2.dll（部分发行版）
        let lib = Library::new("mpv-2.dll")
            .or_else(|_| Library::new("libmpv-2.dll"))
            .map_err(|e| format!("未找到 mpv-2.dll：{e}（请把 mpv 开发库的 dll 放在可执行文件同目录）"))?;
        // 故意泄漏：这个库整个进程生命周期内只加载一次、永不卸载，
        // 取出的函数指针因此始终有效，调用处不需要再持有 Library。
        let lib: &'static Library = Box::leak(Box::new(lib));

        macro_rules! sym {
            ($name:literal) => {
                *lib.get($name).map_err(|e| format!("mpv 符号 {:?} 未找到：{e}", $name))?
            };
        }
        Ok(MpvApi {
            create: sym!(b"mpv_create\0"),
            initialize: sym!(b"mpv_initialize\0"),
            terminate_destroy: sym!(b"mpv_terminate_destroy\0"),
            set_option_string: sym!(b"mpv_set_option_string\0"),
            set_property_string: sym!(b"mpv_set_property_string\0"),
            command: sym!(b"mpv_command\0"),
            wait_event: sym!(b"mpv_wait_event\0"),
        })
    })
}

pub fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new("").unwrap())
}

/// 把 `*mut MpvEvent` 的 event_id 读出来（指针为空时返回 NONE）
pub unsafe fn event_id(ev: *const MpvEvent) -> c_int {
    if ev.is_null() { MPV_EVENT_NONE } else { (*ev).event_id }
}

#[allow(dead_code)]
pub unsafe fn cstr_from_raw(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
}
