//! Private, versioned collaboration primitives owned by Stonepen.
//!
//! The wire representation is intentionally opaque. Callers must not inspect or
//! construct it; compatibility is governed by `WIRE_VERSION`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::brush::Brush;
use crate::doc::InkDoc;
use crate::export_json::{deserialize_doc, serialize_doc};
use crate::ids::{DocId, ItemId, LayerId, StrokeId};
use crate::item::InkItem;
use crate::stroke::InkStroke;
use crate::xform::Xform2D;

const WIRE_VERSION: u8 = 2;
const JSON_WIRE_VERSION: u8 = 1;
const UPDATE_MAGIC: &[u8; 4] = b"SPCU";
const SNAPSHOT_MAGIC: &[u8; 4] = b"SPCS";
const VECTOR_MAGIC: &[u8; 4] = b"SPCV";
const MAX_WIRE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TRANSACTIONS: usize = 100_000;
const MAX_ITEMS_PER_TRANSACTION: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ActorId(pub [u8; 16]);

impl ActorId {
    pub fn new() -> Self {
        Self(*Uuid::new_v4().as_bytes())
    }

    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(self) -> [u8; 16] {
        self.0
    }
}

impl Default for ActorId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TransactionId {
    pub actor: ActorId,
    pub sequence: u64,
}

impl Ord for TransactionId {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sequence
            .cmp(&other.sequence)
            .then_with(|| self.actor.cmp(&other.actor))
    }
}

