//! Paint a [`blitz_dom::BaseDocument`] by pushing [`anyrender`] drawing commands into
//! an impl [`anyrender::PaintScene`].

#![allow(clippy::collapsible_if)]

mod blend;
mod color;
mod debug_overlay;
mod filters;
mod gradient;
mod kurbo_css;
mod layers;
mod render;
mod sizing;
mod text;
mod text_decorations;

use std::collections::HashMap;

use anyrender::{PaintScene, Scene};
use blitz_dom::{BaseDocument, NodeId, util::Color};
use render::BlitzDomPainter;

const FONT_EMBOLDEN_ENABLED: bool = cfg!(any(
    feature = "font-embolden",
    all(feature = "apple-font-embolden", target_os = "macos"),
    all(feature = "apple-font-embolden", target_os = "ios"),
));

/// The default color for text selection highlights
const SELECTION_COLOR: Color = Color::from_rgb8(180, 213, 255);

/// Pre-computed `Scene`s for each CustomWidget, keyed by `(document id, node id)`
type CustomWidgetSceneMap = HashMap<(usize, NodeId), Scene>;

/// Paint a [`blitz_dom::BaseDocument`] by pushing drawing commands into
/// an impl [`anyrender::PaintScene`].
///
/// This function assumes that the styles and layout in the [`BaseDocument`] are already
/// resolved. Please ensure that this is the case before trying to paint.
///
/// The implementation of [`PaintScene`] is responsible for handling the commands that are pushed into it.
/// Generally this will involve executing them to draw a rasterized image/texture. But in some cases it may choose to
/// transform them to a vector format (e.g. SVG/PDF) or serialize them in raw form for later use.
pub fn paint_scene(
    scene: &mut impl PaintScene,
    doc: &mut BaseDocument,
    scale: f64,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
) {
    paint_with_viewports(
        scene, doc, scale, width, height, x_offset, y_offset, None, false, None,
    )
}

/// The offset, recording origin and extra coverage are in device pixels.
/// Called in paint order after recording the descendants of a rectangular
/// scrollport. The callback may replace them with a retained scene reference.
/// Decorations and the surrounding overflow clip stay with the parent.
pub type ViewportRecorder = fn(NodeId, kurbo::Rect, f64, f64, f64, &mut Scene);

/// Inputs that determine the recorded descendants of a scrollport.
/// Sampling a different vertical offset within this range is composition only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportKey {
    pub document: usize,
    pub node: NodeId,
    pub revision: u64,
    pub resources: u64,
    pub bounds: kurbo::Rect,
    pub clip: kurbo::Rect,
    pub transform: kurbo::Affine,
    pub travel: f64,
    pub scale: f64,
}

pub type ViewportCache = fn(ViewportKey, Option<&Scene>) -> Option<Scene>;

pub fn paint_with_viewports(
    scene: &mut impl PaintScene,
    doc: &mut BaseDocument,
    scale: f64,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    recorder: Option<ViewportRecorder>,
    retain_scroll_range: bool,
    cache: Option<ViewportCache>,
) {
    paint_with_sink(
        scene,
        doc,
        scale,
        width,
        height,
        x_offset,
        y_offset,
        recorder.map(|record| SceneSink { record, cache }),
        retain_scroll_range,
    );
}

/// Placement of a recorded scrollport at its position in paint order.
#[derive(Clone, Copy, Debug)]
pub struct ViewportPlacement {
    pub node: NodeId,
    pub bounds: kurbo::Rect,
    pub offset: f64,
    pub origin: f64,
    pub travel: f64,
}

/// Resolved overflow geometry before conversion to a generic path.
#[derive(Clone, Copy)]
pub struct OverflowClip {
    pub shape: anyrender::NonUniformRoundedRect,
    pub transform: kurbo::Affine,
}

impl OverflowClip {
    pub fn push(self, scene: &mut impl PaintScene) {
        scene.push_clip_layer(peniko::Fill::NonZero, self.transform, &self.shape);
    }
}

