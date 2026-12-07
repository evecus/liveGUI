//! 关注页：对接 `silm_core::store::Store`（关注列表持久化）与各平台
//! `Site::live_status()`（开播状态）。
//!
//! 对应原 Kotlin 版「关注页」的功能点：关注列表、开播状态并发刷新、
//! 按状态筛选（全部 / 直播中 / 未开播）、置顶、删除。
//! 原网页版是 `GET /api/follows` 一次性返回 + 前端自己拿每个房间的
//! `/api/rooms/:platform/:room/status` 并发请求；这里是进程内直调
//! `Store::follows()` + 对每条关注 `spawn` 一个 `site.live_status()`，
//! 结果互不阻塞，谁先回来就先更新谁的卡片状态。
//!
//! **正确性修正**（对应 README「弹幕飘屏层」一节指出的待回头修正项）：
//! `silm_core` 的这些调用内部用了 `tokio::sync::RwLock`、`tokio::fs`、
//! `reqwest` 等依赖 tokio reactor 的类型，不能直接在 GPUI 自己的执行器
//! （`cx.spawn` 的 `async move` 块本身跑在 GPUI 的任务系统上，不是 tokio）
//! 里 `.await`，否则运行时会 panic（"no reactor running"）。统一做法：
//! 把所有要调用 silm_core async 函数的部分包进
//! `crate::rt().spawn(async move { ... }).await`，等它在真正的 tokio
//! runtime 里跑完拿到结果，再回到 `cx.spawn` 的 GPUI 执行器上用
//! `this.update(cx, ...)` 改 UI 状态——两段职责分开：tokio 部分只管
//! 拿数据，GPUI 部分只管改状态/重绘，不混在一起。

use gpui::*;
use silm_core::sites::Site;
use silm_core::state::Shared;
use silm_core::store::Follow;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowFilter {
    All,
    Live,
    Offline,
}

/// 发给父视图（主窗口）的事件：用户点了某个关注卡片，要求打开播放页。
pub enum FollowViewEvent {
    OpenPlayer { platform: String, room_id: String },
}

pub struct FollowView {
    state: Shared,
    follows: Vec<Follow>,
    filter: FollowFilter,
    status: String,
    /// 正在刷新开播状态的关注数量，用于显示"刷新中 (3/12)"这类进度文案
    refreshing: usize,
}

impl EventEmitter<FollowViewEvent> for FollowView {}

impl FollowView {
    pub fn new(state: Shared) -> Self {
        Self {
            state,
            follows: Vec::new(),
            filter: FollowFilter::All,
            status: "加载中…".into(),
            refreshing: 0,
        }
    }

    /// 打开页面时调用一次：先把本地存的关注列表读出来（马上能看到卡片和旧状态），
    /// 再对每条关注并发查一次最新开播状态——两步分开，列表不会被网络慢卡住。
    pub fn load(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        cx.spawn(async move |this, cx| {
            // 数据获取：必须跑在真正的 tokio runtime 里（见模块文档）
            let follows = crate::rt().spawn(async move { state.store.follows().await }).await
                .unwrap_or_default();

            // 改 UI 状态：回到 GPUI 自己的执行器上下文
            let count = follows.len();
            let handled = this.update(cx, |this, cx| {
                this.follows = follows;
                this.status = if count == 0 { "还没有关注任何直播间".into() } else { String::new() };
                cx.notify();
            });
            if handled.is_err() {
                return;
            }
            this.update(cx, |this, cx| this.refresh_live_status(cx)).ok();
        })
        .detach();
    }

