//! Stonepen's private ephemeral collaboration protocol.
//!
//! Hosts transport these bytes without decoding them. Preview state is never
//! part of a collaboration snapshot, update, or undo history.

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::brush::Brush;
use crate::ids::{ItemId, StrokeId};
use crate::point::{InkPoint, Point2};
use crate::xform::Xform2D;

const MAGIC: &[u8; 4] = b"SPPV";
const VERSION: u8 = 1;
const MAX_BYTES: usize = 512 * 1024;
const MAX_POINTS: usize = 16_384;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PreviewError {
    #[error("preview payload is too large")]
    PayloadTooLarge,
    #[error("invalid preview payload")]
    InvalidPayload,
    #[error("unsupported preview version {0}")]
    UnsupportedVersion(u8),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum PreviewEvent {
    Pointer {
        point: Point2,
        brush: Brush,
    },
    Begin {
        stroke_id: StrokeId,
        parent_id: Option<ItemId>,
        parent_xform: Xform2D,
        brush: Brush,
        points: Vec<InkPoint>,
    },
    Points {
        stroke_id: StrokeId,
        points: Vec<InkPoint>,
    },
    End {
        stroke_id: StrokeId,
        points: Vec<InkPoint>,
    },
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreviewEnvelope {
    gesture: u64,
    sequence: u64,
    event: PreviewEvent,
}

#[derive(Debug, Clone)]
pub struct RemotePreview {
    pub stroke_id: Option<StrokeId>,
    pub brush: Brush,
    pub points: Vec<InkPoint>,
    pub pointer: Option<Point2>,
    sequence: u64,
    received_at_ms: f64,
}

#[derive(Default)]
pub struct LocalPreview {
    next_gesture: u64,
    next_sequence: u64,
    active_gesture: Option<u64>,
    urgent: VecDeque<Vec<u8>>,
    coalesced: Option<Vec<u8>>,
}

impl LocalPreview {
    pub fn begin(
        &mut self,
        stroke_id: StrokeId,
        parent_id: Option<ItemId>,
        parent_xform: Xform2D,
        brush: Brush,
        points: Vec<InkPoint>,
    ) -> Result<(), PreviewError> {
        self.next_gesture = self.next_gesture.saturating_add(1).max(1);
        self.active_gesture = Some(self.next_gesture);
        self.coalesced = None;
        let bytes = self.encode(PreviewEvent::Begin {
            stroke_id,
            parent_id,
            parent_xform,
            brush,
            points,
        })?;
        self.urgent.push_back(bytes);
        Ok(())
    }

    pub fn points(
        &mut self,
        stroke_id: StrokeId,
        points: Vec<InkPoint>,
    ) -> Result<(), PreviewError> {
        if self.active_gesture.is_none() {
            return Ok(());
        }
        self.coalesced = Some(self.encode(PreviewEvent::Points { stroke_id, points })?);
        Ok(())
    }

    pub fn end(&mut self, stroke_id: StrokeId, points: Vec<InkPoint>) -> Result<(), PreviewError> {
        if self.active_gesture.is_none() {
            return Ok(());
        }
        self.coalesced = None;
        let bytes = self.encode(PreviewEvent::End { stroke_id, points })?;
        self.urgent.push_back(bytes);
        self.active_gesture = None;
        Ok(())
    }

    pub fn cancel(&mut self) -> Result<(), PreviewError> {
        if self.active_gesture.is_none() {
            return Ok(());
        }
        self.coalesced = None;
        let bytes = self.encode(PreviewEvent::Cancel)?;
        self.urgent.push_back(bytes);
        self.active_gesture = None;
        Ok(())
    }

    pub fn pointer(&mut self, point: Point2, brush: Brush) -> Result<(), PreviewError> {
        if self.active_gesture.is_none() {
            self.coalesced = Some(self.encode(PreviewEvent::Pointer { point, brush })?);
        }
        Ok(())
    }

    pub fn take(&mut self) -> Vec<u8> {
        self.urgent
            .pop_front()
            .or_else(|| self.coalesced.take())
            .unwrap_or_default()
    }

    pub fn clear(&mut self) {
        self.active_gesture = None;
        self.urgent.clear();
        self.coalesced = None;
    }

    fn encode(&mut self, event: PreviewEvent) -> Result<Vec<u8>, PreviewError> {
        self.next_sequence = self.next_sequence.saturating_add(1).max(1);
        encode(&PreviewEnvelope {
            gesture: self.active_gesture.unwrap_or(self.next_gesture),
            sequence: self.next_sequence,
            event,
        })
    }
}

#[derive(Default)]
pub struct RemotePreviews {
    entries: HashMap<(Vec<u8>, Vec<u8>), RemotePreview>,
    watermarks: HashMap<(Vec<u8>, Vec<u8>), (u64, u64)>,
}

impl RemotePreviews {
    pub fn apply(
        &mut self,
        participant: &[u8],
        session: &[u8],
        bytes: &[u8],
        now_ms: f64,
    ) -> Result<bool, PreviewError> {
        let envelope = decode(bytes)?;
        let key = (participant.to_vec(), session.to_vec());
        if self.watermarks.get(&key).is_some_and(|watermark| {
            (envelope.gesture, envelope.sequence) <= *watermark || envelope.sequence <= watermark.1
        }) {
            return Ok(false);
        }
        self.watermarks
            .insert(key.clone(), (envelope.gesture, envelope.sequence));
        match envelope.event {
            PreviewEvent::Cancel => Ok(self.entries.remove(&key).is_some()),
            PreviewEvent::Pointer { point, brush } => {
                self.entries.insert(
                    key,
                    RemotePreview {
                        stroke_id: None,
                        brush,
                        points: Vec::new(),
                        pointer: Some(point),
                        sequence: envelope.sequence,
                        received_at_ms: now_ms,
                    },
                );
                Ok(true)
            }
            PreviewEvent::Begin {
                stroke_id,
                parent_id: _,
                parent_xform,
                brush,
                mut points,
            } => {
                for point in &mut points {
                    let world = parent_xform.apply(Point2::new(point.x, point.y));
                    point.x = world.x;
                    point.y = world.y;
                }
                validate_points(&points)?;
                self.entries.insert(
                    key,
                    RemotePreview {
                        stroke_id: Some(stroke_id),
                        brush,
                        pointer: points.last().map(|point| Point2::new(point.x, point.y)),
                        points,
                        sequence: envelope.sequence,
                        received_at_ms: now_ms,
                    },
                );
                Ok(true)
            }
            PreviewEvent::Points { stroke_id, points }
            | PreviewEvent::End { stroke_id, points } => {
                validate_points(&points)?;
                let Some(preview) = self.entries.get_mut(&key) else {
                    return Ok(false);
                };
                if preview.stroke_id != Some(stroke_id) {
                    return Ok(false);
                }
                preview.pointer = points.last().map(|point| Point2::new(point.x, point.y));
                preview.points = points;
                preview.sequence = envelope.sequence;
                preview.received_at_ms = now_ms;
                Ok(true)
            }
        }
    }

    pub fn remove(&mut self, participant: &[u8], session: &[u8]) -> bool {
        let key = (participant.to_vec(), session.to_vec());
        self.watermarks.remove(&key);
        self.entries.remove(&key).is_some()
    }

    pub fn remove_durable(&mut self, stroke_id: StrokeId) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|_, preview| preview.stroke_id != Some(stroke_id));
        before != self.entries.len()
    }

    pub fn expire(&mut self, now_ms: f64, ttl_ms: f64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, preview| {
            now_ms >= preview.received_at_ms && now_ms - preview.received_at_ms <= ttl_ms
        });
        before != self.entries.len()
    }

    pub fn clear(&mut self) -> bool {
        let changed = !self.entries.is_empty();
        self.entries.clear();
        self.watermarks.clear();
        changed
    }

    pub fn values(&self) -> impl Iterator<Item = &RemotePreview> {
        self.entries.values()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

fn encode(envelope: &PreviewEnvelope) -> Result<Vec<u8>, PreviewError> {
    validate_event(&envelope.event)?;
    let body = serde_json::to_vec(envelope).map_err(|_| PreviewError::InvalidPayload)?;
    if body.len() + 5 > MAX_BYTES {
        return Err(PreviewError::PayloadTooLarge);
    }
    let mut bytes = Vec::with_capacity(body.len() + 5);
    bytes.extend_from_slice(MAGIC);
    bytes.push(VERSION);
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Result<PreviewEnvelope, PreviewError> {
    if bytes.len() > MAX_BYTES {
        return Err(PreviewError::PayloadTooLarge);
    }
    if bytes.len() < 5 || &bytes[..4] != MAGIC {
        return Err(PreviewError::InvalidPayload);
    }
    if bytes[4] != VERSION {
        return Err(PreviewError::UnsupportedVersion(bytes[4]));
    }
    let envelope: PreviewEnvelope =
        serde_json::from_slice(&bytes[5..]).map_err(|_| PreviewError::InvalidPayload)?;
    if envelope.sequence == 0 {
        return Err(PreviewError::InvalidPayload);
    }
    validate_event(&envelope.event)?;
    Ok(envelope)
}

fn validate_event(event: &PreviewEvent) -> Result<(), PreviewError> {
    match event {
        PreviewEvent::Pointer { point, brush } => {
            if point.x.is_finite() && point.y.is_finite() && valid_brush(brush) {
                Ok(())
            } else {
                Err(PreviewError::InvalidPayload)
            }
        }
        PreviewEvent::Begin {
            parent_xform,
            brush,
            points,
            ..
        } => {
            if valid_xform(*parent_xform) && valid_brush(brush) {
                validate_points(points)
            } else {
                Err(PreviewError::InvalidPayload)
            }
        }
        PreviewEvent::Points { points, .. } | PreviewEvent::End { points, .. } => {
            validate_points(points)
        }
        PreviewEvent::Cancel => Ok(()),
    }
}

fn valid_xform(xform: Xform2D) -> bool {
    [xform.a, xform.b, xform.c, xform.d, xform.tx, xform.ty]
        .into_iter()
        .all(f32::is_finite)
}

fn valid_brush(brush: &Brush) -> bool {
    [
        brush.base_w,
        brush.opacity,
        brush.min_press,
        brush.max_press,
        brush.smooth,
        brush.streamline,
        brush.taper_start,
        brush.taper_end,
    ]
    .into_iter()
    .all(f32::is_finite)
        && brush.base_w >= 0.0
        && (0.0..=1.0).contains(&brush.opacity)
}

fn validate_points(points: &[InkPoint]) -> Result<(), PreviewError> {
    if points.len() > MAX_POINTS
        || points.iter().any(|point| {
            ![
                point.x,
                point.y,
                point.press,
                point.tilt_x,
                point.tilt_y,
                point.twist,
            ]
            .into_iter()
            .all(f32::is_finite)
                || !point.t_ms.is_finite()
        })
    {
        Err(PreviewError::InvalidPayload)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::point::PointerKind;

    fn point(x: f32) -> InkPoint {
        InkPoint {
            x,
            y: 4.0,
            t_ms: x as f64,
            press: 0.5,
            tilt_x: 0.0,
            tilt_y: 0.0,
            twist: 0.0,
            pointer_type: PointerKind::Pen,
        }
    }

    #[test]
    fn replicas_exchange_coalesced_preview_without_durable_state() {
        let mut local = LocalPreview::default();
        let mut remote = RemotePreviews::default();
        let stroke = StrokeId::new();
        local
            .begin(
                stroke,
                None,
                Xform2D::identity(),
                Brush::default_pen(),
                vec![point(1.0)],
            )
            .unwrap();
        remote.apply(b"a", b"s", &local.take(), 1.0).unwrap();
        local.points(stroke, vec![point(1.0), point(2.0)]).unwrap();
        local.points(stroke, vec![point(1.0), point(3.0)]).unwrap();
        remote.apply(b"a", b"s", &local.take(), 2.0).unwrap();
        assert_eq!(
            remote.values().next().unwrap().points.last().unwrap().x,
            3.0
        );
        local.end(stroke, vec![point(1.0), point(4.0)]).unwrap();
        remote.apply(b"a", b"s", &local.take(), 3.0).unwrap();
        assert_eq!(
            remote.len(),
            1,
            "end remains until its durable stroke arrives"
        );
        assert!(remote.remove_durable(stroke));
        assert_eq!(remote.len(), 0);
    }

    #[test]
    fn preview_lifecycle_is_scoped_replay_safe_and_expires() {
        let mut local = LocalPreview::default();
        local
            .pointer(Point2::new(2.0, 3.0), Brush::default_pen())
            .unwrap();
        let bytes = local.take();
        let mut remote = RemotePreviews::default();
        assert!(remote.apply(b"a", b"one", &bytes, 10.0).unwrap());
        assert!(!remote.apply(b"a", b"one", &bytes, 11.0).unwrap());
        assert!(remote.apply(b"a", b"two", &bytes, 11.0).unwrap());
        assert_eq!(remote.len(), 2);
        assert!(remote.remove(b"a", b"one"));
        assert!(remote.expire(20.0, 5.0));
        assert_eq!(remote.len(), 0);
    }

    #[test]
    fn parent_preview_is_rendered_in_world_coordinates() {
        let mut local = LocalPreview::default();
        let stroke = StrokeId::new();
        local
            .begin(
                stroke,
                Some(ItemId::new()),
                Xform2D::translate(100.0, 200.0),
                Brush::default_pen(),
                vec![point(5.0)],
            )
            .unwrap();
        let mut remote = RemotePreviews::default();
        remote.apply(b"a", b"s", &local.take(), 0.0).unwrap();
        let point = remote.values().next().unwrap().points[0];
        assert_eq!((point.x, point.y), (105.0, 204.0));
    }
}
