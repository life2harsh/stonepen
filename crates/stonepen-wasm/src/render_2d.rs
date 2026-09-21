use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use stonepen_core::brush::BrushKind;
use stonepen_core::doc::{InkBackground, InkDoc};
use stonepen_core::ids::{AssetId, StrokeId};
use stonepen_core::item::InkItem;
use stonepen_core::point::{InkPoint, Point2};
use stonepen_core::preview::RemotePreviews;
use stonepen_core::session::InkSession;
use stonepen_core::stroke::InkStroke;
use stonepen_core::viewport::Viewport;
use wasm_bindgen::JsCast;
use web_sys::{CanvasRenderingContext2d, HtmlImageElement};

struct StrokeCacheEntry {
    geom_rev: u64,
    buckets: HashMap<i32, Rc<Vec<Point2>>>,
    recent_buckets: VecDeque<i32>,
}

impl StrokeCacheEntry {
    fn new(geom_rev: u64) -> Self {
        Self {
            geom_rev,
            buckets: HashMap::new(),
            recent_buckets: VecDeque::new(),
        }
    }

    fn insert(&mut self, zoom_bucket: i32, outline: Rc<Vec<Point2>>) {
        if !self.buckets.contains_key(&zoom_bucket) {
            if self.recent_buckets.len() >= 4 {
                if let Some(old_bucket) = self.recent_buckets.pop_front() {
                    self.buckets.remove(&old_bucket);
                }
            }
            self.recent_buckets.push_back(zoom_bucket);
        }
        self.buckets.insert(zoom_bucket, outline);
    }
}

struct ImageCacheEntry {
    img: HtmlImageElement,
    object_url: String,
    revoked: Rc<std::cell::Cell<bool>>,
    _onload: Option<wasm_bindgen::closure::Closure<dyn FnMut()>>,
    _onerror: Option<wasm_bindgen::closure::Closure<dyn FnMut()>>,
}

impl Drop for ImageCacheEntry {
    fn drop(&mut self) {
        self.img.set_onload(None);
        self.img.set_onerror(None);
        if !self.revoked.get() {
            self.revoked.set(true);
            let _ = web_sys::Url::revoke_object_url(&self.object_url);
        }
    }
}

pub struct Renderer {
    pub ctx: CanvasRenderingContext2d,
    /// Whether to paint the paper background. Off for transparent overlays.
    pub paper: std::cell::Cell<bool>,
    stroke_cache: RefCell<HashMap<StrokeId, StrokeCacheEntry>>,
    image_cache: RefCell<HashMap<AssetId, ImageCacheEntry>>,
    pub reuse_base: std::cell::Cell<bool>,
    base: RefCell<Option<Box<Renderer>>>,
    base_key: std::cell::Cell<Option<BaseKey>>,
    base_pan: std::cell::Cell<(f32, f32)>,
    redraw_target: RefCell<Option<web_sys::HtmlCanvasElement>>,
    images_pending: std::cell::Cell<bool>,
}

#[derive(Clone, Copy, PartialEq)]
struct BaseKey {
    rev: u64,
    generation: u64,
    items: usize,
    view: [f32; 4],
    size: (u32, u32),
    paper: bool,
    background: u8,
}

impl Renderer {
    pub fn new(ctx: CanvasRenderingContext2d) -> Self {
        Self {
            ctx,
            paper: std::cell::Cell::new(true),
            stroke_cache: RefCell::new(HashMap::new()),
            image_cache: RefCell::new(HashMap::new()),
            reuse_base: std::cell::Cell::new(false),
            base: RefCell::new(None),
            base_key: std::cell::Cell::new(None),
            base_pan: std::cell::Cell::new((0.0, 0.0)),
            redraw_target: RefCell::new(None),
            images_pending: std::cell::Cell::new(false),
        }
    }

    fn margins(vp: &Viewport) -> (f32, f32) {
        ((vp.screen_w * 0.1).min(64.0), vp.screen_h * 0.5)
    }

    fn base_key(&self, session: &InkSession, vp: &Viewport) -> Option<BaseKey> {
        let canvas = self.ctx.canvas()?;
        Some(BaseKey {
            rev: session.rev,
            generation: session.doc.runtime.generation,
            items: session
                .doc
                .layers
                .iter()
                .map(|layer| layer.items.len())
                .sum(),
            view: [vp.zoom, vp.dpr, vp.screen_w, vp.screen_h],
            size: (canvas.width(), canvas.height()),
            paper: self.paper.get(),
            background: session.doc.background as u8,
        })
    }

