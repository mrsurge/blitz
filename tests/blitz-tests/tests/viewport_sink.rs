use anyrender::{PaintScene, Scene};
use blitz_dom::{DocumentConfig, LocalName, QualName, ns};
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_paint::{
    ViewportKey, ViewportPlacement, ViewportSink, paint_with_sink, paint_with_viewports,
};
use blitz_traits::shell::{ColorScheme, Viewport};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

#[derive(Default)]
struct Recorder {
    cached: RefCell<Option<(ViewportKey, Scene)>>,
    recordings: Cell<usize>,
}

impl ViewportSink for &Recorder {
    type Child = Scene;
    fn begin(&self, _: ViewportPlacement) -> Scene {
        self.recordings.set(self.recordings.get() + 1);
        Scene::new()
    }
    fn lookup(&self, key: ViewportKey) -> Option<Scene> {
        self.cached
            .borrow()
            .as_ref()
            .filter(|(saved, _)| *saved == key)
            .map(|(_, scene)| scene.clone())
    }
    fn store(&self, key: ViewportKey, child: &Scene) {
        self.cached.replace(Some((key, child.clone())));
    }
    fn finish(&self, parent: &mut impl PaintScene, _: ViewportPlacement, child: Scene) {
        parent.append_scene(child, Default::default());
    }
}

#[test]
fn cached_children_preserve_paint_order_and_invalidate_on_style_change() {
    let mut doc = HtmlDocument::from_html(
        r#"<!doctype html><style>body{margin:0}#port{overflow:auto;width:100px;height:80px}#child{height:400px;background:red}#menu{position:absolute;top:5px;width:40px;height:30px;background:blue;z-index:2}</style><div id="port"><div id="child"></div></div><div id="menu"></div>"#,
        DocumentConfig {
            viewport: Some(Viewport::new(128, 128, 1., ColorScheme::Light)),
            html_parser_provider: Some(Arc::new(HtmlProvider)),
            ..Default::default()
        },
    );
    doc.resolve(0.);
    let sink = Recorder::default();
    let paint = |doc: &mut HtmlDocument| {
        let mut reference = Scene::new();
        paint_with_viewports(
            &mut reference,
            doc,
            1.,
            128,
            128,
            0,
            0,
            Some(|_, _, _, _, _, _| {}),
            true,
            None,
        );
        let mut actual = Scene::new();
        paint_with_sink(&mut actual, doc, 1., 128, 128, 0, 0, Some(&sink), true);
        assert_eq!(actual, reference);
        actual
    };
    let first = paint(&mut doc);
    assert_eq!(paint(&mut doc), first);
    assert_eq!(sink.recordings.get(), 1);
    let child = doc.query_selector("#child").unwrap().unwrap();
    doc.mutate().set_attribute(
        child,
        QualName::new(None, ns!(), LocalName::from("style")),
        "background:green;border-radius:6px",
    );
    doc.resolve(1.);
    assert_ne!(paint(&mut doc), first);
    assert_eq!(sink.recordings.get(), 2);
}
