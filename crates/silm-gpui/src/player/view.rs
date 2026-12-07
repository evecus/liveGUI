//! 播放页：对接 `silm_core` 的站点逆向结果（房间详情 + 清晰度 + 播放地址），
//! 驱动 `MpvHost` 播放，叠加弹幕飘屏层，并提供清晰度切换 UI。
//!
//! 和网页版的关键差异：
//!   - 播放地址：网页版必须代理成 `/api/proxy/stream`（浏览器跨域 + 防盗链限制），
//!     GPUI 客户端没有浏览器沙箱，`PlayQuality.headers` 直接交给 mpv 的
//!     `http-header-fields` 选项即可，省掉整条流代理链路。
//!   - 弹幕：网页版要用 WebSocket 把服务端的广播转发到浏览器标签页，GPUI 客户端
//!     和 `DanmakuHub` 同在一个进程里，直接订阅它的 broadcast channel（见
//!     `danmaku_overlay.rs`），不需要这一跳。

use gpui::*;
use silm_core::models::{PlayQuality, RoomDetail};
use silm_core::state::Shared;
use std::sync::Arc;
use std::time::Duration;

use super::danmaku_overlay::DanmakuOverlay;
use super::mpv_host::{MpvHost, PlayerEvent};
use super::video_surface::VideoSurfaceElement;

#[cfg(windows)]
use windows::Win32::Foundation::HWND;

pub struct PlayerView {
    state: Shared,
    platform: String,
    room_id: String,

    detail: Option<RoomDetail>,
    qualities: Vec<PlayQuality>,
    selected: usize,

    mpv: Option<Arc<MpvHost>>,
    danmaku: Option<DanmakuOverlay>,
    poll_started: bool,
    status: String,
}

impl PlayerView {
    pub fn new(state: Shared, platform: impl Into<String>, room_id: impl Into<String>) -> Self {
        Self {
            state,
            platform: platform.into(),
            room_id: room_id.into(),
            detail: None,
            qualities: Vec::new(),
            selected: 0,
            mpv: None,
            danmaku: None,
            poll_started: false,
            status: "正在获取房间信息…".into(),
        }
    }

    /// 页面打开后调用一次：拉房间详情 -> 拉清晰度列表 -> 拉弹幕显示设置，
    /// 默认选第一个清晰度开始播放，同时连接弹幕。
    /// 对应原来网页版 `GET /api/rooms/:platform/:room` + `/play` + `/api/settings`
    /// 三个接口，这里是进程内直调。
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let platform = self.platform.clone();
        let room_id = self.room_id.clone();