/// The sink owns child recording and placement. Blitz owns eligibility,
/// cache identity and invalidation. Nested viewports finish before their parent.
pub trait ViewportSink {
    type Child: PaintScene;
    /// Emit exactly one clip on the supplied parent or child painter.
    /// Blitz balances it with the usual PaintScene::pop_layer.
    fn push_overflow_clip(&self, scene: &mut impl PaintScene, clip: OverflowClip) {
        clip.push(scene);
    }
    /// Return false to skip key construction and volatility checks.
    fn cache_enabled(&self) -> bool {
        true
    }
    fn begin(&self, placement: ViewportPlacement) -> Self::Child;
    fn lookup(&self, _key: ViewportKey) -> Option<Self::Child> {
        None
    }
    fn store(&self, _key: ViewportKey, _child: &Self::Child) {}
    fn finish(
        &self,
        parent: &mut impl PaintScene,
        placement: ViewportPlacement,
        child: Self::Child,
    );
}

pub(crate) struct SceneSink {
    record: ViewportRecorder,
    cache: Option<ViewportCache>,
}

impl ViewportSink for SceneSink {
    type Child = Scene;
    fn cache_enabled(&self) -> bool {
        self.cache.is_some()
    }
    fn begin(&self, _: ViewportPlacement) -> Scene {
        Scene::new()
    }
    fn lookup(&self, key: ViewportKey) -> Option<Scene> {
        (self.cache?)(key, None)
    }
    fn store(&self, key: ViewportKey, child: &Scene) {
        if let Some(cache) = self.cache {
            cache(key, Some(child));
        }
    }
    fn finish(&self, parent: &mut impl PaintScene, p: ViewportPlacement, mut child: Scene) {
        (self.record)(p.node, p.bounds, p.offset, p.origin, p.travel, &mut child);
        parent.append_scene(child, kurbo::Affine::IDENTITY);
    }
}

/// Paint using a caller-selected child recorder for eligible scrollports.
pub fn paint_with_sink<V: ViewportSink>(
    scene: &mut impl PaintScene,
    doc: &mut BaseDocument,
    scale: f64,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    sink: Option<V>,
    retain_scroll_range: bool,
) {
    // Run `.paint()` on every custom widget in the document (and all subdocuments) ahead of time.
    // This helps us avoid borrow-checker issues as we recurse down the tree (`.paint()` require `&mut self`).
    //
    // TODO: Take widget and sub-document visibility into account
    #[allow(unused_mut)]
    let mut custom_widget_scenes: CustomWidgetSceneMap = HashMap::new();
    #[cfg(feature = "custom-widget")]
    build_custom_widget_scenes(&mut custom_widget_scenes, doc, scene, scale);

    let mut generator = BlitzDomPainter::new(
        doc,
        scale,
        width,
        height,
        x_offset as f64,
        y_offset as f64,
        &custom_widget_scenes,
    );
    generator.sink = sink;
    generator.retain_scroll_range = retain_scroll_range;
    generator.paint_scene(scene);

    // println!(
    //     "Rendered using {} clips (depth: {}) (wanted: {})",
    //     CLIPS_USED.load(atomic::Ordering::SeqCst),
    //     CLIP_DEPTH_USED.load(atomic::Ordering::SeqCst),
    //     CLIPS_WANTED.load(atomic::Ordering::SeqCst)
    // );
}

#[cfg(feature = "custom-widget")]
fn build_custom_widget_scenes(
    custom_widget_scenes: &mut CustomWidgetSceneMap,
    doc: &mut BaseDocument,
    render_ctx: &mut impl anyrender::RenderContext,
    scale: f64,
) {
    let doc_id = doc.id();

    // Process scenes for every custom widget in the document
    let custom_widget_node_ids = doc.custom_widget_node_ids();
    for node_id in custom_widget_node_ids.into_iter() {
        if let Some(scene) = process_custom_widget_node(doc, render_ctx, node_id, scale) {
            custom_widget_scenes.insert((doc_id, node_id), scene);
        }
    }

    // Recurse into sub documents
    let sub_document_node_ids = doc.sub_document_node_ids();
    for node_id in sub_document_node_ids.into_iter() {
        if let Some(sub_doc) = doc.get_node_mut(node_id).and_then(|node| node.subdoc_mut()) {
            let mut inner = sub_doc.inner_mut();
            build_custom_widget_scenes(custom_widget_scenes, &mut inner, render_ctx, scale);
        }
    }
}

