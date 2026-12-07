//! 搜索页 + 链接解析粘贴：对接 `silm_core::sites::{SiteManager, Site::search}`。
//!
//! 和关注页/设置页一样的约束：GPUI 文本输入组件 API 还没锁定具体 commit，
//! 所以关键词输入和链接粘贴都走"剪贴板读取"交互（用户在别处复制好文本，回来
//! 点一下按钮读取），不是临时凑合——很多桌面工具对"偶尔输入一次"的场景也是
//! 用这种交互，状态管理和真正的搜索/解析逻辑之后接文本框也不需要改。
//!
//! 两个功能共享一个页面：
//!   1. 链接解析：粘贴任意平台的分享链接/短链，调用 `SiteManager::parse_link()`
//!      解析出 (平台, 房间号)，一键关注或直接打开播放页。
//!      对应原网页版 `POST /api/parse`。
//!   2. 关键词搜索：选一个平台 + 粘贴关键词，调用 `site.search()` 搜房间/主播。
//!      对应原网页版 `GET /api/search?platform=&kw=&page=&anchor=`。
//!
//! **正确性修正**：下面四处 `cx.spawn` 里调用 silm_core 的 async 函数
//! （`site.search()` / `SiteManager::parse_link()` / `Store::add()`）都统一
//! 包进了 `crate::rt().spawn(async move { ... }).await`，确保跑在真正的
//! tokio runtime 里，而不是直接丢给 GPUI 自己的执行器——和 `follow/view.rs`、
//! `settings/view.rs` 的修正是同一个模式，原因见 `follow/view.rs` 模块文档。

use gpui::*;
use silm_core::models::SearchItem;
use silm_core::state::Shared;

/// 发给父视图的事件：和 FollowView 的 `OpenPlayer` 同一种解耦方式——
/// SearchView 不知道 PlayerView 存在，只管发事件。
pub enum SearchViewEvent {
    OpenPlayer { platform: String, room_id: String },
    /// 关注成功后通知父视图刷新一下关注页列表（如果当前展示的是关注页）
    Followed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Keyword,
    Anchor,
}

pub struct SearchView {
    state: Shared,
    platforms: Vec<(&'static str, &'static str)>, // (id, name)
    selected_platform: usize,
    mode: Mode,

    keyword: String,
    results: Vec<SearchItem>,
    status: String,

    link_input: String,
    parsed: Option<(String, String)>, // (platform, room_id)
    link_status: String,
}

impl EventEmitter<SearchViewEvent> for SearchView {}

impl SearchView {
    pub fn new(state: Shared) -> Self {
        let platforms = state
            .sites
            .sites
            .iter()
            .map(|s| (s.id(), s.name()))
            .collect();
        Self {
            state,
            platforms,
            selected_platform: 0,
            mode: Mode::Keyword,
            keyword: String::new(),
            results: Vec::new(),
            status: String::new(),
            link_input: String::new(),
            parsed: None,
            link_status: String::new(),
        }
    }

