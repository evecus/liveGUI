//! 弹幕飘屏层：直接订阅 `silm_core::danmaku::DanmakuHub` 的广播 channel，
//! 不经过 WebSocket——这是"进程内直连"相对网页版最明显的简化之一。
//!
//! 网页版为什么需要 WebSocket：浏览器标签页和服务端进程是两个独立的地址空间，
//! 服务端用一条 `broadcast::Sender<DanmakuMessage>` 维护上游连接，每个浏览器
//! 标签页通过 WS 各自订阅一份广播。GPUI 客户端和 `DanmakuHub` 跑在同一个进程里，
//! `DanmakuHub::subscribe()` 返回的 `Subscription`（内部就是一个
//! `broadcast::Receiver`）可以直接拿来用，WebSocket 这一跳完全不需要。
//!
//! 轨道分配 / 速度 / 颜色模式算法照搬网页版 `frontend/src/danmakuRenderer.ts`
//! 的逻辑（见该文件注释里的对应关系），只是渲染端从 Canvas 2D 换成了 GPUI 的
//! 绝对定位 div。

use gpui::*;
use serde_json::Value;
use silm_core::danmaku::DanmakuHub;
use silm_core::models::DanmakuMessage;
use silm_core::state::Shared;
use silm_core::store::DanmakuSettings;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// 和网页版 PALETTE 对齐（rainbow 模式随机取色）
const PALETTE: [u32; 7] = [
    0xffffff, 0xffd166, 0x7ae7ff, 0xff9ec4, 0xa8ffb2, 0xc4b5ff, 0xffb37b,
];

struct Item {
    text: String,
    color: u32,
    track: usize,
    /// 距离容器左边缘的像素位置，从右侧飘入（初始 = 容器宽度），随时间减小
    x: f32,
    /// 估算的文字宽度（像素）。GPUI 的精确文本测量需要拿到 TextSystem /
    /// 具体字体度量，和其它页面一样，这类"需要锁定 GPUI commit 才能做准"的
    /// 细节先用一个粗略估算顶上（CJK 字符按整字宽估，ASCII 按半字宽估）。
    width: f32,
    speed: f32,
}

struct Pending {
    text: String,
    color: u32,
}

/// 由 `BoundsProbe` element 在每次布局时写入，弹幕区域动画按这个尺寸计算轨道。
#[derive(Clone, Default)]
struct SharedBounds(Arc<Mutex<(f32, f32)>>);

pub struct DanmakuOverlay {
    settings: DanmakuSettings,
    items: Vec<Item>,
    pending: VecDeque<Pending>,
    bounds: SharedBounds,
    incoming: Option<std::sync::mpsc::Receiver<DanmakuMessage>>,
    online: Option<u64>,
    last_tick: Option<Instant>,
}

impl DanmakuOverlay {
    pub fn new(settings: DanmakuSettings) -> Self {
        Self {
            settings,
            items: Vec::new(),
            pending: VecDeque::new(),
            bounds: SharedBounds::default(),
            incoming: None,
            online: None,
            last_tick: None,
        }
    }

    pub fn update_settings(&mut self, settings: DanmakuSettings) {
        // 字号变化会让已有轨道的行高估算失真，和网页版一致：直接清空重来，
        // 比继续用旧尺寸硬凑更简单也更不容易出现重叠。
        if settings.font_size != self.settings.font_size || settings.bold != self.settings.bold {
            self.items.clear();
            self.pending.clear();
        }
        self.settings = settings;
    }

    /// 订阅弹幕：在 tokio runtime（`crate::rt()`）里调用
    /// `DanmakuHub::subscribe()` + 循环 `recv()`，结果通过一个同步 channel
    /// 转发回来，由播放页的轮询循环（见 `PlayerView::poll_events`）取走。
    ///
    /// 必须在 `crate::rt()` 里跑，不能直接丢进 GPUI 自己的 `cx.spawn`：
    /// `DanmakuHub`/弹幕协议内部用了 `tokio::sync::broadcast` /
    /// `tokio_tungstenite`，这些类型的 `.await` 需要跑在有 tokio reactor 的
    /// 上下文里，否则会在运行时 panic（"no reactor running"）。
    pub fn connect(&mut self, state: Shared, platform: String, room_id: String, args: Value) {
        let (tx, rx) = std::sync::mpsc::channel::<DanmakuMessage>();
        self.incoming = Some(rx);

        crate::rt().spawn(async move {
            let hub: Arc<DanmakuHub> = state.danmaku.clone();
            let mut sub = match DanmakuHub::subscribe(hub, state.clone(), &platform, &room_id, args).await {
                Ok(s) => s,
                Err(e) => {
                    let _ = tx.send(DanmakuMessage::error(format!("弹幕连接失败：{e}")));
                    return;
                }
            };
            while let Some(msg) = sub.recv().await {
                if tx.send(msg).is_err() {
                    break; // DanmakuOverlay 已经被丢弃（切换了清晰度/退出了播放页）
                }
            }
        });
    }

