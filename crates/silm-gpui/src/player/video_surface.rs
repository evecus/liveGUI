//! GPUI 自定义 Element：在布局树里占一块矩形空间，但自身不绘制任何像素——
//! 真正的画面由 `MpvHost` 持有的原生子窗口渲染。这个 Element 的唯一职责是
//! "每次 GPUI 重新布局/绘制时，把这块矩形的像素坐标同步给 MpvHost，让它
//! `SetWindowPos` 挪动子窗口跟上"。也就是常说的"挖洞"（hole-punching）技巧：
//! GPUI 的 UI 树为视频流出一个洞，mpv 的原生表面在洞的位置上单独合成。
//!
//! 这是目前没有现成参考实现、需要先 spike 验证的部分（见落地计划里的主要风险点）；
//! 这版把布局跟随的结构先搭出来，真正接入时要核对：
//!   1. GPUI 当前 commit 的 `Bounds<Pixels>` 坐标系是否已经是"相对窗口客户区"
//!      （不同 commit 可能有 DPI / 窗口装饰偏移的差异，需要实测校准）；
//!   2. 窗口最小化/切到后台时是否要隐藏子窗口（避免残留在屏幕上）。

use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, Pixels, Style,
    Window,
};
use std::sync::Arc;

use super::mpv_host::MpvHost;

pub struct VideoSurfaceElement {
    host: Arc<MpvHost>,
}

impl VideoSurfaceElement {
    pub fn new(host: Arc<MpvHost>) -> Self {
        Self { host }
    }
}

impl Element for VideoSurfaceElement {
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
        // 占满父容器分配给它的空间（典型用法是放在一个 `div().flex_1()` 里）；
        // 具体尺寸约束交给外层布局，这里只声明"我需要一块矩形"。
        let style = Style {
            size: gpui::Size {
                width: gpui::relative(1.).into(),
                height: gpui::relative(1.).into(),
            },
            ..Default::default()
        };
        let id = window.request_layout(style, [], cx);
        (id, ())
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
        self.sync_bounds(bounds);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
        // 窗口大小变化时 prepaint/paint 都会重新跑一遍，这里再同步一次兜底
        // （有些 GPUI 版本的 resize 事件只触发 paint，不单独触发 prepaint）。
        self.sync_bounds(bounds);
    }
}

impl VideoSurfaceElement {
    fn sync_bounds(&self, bounds: Bounds<Pixels>) {
        let x = f32::from(bounds.origin.x).round() as i32;
        let y = f32::from(bounds.origin.y).round() as i32;
        let w = f32::from(bounds.size.width).round() as i32;
        let h = f32::from(bounds.size.height).round() as i32;
        self.host.set_bounds(x, y, w, h);
    }
}

impl gpui::IntoElement for VideoSurfaceElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}
