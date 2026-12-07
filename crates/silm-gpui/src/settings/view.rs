//! 设置页：账号 Cookie（抖音 / 快手）+ 弹幕显示参数。
//! 对接 `silm_core::store::{Settings, AccountCookies, DanmakuSettings}`。
//!
//! **正确性修正**：`load()` / `save()` 调用的 `Store::settings()` /
//! `update_settings()` 内部用了 `tokio::sync::RwLock` / `tokio::fs`，必须跑在
//! 真正的 tokio runtime 里才能 `.await`，不能直接丢进 GPUI 自己 `cx.spawn` 的
//! 执行器（会在运行时 panic："no reactor running"）。这里统一改成：数据相关的
//! `.await` 包进 `crate::rt().spawn(async move { ... }).await`，拿到结果后再用
//! `this.update(cx, ...)` 回到 GPUI 执行器改 UI 状态——和 `follow/view.rs`
//! 的修正是同一个模式，见该文件模块文档的详细说明。
//!

//! 随 Zed 主线 commit 变化较大（目前还没有锁定具体版本，见 silm-gpui 其它
//! 页面的同类备注），这一版故意绕开"需要稳定文本输入框"这个依赖：
//!
//!   - Cookie 粘贴：改成"剪贴板读取"按钮——用户在浏览器里复制好 Cookie 字符串，
//!     回到客户端点一下"从剪贴板粘贴"，`cx.read_from_clipboard()` 直接拿到文本
//!     存进 `Settings`，不需要客户端自己实现一个文本编辑框。
//!   - 数值参数（字号/屏占比/行间距/弹幕速度/透明度等）：改成 +/- 步进按钮，
//!     而不是拖拽滑杆——同样是为了不依赖尚未锁定的 GPUI 滑杆组件。
//!
//! 这两个替代方案不是"降级凑合"，是刻意选择的交互方式：步进按钮和剪贴板粘贴
//! 本身就是很多桌面播放器设置页的常见做法，之后即便接入了成熟的文本框/滑杆，
//! 这里的状态管理（`Store::settings()` / `update_settings()`）也不需要改。

use gpui::*;
use silm_core::state::Shared;
use silm_core::store::{AccountCookies, DanmakuSettings, Settings};

pub struct SettingsView {
    state: Shared,
    settings: Settings,
    status: String,
}

impl SettingsView {
    pub fn new(state: Shared) -> Self {
        Self {
            state,
            settings: Settings::default(),
            status: "加载中…".into(),
        }
    }

    pub fn load(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        cx.spawn(async move |this, cx| {
            let settings = crate::rt()
                .spawn(async move { state.store.settings().await })
                .await
                .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.settings = settings;
                this.status = String::new();
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let settings = self.settings.clone();
        self.status = "保存中…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::rt()
                .spawn(async move { state.store.update_settings(settings).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(Ok(())) => "已保存".to_string(),
                    Ok(Err(e)) => format!("保存失败：{e}"),
                    Err(_) => "保存失败：后台任务异常退出".to_string(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn paste_cookie_from_clipboard(&mut self, target: CookieTarget, cx: &mut Context<Self>) {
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
        let cleaned = text.trim().to_string();
        match target {
            CookieTarget::Douyin => self.settings.cookies.douyin = cleaned,
            CookieTarget::Kuaishou => self.settings.cookies.kuaishou = cleaned,
        }
        self.status = "已从剪贴板读取，点击「保存设置」生效".into();
        cx.notify();
    }

    fn clear_cookie(&mut self, target: CookieTarget, cx: &mut Context<Self>) {
        match target {
            CookieTarget::Douyin => self.settings.cookies.douyin.clear(),
            CookieTarget::Kuaishou => self.settings.cookies.kuaishou.clear(),
        }
        cx.notify();
    }

    fn step_u32(&mut self, field: NumField, delta: i32, cx: &mut Context<Self>) {
        let d = &mut self.settings.danmaku;
        match field {
            NumField::FontSize => d.font_size = step(d.font_size, delta, 12, 48),
            NumField::Area => d.area = step(d.area, delta, 10, 100),
            NumField::LineGap => d.line_gap = step(d.line_gap, delta, 0, 40),
            NumField::ItemGap => d.item_gap = step(d.item_gap, delta, 0, 200),
            NumField::Duration => {
                d.duration = (d.duration + delta as f32).clamp(3.0, 20.0);
            }
            NumField::Opacity => {
                d.opacity = (d.opacity + delta as f32 * 0.1).clamp(0.2, 1.0);
            }
        }
        cx.notify();
    }

    fn cycle_color_mode(&mut self, cx: &mut Context<Self>) {
        const MODES: [&str; 4] = ["platform", "custom", "white", "rainbow"];
        let cur = MODES
            .iter()
            .position(|m| *m == self.settings.danmaku.color_mode)
            .unwrap_or(0);
        self.settings.danmaku.color_mode = MODES[(cur + 1) % MODES.len()].to_string();
        cx.notify();
    }

    fn toggle(&mut self, field: ToggleField, cx: &mut Context<Self>) {
        let d = &mut self.settings.danmaku;
        match field {
            ToggleField::Enabled => d.enabled = !d.enabled,
            ToggleField::Bold => d.bold = !d.bold,
            ToggleField::Stroke => d.stroke = !d.stroke,
            ToggleField::ShowUser => d.show_user = !d.show_user,
        }
        cx.notify();
    }
}

fn step(value: u32, delta: i32, min: u32, max: u32) -> u32 {
    let next = value as i64 + delta as i64;
    next.clamp(min as i64, max as i64) as u32
}

#[derive(Clone, Copy)]
enum CookieTarget {
    Douyin,
    Kuaishou,
}

#[derive(Clone, Copy)]
enum NumField {
    FontSize,
    Area,
    LineGap,
    ItemGap,
    Duration,
    Opacity,
}

#[derive(Clone, Copy)]
enum ToggleField {
    Enabled,
    Bold,
    Stroke,
    ShowUser,
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_4()
            .p_4()
            .bg(rgb(0x161616))
            .text_color(rgb(0xe6e6e6))
            .child(div().text_xl().child("设置"))
            .child(render_cookie_section(&self.settings.cookies, cx))
            .child(render_danmaku_section(&self.settings.danmaku, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id("save-settings")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x3b6ea5))
                            .cursor_pointer()
                            .child("保存设置")
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.save(cx))),
                    )
                    .child(div().text_sm().text_color(rgb(0x999999)).child(self.status.clone())),
            )
    }
}

fn render_cookie_section(cookies: &AccountCookies, cx: &mut Context<SettingsView>) -> impl IntoElement {
    let row = |label: &'static str, target: CookieTarget, value: &str, cx: &mut Context<SettingsView>| {
        let has_value = !value.trim().is_empty();
        div()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(0x1f1f1f))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(label)
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x999999))
                            .child(if has_value { "已设置（点击右侧粘贴可覆盖）".to_string() } else { "未设置".to_string() }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id(SharedString::from(format!("paste-{label}")))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0x2d2d2d))
                            .cursor_pointer()
                            .child("从剪贴板粘贴")
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| {
                                this.paste_cookie_from_clipboard(target, cx);
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("clear-{label}")))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0x2d2d2d))
                            .cursor_pointer()
                            .child("清除")
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| {
                                this.clear_cookie(target, cx);
                            })),
                    ),
            )
    };

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_lg().child("账号 Cookie"))
        .child(div().text_sm().text_color(rgb(0x999999)).child(
            "抖音 / 快手搜索与弹幕凭证需要登录态。在浏览器登录后复制 Cookie，回到这里点击「从剪贴板粘贴」。",
        ))
        .child(row("抖音", CookieTarget::Douyin, &cookies.douyin, cx))
        .child(row("快手", CookieTarget::Kuaishou, &cookies.kuaishou, cx))
}