    fn ensure_base(&self, width: u32, height: u32) -> bool {
        let Some(main) = self.ctx.canvas() else {
            return false;
        };
        let mut base = self.base.borrow_mut();
        if base.is_none() {
            *base = web_sys::window()
                .and_then(|window| window.document())
                .and_then(|document| document.create_element("canvas").ok())
                .and_then(|element| element.dyn_into::<web_sys::HtmlCanvasElement>().ok())
                .and_then(|canvas| {
                    canvas
                        .get_context("2d")
                        .ok()
                        .flatten()?
                        .dyn_into::<CanvasRenderingContext2d>()
                        .ok()
                })
                .map(|context| {
                    let renderer = Renderer::new(context);
                    *renderer.redraw_target.borrow_mut() = Some(main);
                    Box::new(renderer)
                });
        }
        let Some(canvas) = base.as_ref().and_then(|base| base.ctx.canvas()) else {
            return false;
        };
        if canvas.width() != width || canvas.height() != height {
            canvas.set_width(width);
            canvas.set_height(height);
        }
        true
    }

    fn render_base(&self, session: &InkSession, vp: &Viewport, reuse: bool) -> bool {
        let dpr = vp.dpr;
        let (mx, my) = Self::margins(vp);
        let key = self.base_key(session, vp);
        let (bx, by) = self.base_pan.get();
        let covered = (vp.pan_x - bx).abs() <= mx && (vp.pan_y - by).abs() <= my;
        let fresh = reuse && key.is_some() && self.base_key.get() == key && covered;
        if !fresh {
            let width = ((vp.screen_w + 2.0 * mx) * dpr).ceil().max(1.0) as u32;
            let height = ((vp.screen_h + 2.0 * my) * dpr).ceil().max(1.0) as u32;
            if !self.ensure_base(width, height) {
                return false;
            }
        }
        let base = self.base.borrow();
        let Some(base) = base.as_ref() else {
            return false;
        };
        let Some(canvas) = base.ctx.canvas() else {
            return false;
        };
        if !fresh {
            {
                let mut sc = base.stroke_cache.borrow_mut();
                sc.retain(|sid, _| session.doc.get_stroke(*sid).is_some());
            }
            {
                let mut ic = base.image_cache.borrow_mut();
                ic.retain(|aid, _| session.doc.get_asset(*aid).is_some());
            }
            let wide = Viewport {
                pan_x: vp.pan_x + mx,
                pan_y: vp.pan_y + my,
                screen_w: vp.screen_w + 2.0 * mx,
                screen_h: vp.screen_h + 2.0 * my,
                ..*vp
            };
            base.paper.set(self.paper.get());
            base.images_pending.set(false);
            let _ = base.ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
            base.ctx
                .clear_rect(0.0, 0.0, canvas.width() as f64, canvas.height() as f64);
            let _ = base
                .ctx
                .set_transform(dpr as f64, 0.0, 0.0, dpr as f64, 0.0, 0.0);
            base.draw_paper(
                &wide,
                wide.screen_w as f64,
                wide.screen_h as f64,
                &session.doc,
            );
            base.draw_items(session, &wide);
            self.base_pan.set((vp.pan_x, vp.pan_y));
            self.base_key
                .set(if base.images_pending.get() { None } else { key });
        }
        let (bx, by) = self.base_pan.get();
        let ox = ((vp.pan_x - bx - mx) * dpr).round() as f64;
        let oy = ((vp.pan_y - by - my) * dpr).round() as f64;
        let _ = self.ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        self.ctx
            .draw_image_with_html_canvas_element(&canvas, ox, oy)
            .is_ok()
    }