    fn select_platform(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.selected_platform = idx;
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    /// 关键词从剪贴板读取（见模块文档：GPUI 文本框 API 未锁定前的替代交互）
    fn paste_keyword(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            self.status = "剪贴板为空".into();
            cx.notify();
            return;
        };
        let Some(text) = item.text() else {
            self.status = "剪贴板内容不是文本".into();
            cx.notify();
            return;
        };
        self.keyword = text.trim().to_string();
        self.status = format!("关键词：{}（点击「搜索」执行）", self.keyword);
        cx.notify();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some((id, name)) = self.platforms.get(self.selected_platform).copied() else {
            return;
        };
        if self.keyword.trim().is_empty() {
            self.status = "请先粘贴关键词".into();
            cx.notify();
            return;
        }
        let state = self.state.clone();
        let kw = self.keyword.clone();
        let anchor = self.mode == Mode::Anchor;
        self.status = format!("正在 {name} 搜索…");
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = crate::rt()
                .spawn(async move {
                    let site = state
                        .sites
                        .by_id(id)
                        .ok_or_else(|| anyhow::anyhow!("不支持的平台：{id}"))?;
                    site.search(&state, &kw, 1, anchor).await
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(r)) => {
                        this.results = r.items;
                        this.status = if this.results.is_empty() {
                            "没有找到结果".into()
                        } else {
                            format!("共 {} 条结果", this.results.len())
                        };
                    }
                    Ok(Err(e)) => {
                        this.results.clear();
                        this.status = format!("搜索失败：{e}");
                    }
                    Err(_) => {
                        this.results.clear();
                        this.status = "搜索失败：后台任务异常退出".into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_result(&mut self, item: &SearchItem, cx: &mut Context<Self>) {
        let platform = self.platforms[self.selected_platform].0.to_string();
        cx.emit(SearchViewEvent::OpenPlayer {
            platform,
            room_id: item.room_id.clone(),
        });
    }

    fn follow_result(&mut self, item: SearchItem, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let platform = self.platforms[self.selected_platform].0.to_string();
        cx.spawn(async move |this, cx| {
            let result = crate::rt()
                .spawn(async move {
                    state
                        .store
                        .add(&platform, &item.room_id, &item.title, &item.cover, &item.user_name)
                        .await
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(Ok(_)) => "已关注".to_string(),
                    Ok(Err(e)) => format!("关注失败：{e}"),
                    Err(_) => "关注失败：后台任务异常退出".to_string(),
                };
                cx.notify();
                cx.emit(SearchViewEvent::Followed);
            });
        })
        .detach();
    }

    // ---------------- 链接解析 ----------------

    fn paste_link(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            self.link_status = "剪贴板为空".into();
            cx.notify();
            return;
        };
        let Some(text) = item.text() else {
            self.link_status = "剪贴板内容不是文本".into();
            cx.notify();
            return;
        };
        self.link_input = text.trim().to_string();
        self.parse_link(cx);
    }

    fn parse_link(&mut self, cx: &mut Context<Self>) {
        if self.link_input.trim().is_empty() {
            self.link_status = "请先粘贴分享链接或房间信息".into();
            cx.notify();
            return;
        }
        let state = self.state.clone();
        let text = self.link_input.clone();
        self.link_status = "解析中…".into();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = crate::rt()
                .spawn(async move { state.sites.parse_link(&state, &text).await })
                .await
                .unwrap_or(None);
            let _ = this.update(cx, |this, cx| {
                match result {
                    Some((platform, room_id)) => {
                        this.link_status = format!("已识别：{platform} / 房间 {room_id}");
                        this.parsed = Some((platform, room_id));
                    }
                    None => {
                        this.link_status = "无法识别该链接 / 房间号，请检查输入".into();
                        this.parsed = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_parsed(&mut self, cx: &mut Context<Self>) {
        if let Some((platform, room_id)) = self.parsed.clone() {
            cx.emit(SearchViewEvent::OpenPlayer { platform, room_id });
        }
    }

    fn follow_parsed(&mut self, cx: &mut Context<Self>) {
        let Some((platform, room_id)) = self.parsed.clone() else { return };
        let state = self.state.clone();
        cx.spawn(async move |this, cx| {
            // 链接解析场景下没有搜索结果里的标题/头像，先拉一次房间详情补全，
            // 失败也不阻塞关注（和 FollowView::add_follow 的降级策略一致）。
            let result = crate::rt()
                .spawn(async move {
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
                this.link_status = match result {
                    Ok(Ok(_)) => "已关注".to_string(),
                    Ok(Err(e)) => format!("关注失败：{e}"),
                    Err(_) => "关注失败：后台任务异常退出".to_string(),
                };
                cx.notify();
                cx.emit(SearchViewEvent::Followed);
            });
        })
        .detach();
    }
}

impl Render for SearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_4()
            .p_4()
            .bg(rgb(0x161616))
            .text_color(rgb(0xe6e6e6))
            .child(render_link_section(self, cx))
            .child(render_search_section(self, cx))
    }
}

fn render_link_section(view: &SearchView, cx: &mut Context<SearchView>) -> impl IntoElement {
    let has_parsed = view.parsed.is_some();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_lg().child("链接解析"))
        .child(
            div()
                .text_sm()
                .text_color(rgb(0x999999))
                .child("复制任意平台的分享链接（或短链），回到这里点击「粘贴并解析」。"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("paste-link")
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(0x2d2d2d))
                        .cursor_pointer()
                        .child("粘贴并解析")
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.paste_link(cx))),
                )
                .child(div().text_sm().text_color(rgb(0x999999)).child(view.link_status.clone())),
        )
        .child(if has_parsed {
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .id("open-parsed")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x3b6ea5))
                        .cursor_pointer()
                        .child("打开播放页")
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.open_parsed(cx))),
                )
                .child(
                    div()
                        .id("follow-parsed")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x2d2d2d))
                        .cursor_pointer()
                        .child("加入关注")
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.follow_parsed(cx))),
                )
                .into_any_element()
        } else {
            div().into_any_element()
        })
}