fn render_danmaku_section(d: &DanmakuSettings, cx: &mut Context<SettingsView>) -> impl IntoElement {
    let stepper = |label: &'static str, value: String, field: NumField, cx: &mut Context<SettingsView>| {
        div()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(rgb(0x1f1f1f))
            .child(label)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(stepper_btn("-", field, -1, cx))
                    .child(div().w(px(56.)).text_center().child(value))
                    .child(stepper_btn("+", field, 1, cx)),
            )
    };

    let toggle_chip = |label: &'static str, on: bool, field: ToggleField, cx: &mut Context<SettingsView>| {
        div()
            .id(SharedString::from(label))
            .px_2()
            .py_1()
            .rounded_md()
            .bg(if on { rgb(0x3b6ea5) } else { rgb(0x2d2d2d) })
            .cursor_pointer()
            .child(label)
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| this.toggle(field, cx)))
    };

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_lg().child("弹幕显示"))
        .child(
            div()
                .flex()
                .gap_2()
                .child(toggle_chip("启用弹幕", d.enabled, ToggleField::Enabled, cx))
                .child(toggle_chip("加粗", d.bold, ToggleField::Bold, cx))
                .child(toggle_chip("描边", d.stroke, ToggleField::Stroke, cx))
                .child(toggle_chip("显示用户名", d.show_user, ToggleField::ShowUser, cx)),
        )
        .child(stepper("字号 (px)", d.font_size.to_string(), NumField::FontSize, cx))
        .child(stepper("显示区域 (% 高度)", d.area.to_string(), NumField::Area, cx))
        .child(stepper("行间距 (px)", d.line_gap.to_string(), NumField::LineGap, cx))
        .child(stepper("弹幕间距 (px)", d.item_gap.to_string(), NumField::ItemGap, cx))
        .child(stepper("横穿耗时 (秒)", format!("{:.0}", d.duration), NumField::Duration, cx))
        .child(stepper("不透明度", format!("{:.1}", d.opacity), NumField::Opacity, cx))
        .child(
            div()
                .id("color-mode")
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_1()
                .rounded_md()
                .bg(rgb(0x1f1f1f))
                .cursor_pointer()
                .child("颜色模式（点击切换）")
                .child(color_mode_label(&d.color_mode))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _window, cx| this.cycle_color_mode(cx))),
        )
}

fn stepper_btn(
    label: &'static str,
    field: NumField,
    delta: i32,
    cx: &mut Context<SettingsView>,
) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("{label}-{delta}")))
        .w(px(24.))
        .h(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(rgb(0x2d2d2d))
        .cursor_pointer()
        .child(label)
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _window, cx| this.step_u32(field, delta, cx)))
}

fn color_mode_label(mode: &str) -> &'static str {
    match mode {
        "custom" => "自定义",
        "white" => "纯白",
        "rainbow" => "彩虹",
        _ => "跟随平台",
    }
}