    pub fn render(
        &self,
        session: &InkSession,
        vp: &Viewport,
        preview: &[InkPoint],
        preview_xform: stonepen_core::xform::Xform2D,
        remote_previews: &RemotePreviews,
        lasso_poly: &[Point2],
        marquee_rect: Option<stonepen_core::bbox::BBox>,
        canvas_w: f64,
        canvas_h: f64,
    ) {
        let dpr = vp.dpr as f64;
        let _ = self.ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        if let Some(canvas) = self.ctx.canvas() {
            self.ctx
                .clear_rect(0.0, 0.0, canvas.width() as f64, canvas.height() as f64);
        }
        if !self.render_base(session, vp, self.reuse_base.get()) {
            self.base_key.set(None);
            {
                let mut sc = self.stroke_cache.borrow_mut();
                sc.retain(|sid, _| session.doc.get_stroke(*sid).is_some());
            }
            {
                let mut ic = self.image_cache.borrow_mut();
                ic.retain(|aid, _| session.doc.get_asset(*aid).is_some());
            }
            let _ = self.ctx.set_transform(dpr, 0.0, 0.0, dpr, 0.0, 0.0);
            self.draw_paper(vp, canvas_w, canvas_h, &session.doc);
            self.draw_items(session, vp);
        }
        let _ = self.ctx.set_transform(dpr, 0.0, 0.0, dpr, 0.0, 0.0);
        if !preview.is_empty() {
            self.draw_preview(preview, preview_xform, &session.active_brush, vp);
        }
        self.draw_remote_previews(remote_previews, vp);
        if !lasso_poly.is_empty() {
            self.draw_lasso(lasso_poly, vp);
        }
        if let Some(marquee) = marquee_rect {
            self.draw_marquee(marquee);
        }
        self.draw_selection_overlay(session, vp);
    }

    fn clear(&self, w: f64, h: f64) {
        self.ctx.clear_rect(0.0, 0.0, w, h);
    }

    fn draw_paper(&self, vp: &Viewport, canvas_w: f64, canvas_h: f64, doc: &InkDoc) {
        if !self.paper.get() {
            return;
        }
        self.ctx.set_fill_style_str("#f8f6f0");
        self.ctx.fill_rect(0.0, 0.0, canvas_w, canvas_h);
        match doc.background {
            InkBackground::Dots => self.draw_dots(vp, canvas_w, canvas_h),
            InkBackground::Grid => self.draw_grid(vp, canvas_w, canvas_h),
            InkBackground::Ruled => self.draw_ruled(vp, canvas_w, canvas_h),
            InkBackground::Plain => {}
        }
    }

    fn draw_dots(&self, vp: &Viewport, _canvas_w: f64, _canvas_h: f64) {
        let spacing = 24.0f32;
        let world_bbox = vp.visible_world_bbox();
        let start_x = (world_bbox.min_x / spacing).floor() * spacing;
        let start_y = (world_bbox.min_y / spacing).floor() * spacing;
        self.ctx.set_fill_style_str("#c8c0b8");
        let mut wx = start_x;
        while wx < world_bbox.max_x + spacing {
            let mut wy = start_y;
            while wy < world_bbox.max_y + spacing {
                let sp = vp.world_to_screen(Point2::new(wx, wy));
                self.ctx.begin_path();
                let _ = self
                    .ctx
                    .arc(sp.x as f64, sp.y as f64, 1.2, 0.0, std::f64::consts::TAU);
                self.ctx.fill();
                wy += spacing;
            }
            wx += spacing;
        }
    }

    fn draw_grid(&self, vp: &Viewport, canvas_w: f64, canvas_h: f64) {
        let spacing = 24.0f32;
        let world_bbox = vp.visible_world_bbox();
        self.ctx.set_stroke_style_str("#ddd8d0");
        self.ctx.set_line_width(0.5);
        let start_x = (world_bbox.min_x / spacing).floor() * spacing;
        let mut wx = start_x;
        while wx < world_bbox.max_x + spacing {
            let sx = vp.world_to_screen(Point2::new(wx, 0.0)).x as f64;
            self.ctx.begin_path();
            self.ctx.move_to(sx, 0.0);
            self.ctx.line_to(sx, canvas_h);
            self.ctx.stroke();
            wx += spacing;
        }
        let start_y = (world_bbox.min_y / spacing).floor() * spacing;
        let mut wy = start_y;
        while wy < world_bbox.max_y + spacing {
            let sy = vp.world_to_screen(Point2::new(0.0, wy)).y as f64;
            self.ctx.begin_path();
            self.ctx.move_to(0.0, sy);
            self.ctx.line_to(canvas_w, sy);
            self.ctx.stroke();
            wy += spacing;
        }
    }

