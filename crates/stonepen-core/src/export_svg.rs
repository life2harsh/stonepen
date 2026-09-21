use std::collections::BTreeMap;
use std::fmt::Write;

use base64::Engine;

use crate::bbox::BBox;
use crate::brush::{Brush, BrushKind};
use crate::doc::InkDoc;
use crate::ids::ItemId;
use crate::item::InkItem;
use crate::session::InkError;
use crate::stroke::InkStroke;
use crate::xform::Xform2D;

const EXPORT_ZOOM: f32 = 2.0;

pub struct GroupSvg {
    pub group: Option<ItemId>,
    pub bounds: BBox,
    pub svg: String,
}

pub fn export_svg(doc: &InkDoc) -> Result<String, InkError> {
    Ok(export_svg_view(
        doc,
        BBox::new(0.0, 0.0, doc.width, doc.height),
    ))
}

pub fn export_svg_view(doc: &InkDoc, view: BBox) -> String {
    let mut body = String::new();
    for layer in doc.layers.iter().filter(|layer| layer.visible) {
        let _ = writeln!(
            body,
            r#"  <g id="layer-{}" opacity="{:.3}">"#,
            layer.id.0, layer.opacity
        );
        for item in &layer.items {
            match item {
                InkItem::Stroke(stroke) => {
                    push_stroke(&mut body, stroke, doc.effective_xform(stroke.id));
                }
                InkItem::Image(img) => {
                    if let Some(asset) = doc.get_asset(img.asset_id) {
                        let data = base64::engine::general_purpose::STANDARD.encode(&asset.bytes);
                        let _ = writeln!(
                            body,
                            r#"    <image href="data:{};base64,{}" width="{}" height="{}" opacity="{:.3}" transform="{}" />"#,
                            asset.mime,
                            data,
                            img.width,
                            img.height,
                            img.opacity,
                            xform_to_svg(img.xform)
                        );
                    }
                }
            }
        }
        body.push_str("  </g>\n");
    }
    wrap(view, &body)
}

pub fn export_group_svgs(doc: &InkDoc, padding: f32) -> Vec<GroupSvg> {
    let mut groups: BTreeMap<Option<uuid::Uuid>, (BBox, String)> = BTreeMap::new();
    for layer in doc.layers.iter().filter(|layer| layer.visible) {
        for item in &layer.items {
            let InkItem::Stroke(stroke) = item else {
                continue;
            };
            let framed = stroke
                .parent_id
                .filter(|parent| doc.get_item(*parent).is_none());
            let xform = if framed.is_some() {
                stroke.xform
            } else {
                doc.effective_xform(stroke.id)
            };
            let Some(outline) = outline_points(stroke, xform) else {
                continue;
            };
            let bounds = outline
                .iter()
                .skip(1)
                .fold(BBox::from_point(outline[0]), |bounds, point| {
                    bounds.union(BBox::from_point(*point))
                });
            let entry = groups
                .entry(framed.map(|parent| parent.0))
                .or_insert_with(|| (bounds, String::new()));
            entry.0 = entry.0.union(bounds);
            push_outline(&mut entry.1, &outline, &stroke.brush, layer.opacity);
        }
    }
    groups
        .into_iter()
        .map(|(group, (bounds, body))| {
            let bounds = bounds.expand_by(padding);
            GroupSvg {
                group: group.map(ItemId),
                bounds,
                svg: wrap(bounds, &body),
            }
        })
        .collect()
}

fn wrap(view: BBox, body: &str) -> String {
    let width = view.width().max(1.0);
    let height = view.height().max(1.0);
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"{} {} {} {}\">\n{}</svg>\n",
        number(width),
        number(height),
        number(view.min_x),
        number(view.min_y),
        number(width),
        number(height),
        body
    )
}

fn push_stroke(out: &mut String, stroke: &InkStroke, xform: Xform2D) {
    if let Some(outline) = outline_points(stroke, xform) {
        push_outline(out, &outline, &stroke.brush, 1.0);
    }
}

fn outline_points(stroke: &InkStroke, xform: Xform2D) -> Option<Vec<crate::point::Point2>> {
    if stroke.pts.is_empty() {
        return None;
    }
    let scale = crate::geom::xform_scale(xform).max(f32::EPSILON);
    let centerline = crate::smooth::adaptive_catmull_rom(&stroke.pts, EXPORT_ZOOM * scale);
    let radius = stroke.brush.base_w * 0.5 * EXPORT_ZOOM * scale;
    let cap_segments = ((radius * 1.5).round() as usize).clamp(8, 64);
    let outline = crate::geom::generate_stroke_outline(&centerline, &stroke.brush, cap_segments)?;
    if outline.is_empty() {
        return None;
    }
    Some(
        outline
            .into_iter()
            .map(|point| xform.apply(point))
            .collect(),
    )
}

fn push_outline(out: &mut String, outline: &[crate::point::Point2], brush: &Brush, opacity: f32) {
    let mut path = String::with_capacity(outline.len() * 14);
    for (index, point) in outline.iter().enumerate() {
        let _ = write!(
            path,
            "{}{} {}",
            if index == 0 { "M " } else { " L " },
            number(point.x),
            number(point.y)
        );
    }
    path.push_str(" Z");
    let color = &brush.color;
    let alpha = match brush.kind {
        BrushKind::Highlighter => (brush.opacity * 0.6).min(0.55),
        _ => brush.opacity,
    } * opacity;
    let _ = writeln!(
        out,
        r#"    <path d="{}" fill="rgb({},{},{})" fill-opacity="{:.3}" />"#,
        path, color.r, color.g, color.b, alpha
    );
}

fn number(value: f32) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    if rounded == rounded.trunc() {
        format!("{}", rounded as i64)
    } else {
        format!("{rounded}")
    }
}

fn xform_to_svg(xf: Xform2D) -> String {
    format!(
        "matrix({:.6},{:.6},{:.6},{:.6},{:.6},{:.6})",
        xf.a, xf.b, xf.c, xf.d, xf.tx, xf.ty
    )
}