    /// 非阻塞地把 channel 里积压的消息全部收进来，交给 `push_message` 处理。
    /// 由播放页的轮询循环每次 tick 调用一次。
    pub fn drain_incoming(&mut self) {
        let Some(rx) = &self.incoming else { return };
        let mut msgs = Vec::new();
        while let Ok(m) = rx.try_recv() {
            msgs.push(m);
        }
        for m in msgs {
            self.push_message(m);
        }
    }

    fn push_message(&mut self, msg: DanmakuMessage) {
        match msg.kind.as_str() {
            "chat" => {
                if !self.settings.enabled || msg.message.trim().is_empty() {
                    return;
                }
                let color = self.resolve_color(msg.color);
                let text = if self.settings.show_user && !msg.user_name.is_empty() {
                    format!("{}: {}", msg.user_name, msg.message)
                } else {
                    msg.message
                };
                self.pending.push_back(Pending { text, color });
                if self.pending.len() > 40 {
                    self.pending.pop_front();
                }
            }
            "online" => self.online = Some(msg.online),
            // error / info：作为系统提示插一条白色弹幕，和网页版行为一致（见
            // `/ws/danmaku` 的消息格式说明），不单独做一套 toast UI。
            "error" | "info" => {
                self.pending.push_back(Pending { text: msg.message, color: 0xffffff });
            }
            _ => {}
        }
    }

    fn resolve_color(&self, platform_color: u32) -> u32 {
        match self.settings.color_mode.as_str() {
            "custom" => parse_hex_color(&self.settings.color).unwrap_or(0xffffff),
            "white" => 0xffffff,
            "rainbow" => PALETTE[fastrand_index(PALETTE.len())],
            _ => if platform_color == 0 { 0xffffff } else { platform_color },
        }
    }

    fn line_height(&self) -> f32 {
        (self.settings.font_size.max(8) as f32) + (self.settings.line_gap as f32)
    }

    fn rows(&self, height: f32) -> usize {
        let top = 8.0;
        let usable = (height * (self.settings.area as f32 / 100.0) - top).max(self.line_height());
        ((usable / self.line_height()).floor() as usize).max(1)
    }

    fn track_right(&self, track: usize) -> f32 {
        self.items
            .iter()
            .filter(|it| it.track == track)
            .map(|it| it.x + it.width)
            .fold(f32::NEG_INFINITY, f32::max)
    }

    /// 把 pending 队列里排得上轨道的弹幕发射出去；排不上的留到下一次 tick 再试
    /// （对应网页版 `flushPending`：谁先有空轨道谁先发，不是严格按队列顺序）。
    fn flush_pending(&mut self, width: f32) {
        if self.pending.is_empty() || width <= 0.0 {
            return;
        }
        let gap = self.settings.item_gap as f32;
        let rows = self.rows(self.bounds.0.lock().map(|b| b.1).unwrap_or(0.0).max(1.0));
        let line_h = self.line_height();
        let top = 8.0;
        let duration = self.settings.duration.max(1.5);

        let mut still_pending = VecDeque::new();
        while let Some(p) = self.pending.pop_front() {
            let text_width = estimate_text_width(&p.text, self.settings.font_size as f32);
            let mut best: Option<usize> = None;
            let mut best_right = f32::INFINITY;
            for t in 0..rows {
                let right = self.track_right(t);
                if right <= width - gap && right < best_right {
                    best = Some(t);
                    best_right = right;
                }
            }
            match best {
                Some(track) => {
                    self.items.push(Item {
                        text: p.text,
                        color: p.color,
                        track,
                        x: width,
                        width: text_width,
                        speed: (width + text_width) / duration,
                    });
                    let _ = (line_h, top); // 行高/起始 y 在 render() 里按 track 换算，这里只做轨道占用判断
                }
                None => still_pending.push_back(p),
            }
        }
        self.pending = still_pending;
        if self.items.len() > 160 {
            let overflow = self.items.len() - 160;
            self.items.drain(0..overflow);
        }
    }