    fn draw_ruled(&self, vp: &Viewport, canvas_w: f64, _canvas_h: f64) {
        let spacing = 32.0f32;
        let world_bbox = vp.visible_world_bbox();
        self.ctx.set_stroke_style_str("#d0c8c0");
        self.ctx.set_line_width(0.75);
        let start_y = (world_bbox.min_y / spacing).floor() * spacing;
        let mut wy = start_y;
        while wy < world_bbox.max_y + spacing {
            let sy = vp.world_to_screen(Point2::new(0.0, wy)).y as f64;
            self.ctx.begin_path();
            self.ctx.move_to(0.0, sy);
            self.ctx.line_to(canvas_w, sy);
            self.ctx.stroke();
            wy += spacing;
        }
    }

    fn draw_items(&self, session: &InkSession, vp: &Viewport) {
        let visible = vp.visible_world_bbox();
        let candidates = session.doc.query_bbox(visible);
        let candidate_set: std::collections::HashSet<stonepen_core::ids::ItemId> =
            candidates.into_iter().collect();
        for layer in &session.doc.layers {
            if !layer.visible {
                continue;
            }
            let layer_opacity = layer.opacity as f64;
            self.ctx.set_global_alpha(layer_opacity);
            for item in &layer.items {
                if !candidate_set.contains(&item.id()) {
                    continue;
                }
                match item {
                    InkItem::Stroke(stroke) => {
                        let eff_xf = session.doc.effective_xform(stroke.id);
                        self.draw_stroke(stroke, eff_xf, vp);
                    }
                    InkItem::Image(img) => {
                        if let Some(asset) = session.doc.get_asset(img.asset_id) {
                            let mut cache = self.image_cache.borrow_mut();
                            let entry = cache.entry(img.asset_id).or_insert_with(|| {
                                let html_img = HtmlImageElement::new().unwrap();
                                let array = unsafe { js_sys::Uint8Array::view(&asset.bytes) };
                                let parts = js_sys::Array::new();
                                parts.push(&array);
                                let property_bag = web_sys::BlobPropertyBag::new();
                                property_bag.set_type(&asset.mime);
                                let blob = web_sys::Blob::new_with_blob_sequence_and_options(
                                    &parts,
                                    &property_bag,
                                )
                                .unwrap();
                                let url = web_sys::Url::create_object_url_with_blob(&blob).unwrap();

                                let revoked = Rc::new(std::cell::Cell::new(false));

                                let canvas_clone = self
                                    .redraw_target
                                    .borrow()
                                    .clone()
                                    .or_else(|| self.ctx.canvas())
                                    .unwrap();
                                let url_clone = url.clone();
                                let revoked_clone = Rc::clone(&revoked);
                                let onload =
                                    wasm_bindgen::closure::Closure::wrap(Box::new(move || {
                                        if !revoked_clone.get() {
                                            revoked_clone.set(true);
                                            let _ = web_sys::Url::revoke_object_url(&url_clone);
                                        }
                                        let _ = canvas_clone.dispatch_event(
                                            &web_sys::Event::new("redraw").unwrap(),
                                        );
                                    })
                                        as Box<dyn FnMut()>);
                                html_img.set_onload(Some(onload.as_ref().unchecked_ref()));

                                let url_clone2 = url.clone();
                                let revoked_clone2 = Rc::clone(&revoked);
                                let onerror =
                                    wasm_bindgen::closure::Closure::wrap(Box::new(move || {
                                        if !revoked_clone2.get() {
                                            revoked_clone2.set(true);
                                            let _ = web_sys::Url::revoke_object_url(&url_clone2);
                                        }
                                    })
                                        as Box<dyn FnMut()>);
                                html_img.set_onerror(Some(onerror.as_ref().unchecked_ref()));

                                html_img.set_src(&url);

                                ImageCacheEntry {
                                    img: html_img,
                                    object_url: url,
                                    revoked,
                                    _onload: Some(onload),
                                    _onerror: Some(onerror),
                                }
                            });

                            if !entry.img.complete() {
                                self.images_pending.set(true);
                            }
                            if entry.img.complete() {
                                let _ = self.ctx.save();
                                let m = img.xform;
                                let sp = vp.world_to_screen(Point2::new(m.tx, m.ty));
                                let s_scale = vp.zoom;
                                let _ = self.ctx.translate(sp.x as f64, sp.y as f64);
                                let _ = self.ctx.transform(
                                    (m.a) as f64,
                                    (m.b) as f64,
                                    (m.c) as f64,
                                    (m.d) as f64,
                                    0.0,
                                    0.0,
                                );
                                let _ = self.ctx.scale(s_scale as f64, s_scale as f64);
                                let _ = self.ctx.draw_image_with_html_image_element_and_dw_and_dh(
                                    &entry.img,
                                    0.0,
                                    0.0,
                                    img.width as f64,
                                    img.height as f64,
                                );
                                let _ = self.ctx.restore();
                            } else {
                                let corners = [
                                    img.xform.apply(Point2::new(0.0, 0.0)),
                                    img.xform.apply(Point2::new(img.width, 0.0)),
                                    img.xform.apply(Point2::new(img.width, img.height)),
                                    img.xform.apply(Point2::new(0.0, img.height)),
                                ];
                                let sps: Vec<Point2> =
                                    corners.iter().map(|&p| vp.world_to_screen(p)).collect();
                                self.ctx.set_stroke_style_str("rgba(160,160,160,0.5)");
                                self.ctx.set_line_width(1.0);
                                let _ = self.ctx.set_line_dash(&js_sys::Array::of2(
                                    &wasm_bindgen::JsValue::from(4.0),
                                    &wasm_bindgen::JsValue::from(4.0),
                                ));
                                self.ctx.begin_path();
                                self.ctx.move_to(sps[0].x as f64, sps[0].y as f64);
                                for p in sps.iter().skip(1) {
                                    self.ctx.line_to(p.x as f64, p.y as f64);
                                }
                                self.ctx.close_path();
                                self.ctx.stroke();
                                let _ = self.ctx.set_line_dash(&js_sys::Array::new());
                            }
                        }
                    }
                }
            }
        }
        self.ctx.set_global_alpha(1.0);
    }