impl PartialOrd for TransactionId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Error)]
pub enum CollaborationError {
    #[error("collaboration payload is too large")]
    PayloadTooLarge,
    #[error("invalid collaboration payload header")]
    InvalidHeader,
    #[error("unsupported collaboration payload version {0}")]
    UnsupportedVersion(u8),
    #[error("malformed collaboration payload: {0}")]
    Malformed(String),
    #[error("collaboration payload belongs to a different document")]
    DocumentMismatch,
    #[error("transaction ID collision")]
    TransactionCollision,
    #[error("legacy document is invalid: {0}")]
    LegacyDocument(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum CollaborationOp {
    AddStroke {
        layer_id: LayerId,
        after: Option<ItemId>,
        stroke: InkStroke,
    },
    DeleteItems {
        item_ids: Vec<ItemId>,
    },
    TransformItems {
        items: Vec<(ItemId, Xform2D)>,
    },
    StyleStrokes {
        strokes: Vec<(StrokeId, Brush)>,
    },
    Undo {
        target: TransactionId,
    },
    Redo {
        target: TransactionId,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Transaction {
    id: TransactionId,
    op: CollaborationOp,
}

#[derive(Serialize, Deserialize)]
struct UpdateEnvelope {
    doc_id: DocId,
    transactions: Vec<Transaction>,
}

#[derive(Serialize, Deserialize)]
struct SnapshotEnvelope {
    base_json: String,
    transactions: Vec<Transaction>,
}

#[derive(Serialize, Deserialize)]
struct StateVectorEnvelope {
    doc_id: DocId,
    transactions: Vec<TransactionId>,
}

/// Stonepen's private collaboration state. The projected document remains a
/// regular `InkDoc`, so rendering and editing semantics stay Stonepen-owned.
#[derive(Clone)]
pub struct CollaborationDoc {
    actor: ActorId,
    next_sequence: u64,
    base_json: String,
    base: InkDoc,
    transactions: BTreeMap<TransactionId, Transaction>,
    pending: BTreeSet<TransactionId>,
    projected: InkDoc,
}

impl CollaborationDoc {
    pub fn new(actor: ActorId, doc: InkDoc) -> Result<Self, CollaborationError> {
        let base_json = serialize_doc(&doc)
            .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?;
        let base = deserialize_doc(&base_json)
            .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?;
        let projected = base.clone();
        Ok(Self {
            actor,
            next_sequence: 1,
            base_json,
            base,
            transactions: BTreeMap::new(),
            pending: BTreeSet::new(),
            projected,
        })
    }

    pub fn import_legacy_json(
        actor: ActorId,
        legacy_json: &str,
    ) -> Result<Self, CollaborationError> {
        let doc = deserialize_doc(legacy_json)
            .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?;
        Self::new(actor, doc)
    }

    pub fn from_snapshot(actor: ActorId, bytes: &[u8]) -> Result<Self, CollaborationError> {
        let snapshot: SnapshotEnvelope = decode(SNAPSHOT_MAGIC, bytes)?;
        if snapshot.transactions.len() > MAX_TRANSACTIONS {
            return Err(CollaborationError::Malformed(
                "too many transactions".into(),
            ));
        }
        let base = deserialize_doc(&snapshot.base_json)
            .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?;
        let mut transactions = BTreeMap::new();
        for transaction in snapshot.transactions {
            validate_transaction(&transaction)?;
            insert_transaction(&mut transactions, transaction)?;
        }
        let next_sequence = next_sequence(actor, &transactions)?;
        let mut result = Self {
            actor,
            next_sequence,
            base_json: serialize_doc(&base)
                .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?,
            projected: base.clone(),
            base,
            transactions,
            pending: BTreeSet::new(),
        };
        result.rebuild();
        Ok(result)
    }

    pub fn actor_id(&self) -> ActorId {
        self.actor
    }

    pub fn projection_json(&self) -> Result<String, CollaborationError> {
        serialize_doc(&self.projected)
            .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))
    }

    pub fn document(&self) -> &InkDoc {
        &self.projected
    }

    pub fn add_stroke(
        &mut self,
        layer_id: LayerId,
        after: Option<ItemId>,
        stroke: InkStroke,
    ) -> Result<TransactionId, CollaborationError> {
        self.commit(CollaborationOp::AddStroke {
            layer_id,
            after,
            stroke,
        })
    }

    pub fn delete_items(
        &mut self,
        item_ids: Vec<ItemId>,
    ) -> Result<TransactionId, CollaborationError> {
        self.commit(CollaborationOp::DeleteItems { item_ids })
    }

    pub fn transform_item(
        &mut self,
        item_id: ItemId,
        xform: Xform2D,
    ) -> Result<TransactionId, CollaborationError> {
        self.transform_items(vec![(item_id, xform)])
    }

    pub fn transform_items(
        &mut self,
        items: Vec<(ItemId, Xform2D)>,
    ) -> Result<TransactionId, CollaborationError> {
        self.commit(CollaborationOp::TransformItems { items })
    }

    pub fn style_stroke(
        &mut self,
        stroke_id: StrokeId,
        brush: Brush,
    ) -> Result<TransactionId, CollaborationError> {
        self.style_strokes(vec![(stroke_id, brush)])
    }

    pub fn style_strokes(
        &mut self,
        strokes: Vec<(StrokeId, Brush)>,
    ) -> Result<TransactionId, CollaborationError> {
        self.commit(CollaborationOp::StyleStrokes { strokes })
    }

    /// Retracts only the latest active transaction authored by this actor.
    pub fn undo(&mut self) -> Result<Option<TransactionId>, CollaborationError> {
        let retracted = self.retracted_transactions();
        let target = self
            .transactions
            .values()
            .rev()
            .find(|transaction| {
                transaction.id.actor == self.actor
                    && !matches!(
                        transaction.op,
                        CollaborationOp::Undo { .. } | CollaborationOp::Redo { .. }
                    )
                    && !retracted.contains(&transaction.id)
            })
            .map(|transaction| transaction.id);
        target
            .map(|target| self.commit(CollaborationOp::Undo { target }))
            .transpose()
    }

    /// Restores only the latest undo transaction authored by this actor.
    pub fn redo(&mut self) -> Result<Option<TransactionId>, CollaborationError> {
        let redone: HashSet<_> = self
            .transactions
            .values()
            .filter_map(|transaction| match transaction.op {
                CollaborationOp::Redo { target } => Some(target),
                _ => None,
            })
            .collect();
        let target = self
            .transactions
            .values()
            .rev()
            .find(|transaction| {
                transaction.id.actor == self.actor
                    && matches!(transaction.op, CollaborationOp::Undo { .. })
                    && !redone.contains(&transaction.id)
            })
            .map(|transaction| transaction.id);
        target
            .map(|target| self.commit(CollaborationOp::Redo { target }))
            .transpose()
    }

    pub fn apply_update(&mut self, bytes: &[u8]) -> Result<(), CollaborationError> {
        let update: UpdateEnvelope = decode(UPDATE_MAGIC, bytes)?;
        if update.doc_id != self.base.id {
            return Err(CollaborationError::DocumentMismatch);
        }
        if update.transactions.len() > MAX_TRANSACTIONS {
            return Err(CollaborationError::Malformed(
                "too many transactions".into(),
            ));
        }

        let mut merged = self.transactions.clone();
        for transaction in update.transactions {
            validate_transaction(&transaction)?;
            insert_transaction(&mut merged, transaction)?;
        }
        self.transactions = merged;
        self.next_sequence = next_sequence(self.actor, &self.transactions)?;
        self.rebuild();
        Ok(())
    }

    pub fn take_local_update(&mut self) -> Result<Vec<u8>, CollaborationError> {
        if self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let transactions = self
            .pending
            .iter()
            .filter_map(|id| self.transactions.get(id).cloned())
            .collect();
        let bytes = encode(
            UPDATE_MAGIC,
            &UpdateEnvelope {
                doc_id: self.base.id,
                transactions,
            },
        )?;
        self.pending.clear();
        Ok(bytes)
    }

    pub fn snapshot(&self) -> Result<Vec<u8>, CollaborationError> {
        encode(
            SNAPSHOT_MAGIC,
            &SnapshotEnvelope {
                base_json: self.base_json.clone(),
                transactions: self.transactions.values().cloned().collect(),
            },
        )
    }

    pub fn state_vector(&self) -> Result<Vec<u8>, CollaborationError> {
        encode(
            VECTOR_MAGIC,
            &StateVectorEnvelope {
                doc_id: self.base.id,
                transactions: self.transactions.keys().copied().collect(),
            },
        )
    }

    pub fn update_since(&self, state_vector: &[u8]) -> Result<Vec<u8>, CollaborationError> {
        let vector: StateVectorEnvelope = decode(VECTOR_MAGIC, state_vector)?;
        if vector.doc_id != self.base.id {
            return Err(CollaborationError::DocumentMismatch);
        }
        if vector.transactions.len() > MAX_TRANSACTIONS {
            return Err(CollaborationError::Malformed(
                "state vector is too large".into(),
            ));
        }
        let known: HashSet<_> = vector.transactions.into_iter().collect();
        encode(
            UPDATE_MAGIC,
            &UpdateEnvelope {
                doc_id: self.base.id,
                transactions: self
                    .transactions
                    .iter()
                    .filter(|(id, _)| !known.contains(id))
                    .map(|(_, transaction)| transaction.clone())
                    .collect(),
            },
        )
    }

    fn commit(&mut self, op: CollaborationOp) -> Result<TransactionId, CollaborationError> {
        let id = TransactionId {
            actor: self.actor,
            sequence: self.next_sequence,
        };
        let transaction = Transaction { id, op };
        validate_transaction(&transaction)?;
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or_else(|| CollaborationError::Malformed("actor sequence exhausted".into()))?;
        self.transactions.insert(id, transaction);
        self.pending.insert(id);
        self.rebuild();
        Ok(id)
    }

    fn retracted_transactions(&self) -> HashSet<TransactionId> {
        let redone: HashSet<_> = self
            .transactions
            .values()
            .filter_map(|transaction| match transaction.op {
                CollaborationOp::Redo { target } => Some(target),
                _ => None,
            })
            .collect();
        self.transactions
            .values()
            .filter_map(|transaction| match transaction.op {
                CollaborationOp::Undo { target } if !redone.contains(&transaction.id) => {
                    Some(target)
                }
                _ => None,
            })
            .collect()
    }

    fn rebuild(&mut self) {
        let retracted = self.retracted_transactions();
        let active = self
            .transactions
            .values()
            .filter(|transaction| !retracted.contains(&transaction.id));
        let mut doc = self.base.clone();
        let base_ids: HashSet<ItemId> = doc
            .layers
            .iter()
            .flat_map(|layer| layer.items.iter().map(InkItem::id))
            .collect();
        let mut added_ids = HashSet::new();
        let mut placing = Vec::new();
        for transaction in self.transactions.values() {
            if let CollaborationOp::AddStroke {
                layer_id,
                after,
                stroke,
            } = &transaction.op
            {
                if base_ids.contains(&stroke.id) || !added_ids.insert(stroke.id) {
                    continue;
                }
                placing.push((*layer_id, *after, stroke));
            }
        }
        loop {
            let waiting = placing.len();
            placing.retain(|(layer_id, after, stroke)| {
                let Some(layer) = doc.layers.iter_mut().find(|layer| layer.id == *layer_id) else {
                    return false;
                };
                let index = match after {
                    Some(id) => match layer.items.iter().position(|item| item.id() == *id) {
                        Some(index) => index + 1,
                        None => return true,
                    },
                    None => layer.items.len(),
                };
                layer
                    .items
                    .insert(index, InkItem::Stroke((*stroke).clone()));
                false
            });
            if placing.is_empty() || placing.len() == waiting {
                break;
            }
        }
        for (layer_id, _, stroke) in placing {
            if let Some(layer) = doc.layers.iter_mut().find(|layer| layer.id == layer_id) {
                layer.items.push(InkItem::Stroke(stroke.clone()));
            }
        }
        let kept: HashSet<ItemId> = active
            .clone()
            .filter_map(|transaction| match &transaction.op {
                CollaborationOp::AddStroke { stroke, .. } => Some(stroke.id),
                _ => None,
            })
            .collect();
        let withdrawn: HashSet<ItemId> = added_ids.difference(&kept).copied().collect();
        if !withdrawn.is_empty() {
            for layer in &mut doc.layers {
                layer.items.retain(|item| !withdrawn.contains(&item.id()));
            }
        }

        for transaction in active.clone() {
            match &transaction.op {
                CollaborationOp::TransformItems { items } => {
                    for (item_id, xform) in items {
                        if let Some(item) = doc
                            .layers
                            .iter_mut()
                            .flat_map(|layer| layer.items.iter_mut())
                            .find(|item| item.id() == *item_id)
                        {
                            item.set_xform(*xform);
                        }
                    }
                }
                CollaborationOp::StyleStrokes { strokes } => {
                    for (stroke_id, brush) in strokes {
                        if let Some(InkItem::Stroke(stroke)) = doc
                            .layers
                            .iter_mut()
                            .flat_map(|layer| layer.items.iter_mut())
                            .find(|item| item.id() == *stroke_id)
                        {
                            stroke.brush = brush.clone();
                            stroke.recompute_local_bbox();
                            stroke.geom_rev = stroke.geom_rev.wrapping_add(1);
                        }
                    }
                }
                _ => {}
            }
        }

        let deleted: HashSet<ItemId> = active
            .filter_map(|transaction| match &transaction.op {
                CollaborationOp::DeleteItems { item_ids } => Some(item_ids.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect();
        if !deleted.is_empty() {
            doc.delete_items(&deleted.into_iter().collect::<Vec<_>>());
        }
        doc.rebuild_runtime();
        self.projected = doc;
    }
}

fn next_sequence(
    actor: ActorId,
    transactions: &BTreeMap<TransactionId, Transaction>,
) -> Result<u64, CollaborationError> {
    transactions
        .keys()
        .filter(|id| id.actor == actor)
        .map(|id| id.sequence)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| CollaborationError::Malformed("actor sequence exhausted".into()))
}

fn insert_transaction(
    transactions: &mut BTreeMap<TransactionId, Transaction>,
    transaction: Transaction,
) -> Result<(), CollaborationError> {
    if let Some(existing) = transactions.get(&transaction.id) {
        let existing = serde_json::to_vec(existing)
            .map_err(|error| CollaborationError::Malformed(error.to_string()))?;
        let incoming = serde_json::to_vec(&transaction)
            .map_err(|error| CollaborationError::Malformed(error.to_string()))?;
        if existing != incoming {
            return Err(CollaborationError::TransactionCollision);
        }
        return Ok(());
    }
    transactions.insert(transaction.id, transaction);
    Ok(())
}

fn validate_transaction(transaction: &Transaction) -> Result<(), CollaborationError> {
    if transaction.id.sequence == 0 {
        return Err(CollaborationError::Malformed(
            "transaction sequence must be non-zero".into(),
        ));
    }
    match &transaction.op {
        CollaborationOp::AddStroke { stroke, .. } => validate_stroke(stroke),
        CollaborationOp::DeleteItems { item_ids } => {
            if item_ids.is_empty() || item_ids.len() > MAX_ITEMS_PER_TRANSACTION {
                return Err(CollaborationError::Malformed(
                    "invalid delete item count".into(),
                ));
            }
            let unique: HashSet<_> = item_ids.iter().collect();
            if unique.len() != item_ids.len() {
                return Err(CollaborationError::Malformed(
                    "duplicate item in delete transaction".into(),
                ));
            }
            Ok(())
        }
        CollaborationOp::TransformItems { items } => {
            if items.is_empty() || items.len() > MAX_ITEMS_PER_TRANSACTION {
                return Err(CollaborationError::Malformed(
                    "invalid transform item count".into(),
                ));
            }
            let unique: HashSet<_> = items.iter().map(|(id, _)| id).collect();
            if unique.len() != items.len() {
                return Err(CollaborationError::Malformed(
                    "duplicate item in transform transaction".into(),
                ));
            }
            items
                .iter()
                .try_for_each(|(_, xform)| validate_xform(*xform))
        }
        CollaborationOp::StyleStrokes { strokes } => {
            if strokes.is_empty() || strokes.len() > MAX_ITEMS_PER_TRANSACTION {
                return Err(CollaborationError::Malformed(
                    "invalid style stroke count".into(),
                ));
            }
            let unique: HashSet<_> = strokes.iter().map(|(id, _)| id).collect();
            if unique.len() != strokes.len() {
                return Err(CollaborationError::Malformed(
                    "duplicate stroke in style transaction".into(),
                ));
            }
            strokes
                .iter()
                .try_for_each(|(_, brush)| validate_brush(brush))
        }
        CollaborationOp::Undo { target } => {
            if target.actor != transaction.id.actor || target.sequence >= transaction.id.sequence {
                return Err(CollaborationError::Malformed(
                    "undo must target an earlier transaction by the same actor".into(),
                ));
            }
            Ok(())
        }
        CollaborationOp::Redo { target } => {
            if target.actor != transaction.id.actor || target.sequence >= transaction.id.sequence {
                return Err(CollaborationError::Malformed(
                    "redo must target an earlier transaction by the same actor".into(),
                ));
            }
            Ok(())
        }
    }
}

fn validate_stroke(stroke: &InkStroke) -> Result<(), CollaborationError> {
    if stroke.raw_pts.len() > MAX_ITEMS_PER_TRANSACTION
        || stroke.pts.len() > MAX_ITEMS_PER_TRANSACTION
        || stroke.raw_pts.iter().chain(&stroke.pts).any(|point| {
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
        return Err(CollaborationError::Malformed(
            "invalid stroke points".into(),
        ));
    }
    validate_brush(&stroke.brush)?;
    validate_xform(stroke.xform)?;
    let bbox_values = [
        stroke.local_bbox.min_x,
        stroke.local_bbox.min_y,
        stroke.local_bbox.max_x,
        stroke.local_bbox.max_y,
        stroke.world_bbox.min_x,
        stroke.world_bbox.min_y,
        stroke.world_bbox.max_x,
        stroke.world_bbox.max_y,
    ];
    if !bbox_values.into_iter().all(f32::is_finite)
        || stroke.local_bbox.min_x > stroke.local_bbox.max_x
        || stroke.local_bbox.min_y > stroke.local_bbox.max_y
    {
        return Err(CollaborationError::Malformed(
            "invalid stroke bounds".into(),
        ));
    }
    Ok(())
}

fn validate_brush(brush: &Brush) -> Result<(), CollaborationError> {
    if ![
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
        || brush.base_w < 0.0
        || !(0.0..=1.0).contains(&brush.opacity)
        || brush.min_press < 0.0
        || brush.max_press < brush.min_press
    {
        return Err(CollaborationError::Malformed("invalid brush".into()));
    }
    Ok(())
}

fn validate_xform(xform: Xform2D) -> Result<(), CollaborationError> {
    if [xform.a, xform.b, xform.c, xform.d, xform.tx, xform.ty]
        .into_iter()
        .all(f32::is_finite)
    {
        Ok(())
    } else {
        Err(CollaborationError::Malformed("invalid transform".into()))
    }
}

fn wire_options() -> impl bincode::Options {
    use bincode::Options;
    bincode::DefaultOptions::new().with_limit(MAX_WIRE_BYTES as u64)
}

fn encode<T: Serialize>(magic: &[u8; 4], value: &T) -> Result<Vec<u8>, CollaborationError> {
    use bincode::Options;
    let size = wire_options()
        .serialized_size(value)
        .map_err(|_| CollaborationError::PayloadTooLarge)? as usize;
    if size + 5 > MAX_WIRE_BYTES {
        return Err(CollaborationError::PayloadTooLarge);
    }
    let mut bytes = Vec::with_capacity(size + 5);
    bytes.extend_from_slice(magic);
    bytes.push(WIRE_VERSION);
    wire_options()
        .serialize_into(&mut bytes, value)
        .map_err(|error| CollaborationError::Malformed(error.to_string()))?;
    Ok(bytes)
}

fn decode<T: DeserializeOwned>(magic: &[u8; 4], bytes: &[u8]) -> Result<T, CollaborationError> {
    use bincode::Options;
    if bytes.len() > MAX_WIRE_BYTES {
        return Err(CollaborationError::PayloadTooLarge);
    }
    if bytes.len() < 5 || &bytes[..4] != magic {
        return Err(CollaborationError::InvalidHeader);
    }
    match bytes[4] {
        WIRE_VERSION => wire_options()
            .reject_trailing_bytes()
            .deserialize(&bytes[5..])
            .map_err(|error| CollaborationError::Malformed(error.to_string())),
        JSON_WIRE_VERSION => serde_json::from_slice(&bytes[5..])
            .map_err(|error| CollaborationError::Malformed(error.to_string())),
        version => Err(CollaborationError::UnsupportedVersion(version)),
    }
}

/// Imports legacy Stonepen JSON into an opaque collaboration snapshot.
pub fn snapshot_from_legacy_json(legacy_json: &str) -> Result<Vec<u8>, CollaborationError> {
    CollaborationDoc::import_legacy_json(ActorId::from_bytes([0; 16]), legacy_json)?.snapshot()
}

/// Creates a new Stonepen document and returns only its opaque collaboration
/// snapshot and legacy JSON projection.
pub fn new_opaque_document(
    width: f32,
    height: f32,
) -> Result<(Vec<u8>, String), CollaborationError> {
    let doc = CollaborationDoc::new(ActorId::from_bytes([0; 16]), InkDoc::new(width, height))?;
    let projection = serialize_doc(doc.document())
        .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?;
    Ok((doc.snapshot()?, projection))
}

pub fn new_seeded_opaque_document(
    width: f32,
    height: f32,
    seed: [u8; 16],
) -> Result<(Vec<u8>, String), CollaborationError> {
    let mut doc = InkDoc::new(width, height);
    doc.id = crate::ids::DocId(uuid::Uuid::from_bytes(seed));
    let mut layer_seed = seed;
    for byte in &mut layer_seed {
        *byte ^= 0xa5;
    }
    let layer_id = LayerId(uuid::Uuid::from_bytes(layer_seed));
    doc.layers[0].id = layer_id;
    doc.active_layer_id = layer_id;
    doc.rebuild_runtime();
    let doc = CollaborationDoc::new(ActorId::from_bytes([0; 16]), doc)?;
    let projection = serialize_doc(doc.document())
        .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?;
    Ok((doc.snapshot()?, projection))
}

/// Applies an opaque update to an opaque snapshot and returns the new snapshot
/// plus Stonepen's deterministic legacy JSON projection.
pub fn apply_opaque_update(
    snapshot: &[u8],
    update: &[u8],
) -> Result<(Vec<u8>, String), CollaborationError> {
    let mut doc = CollaborationDoc::from_snapshot(ActorId::from_bytes([0; 16]), snapshot)?;
    if !update.is_empty() {
        doc.apply_update(update)?;
    }
    let projection = serialize_doc(doc.document())
        .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?;
    Ok((doc.snapshot()?, projection))
}

/// Materializes Stonepen's legacy JSON projection from an opaque snapshot.
pub fn project_opaque_snapshot(snapshot: &[u8]) -> Result<String, CollaborationError> {
    let doc = CollaborationDoc::from_snapshot(ActorId::from_bytes([0; 16]), snapshot)?;
    serialize_doc(doc.document())
        .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))
}

/// Composes several opaque documents into one new opaque document.
///
/// Each part's top-level strokes are re-parented into the host frame named by
/// that part, so a host can position every part independently (see
/// [`InkDoc::frames`]). Strokes attached to images keep their image parent.
/// Images and assets are carried over unchanged.
pub fn compose_framed_document(
    width: f32,
    height: f32,
    parts: &[(Uuid, &[u8])],
) -> Result<(Vec<u8>, String), CollaborationError> {
    let mut composed = InkDoc::new(width, height);
    let layer_id = composed.active_layer_id;
    for (frame, snapshot) in parts {
        let source = CollaborationDoc::from_snapshot(ActorId::from_bytes([0; 16]), snapshot)?;
        let source = source.document();
        for asset in &source.assets {
            composed.add_asset(asset.clone());
        }
        let mut items = Vec::new();
        for layer in &source.layers {
            for item in &layer.items {
                let mut item = item.clone();
                if let InkItem::Stroke(stroke) = &mut item {
                    if stroke.parent_id.is_none() {
                        stroke.parent_id = Some(ItemId(*frame));
                    }
                }
                items.push(item);
            }
        }
        let start = composed
            .active_layer()
            .map(|layer| layer.items.len())
            .unwrap_or(0);
        composed.add_items(
            layer_id,
            items
                .into_iter()
                .enumerate()
                .map(|(offset, item)| (start + offset, item))
                .collect(),
        );
    }
    let doc = CollaborationDoc::new(ActorId::from_bytes([0; 16]), composed)?;
    let projection = serialize_doc(doc.document())
        .map_err(|error| CollaborationError::LegacyDocument(error.to_string()))?;
    Ok((doc.snapshot()?, projection))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bbox::BBox;
    use crate::geom::compute_conservative_stroke_bbox;
    use crate::point::{InkPoint, PointerKind};

    fn actor(byte: u8) -> ActorId {
        ActorId([byte; 16])
    }

    fn stroke(x: f32) -> InkStroke {
        let brush = Brush::default_pen();
        let point = InkPoint {
            x,
            y: 10.0,
            t_ms: 0.0,
            press: 1.0,
            tilt_x: 0.0,
            tilt_y: 0.0,
            twist: 0.0,
            pointer_type: PointerKind::Pen,
        };
        let points = vec![point];
        let bbox = compute_conservative_stroke_bbox(&points, &brush)
            .unwrap_or(BBox::new(x, 10.0, x, 10.0));
        InkStroke {
            id: StrokeId::new(),
            parent_id: None,
            brush,
            raw_pts: points.clone(),
            pts: points,
            local_bbox: bbox,
            world_bbox: bbox,
            xform: Xform2D::identity(),
            created_at_ms: 0,
            updated_at_ms: 0,
            geom_rev: 0,
        }
    }

    #[test]
    fn compose_framed_document_reparents_top_level_strokes() {
        let mut first = CollaborationDoc::new(actor(1), InkDoc::new(100.0, 100.0)).unwrap();
        let layer = first.document().active_layer_id;
        first.add_stroke(layer, None, stroke(10.0)).unwrap();
        let mut second = CollaborationDoc::new(actor(2), InkDoc::new(100.0, 100.0)).unwrap();
        let layer = second.document().active_layer_id;
        second.add_stroke(layer, None, stroke(20.0)).unwrap();
        second.add_stroke(layer, None, stroke(30.0)).unwrap();
        let frame_a = Uuid::new_v4();
        let frame_b = Uuid::new_v4();

        let (snapshot, _) = compose_framed_document(
            760.0,
            400.0,
            &[
                (frame_a, &first.snapshot().unwrap()),
                (frame_b, &second.snapshot().unwrap()),
            ],
        )
        .unwrap();

        let composed = CollaborationDoc::from_snapshot(actor(3), &snapshot).unwrap();
        let parents = composed.document().layers[0]
            .items
            .iter()
            .map(|item| match item {
                InkItem::Stroke(s) => s.parent_id.map(|id| id.0),
                InkItem::Image(_) => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(parents, vec![Some(frame_a), Some(frame_b), Some(frame_b)]);
        let bounds = composed.document().frame_bounds();
        assert_eq!(bounds.len(), 2);
    }

    fn replicas() -> (CollaborationDoc, CollaborationDoc) {
        let first = CollaborationDoc::new(actor(1), InkDoc::new(800.0, 600.0)).unwrap();
        let second = CollaborationDoc::from_snapshot(actor(2), &first.snapshot().unwrap()).unwrap();
        (first, second)
    }

    fn ids(doc: &CollaborationDoc) -> Vec<ItemId> {
        doc.document().layers[0]
            .items
            .iter()
            .map(InkItem::id)
            .collect()
    }

    #[test]
    fn two_replicas_converge_with_concurrent_strokes() {
        let (mut a, mut b) = replicas();
        let layer = a.document().active_layer_id;
        let a_id = stroke(10.0).id;
        let b_id = stroke(20.0).id;
        let mut a_stroke = stroke(10.0);
        a_stroke.id = a_id;
        let mut b_stroke = stroke(20.0);
        b_stroke.id = b_id;
        a.add_stroke(layer, None, a_stroke).unwrap();
        b.add_stroke(layer, None, b_stroke).unwrap();
        let au = a.take_local_update().unwrap();
        let bu = b.take_local_update().unwrap();
        a.apply_update(&bu).unwrap();
        b.apply_update(&au).unwrap();
        assert_eq!(ids(&a), ids(&b));
        assert_eq!(ids(&a).len(), 2);
    }

    #[test]
    fn seeded_documents_from_two_devices_merge() {
        let seed = [7; 16];
        let (first, _) = new_seeded_opaque_document(800.0, 800.0, seed).unwrap();
        let (second, _) = new_seeded_opaque_document(800.0, 800.0, seed).unwrap();
        assert_eq!(first, second);
        let mut a = CollaborationDoc::from_snapshot(actor(1), &first).unwrap();
        let mut b = CollaborationDoc::from_snapshot(actor(2), &second).unwrap();
        let layer = a.document().active_layer_id;
        a.add_stroke(layer, None, stroke(1.0)).unwrap();
        b.add_stroke(layer, None, stroke(2.0)).unwrap();
        let from_b = b.take_local_update().unwrap();
        let (merged, _) = apply_opaque_update(&a.snapshot().unwrap(), &from_b).unwrap();
        let merged = CollaborationDoc::from_snapshot(actor(3), &merged).unwrap();
        assert_eq!(ids(&merged).len(), 2);
    }

    #[test]
    fn a_stroke_drawn_over_another_device_stays_on_top() {
        let (mut low, mut high) = replicas();
        let layer = low.document().active_layer_id;
        let under = stroke(1.0);
        let under_id = under.id;
        high.add_stroke(layer, None, under).unwrap();
        low.apply_update(&high.take_local_update().unwrap())
            .unwrap();
        let over = stroke(2.0);
        let over_id = over.id;
        low.add_stroke(layer, Some(under_id), over).unwrap();
        high.apply_update(&low.take_local_update().unwrap())
            .unwrap();
        assert_eq!(ids(&low), vec![under_id, over_id]);
        assert_eq!(ids(&high), vec![under_id, over_id]);
        let reloaded =
            CollaborationDoc::from_snapshot(actor(3), &high.snapshot().unwrap()).unwrap();
        assert_eq!(ids(&reloaded), vec![under_id, over_id]);
    }

    #[test]
    fn undoing_a_stroke_keeps_strokes_drawn_after_it_in_place() {
        let (mut a, mut b) = replicas();
        let layer = a.document().active_layer_id;
        let first = stroke(1.0);
        let first_id = first.id;
        b.add_stroke(layer, None, first).unwrap();
        a.apply_update(&b.take_local_update().unwrap()).unwrap();
        let middle = stroke(2.0);
        let middle_id = middle.id;
        a.add_stroke(layer, Some(first_id), middle).unwrap();
        b.apply_update(&a.take_local_update().unwrap()).unwrap();
        let last = stroke(3.0);
        let last_id = last.id;
        b.add_stroke(layer, Some(middle_id), last).unwrap();
        let fourth = stroke(4.0);
        let fourth_id = fourth.id;
        b.add_stroke(layer, Some(last_id), fourth).unwrap();
        a.apply_update(&b.take_local_update().unwrap()).unwrap();
        a.undo().unwrap();
        b.apply_update(&a.take_local_update().unwrap()).unwrap();
        assert_eq!(ids(&a), vec![first_id, last_id, fourth_id]);
        assert_eq!(ids(&b), ids(&a));
        a.redo().unwrap();
        assert_eq!(ids(&a), vec![first_id, middle_id, last_id, fourth_id]);
    }

    #[test]
    fn duplicate_and_reordered_updates_are_idempotent() {
        let (mut a, mut b) = replicas();
        let layer = a.document().active_layer_id;
        a.add_stroke(layer, None, stroke(1.0)).unwrap();
        let first = a.take_local_update().unwrap();
        a.add_stroke(layer, None, stroke(2.0)).unwrap();
        let second = a.take_local_update().unwrap();
        b.apply_update(&second).unwrap();
        b.apply_update(&first).unwrap();
        b.apply_update(&second).unwrap();
        assert_eq!(ids(&a), ids(&b));
    }

    #[test]
    fn concurrent_delete_transform_and_style_converge() {
        let (mut a, mut b) = replicas();
        let layer = a.document().active_layer_id;
        let item = stroke(1.0);
        let item_id = item.id;
        a.add_stroke(layer, None, item).unwrap();
        b.apply_update(&a.take_local_update().unwrap()).unwrap();

        a.delete_items(vec![item_id]).unwrap();
        b.transform_item(item_id, Xform2D::translate(20.0, 30.0))
            .unwrap();
        let mut brush = Brush::default_highlighter();
        brush.base_w = 12.0;
        b.style_stroke(item_id, brush).unwrap();
        let au = a.take_local_update().unwrap();
        let bu = b.take_local_update().unwrap();
        a.apply_update(&bu).unwrap();
        b.apply_update(&au).unwrap();
        assert_eq!(ids(&a), ids(&b));
        assert!(ids(&a).is_empty(), "delete must win over field updates");
    }

    #[test]
    fn concurrent_transforms_use_transaction_id_lww() {
        let (mut a, mut b) = replicas();
        let layer = a.document().active_layer_id;
        let item = stroke(1.0);
        let item_id = item.id;
        a.add_stroke(layer, None, item).unwrap();
        b.apply_update(&a.take_local_update().unwrap()).unwrap();
        a.transform_item(item_id, Xform2D::translate(10.0, 0.0))
            .unwrap();
        b.transform_item(item_id, Xform2D::translate(20.0, 0.0))
            .unwrap();
        let au = a.take_local_update().unwrap();
        let bu = b.take_local_update().unwrap();
        a.apply_update(&bu).unwrap();
        b.apply_update(&au).unwrap();
        assert_eq!(
            a.document().get_item(item_id).unwrap().xform(),
            b.document().get_item(item_id).unwrap().xform()
        );
    }

    #[test]
    fn snapshot_and_delta_restore_complete_state() {
        let (mut a, _) = replicas();
        let layer = a.document().active_layer_id;
        a.add_stroke(layer, None, stroke(1.0)).unwrap();
        let mut b = CollaborationDoc::from_snapshot(actor(2), &a.snapshot().unwrap()).unwrap();
        let vector = b.state_vector().unwrap();
        a.add_stroke(layer, None, stroke(2.0)).unwrap();
        b.apply_update(&a.update_since(&vector).unwrap()).unwrap();
        assert_eq!(ids(&a), ids(&b));
    }

    #[test]
    fn local_undo_preserves_remote_operations() {
        let (mut a, mut b) = replicas();
        let layer = a.document().active_layer_id;
        let local = stroke(1.0);
        let local_id = local.id;
        let remote = stroke(2.0);
        let remote_id = remote.id;
        a.add_stroke(layer, None, local).unwrap();
        b.add_stroke(layer, None, remote).unwrap();
        a.apply_update(&b.take_local_update().unwrap()).unwrap();
        a.undo().unwrap().unwrap();
        let current = ids(&a);
        assert!(!current.contains(&local_id));
        assert!(current.contains(&remote_id));
    }

    #[test]
    fn local_redo_restores_only_the_local_operation() {
        let (mut a, mut b) = replicas();
        let layer = a.document().active_layer_id;
        let local = stroke(1.0);
        let local_id = local.id;
        let remote = stroke(2.0);
        let remote_id = remote.id;
        a.add_stroke(layer, None, local).unwrap();
        b.add_stroke(layer, None, remote).unwrap();
        a.apply_update(&b.take_local_update().unwrap()).unwrap();
        a.undo().unwrap().unwrap();
        a.redo().unwrap().unwrap();
        let current = ids(&a);
        assert!(current.contains(&local_id));
        assert!(current.contains(&remote_id));
    }

    #[test]
    fn malformed_updates_are_rejected_without_mutation() {
        let (mut a, _) = replicas();
        let before = ids(&a);
        assert!(a.apply_update(b"not an update").is_err());
        assert_eq!(ids(&a), before);
        let mut wrong_version = b"SPCU\x03{}".to_vec();
        assert!(matches!(
            a.apply_update(&wrong_version),
            Err(CollaborationError::UnsupportedVersion(3))
        ));
        wrong_version[4] = WIRE_VERSION;
        assert!(a.apply_update(&wrong_version).is_err());
    }

    #[test]
    fn snapshots_written_as_json_still_load() {
        let (mut a, _) = replicas();
        let layer = a.document().active_layer_id;
        a.add_stroke(layer, None, stroke(42.0)).unwrap();
        let mut legacy = SNAPSHOT_MAGIC.to_vec();
        legacy.push(JSON_WIRE_VERSION);
        legacy.extend(
            serde_json::to_vec(&SnapshotEnvelope {
                base_json: a.base_json.clone(),
                transactions: a.transactions.values().cloned().collect(),
            })
            .unwrap(),
        );
        let restored = CollaborationDoc::from_snapshot(actor(9), &legacy).unwrap();
        assert_eq!(ids(&restored), ids(&a));
        let binary = a.snapshot().unwrap();
        assert_eq!(binary[4], WIRE_VERSION);
        assert!(binary.len() * 2 < legacy.len());
    }

    #[test]
    fn legacy_json_import_becomes_snapshot_base() {
        let doc = InkDoc::new(320.0, 200.0);
        let json = serialize_doc(&doc).unwrap();
        let collab = CollaborationDoc::import_legacy_json(actor(1), &json).unwrap();
        let restored =
            CollaborationDoc::from_snapshot(actor(2), &collab.snapshot().unwrap()).unwrap();
        assert_eq!(restored.document().id, doc.id);
        assert_eq!(restored.document().width, 320.0);
    }
}

#[cfg(test)]
mod scale_bench {
    use super::*;
    use crate::point::{InkPoint, PointerKind};
    use crate::stroke::StrokeBuilder;

    fn stroke(seed: usize) -> InkStroke {
        let mut builder = StrokeBuilder::new(Brush::default_pen());
        for step in 0..40 {
            builder.push(InkPoint {
                x: (seed % 40) as f32 * 18.0 + step as f32 * 0.7,
                y: (seed / 40) as f32 * 30.0 + (step as f32 * 0.3).sin() * 8.0,
                t_ms: step as f64 * 8.0,
                press: 0.6,
                tilt_x: 0.0,
                tilt_y: 0.0,
                twist: 0.0,
                pointer_type: PointerKind::Pen,
            });
        }
        builder.finish(0, None).unwrap()
    }

    #[test]
    #[ignore]
    fn cost_of_one_more_stroke_on_a_full_page() {
        let mut writer =
            CollaborationDoc::new(ActorId([1; 16]), InkDoc::new(760.0, 760.0)).unwrap();
        let layer = writer.document().active_layer_id;
        let mut last = None;
        for index in 0..1000 {
            let s = stroke(index);
            let id = s.id;
            writer.add_stroke(layer, last, s).unwrap();
            last = Some(id);
        }
        writer.take_local_update().unwrap();
        let snapshot = writer.snapshot().unwrap();
        println!("snapshot bytes {}", snapshot.len());
        let mut reader = CollaborationDoc::from_snapshot(ActorId([0; 16]), &snapshot).unwrap();
        writer.add_stroke(layer, last, stroke(1000)).unwrap();
        let update = writer.take_local_update().unwrap();
        let time = |label: &str, f: &mut dyn FnMut()| {
            let start = std::time::Instant::now();
            for _ in 0..10 {
                f();
            }
            println!("{label}: {:.2} ms", start.elapsed().as_secs_f64() * 100.0);
        };
        time("clone", &mut || drop(reader.clone()));
        time("rebuild", &mut || reader.rebuild());
        time("apply_update", &mut || {
            let mut copy = reader.clone();
            copy.apply_update(&update).unwrap();
        });
        time("snapshot", &mut || drop(reader.snapshot().unwrap()));
        time("from_snapshot", &mut || {
            drop(CollaborationDoc::from_snapshot(ActorId([0; 16]), &snapshot).unwrap())
        });
        time("state_vector", &mut || drop(reader.state_vector().unwrap()));
        reader.apply_update(&update).unwrap();
    }
}