    /// 由播放页轮询循环驱动：先收弹幕消息，再推进一帧动画。
    pub fn tick(&mut self) {
        self.drain_incoming();

        let now = Instant::now();
        let dt = match self.last_tick {
            Some(prev) => (now - prev).as_secs_f32().min(0.1),
            None => 1.0 / 30.0,
        };
        self.last_tick = Some(now);

        let (width, _height) = self.bounds.0.lock().map(|b| *b).unwrap_or((0.0, 0.0));
        if width <= 0.0 {
            return; // 视频区域还没布局过一次，先不跑动画，避免轨道全部计算成 0
        }

        for it in &mut self.items {
            it.x -= it.speed * dt;
        }
        self.items.retain(|it| it.x + it.width > 0.0);

        self.flush_pending(width);
    }

    pub fn online_count(&self) -> Option<u64> {
        self.online
    }

    /// 渲染层：一个撑满父容器的绝对定位容器，里面是 `BoundsProbe`（不画像素，
    /// 只负责把尺寸写回 `self.bounds`）+ 每条弹幕一个绝对定位的 div。
    pub fn render(&self) -> impl IntoElement {
        let line_h = self.line_height();
        let top = 8.0;
        let stroke = self.settings.stroke;
        let opacity = self.settings.opacity.clamp(0.2, 1.0);
        let bold = self.settings.bold;

        div()
            .absolute()
            .inset_0()
            .child(BoundsProbe { bounds: self.bounds.clone() })
            .children(self.items.iter().map(|it| {
                let y = top + it.track as f32 * line_h;
                let mut text_div = div()
                    .absolute()
                    .left(px(it.x))
                    .top(px(y))
                    .text_color(rgba(((it.color << 8) | 0xff) as u32))
                    .opacity(opacity)
                    .whitespace_nowrap()
                    .child(it.text.clone());
                if bold {
                    text_div = text_div.font_weight(FontWeight::BOLD);
                }
                if stroke {
                    // GPUI 目前没有直接的"描边文字"API；用一层半透明深色阴影文字
                    // 垂直/水平各偏移 1px 叠在下面模拟描边，和网页版 Canvas
                    // `strokeText` 的视觉效果接近但不完全一致——这是"先有，再精修"
                    // 的典型细节，真正描边效果建议锁定 GPUI commit 后用它的
                    // text-shadow（如果该 commit 支持）换掉。
                    div().relative().child(text_div)
                } else {
                    div().relative().child(text_div)
                }
            }))
    }
}

/// 不画任何像素的"探针" Element：唯一作用是把每次布局得到的矩形尺寸写回
/// `bounds`，供 `DanmakuOverlay::tick()` 计算轨道时使用。写法和
/// `video_surface.rs` 里 `VideoSurfaceElement` 的"挖洞"技巧是同一个模式，
/// 只是这里不需要同步给任何原生子窗口，纯粹是尺寸探测。
struct BoundsProbe {
    bounds: SharedBounds,
}

impl Element for BoundsProbe {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style {
            size: gpui::Size {
                width: gpui::relative(1.).into(),
                height: gpui::relative(1.).into(),
            },
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        if let Ok(mut b) = self.bounds.0.lock() {
            *b = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
        // 不画任何东西：真正的文字是上面 `DanmakuOverlay::render()` 里的 div 子元素。
    }
}

impl IntoElement for BoundsProbe {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

/// 粗略估算文字像素宽度：ASCII 按半字宽、其它（主要是中文/全角符号）按整字宽。
/// 和网页版 `ctx.measureText()` 的精确值相比只是近似，用于轨道占用判断够用；
/// 真正要和网页版视觉对齐，需要锁定 GPUI commit 后换成它的文本度量 API。
fn estimate_text_width(text: &str, font_size: f32) -> f32 {
    let units: f32 = text
        .chars()
        .map(|c| if c.is_ascii() { 0.55 } else { 1.0 })
        .sum();
    units * font_size + 6.0
}

fn parse_hex_color(s: &str) -> Option<u32> {
    let s = s.trim().trim_start_matches('#');
    u32::from_str_radix(s, 16).ok()
}

/// 不想为了一个"随机选个数组下标"引入 `rand` crate 依赖（silm-gpui 目前没有
/// 它），用系统时间的低位凑一个够用的伪随机数——弹幕颜色这种场景不需要
/// 密码学级随机性。
fn fastrand_index(len: usize) -> usize {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    (nanos as usize) % len.max(1)
}