    fn stroke_style_str(brush: &stonepen_core::brush::Brush) -> String {
        let color = &brush.color;
        let opacity = match brush.kind {
            BrushKind::Highlighter => (brush.opacity * 0.6).min(0.55) as f64,
            _ => brush.opacity as f64,
        };
        format!("rgba({},{},{},{:.3})", color.r, color.g, color.b, opacity)
    }

    fn draw_pts(
        &self,
        pts: &[InkPoint],
        brush: &stonepen_core::brush::Brush,
        xform: stonepen_core::xform::Xform2D,
        vp: &Viewport,
        stroke_id_opt: Option<(stonepen_core::ids::StrokeId, u64)>,
    ) {
        if pts.is_empty() {
            return;
        }
        let effective_zoom = vp.zoom * stonepen_core::geom::xform_scale(xform);
        let zoom_bucket = (effective_zoom.log2() * 4.0).round() as i32;
        let outline = if let Some((id, geom_rev)) = stroke_id_opt {
            let mut cache = self.stroke_cache.borrow_mut();
            let entry = cache
                .entry(id)
                .or_insert_with(|| StrokeCacheEntry::new(geom_rev));
            if entry.geom_rev != geom_rev {
                entry.geom_rev = geom_rev;
                entry.buckets.clear();
                entry.recent_buckets.clear();
            }
            if let Some(cached) = entry.buckets.get(&zoom_bucket) {
                cached.clone()
            } else {
                let centerline = stonepen_core::smooth::adaptive_catmull_rom(pts, effective_zoom);
                let radius_world = brush.base_w * 0.5;
                let radius_screen = radius_world * effective_zoom;
                let cap_segments = ((radius_screen * 1.5).round() as usize).clamp(8, 64);
                let o = Rc::new(
                    stonepen_core::geom::generate_stroke_outline(&centerline, brush, cap_segments)
                        .unwrap_or_default(),
                );
                entry.insert(zoom_bucket, o.clone());
                o
            }
        } else {
            let centerline = stonepen_core::smooth::adaptive_catmull_rom(pts, vp.zoom);
            let radius_world = brush.base_w * 0.5;
            let radius_screen = radius_world * vp.zoom;
            let cap_segments = ((radius_screen * 1.5).round() as usize).clamp(8, 64);
            Rc::new(
                stonepen_core::geom::generate_stroke_outline(&centerline, brush, cap_segments)
                    .unwrap_or_default(),
            )
        };
        if outline.is_empty() {
            return;
        }
        let style = Self::stroke_style_str(brush);
        self.ctx.set_fill_style_str(&style);
        self.ctx.begin_path();
        let p0 = xform.apply(outline[0]);
        let sp0 = vp.world_to_screen(p0);
        self.ctx.move_to(sp0.x as f64, sp0.y as f64);
        for pt in outline.iter().skip(1) {
            let p = xform.apply(*pt);
            let sp = vp.world_to_screen(p);
            self.ctx.line_to(sp.x as f64, sp.y as f64);
        }
        self.ctx.close_path();
        self.ctx.fill();
    }