        cx.spawn_in(window, async move |this, cx| {
            // 这几步（房间详情 / 清晰度 / 弹幕设置）全部要调用 silm_core 的
            // async 函数，统一丢进 crate::rt() 的真实 tokio runtime 里跑
            // （原因见 follow/view.rs 模块文档，这里是同一类修正）。
            let result: Result<
                (RoomDetail, Vec<PlayQuality>, silm_core::store::DanmakuSettings),
                anyhow::Error,
            > = crate::rt()
                .spawn(async move {
                    let site = state
                        .sites
                        .by_id(&platform)
                        .ok_or_else(|| anyhow::anyhow!("不支持的平台：{platform}"))?;
                    let detail = site.room_detail(&state, &room_id).await?;
                    let qualities = site.play(&state, &detail).await?;
                    let danmaku_settings = state.store.settings().await.danmaku;
                    Ok((detail, qualities, danmaku_settings))
                })
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("后台任务异常退出：{e}")));

            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((detail, qualities, danmaku_settings)) => {
                        let mut overlay = DanmakuOverlay::new(danmaku_settings);
                        overlay.connect(
                            this.state.clone(),
                            this.platform.clone(),
                            this.room_id.clone(),
                            detail.danmaku_args.clone(),
                        );
                        this.danmaku = Some(overlay);
                        this.detail = Some(detail);
                        this.qualities = qualities;
                        this.selected = 0;
                        this.status = "已获取播放信息".into();
                        this.ensure_poll_loop(cx);
                        this.start_playback(window, cx);
                    }
                    Err(e) => {
                        this.status = format!("获取失败：{e}");
                    }
                }
                cx.notify();
            })
        })
        .detach();
    }

    /// 用当前选中的清晰度（`self.selected`）开始播放。
    /// `MpvHost` 只在第一次调用时创建（需要拿到原生窗口句柄），之后切换清晰度/线路
    /// 只是重新 `load_url`，不重建子窗口——避免每次切换清晰度都闪烁一下。
    #[cfg_attr(not(windows), allow(unused_variables))]
    fn start_playback(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(quality) = self.qualities.get(self.selected) else {
            self.status = "没有可用的播放线路".into();
            return;
        };
        let Some(url) = quality.urls.first() else {
            self.status = "该清晰度没有可用线路".into();
            return;
        };
        let url = url.clone();
        let headers = quality.headers.clone();

        if self.mpv.is_none() {
            #[cfg(windows)]
            {
                match window_hwnd(window) {
                    Ok(parent) => match MpvHost::new(parent, (0, 0, 640, 360)) {
                        Ok(host) => self.mpv = Some(Arc::new(host)),
                        Err(e) => {
                            self.status = format!("初始化播放器失败：{e}");
                            return;
                        }
                    },
                    Err(e) => {
                        self.status = format!("无法获取窗口句柄：{e}");
                        return;
                    }
                }
            }
            #[cfg(not(windows))]
            {
                self.status = "当前方案只实现了 Windows 的播放嵌入".into();
                return;
            }
        }

        if let Some(mpv) = &self.mpv {
            if let Err(e) = mpv.load_url(&url, &headers) {
                self.status = format!("播放失败：{e}");
            } else {
                self.status = format!("播放中：{}", quality.name);
            }
        }
    }

    fn switch_quality(&mut self, idx: usize, window: &Window, cx: &mut Context<Self>) {
        if idx == self.selected || idx >= self.qualities.len() {
            return;
        }
        self.selected = idx;
        self.start_playback(window, cx);
        cx.notify();
    }

    /// 只启动一次的轮询循环：每个 tick 既收 `MpvHost` 的播放事件，也驱动弹幕
    /// 飘屏层前进一帧（`DanmakuOverlay::tick()` 内部会先 drain 弹幕消息队列
    /// 再推进动画）。两者共用一个循环只是图实现简单；弹幕动画想要更顺滑的话，
    /// 可以把这里拆成两个不同间隔的循环（弹幕 ~33ms / mpv 事件 ~300ms）。
    fn ensure_poll_loop(&mut self, cx: &mut Context<Self>) {
        if self.poll_started {
            return;
        }
        self.poll_started = true;
        self.poll_events(cx);
    }

    fn poll_events(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(80)).await;
                let handled = this.update(cx, |this, cx| {
                    let mut changed = false;

                    if let Some(mpv) = this.mpv.clone() {
                        while let Some(ev) = mpv.try_recv_event() {
                            changed = true;
                            match ev {
                                PlayerEvent::FileLoaded => this.status = "播放中".into(),
                                PlayerEvent::EndOfFile => this.status = "播放结束".into(),
                                PlayerEvent::Error(e) => this.status = format!("播放出错：{e}"),
                                PlayerEvent::Shutdown => this.status = "播放器已关闭".into(),
                            }
                        }
                    }
                    if let Some(overlay) = &mut this.danmaku {
                        overlay.tick();
                        changed = true; // 弹幕持续移动，每 tick 都要重绘
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if handled.is_err() {
                    break; // 视图已销毁（用户返回了关注列表），退出轮询循环
                }
            }
        })
        .detach();
    }
}

#[cfg(windows)]
fn window_hwnd(window: &Window) -> anyhow::Result<HWND> {
    // gpui 0.2.x 的 `Window` 直接实现了 `raw_window_handle::HasWindowHandle`。
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|e| anyhow::anyhow!("获取窗口句柄失败：{e}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Ok(HWND(h.hwnd.get() as *mut core::ffi::c_void)),
        _ => anyhow::bail!("非 Win32 窗口句柄"),
    }
}

impl Render for PlayerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x000000))
            .text_color(rgb(0xe6e6e6));

        if let Some(detail) = &self.detail {
            let online_text = self
                .danmaku
                .as_ref()
                .and_then(|d| d.online_count())
                .map(|n| format!("在线 {n}"))
                .unwrap_or_default();
            root = root.child(
                div()
                    .flex()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .bg(rgb(0x1a1a1a))
                    .child(format!("{}（{}）", detail.user_name, detail.platform))
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .child(online_text)
                            .child(if detail.status { "● 直播中" } else { "○ 未开播" }),
                    ),
            );
        }

        // 视频区域：撑满剩余空间。真正的画面由 MpvHost 的原生子窗口叠加渲染
        // （VideoSurfaceElement 只同步坐标），弹幕飘屏层叠在上面绝对定位——
        // 两者共享同一个 `.relative()` 容器，弹幕的 `.absolute().inset_0()`
        // 才能正确锚定到视频区域而不是整个窗口。
        let video_area = div().relative().flex_1().child(if let Some(mpv) = &self.mpv {
            VideoSurfaceElement::new(mpv.clone()).into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child("加载中…")
                .into_any_element()
        });
        let video_area = if let Some(overlay) = &self.danmaku {
            video_area.child(overlay.render())
        } else {
            video_area
        };
        root = root.child(video_area);

        root = root.child(
            div()
                .flex()
                .gap_2()
                .px_3()
                .py_2()
                .bg(rgb(0x1a1a1a))
                .children(self.qualities.iter().enumerate().map(|(idx, q)| {
                    let selected = idx == self.selected;
                    div()
                        .id(ElementId::Integer(idx as u64))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(if selected { rgb(0x3b6ea5) } else { rgb(0x2d2d2d) })
                        .cursor_pointer()
                        .child(q.name.clone())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| this.switch_quality(idx, window, cx)),
                        )
                })),
        );

        root.child(div().px_3().py_1().text_sm().child(self.status.clone()))
    }
}