fn render_search_section(view: &SearchView, cx: &mut Context<SearchView>) -> impl IntoElement {
    let platform_chips = div().flex().flex_wrap().gap_2().children(
        view.platforms.iter().enumerate().map(|(idx, (id, name))| {
            let selected = idx == view.selected_platform;
            div()
                .id(SharedString::from(*id))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(if selected { rgb(0x3b6ea5) } else { rgb(0x2d2d2d) })
                .cursor_pointer()
                .child(*name)
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| this.select_platform(idx, cx)))
        }),
    );

    let mode_chips = div()
        .flex()
        .gap_2()
        .child(mode_chip("搜房间", Mode::Keyword, view.mode, cx))
        .child(mode_chip("搜主播", Mode::Anchor, view.mode, cx));

    let results = if view.results.is_empty() {
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(0x888888))
            .child(if view.status.is_empty() { "还没有搜索结果".to_string() } else { view.status.clone() })
            .into_any_element()
    } else {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap_1()
            .children(view.results.iter().map(|item| render_result_row(item, cx)))
            .into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .gap_2()
        .child(div().text_lg().child("关键词搜索"))
        .child(platform_chips)
        .child(mode_chips)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("paste-keyword")
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(0x2d2d2d))
                        .cursor_pointer()
                        .child("从剪贴板粘贴关键词")
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.paste_keyword(cx))),
                )
                .child(
                    div()
                        .id("run-search")
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(0x3b6ea5))
                        .cursor_pointer()
                        .child("搜索")
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.run_search(cx))),
                )
                .child(div().text_sm().text_color(rgb(0x999999)).child(view.status.clone())),
        )
        .child(results)
}

fn mode_chip(label: &'static str, value: Mode, current: Mode, cx: &mut Context<SearchView>) -> impl IntoElement {
    let selected = value == current;
    div()
        .id(SharedString::from(label))
        .px_2()
        .py_1()
        .rounded_md()
        .bg(if selected { rgb(0x3b6ea5) } else { rgb(0x2d2d2d) })
        .cursor_pointer()
        .child(label)
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| this.set_mode(value, cx)))
}

fn render_result_row(item: &SearchItem, cx: &mut Context<SearchView>) -> impl IntoElement {
    let item_for_open = item.clone();
    let item_for_follow = item.clone();
    div()
        .id(SharedString::from(item.room_id.clone()))
        .flex()
        .items_center()
        .justify_between()
        .px_2()
        .py_2()
        .rounded_md()
        .bg(rgb(0x1f1f1f))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .size(px(10.))
                        .rounded_full()
                        .bg(if item.live_status { rgb(0x4caf50) } else { rgb(0x555555) }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(if item.title.is_empty() { item.user_name.clone() } else { item.title.clone() })
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x999999))
                                .child(format!("{} · 在线 {}", item.user_name, item.online)),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .id(SharedString::from(format!("{}-open", item.room_id)))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x3b6ea5))
                        .cursor_pointer()
                        .child("打开")
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| {
                            this.open_result(&item_for_open, cx);
                        })),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{}-follow", item.room_id)))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x2d2d2d))
                        .cursor_pointer()
                        .child("关注")
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| {
                            this.follow_result(item_for_follow.clone(), cx);
                        })),
                ),
        )
}