#[cfg(feature = "custom-widget")]
fn process_custom_widget_node(
    doc: &mut BaseDocument,
    render_ctx: &mut impl anyrender::RenderContext,
    node_id: NodeId,
    scale: f64,
) -> Option<Scene> {
    use blitz_dom::node::{CustomWidgetStatus, ProxyRenderContext};

    let node = doc.get_node_mut(node_id)?;
    let width = (node.final_layout().size.width as f64 * scale) as u32;
    let height = (node.final_layout().size.height as f64 * scale) as u32;

    if width == 0 || height == 0 {
        return None;
    }

    let style = (*node.stylo_element_data().primary_styles()?).clone();
    let element = node.data.downcast_element_mut()?;
    let widget_data = element.custom_widget_data_mut()?;

    let mut render_ctx = ProxyRenderContext {
        inner: render_ctx,
        resource_ids: &mut widget_data.active_resource_ids,
    };

    if widget_data.status == CustomWidgetStatus::Suspended {
        widget_data.widget.can_create_surfaces(&mut render_ctx);
        widget_data.status = CustomWidgetStatus::Active;
    }

    let widget_scene = widget_data
        .widget
        .paint(&mut render_ctx, &style, width, height, scale);

    Some(widget_scene)
}

/// A complete paint generation with the scrollport clip split across the
/// stationary prefix and suffix. Replay all three pieces in order.
pub struct ScrollScene {
    pub before: Scene,
    pub content: Scene,
    pub after: Scene,
    pub animation: blitz_dom::ScrollToState,
    pub offset: f64,
    pub scale: f64,
}

struct ScrollBoundary;

// AnyRender preserves owned custom brushes through append_scene. These
// private delimiters never reach a renderer or depend on pixel coordinates.
fn scroll_boundary(scene: &mut impl PaintScene) {
    use anyrender::recording::RenderCommand;
    let mut marker = Scene::new();
    marker.fill(
        peniko::Fill::NonZero,
        kurbo::Affine::IDENTITY,
        peniko::Color::TRANSPARENT,
        None,
        &kurbo::Rect::ZERO,
        anyrender::AntiAliasing::Enabled,
    );
    if let Some(RenderCommand::Fill(fill)) = marker.commands.last_mut() {
        fill.brush = anyrender::Paint::Custom(std::sync::Arc::new(ScrollBoundary));
    }
    scene.append_scene(marker, kurbo::Affine::IDENTITY);
}

#[cfg(feature = "custom-widget")]
pub fn record_scroll_scene(doc: &mut BaseDocument) -> Option<ScrollScene> {
    use anyrender::recording::RenderCommand;
    let (target, animation) = doc.compositor_scroll()?;
    let offset = animation.origin_y().min(animation.destination_y());
    let scale = doc.viewport().scale_f64();
    let (width, height) = doc.viewport().window_size;
    let mut before = Scene::new();
    let mut widgets = HashMap::new();
    build_custom_widget_scenes(&mut widgets, doc, &mut before, scale);
    let mut painter =
        BlitzDomPainter::<SceneSink>::new(doc, scale, width, height, 0., 0., &widgets);
    // Keep layer coordinates and coverage invariant as the host samples
    // the animation. A compositor can reuse the raster across commits.
    let travel = (animation.destination_y() - animation.origin_y()).abs();
    painter.scroll_target = Some((target, offset * scale, travel * scale));
    painter.paint_scene(&mut before);
    let indices: Vec<_> = before
        .commands
        .iter()
        .enumerate()
        .filter_map(|(index, cmd)| {
            let RenderCommand::Fill(fill) = cmd else {
                return None;
            };
            matches!(&fill.brush, anyrender::Paint::Custom(value) if value.is::<ScrollBoundary>())
                .then_some(index)
        })
        .collect();
    let &[start, end] = indices.as_slice() else {
        return None;
    };
    if end == start + 1 {
        return None;
    }
    let mut after = Scene::new();
    after.commands = before.commands.split_off(end + 1);
    before.commands.pop();
    let mut content = Scene::new();
    content.commands = before.commands.split_off(start + 1);
    before.commands.pop();
    Some(ScrollScene {
        before,
        content,
        after,
        animation,
        offset,
        scale,
    })
}
