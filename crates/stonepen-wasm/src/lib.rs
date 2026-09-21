mod app;
mod canvas;
mod file_io;
mod keyboard;
mod pointer;
mod render_2d;
mod web_runtime;
mod web_ui;

use wasm_bindgen::prelude::*;
use web_runtime::WebRuntime;

#[wasm_bindgen]
pub struct StonepenHandle {
    runtime: Option<WebRuntime>,
}

#[wasm_bindgen]
pub fn mount_stonepen(canvas_id: &str) -> Result<StonepenHandle, JsValue> {
    let runtime = WebRuntime::new(canvas_id)?;
    Ok(StonepenHandle {
        runtime: Some(runtime),
    })
}

fn make_err(msg: &str) -> JsValue {
    #[cfg(target_arch = "wasm32")]
    {
        JsValue::from_str(msg)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = msg;
        JsValue::null()
    }
}

#[wasm_bindgen]
impl StonepenHandle {
    pub fn destroy(&mut self) {
        if let Some(mut runtime) = self.runtime.take() {
            runtime.destroy();
        }
    }

    pub fn load_json(&mut self, json: &str) -> Result<(), JsValue> {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().load_json(json)
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn export_json(&self) -> Result<String, JsValue> {
        if let Some(ref runtime) = self.runtime {
            runtime
                .app
                .borrow()
                .session
                .export_json()
                .map_err(|e| make_err(&format!("{:?}", e)))
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn collaboration_snapshot(&self) -> Result<Vec<u8>, JsValue> {
        if let Some(ref runtime) = self.runtime {
            let app = runtime.app.borrow();
            if !app.collaboration_is_synced() {
                return Err(make_err(
                    "legacy edits must be saved or reloaded before taking a collaboration snapshot",
                ));
            }
            app.collaboration
                .snapshot()
                .map_err(|error| make_err(&error.to_string()))
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn set_collaboration_actor(&mut self, actor: &[u8]) -> Result<(), JsValue> {
        let bytes: [u8; 16] = actor
            .try_into()
            .map_err(|_| make_err("collaboration actor must be 16 bytes"))?;
        if let Some(ref mut runtime) = self.runtime {
            runtime
                .app
                .borrow_mut()
                .set_collaboration_actor(stonepen_core::ActorId::from_bytes(bytes))
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn collaboration_state_vector(&self) -> Result<Vec<u8>, JsValue> {
        if let Some(ref runtime) = self.runtime {
            runtime
                .app
                .borrow()
                .collaboration
                .state_vector()
                .map_err(|error| make_err(&error.to_string()))
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn take_local_update(&mut self) -> Result<Vec<u8>, JsValue> {
        if let Some(ref mut runtime) = self.runtime {
            runtime
                .app
                .borrow_mut()
                .collaboration
                .take_local_update()
                .map_err(|error| make_err(&error.to_string()))
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn take_local_preview(&mut self) -> Result<Vec<u8>, JsValue> {
        if let Some(ref mut runtime) = self.runtime {
            Ok(runtime.app.borrow_mut().local_preview.take())
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn apply_remote_preview(
        &mut self,
        participant: &[u8],
        session: &[u8],
        preview: &[u8],
        now_ms: f64,
    ) -> Result<bool, JsValue> {
        if let Some(ref mut runtime) = self.runtime {
            let changed = runtime
                .app
                .borrow_mut()
                .remote_previews
                .apply(participant, session, preview, now_ms)
                .map_err(|error| make_err(&error.to_string()))?;
            if changed {
                runtime.request_preview_redraw();
            }
            Ok(changed)
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn remove_remote_preview(&mut self, participant: &[u8], session: &[u8]) -> bool {
        let Some(ref mut runtime) = self.runtime else {
            return false;
        };
        let changed = runtime
            .app
            .borrow_mut()
            .remote_previews
            .remove(participant, session);
        if changed {
            runtime.request_preview_redraw();
        }
        changed
    }

    pub fn expire_remote_previews(&mut self, now_ms: f64, ttl_ms: f64) -> bool {
        let Some(ref mut runtime) = self.runtime else {
            return false;
        };
        let changed = runtime
            .app
            .borrow_mut()
            .remote_previews
            .expire(now_ms, ttl_ms);
        if changed {
            runtime.request_preview_redraw();
        }
        changed
    }

    pub fn clear_remote_previews(&mut self) -> bool {
        let Some(ref mut runtime) = self.runtime else {
            return false;
        };
        let changed = runtime.app.borrow_mut().remote_previews.clear();
        if changed {
            runtime.request_preview_redraw();
        }
        changed
    }

    pub fn apply_collaboration_update(&mut self, update: &[u8]) -> Result<(), JsValue> {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().apply_collaboration_update(update)
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn load_collaboration_snapshot(&mut self, snapshot: &[u8]) -> Result<(), JsValue> {
        if let Some(ref mut runtime) = self.runtime {
            runtime
                .app
                .borrow_mut()
                .load_collaboration_snapshot(snapshot)
        } else {
            Err(make_err("Stonepen handle is destroyed"))
        }
    }

    pub fn undo(&mut self) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().action_undo();
        }
    }

    pub fn redo(&mut self) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().action_redo();
        }
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.set_read_only(read_only);
        }
    }

    pub fn set_tool(&mut self, tool_id: &str) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().set_tool(tool_id);
        }
    }

    pub fn set_brush_width(&mut self, width: f32) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().set_brush_width(width);
        }
    }

    pub fn set_brush_color(&mut self, r: u8, g: u8, b: u8) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().set_brush_color(r, g, b);
        }
    }

    pub fn resize(&mut self) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().resize();
        }
    }

    pub fn redraw(&self) {
        if let Some(ref runtime) = self.runtime {
            runtime.app.borrow().redraw();
        }
    }

    pub fn is_dirty(&self) -> bool {
        if let Some(ref runtime) = self.runtime {
            runtime.app.borrow().session.dirty
        } else {
            false
        }
    }
}

/// Page-surface embedding API. These methods are for Rust hosts that embed
/// Stonepen as a transparent ink layer over their own content: the host owns
/// scrolling (`set_view`), positions groups of strokes (`set_frames`), and
/// routes pointer input (`forward_pointer_*`).
impl StonepenHandle {
    pub fn set_surface_mode(&mut self, enabled: bool) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().set_surface_mode(enabled);
        }
    }

    /// Sets the camera: world point (0, 0) appears at canvas CSS pixel
    /// (`pan_x`, `pan_y`), scaled by `zoom`.
    pub fn set_view(&mut self, pan_x: f32, pan_y: f32, zoom: f32) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().set_view(pan_x, pan_y, zoom);
        }
    }

    pub fn set_finger_drawing(&mut self, enabled: bool) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().finger_drawing = enabled;
        }
    }

    pub fn set_frames(&mut self, frames: &[([u8; 16], f32, f32, f32)]) {
        if let Some(ref mut runtime) = self.runtime {
            let frames = frames
                .iter()
                .map(|(id, x, y, scale)| {
                    (
                        stonepen_core::ids::ItemId::from_bytes(*id),
                        stonepen_core::xform::Xform2D {
                            a: *scale,
                            b: 0.0,
                            c: 0.0,
                            d: *scale,
                            tx: *x,
                            ty: *y,
                        },
                    )
                })
                .collect();
            runtime.app.borrow_mut().set_frames(frames);
        }
    }

    /// Frame that subsequent top-level strokes are drawn into.
    pub fn set_active_frame(&mut self, frame: Option<[u8; 16]>) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().active_frame =
                frame.map(stonepen_core::ids::ItemId::from_bytes);
        }
    }

    /// Frame-local bounds `(frame, min_x, min_y, max_x, max_y)` of every
    /// frame-parented stroke group.
    pub fn frame_bounds(&self) -> Vec<([u8; 16], f32, f32, f32, f32)> {
        let Some(ref runtime) = self.runtime else {
            return Vec::new();
        };
        runtime
            .app
            .borrow()
            .session
            .doc
            .frame_bounds()
            .into_iter()
            .map(|(id, b)| (id.as_bytes(), b.min_x, b.min_y, b.max_x, b.max_y))
            .collect()
    }

    pub fn export_view_svg(&self, x: f32, y: f32, width: f32, height: f32) -> String {
        let Some(ref runtime) = self.runtime else {
            return String::new();
        };
        stonepen_core::export_svg::export_svg_view(
            &runtime.app.borrow().session.doc,
            stonepen_core::BBox::new(x, y, x + width, y + height),
        )
    }

    /// Frames of the strokes currently selected (for regrouping).
    pub fn selected_frames(&self) -> Vec<[u8; 16]> {
        let Some(ref runtime) = self.runtime else {
            return Vec::new();
        };
        let app = runtime.app.borrow();
        let doc = &app.session.doc;
        let mut frames = doc
            .runtime
            .sel_items
            .iter()
            .filter_map(|id| match doc.get_item(*id) {
                Some(stonepen_core::item::InkItem::Stroke(s)) => s.parent_id,
                _ => None,
            })
            .filter(|id| doc.is_frame(*id))
            .map(|id| id.as_bytes())
            .collect::<Vec<_>>();
        frames.sort();
        frames.dedup();
        frames
    }

    pub fn has_selection(&self) -> bool {
        self.runtime
            .as_ref()
            .map(|runtime| {
                !runtime
                    .app
                    .borrow()
                    .session
                    .doc
                    .runtime
                    .sel_items
                    .is_empty()
            })
            .unwrap_or(false)
    }

    /// Whether a pointer gesture is in progress.
    pub fn is_gesture_active(&self) -> bool {
        self.runtime
            .as_ref()
            .map(|runtime| !matches!(runtime.app.borrow().input, crate::app::InputState::Idle))
            .unwrap_or(false)
    }

    /// Runs a named Stonepen command (see `Command::to_id`), such as
    /// `"delete_selection"` or `"clear_selection"`.
    pub fn run_command(&mut self, command_id: &str) -> bool {
        let Some(ref mut runtime) = self.runtime else {
            return false;
        };
        let Some(cmd) = stonepen_core::shortcuts::Command::from_id(command_id) else {
            return false;
        };
        runtime.app.borrow_mut().dispatch_command(cmd);
        true
    }

    /// Feeds a pointer-down from the host. Returns whether a gesture started;
    /// the host should then capture the pointer and forward move/up/cancel.
    pub fn forward_pointer_down(&mut self, e: &web_sys::PointerEvent) -> bool {
        match self.runtime {
            Some(ref mut runtime) => runtime.app.borrow_mut().on_pointer_down(e),
            None => false,
        }
    }

    pub fn forward_pointer_move(&mut self, e: &web_sys::PointerEvent) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().on_pointer_move(e);
        }
    }

    pub fn forward_pointer_up(&mut self, e: &web_sys::PointerEvent) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().on_pointer_up(e);
        }
    }

    pub fn forward_pointer_cancel(&mut self, e: &web_sys::PointerEvent) {
        if let Some(ref mut runtime) = self.runtime {
            runtime.app.borrow_mut().on_pointer_cancel(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stonepen_core::bbox::BBox;
    use stonepen_core::brush::Brush;
    use stonepen_core::ids::StrokeId;
    use stonepen_core::point::PointerKind;
    use stonepen_core::session::{InkSession, Tool};
    use stonepen_core::stroke::InkStroke;
    use stonepen_core::xform::Xform2D;

    #[test]
    fn test_handle_destroy_idempotent() {
        let mut handle = StonepenHandle { runtime: None };
        handle.destroy();
        handle.destroy();
    }

    #[test]
    fn test_destroyed_handle_ignores_mutations() {
        let mut handle = StonepenHandle { runtime: None };
        assert!(handle.load_json("{}").is_err());
        assert!(handle.export_json().is_err());
        assert!(handle.collaboration_snapshot().is_err());
        assert!(handle.set_collaboration_actor(&[0; 16]).is_err());
        assert!(handle.set_collaboration_actor(&[0; 15]).is_err());
        assert!(handle.collaboration_state_vector().is_err());
        assert!(handle.take_local_update().is_err());
        assert!(handle.take_local_preview().is_err());
        assert!(handle
            .apply_remote_preview(b"participant", b"session", b"preview", 0.0)
            .is_err());
        assert!(!handle.remove_remote_preview(b"participant", b"session"));
        assert!(!handle.expire_remote_previews(10.0, 5.0));
        assert!(!handle.clear_remote_previews());
        assert!(handle.apply_collaboration_update(&[]).is_err());
        assert!(handle.load_collaboration_snapshot(&[]).is_err());
        handle.undo();
        handle.redo();
        handle.set_read_only(true);
        handle.set_read_only(false);
        handle.set_tool("pen");
        handle.set_brush_width(5.0);
        handle.set_brush_color(255, 0, 0);
        handle.resize();
        handle.redraw();
        assert!(!handle.is_dirty());
    }

    #[test]
    fn test_read_only_command_mutation_policy() {
        use crate::app::StonepenApp;
        use stonepen_core::shortcuts::Command;

        for cmd in [
            Command::Undo,
            Command::Redo,
            Command::DeleteSelection,
            Command::DuplicateSelection,
            Command::Cut,
            Command::Paste,
            Command::NudgeLeft,
            Command::BringToFront,
        ] {
            assert!(StonepenApp::command_mutates_ink(cmd), "{cmd:?}");
        }
        for cmd in [
            Command::ToolPen,
            Command::ToolPan,
            Command::SelectAll,
            Command::ClearSelection,
            Command::Copy,
            Command::HoldPan,
        ] {
            assert!(!StonepenApp::command_mutates_ink(cmd), "{cmd:?}");
        }
    }

    #[test]
    fn test_gesture_start_distinguishes_real_gesture() {
        use crate::app::StonepenApp;
        assert!(StonepenApp::should_start_gesture(
            Tool::Pen,
            PointerKind::Pen,
            0
        ));
        assert!(StonepenApp::should_start_gesture(
            Tool::Pen,
            PointerKind::Mouse,
            1
        ));
        assert!(!StonepenApp::should_start_gesture(
            Tool::Pen,
            PointerKind::Mouse,
            0
        ));
        assert!(!StonepenApp::should_start_gesture(
            Tool::Pen,
            PointerKind::Touch,
            0
        ));

        assert!(StonepenApp::should_start_gesture(
            Tool::StrokeEraser,
            PointerKind::Touch,
            0
        ));
        assert!(StonepenApp::should_start_gesture(
            Tool::Lasso,
            PointerKind::Touch,
            0
        ));
        assert!(StonepenApp::should_start_gesture(
            Tool::Pan,
            PointerKind::Touch,
            0
        ));
        assert!(StonepenApp::should_start_gesture(
            Tool::Select,
            PointerKind::Touch,
            0
        ));
    }

    #[test]
    fn test_pointer_interruption_cancels_active_gesture() {
        use crate::app::{InputState, StonepenApp};
        let drawing_state = InputState::Drawing {
            ptr_id: 42,
            stroke_id: StrokeId::new(),
            builder: stonepen_core::stroke::StrokeBuilder::new(Brush::default_pen()),
            parent_id: None,
            parent_xform_inv: None,
        };

        assert!(StonepenApp::should_cancel_gesture(&drawing_state, 42));
        assert!(!StonepenApp::should_cancel_gesture(&drawing_state, 99));
        assert!(!StonepenApp::should_cancel_gesture(&InputState::Idle, 42));
    }

    #[test]
    fn test_host_load_export_round_trip() {
        let mut session = InkSession::new(800.0, 600.0);
        let stroke = InkStroke {
            id: StrokeId::new(),
            parent_id: None,
            brush: Brush::default_pen(),
            raw_pts: vec![],
            pts: vec![],
            local_bbox: BBox::new(0.0, 0.0, 10.0, 10.0),
            world_bbox: BBox::new(0.0, 0.0, 10.0, 10.0),
            xform: Xform2D::identity(),
            created_at_ms: 0,
            updated_at_ms: 0,
            geom_rev: 0,
        };
        session.add_stroke(stroke);

        let exported = session.export_json().unwrap();
        let imported = InkSession::import_json(&exported).unwrap();

        assert_eq!(imported.doc.layers.len(), session.doc.layers.len());
    }
}
