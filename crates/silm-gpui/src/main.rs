//! silm-gpui：Windows 原生客户端入口。
//!
//! 关键点：直接 `use silm_core::...`，`AppState::build()` 在本进程内把
//! SiteManager / DanmakuHub / Store / SignEngine 全部装配起来——和 silm-web
//! 跑的是**完全相同**的 silm-core 代码，区别只是这里没有 axum/HTTP 这一层，
//! UI 线程通过一个后台 tokio runtime 直接调用 async 函数。

mod follow;
mod player;
mod search;
mod settings;

use silm_core::config::Config;
use silm_core::state::{AppState, Shared};
use std::sync::OnceLock;
use tokio::runtime::Runtime;

use follow::{FollowView, FollowViewEvent};
use gpui::*;
use player::PlayerView;
use search::{SearchView, SearchViewEvent};
use settings::SettingsView;

/// 后台 tokio runtime：GPUI 的主循环是同步的，所有 silm-core 的 async 调用
/// （HTTP 请求、QuickJS 签名、WebSocket 弹幕）都派发到这里执行，
/// 结果通过 `cx.spawn` / channel 回传给 UI 线程更新视图。
///
/// 这是全项目里唯一正确的「从 GPUI 调 silm-core async 函数」方式：
/// `follow/view.rs`、`search/view.rs`、`settings/view.rs`、`player/view.rs`、
/// `player/danmaku_overlay.rs` 现在都统一遵循——调 silm_core 的部分包进
/// `crate::rt().spawn(async move { ... }).await`，拿到结果后再用
/// `this.update(cx, ...)` 回到 GPUI 执行器改状态。新增页面时也要照这个
/// 模式写，不要直接在 `cx.spawn` 的 async 块里 `.await` silm-core 的函数
/// （那是 GPUI 自己的任务执行器，不是 tokio，会在运行时 panic）。
pub(crate) fn rt() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| Runtime::new().expect("创建 tokio runtime 失败"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Follow,
    Search,
    Settings,
}

enum Screen {
    Tabbed(Tab),
    Player { view: Entity<PlayerView> },
}

/// 应用根视图：顶部一行 Tab（关注 / 搜索 / 设置），默认停在关注页；
/// 点一条关注卡片或搜索结果切到全屏播放页，播放页顶部有"返回"按钮切回原来的 Tab。
struct SliveApp {
    state: Shared,
    follow_view: Entity<FollowView>,
    search_view: Entity<SearchView>,
    settings_view: Entity<SettingsView>,
    tab: Tab,
    screen: Screen,
}

impl SliveApp {
    fn new(state: Shared, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let follow_view = cx.new(|cx| {
            let mut v = FollowView::new(state.clone());
            v.load(cx);
            v
        });
        let search_view = cx.new(|cx| SearchView::new(state.clone()));
        let settings_view = cx.new(|cx| {
            let mut v = SettingsView::new(state.clone());
            v.load(cx);
            v
        });

        cx.subscribe_in(&follow_view, window, |this, _view, event: &FollowViewEvent, window, cx| {
            if let FollowViewEvent::OpenPlayer { platform, room_id } = event {
                this.open_player(platform.clone(), room_id.clone(), window, cx);
            }
        })
        .detach();

        cx.subscribe_in(&search_view, window, |this, _view, event: &SearchViewEvent, window, cx| {
            match event {
                SearchViewEvent::OpenPlayer { platform, room_id } => {
                    this.open_player(platform.clone(), room_id.clone(), window, cx);
                }
                SearchViewEvent::Followed => {
                    // 搜索页/链接解析加了新关注：重建关注页触发一次重新加载，
                    // 下次切到「关注」Tab 就能看到新条目（和 FollowView 内部
                    // add_follow() 成功后调用 self.load() 是同一种"重新拉一次"
                    // 的朴素实现，后续可以换成更细粒度的增量更新）。
                    this.follow_view = Self::build_follow_view(this.state.clone(), window, cx);
                }
            }
        })
        .detach();

        Self {
            state,
            follow_view,
            search_view,
            settings_view,
            tab: Tab::Follow,
            screen: Screen::Tabbed(Tab::Follow),
        }
    }

    fn build_follow_view(state: Shared, window: &mut Window, cx: &mut Context<Self>) -> Entity<FollowView> {
        let view = cx.new(|cx| {
            let mut v = FollowView::new(state);
            v.load(cx);
            v
        });
        cx.subscribe_in(&view, window, |this, _view, event: &FollowViewEvent, window, cx| {
            if let FollowViewEvent::OpenPlayer { platform, room_id } = event {
                this.open_player(platform.clone(), room_id.clone(), window, cx);
            }
        })
        .detach();
        view
    }

    fn switch_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.screen = Screen::Tabbed(tab);
        cx.notify();
    }

    fn open_player(&mut self, platform: String, room_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let view = cx.new(|_cx| PlayerView::new(state, platform, room_id));
        view.update(cx, |v, cx| v.load(window, cx));
        self.screen = Screen::Player { view };
        cx.notify();
    }

    fn back_from_player(&mut self, cx: &mut Context<Self>) {
        self.screen = Screen::Tabbed(self.tab);
        cx.notify();
    }
}

impl Render for SliveApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Screen::Player { view } = &self.screen {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .child(
                    div()
                        .id("back-to-tabs")
                        .px_3()
                        .py_1()
                        .bg(rgb(0x2d2d2d))
                        .text_color(rgb(0xe6e6e6))
                        .cursor_pointer()
                        .child("← 返回")
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.back_from_player(cx))),
                )
                .child(div().flex_1().child(view.clone()))
                .into_any_element();
        }

        let tab_chip = |label: &'static str, value: Tab, current: Tab, cx: &mut Context<Self>| {
            let selected = value == current;
            div()
                .id(SharedString::from(label))
                .px_3()
                .py_2()
                .rounded_md()
                .bg(if selected { rgb(0x3b6ea5) } else { rgb(0x2d2d2d) })
                .cursor_pointer()
                .child(label)
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| this.switch_tab(value, cx)))
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x1e1e1e))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .child(tab_chip("关注", Tab::Follow, self.tab, cx))
                    .child(tab_chip("搜索", Tab::Search, self.tab, cx))
                    .child(tab_chip("设置", Tab::Settings, self.tab, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .child(match self.tab {
                        Tab::Follow => self.follow_view.clone().into_any_element(),
                        Tab::Search => self.search_view.clone().into_any_element(),
                        Tab::Settings => self.settings_view.clone().into_any_element(),
                    }),
            )
            .into_any_element()
    }
}

fn main() {
    // 启动阶段先在后台 runtime 里同步装配一次 AppState（本地 JSON 存储 + QuickJS 引擎 + 鉴权占位）。
    // 和 silm-web 的 `AppState::build(cfg)` 是同一行代码，没有分叉。
    let state: Shared = rt()
        .block_on(async {
            let cfg = Config::default();
            AppState::build(cfg).await
        })
        .expect("AppState 初始化失败");

    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(820.0), px(560.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| SliveApp::new(state.clone(), window, cx)),
        )
        .expect("打开窗口失败");
    });
}