    /// 对当前列表里的每一条关注并发发起一次 `live_status` 查询；
    /// 单条失败不影响其它卡片（吞掉错误，保持该条原状态不变）。
    pub fn refresh_live_status(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<(String, String, String)> = self
            .follows
            .iter()
            .map(|f| (f.id.clone(), f.platform.clone(), f.room_id.clone()))
            .collect();
        if ids.is_empty() {
            return;
        }
        self.refreshing = ids.len();
        let state = self.state.clone();

        for (id, platform, room_id) in ids {
            let state = state.clone();
            // `id` 要在 rt() 任务内（查完写 Store）和任务外（更新本地列表）都用到，
            // 克隆一份进任务，自己留一份给外层——避免 move 之后外层再借用报错。
            let id_for_task = id.clone();
            cx.spawn(async move |this, cx| {
                let live = crate::rt()
                    .spawn(async move {
                        let site: Option<Arc<dyn Site>> = state.sites.by_id(&platform);
                        let live = match site {
                            Some(site) => site.live_status(&state, &room_id).await.unwrap_or(false),
                            None => false,
                        };
                        state.store.set_live(&id_for_task, live).await;
                        live
                    })
                    .await
                    .unwrap_or(false);

                let _ = this.update(cx, |this, cx| {
                    if let Some(f) = this.follows.iter_mut().find(|f| f.id == id) {
                        f.live = live;
                    }
                    this.refreshing = this.refreshing.saturating_sub(1);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub fn add_follow(
        &mut self,
        platform: impl Into<String>,
        room_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.clone();
        let platform = platform.into();
        let room_id = room_id.into();
        cx.spawn(async move |this, cx| {
            let result = crate::rt()
                .spawn(async move {
                    // 先拿一次房间详情，把标题/头像/主播名一起存下来，关注卡片不会显示空白占位
                    let site = state.sites.by_id(&platform);
                    let (title, cover, user_name) = match &site {
                        Some(site) => match site.room_detail(&state, &room_id).await {
                            Ok(d) => (d.title, d.cover, d.user_name),
                            Err(_) => (String::new(), String::new(), String::new()),
                        },
                        None => (String::new(), String::new(), String::new()),
                    };
                    state.store.add(&platform, &room_id, &title, &cover, &user_name).await
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(_)) => this.load(cx),
                    Ok(Err(e)) => {
                        this.status = format!("关注失败：{e}");
                        cx.notify();
                    }
                    Err(_) => {
                        this.status = "关注失败：后台任务异常退出".into();
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn remove_follow(&mut self, id: String, cx: &mut Context<Self>) {
        let state = self.state.clone();
        self.follows.retain(|f| f.id != id); // 先本地移除，交互不等网络
        cx.notify();
        crate::rt().spawn(async move {
            let _ = state.store.remove(&id).await;
        });
    }

    pub fn toggle_top(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(f) = self.follows.iter_mut().find(|f| f.id == id) else { return };
        f.top = !f.top;
        let top = f.top;
        self.follows.sort_by(|a, b| b.top.cmp(&a.top).then(b.add_time.cmp(&a.add_time)));
        cx.notify();
        let state = self.state.clone();
        crate::rt().spawn(async move {
            let _ = state.store.set_top(&id, top).await;
        });
    }

    pub fn set_filter(&mut self, filter: FollowFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    fn visible(&self) -> Vec<&Follow> {
        self.follows
            .iter()
            .filter(|f| match self.filter {
                FollowFilter::All => true,
                FollowFilter::Live => f.live,
                FollowFilter::Offline => !f.live,
            })
            .collect()
    }
}

impl Render for FollowView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let filter_chip = |label: &'static str, value: FollowFilter, current: FollowFilter| {
            let selected = value == current;
            div()
                .id(SharedString::from(label))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(if selected { rgb(0x3b6ea5) } else { rgb(0x2d2d2d) })
                .cursor_pointer()
                .child(label)
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| this.set_filter(value, cx)))
        };

        let header = div()
            .flex()
            .justify_between()
            .items_center()
            .px_3()
            .py_2()
            .bg(rgb(0x1a1a1a))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(filter_chip("全部", FollowFilter::All, self.filter))
                    .child(filter_chip("直播中", FollowFilter::Live, self.filter))
                    .child(filter_chip("未开播", FollowFilter::Offline, self.filter)),
            )
            .child(
                div()
                    .id("refresh")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(0x2d2d2d))
                    .cursor_pointer()
                    .child(if self.refreshing > 0 {
                        format!("刷新中…({})", self.refreshing)
                    } else {
                        "刷新开播状态".to_string()
                    })
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.refresh_live_status(cx))),
            );

        let visible = self.visible();
        let list = if visible.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(0x888888))
                .child(if self.status.is_empty() { "没有符合条件的关注".to_string() } else { self.status.clone() })
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .children(visible.into_iter().map(|f| render_follow_row(f, cx)))
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x161616))
            .text_color(rgb(0xe6e6e6))
            .child(header)
            .child(list)
    }
}

fn render_follow_row(f: &Follow, cx: &mut Context<FollowView>) -> impl IntoElement {
    let id = f.id.clone();
    let id_for_top = id.clone();
    let id_for_remove = id.clone();
    let platform = f.platform.clone();
    let room_id = f.room_id.clone();

    div()
        .id(SharedString::from(id.clone()))
        .flex()
        .items_center()
        .justify_between()
        .px_2()
        .py_2()
        .rounded_md()
        .bg(rgb(0x1f1f1f))
        .cursor_pointer()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .size(px(10.))
                        .rounded_full()
                        .bg(if f.live { rgb(0x4caf50) } else { rgb(0x555555) }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(if f.title.is_empty() {
                            format!("{}（{}）", f.room_id, f.platform)
                        } else {
                            f.title.clone()
                        })
                        .child(div().text_sm().text_color(rgb(0x999999)).child(f.user_name.clone())),
                ),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .id(SharedString::from(format!("{id_for_top}-top")))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(if f.top { rgb(0x3b6ea5) } else { rgb(0x2d2d2d) })
                        .child(if f.top { "取消置顶" } else { "置顶" })
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| {
                            this.toggle_top(id_for_top.clone(), cx);
                        })),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id_for_remove}-remove")))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x6a2d2d))
                        .child("删除")
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| {
                            this.remove_follow(id_for_remove.clone(), cx);
                        })),
                ),
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| {
            cx.emit(FollowViewEvent::OpenPlayer {
                platform: platform.clone(),
                room_id: room_id.clone(),
            });
            let _ = this; // 事件已发出，具体切屏逻辑由父视图（主窗口）订阅处理
        }))
}