    fn draw_stroke(&self, stroke: &InkStroke, xform: stonepen_core::xform::Xform2D, vp: &Viewport) {
        self.draw_pts(
            &stroke.pts,
            &stroke.brush,
            xform,
            vp,
            Some((stroke.id, stroke.geom_rev)),
        );
    }

    fn draw_preview(
        &self,
        pts: &[InkPoint],
        xform: stonepen_core::xform::Xform2D,
        brush: &stonepen_core::brush::Brush,
        vp: &Viewport,
    ) {
        self.draw_pts(pts, brush, xform, vp, None);
    }

    fn draw_remote_previews(&self, previews: &RemotePreviews, vp: &Viewport) {
        for preview in previews.values() {
            if !preview.points.is_empty() {
                self.draw_pts(
                    &preview.points,
                    &preview.brush,
                    stonepen_core::xform::Xform2D::identity(),
                    vp,
                    None,
                );
            }
            if let Some(pointer) = preview.pointer {
                let screen = vp.world_to_screen(pointer);
                let color = &preview.brush.color;
                self.ctx
                    .set_fill_style_str(&format!("rgba({},{},{},0.85)", color.r, color.g, color.b));
                self.ctx.begin_path();
                let _ = self.ctx.arc(
                    screen.x as f64,
                    screen.y as f64,
                    3.5,
                    0.0,
                    std::f64::consts::TAU,
                );
                self.ctx.fill();
            }
        }
    }

    fn draw_lasso(&self, poly: &[Point2], vp: &Viewport) {
        if poly.len() < 2 {
            return;
        }
        self.ctx.set_stroke_style_str("rgba(60,120,220,0.8)");
        self.ctx.set_fill_style_str("rgba(60,120,220,0.08)");
        self.ctx.set_line_width(1.5);
        let _ = self.ctx.set_line_dash(&js_sys::Array::of2(
            &wasm_bindgen::JsValue::from(5.0),
            &wasm_bindgen::JsValue::from(3.0),
        ));
        self.ctx.begin_path();
        let sp0 = vp.world_to_screen(poly[0]);
        self.ctx.move_to(sp0.x as f64, sp0.y as f64);
        for p in poly.iter().skip(1) {
            let sp = vp.world_to_screen(*p);
            self.ctx.line_to(sp.x as f64, sp.y as f64);
        }
        self.ctx.close_path();
        self.ctx.fill();
        self.ctx.stroke();
        let _ = self.ctx.set_line_dash(&js_sys::Array::new());
    }

    fn draw_marquee(&self, rect: stonepen_core::bbox::BBox) {
        self.ctx.set_stroke_style_str("rgba(60, 120, 220, 0.9)");
        self.ctx.set_fill_style_str("rgba(60, 120, 220, 0.08)");
        self.ctx.set_line_width(1.0);
        let x = rect.min_x as f64;
        let y = rect.min_y as f64;
        let w = (rect.max_x - rect.min_x) as f64;
        let h = (rect.max_y - rect.min_y) as f64;
        self.ctx.begin_path();
        self.ctx.rect(x, y, w, h);
        self.ctx.fill();
        self.ctx.stroke();
    }

    fn draw_selection_overlay(&self, session: &InkSession, vp: &Viewport) {
        let sel = &session.doc.runtime.sel_items;
        if sel.is_empty() {
            return;
        }

        self.ctx.set_fill_style_str("#ffffff");
        self.ctx.set_stroke_style_str("#3b78dc");
        self.ctx.set_line_width(2.0);

        let h_size = 10.0;
        let h_half = h_size * 0.5;

        let draw_corner = |cx: f64, cy: f64| {
            self.ctx.fill_rect(cx - h_half, cy - h_half, h_size, h_size);
            self.ctx
                .stroke_rect(cx - h_half, cy - h_half, h_size, h_size);
        };

        let mut single_image = None;
        if sel.len() == 1 {
            let id = *sel.iter().next().unwrap();
            if let Some(InkItem::Image(img)) = session.doc.get_item(id) {
                single_image = Some(img);
            }
        }

        if let Some(img) = single_image {
            let w = img.width;
            let h = img.height;
            let corners = [
                Point2::new(0.0, 0.0),
                Point2::new(w, 0.0),
                Point2::new(w, h),
                Point2::new(0.0, h),
            ];
            let sc: Vec<Point2> = corners
                .iter()
                .map(|&p| vp.world_to_screen(img.xform.apply(p)))
                .collect();
            let midpoints = [
                Point2::new((sc[0].x + sc[1].x) * 0.5, (sc[0].y + sc[1].y) * 0.5), // Top
                Point2::new((sc[1].x + sc[2].x) * 0.5, (sc[1].y + sc[2].y) * 0.5), // Right
                Point2::new((sc[2].x + sc[3].x) * 0.5, (sc[2].y + sc[3].y) * 0.5), // Bottom
                Point2::new((sc[3].x + sc[0].x) * 0.5, (sc[3].y + sc[0].y) * 0.5), // Left
            ];

            self.ctx.set_stroke_style_str("rgba(60,120,220,0.85)");
            self.ctx.set_line_width(1.5);
            self.ctx.begin_path();
            self.ctx.move_to(sc[0].x as f64, sc[0].y as f64);
            self.ctx.line_to(sc[1].x as f64, sc[1].y as f64);
            self.ctx.line_to(sc[2].x as f64, sc[2].y as f64);
            self.ctx.line_to(sc[3].x as f64, sc[3].y as f64);
            self.ctx.close_path();
            self.ctx.stroke();

            self.ctx.set_stroke_style_str("#3b78dc");
            self.ctx.set_line_width(2.0);
            for p in &sc {
                draw_corner(p.x as f64, p.y as f64);
            }
            for p in &midpoints {
                draw_corner(p.x as f64, p.y as f64);
            }

            let top_mid = Point2::new((sc[0].x + sc[1].x) * 0.5, (sc[0].y + sc[1].y) * 0.5);
            let dx = sc[1].x - sc[0].x;
            let dy = sc[1].y - sc[0].y;
            let len = (dx * dx + dy * dy).sqrt();
            let (nx, ny) = if len > 1e-4 {
                (dy / len, -dx / len)
            } else {
                (0.0, -1.0)
            };
            let rx = top_mid.x + nx * 25.0;
            let ry = top_mid.y + ny * 25.0;

            self.ctx.begin_path();
            self.ctx.move_to(top_mid.x as f64, top_mid.y as f64);
            self.ctx.line_to(rx as f64, ry as f64);
            self.ctx.stroke();

            self.ctx.begin_path();
            let _ = self
                .ctx
                .arc(rx as f64, ry as f64, 5.0, 0.0, std::f64::consts::TAU);
            self.ctx.fill();
            self.ctx.stroke();
        } else {
            if let Some(bbox) = session.doc.selection_bbox() {
                let tl = vp.world_to_screen(Point2::new(bbox.min_x, bbox.min_y));
                let br = vp.world_to_screen(Point2::new(bbox.max_x, bbox.max_y));
                let x = tl.x as f64;
                let y = tl.y as f64;
                let w = (br.x - tl.x) as f64;
                let h = (br.y - tl.y) as f64;

                self.ctx.set_stroke_style_str("rgba(60,120,220,0.85)");
                self.ctx.set_line_width(1.5);
                self.ctx.stroke_rect(x, y, w, h);

                self.ctx.set_stroke_style_str("#3b78dc");
                self.ctx.set_line_width(2.0);
                draw_corner(x, y);
                draw_corner(x + w, y);
                draw_corner(x + w, y + h);
                draw_corner(x, y + h);
                draw_corner(x + w * 0.5, y);
                draw_corner(x + w, y + h * 0.5);
                draw_corner(x + w * 0.5, y + h);
                draw_corner(x, y + h * 0.5);

                let rx = x + w * 0.5;
                let ry = y - 25.0;
                self.ctx.begin_path();
                self.ctx.move_to(rx, y);
                self.ctx.line_to(rx, ry);
                self.ctx.stroke();

                self.ctx.begin_path();
                let _ = self.ctx.arc(rx, ry, 5.0, 0.0, std::f64::consts::TAU);
                self.ctx.fill();
                self.ctx.stroke();
            }
        }
    }
}
