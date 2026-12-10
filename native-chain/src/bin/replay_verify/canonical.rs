//! Order-independent digest of a whole serialized `State` (r4.8 range replay).
//!
//! Why not hash the checkpoint bytes: `State` holds `FxHashMap`/`HashMap`
//! collections, whose serialized order depends on insertion history and
//! capacity, so two states with identical content can serialize to different
//! bytes (a state decoded from a checkpoint is rebuilt in a different order than
//! the one that was applied block by block). Why not the state root: it covers
//! only `STATE_ROOT_MATERIAL_FIELD_NAMES`; a range seam compared by root alone
//! is blind to every other serialized field (prune-height maps, oracle
//! registry, emission ledger, audit events …) that still travels with a
//! checkpoint and can change how a later block applies.
//!
//! This digest walks the serde data model of the value:
//! - structs: field names and values in declaration order;
//! - enums: variant name and payload;
//! - maps: entries encoded independently, then SORTED by their encoding;
//! - sequences: elements in their ORDER, except inside the struct fields named
//!   in [`UNORDERED_FIELDS`] (hash sets, whose serialized order depends on
//!   insertion history and capacity), where elements are encoded
//!   independently and SORTED. Order is content for the rest: `audit_events`,
//!   `producer_set_history` and other Vecs outside the state root are drained
//!   or read by position, so a reorder must change the digest;
//! - every node is length-prefixed and type-tagged, so different shapes
//!   cannot collide by concatenation.
//!
//! Fail-closed by construction: a hash-set field missing from the list is
//! digested in iteration order, which can only make two equal states DIFFER
//! (a spurious seam failure), never make two different states agree. A field
//! wrongly listed would hide reorders of that field only.
//!
//! `#[serde(skip)]` fields are not serialized, so they are not in the digest —
//! the same fields a node loses when it restarts from a checkpoint.

use serde::ser::{self, Serialize};
use sha3::{Digest, Sha3_256};

/// SHA3-256 (hex) of the canonical encoding of `value`.
pub fn canonical_digest<T: Serialize + ?Sized>(value: &T) -> Result<String, String> {
    let bytes = canonical_bytes(value)?;
    Ok(hex::encode(Sha3_256::digest(&bytes)))
}

/// The canonical encoding itself (tests and diagnostics).
pub fn canonical_bytes<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, String> {
    value.serialize(Canon::ORDERED).map_err(|e| e.0)
}

#[derive(Debug)]
pub struct CanonError(String);
impl std::fmt::Display for CanonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for CanonError {}
impl ser::Error for CanonError {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        CanonError(msg.to_string())
    }
}

fn node(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 9);
    out.push(tag);
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(body);
    out
}

fn sorted_join(mut items: Vec<Vec<u8>>) -> Vec<u8> {
    items.sort_unstable();
    let mut body = Vec::new();
    body.extend_from_slice(&(items.len() as u64).to_le_bytes());
    for item in items {
        body.extend_from_slice(&item);
    }
    body
}

const T_BOOL: u8 = 1;
const T_INT: u8 = 2;
const T_UINT: u8 = 3;
const T_F32: u8 = 4;
const T_F64: u8 = 5;
const T_CHAR: u8 = 6;
const T_STR: u8 = 7;
const T_BYTES: u8 = 8;
const T_NONE: u8 = 9;
const T_SOME: u8 = 10;
const T_UNIT: u8 = 11;
const T_UNIT_STRUCT: u8 = 12;
const T_UNIT_VARIANT: u8 = 13;
const T_NEWTYPE_STRUCT: u8 = 14;
const T_NEWTYPE_VARIANT: u8 = 15;
const T_SEQ: u8 = 16;
const T_TUPLE: u8 = 17;
const T_TUPLE_STRUCT: u8 = 18;
const T_TUPLE_VARIANT: u8 = 19;
const T_MAP: u8 = 20;
const T_STRUCT: u8 = 21;
const T_STRUCT_VARIANT: u8 = 22;
const T_MAP_ENTRY: u8 = 23;

/// `(struct, field)` pairs whose sequences are unordered sets (`FxHashSet` /
/// `HashSet`) in the types a checkpointed `State` serializes. Sequences
/// anywhere under one of these fields (until a nested struct) are sorted.
pub const UNORDERED_FIELDS: &[(&str, &str)] = &[
    ("State", "oracle_set"),
    ("State", "privacy_commitments"),
    ("State", "privacy_spent_key_images"),
    ("State", "privacy_spent_nullifiers"),
    ("State", "privacy_disclosure_ids"),
    ("State", "spent_oracle_nonces"),
    ("State", "reward_claim_key_images"),
    ("State", "slashing_evidence_seen"),
    ("State", "gamification_claims_seen"),
    ("GovernanceParameters", "oracle_set"),
    ("ContributorTierPolicy", "trusted_provider_station_ids"),
    ("CommitRevealState", "replay_keys"),
    ("OracleRegistry", "oracle_set"),
    ("RelayQueue", "pending_ids"),
    ("RelayQueue", "processed_ids"),
];

/// The serializer. `sort_seqs` is true only under an [`UNORDERED_FIELDS`]
/// field; a nested struct decides again for its own fields.
#[derive(Clone, Copy)]
struct Canon {
    sort_seqs: bool,
}

impl Canon {
    const ORDERED: Canon = Canon { sort_seqs: false };
}

/// Collects element encodings of a compound value.
pub struct Compound {
    tag: u8,
    /// Name/variant prefix (struct and variant names).
    prefix: Vec<u8>,
    items: Vec<Vec<u8>>,
    /// Sort the items (maps and sequences) or keep declaration order.
    sort: bool,
    pending_key: Option<Vec<u8>>,
    /// Serializer for the elements / values (maps and sequences pass their
    /// own context down; tuples and structs start ordered).
    child: Canon,
    /// The struct name, for [`UNORDERED_FIELDS`] lookups of its fields.
    struct_name: &'static str,
}

impl Compound {
    fn new(tag: u8, prefix: Vec<u8>, sort: bool, child: Canon) -> Self {
        Compound {
            tag,
            prefix,
            items: Vec::new(),
            sort,
            pending_key: None,
            child,
            struct_name: "",
        }
    }
    fn field_serializer(&self, key: &'static str) -> Canon {
        Canon {
            sort_seqs: UNORDERED_FIELDS.contains(&(self.struct_name, key)),
        }
    }
    fn finish(self) -> Result<Vec<u8>, CanonError> {
        if self.pending_key.is_some() {
            return Err(CanonError("map key without a value".into()));
        }
        let mut body = self.prefix;
        if self.sort {
            body.extend_from_slice(&sorted_join(self.items));
        } else {
            body.extend_from_slice(&(self.items.len() as u64).to_le_bytes());
            for item in self.items {
                body.extend_from_slice(&item);
            }
        }
        Ok(node(self.tag, &body))
    }
}

fn name(s: &str) -> Vec<u8> {
    node(T_STR, s.as_bytes())
}

impl ser::Serializer for Canon {
    type Ok = Vec<u8>;
    type Error = CanonError;
    type SerializeSeq = Compound;
    type SerializeTuple = Compound;
    type SerializeTupleStruct = Compound;
    type SerializeTupleVariant = Compound;
    type SerializeMap = Compound;
    type SerializeStruct = Compound;
    type SerializeStructVariant = Compound;

    fn serialize_bool(self, v: bool) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_BOOL, &[v as u8]))
    }
    fn serialize_i8(self, v: i8) -> Result<Vec<u8>, CanonError> {
        self.serialize_i128(v as i128)
    }
    fn serialize_i16(self, v: i16) -> Result<Vec<u8>, CanonError> {
        self.serialize_i128(v as i128)
    }
    fn serialize_i32(self, v: i32) -> Result<Vec<u8>, CanonError> {
        self.serialize_i128(v as i128)
    }
    fn serialize_i64(self, v: i64) -> Result<Vec<u8>, CanonError> {
        self.serialize_i128(v as i128)
    }
    fn serialize_i128(self, v: i128) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_INT, &v.to_le_bytes()))
    }
    fn serialize_u8(self, v: u8) -> Result<Vec<u8>, CanonError> {
        self.serialize_u128(v as u128)
    }
    fn serialize_u16(self, v: u16) -> Result<Vec<u8>, CanonError> {
        self.serialize_u128(v as u128)
    }
    fn serialize_u32(self, v: u32) -> Result<Vec<u8>, CanonError> {
        self.serialize_u128(v as u128)
    }
    fn serialize_u64(self, v: u64) -> Result<Vec<u8>, CanonError> {
        self.serialize_u128(v as u128)
    }
    fn serialize_u128(self, v: u128) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_UINT, &v.to_le_bytes()))
    }
    // determinism-ok: exact IEEE bits into an offline digest; no arithmetic, never fed into state
    fn serialize_f32(self, v: f32) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_F32, &v.to_bits().to_le_bytes()))
    }
    // determinism-ok: exact IEEE bits into an offline digest; no arithmetic, never fed into state
    fn serialize_f64(self, v: f64) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_F64, &v.to_bits().to_le_bytes()))
    }
    fn serialize_char(self, v: char) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_CHAR, &(v as u32).to_le_bytes()))
    }
    fn serialize_str(self, v: &str) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_STR, v.as_bytes()))
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_BYTES, v))
    }
    fn serialize_none(self) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_NONE, &[]))
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_SOME, &value.serialize(self)?))
    }
    fn serialize_unit(self) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_UNIT, &[]))
    }
    fn serialize_unit_struct(self, n: &'static str) -> Result<Vec<u8>, CanonError> {
        Ok(node(T_UNIT_STRUCT, &name(n)))
    }
    fn serialize_unit_variant(
        self,
        n: &'static str,
        _index: u32,
        variant: &'static str,
    ) -> Result<Vec<u8>, CanonError> {
        let mut body = name(n);
        body.extend_from_slice(&name(variant));
        Ok(node(T_UNIT_VARIANT, &body))
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        n: &'static str,
        value: &T,
    ) -> Result<Vec<u8>, CanonError> {
        let mut body = name(n);
        body.extend_from_slice(&value.serialize(self)?);
        Ok(node(T_NEWTYPE_STRUCT, &body))
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        n: &'static str,
        _index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Vec<u8>, CanonError> {
        let mut body = name(n);
        body.extend_from_slice(&name(variant));
        body.extend_from_slice(&value.serialize(Canon::ORDERED)?);
        Ok(node(T_NEWTYPE_VARIANT, &body))
    }
    fn serialize_seq(self, _len: Option<usize>) -> Result<Compound, CanonError> {
        Ok(Compound::new(T_SEQ, Vec::new(), self.sort_seqs, self))
    }
    fn serialize_tuple(self, _len: usize) -> Result<Compound, CanonError> {
        Ok(Compound::new(T_TUPLE, Vec::new(), false, Canon::ORDERED))
    }
    fn serialize_tuple_struct(self, n: &'static str, _len: usize) -> Result<Compound, CanonError> {
        Ok(Compound::new(
            T_TUPLE_STRUCT,
            name(n),
            false,
            Canon::ORDERED,
        ))
    }
    fn serialize_tuple_variant(
        self,
        n: &'static str,
        _index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Compound, CanonError> {
        let mut prefix = name(n);
        prefix.extend_from_slice(&name(variant));
        Ok(Compound::new(
            T_TUPLE_VARIANT,
            prefix,
            false,
            Canon::ORDERED,
        ))
    }
    fn serialize_map(self, _len: Option<usize>) -> Result<Compound, CanonError> {
        Ok(Compound::new(T_MAP, Vec::new(), true, self))
    }
    fn serialize_struct(self, n: &'static str, _len: usize) -> Result<Compound, CanonError> {
        let mut c = Compound::new(T_STRUCT, name(n), false, Canon::ORDERED);
        c.struct_name = n;
        Ok(c)
    }
    fn serialize_struct_variant(
        self,
        n: &'static str,
        _index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Compound, CanonError> {
        let mut prefix = name(n);
        prefix.extend_from_slice(&name(variant));
        Ok(Compound::new(
            T_STRUCT_VARIANT,
            prefix,
            false,
            Canon::ORDERED,
        ))
    }
}

impl ser::SerializeSeq for Compound {
    type Ok = Vec<u8>;
    type Error = CanonError;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CanonError> {
        self.items.push(value.serialize(self.child)?);
        Ok(())
    }
    fn end(self) -> Result<Vec<u8>, CanonError> {
        self.finish()
    }
}
impl ser::SerializeTuple for Compound {
    type Ok = Vec<u8>;
    type Error = CanonError;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CanonError> {
        self.items.push(value.serialize(self.child)?);
        Ok(())
    }
    fn end(self) -> Result<Vec<u8>, CanonError> {
        self.finish()
    }
}
impl ser::SerializeTupleStruct for Compound {
    type Ok = Vec<u8>;
    type Error = CanonError;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CanonError> {
        self.items.push(value.serialize(self.child)?);
        Ok(())
    }
    fn end(self) -> Result<Vec<u8>, CanonError> {
        self.finish()
    }
}
impl ser::SerializeTupleVariant for Compound {
    type Ok = Vec<u8>;
    type Error = CanonError;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CanonError> {
        self.items.push(value.serialize(self.child)?);
        Ok(())
    }
    fn end(self) -> Result<Vec<u8>, CanonError> {
        self.finish()
    }
}
impl ser::SerializeMap for Compound {
    type Ok = Vec<u8>;
    type Error = CanonError;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), CanonError> {
        if self.pending_key.is_some() {
            return Err(CanonError("two map keys in a row".into()));
        }
        self.pending_key = Some(key.serialize(self.child)?);
        Ok(())
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CanonError> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| CanonError("map value without a key".into()))?;
        let mut entry = key;
        entry.extend_from_slice(&value.serialize(self.child)?);
        self.items.push(node(T_MAP_ENTRY, &entry));
        Ok(())
    }
    fn end(self) -> Result<Vec<u8>, CanonError> {
        self.finish()
    }
}
impl ser::SerializeStruct for Compound {
    type Ok = Vec<u8>;
    type Error = CanonError;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), CanonError> {
        let mut field = name(key);
        field.extend_from_slice(&value.serialize(self.field_serializer(key))?);
        self.items.push(field);
        Ok(())
    }
    fn skip_field(&mut self, key: &'static str) -> Result<(), CanonError> {
        // A field skipped by `skip_serializing_if` is recorded by name only,
        // so "absent" and "present with a value" cannot collide.
        self.items.push(node(T_UNIT, key.as_bytes()));
        Ok(())
    }
    fn end(self) -> Result<Vec<u8>, CanonError> {
        self.finish()
    }
}
impl ser::SerializeStructVariant for Compound {
    type Ok = Vec<u8>;
    type Error = CanonError;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), CanonError> {
        let mut field = name(key);
        field.extend_from_slice(&value.serialize(Canon::ORDERED)?);
        self.items.push(field);
        Ok(())
    }
    fn end(self) -> Result<Vec<u8>, CanonError> {
        self.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashMap};

    #[derive(serde::Serialize)]
    struct Sample {
        a: HashMap<String, u64>,
        b: BTreeSet<[u8; 4]>,
        c: Vec<u32>,
        d: Option<String>,
    }

    fn sample(order: &[(&str, u64)]) -> Sample {
        let mut a = HashMap::new();
        for (k, v) in order {
            a.insert(k.to_string(), *v);
        }
        Sample {
            a,
            b: [[1, 2, 3, 4], [9, 9, 9, 9]].into_iter().collect(),
            c: vec![3, 1, 2],
            d: Some("x".into()),
        }
    }

    #[test]
    fn insertion_order_does_not_change_the_digest() {
        let one = sample(&[("k1", 1), ("k2", 2), ("k3", 3)]);
        let two = sample(&[("k3", 3), ("k1", 1), ("k2", 2)]);
        assert_eq!(
            canonical_digest(&one).unwrap(),
            canonical_digest(&two).unwrap()
        );
    }

    #[test]
    fn any_content_change_changes_the_digest() {
        let base = canonical_digest(&sample(&[("k1", 1), ("k2", 2)])).unwrap();
        // a value
        assert_ne!(
            base,
            canonical_digest(&sample(&[("k1", 1), ("k2", 3)])).unwrap()
        );
        // a key
        assert_ne!(
            base,
            canonical_digest(&sample(&[("k1", 1), ("k9", 2)])).unwrap()
        );
        // an extra entry
        assert_ne!(
            base,
            canonical_digest(&sample(&[("k1", 1), ("k2", 2), ("k3", 0)])).unwrap()
        );
        // a nested option
        let mut s = sample(&[("k1", 1), ("k2", 2)]);
        s.d = None;
        assert_ne!(base, canonical_digest(&s).unwrap());
    }

    #[test]
    fn map_entries_do_not_collide_by_regrouping() {
        // {"ab": "c"} vs {"a": "bc"}: same concatenated bytes without framing.
        let x: BTreeMap<&str, &str> = [("ab", "c")].into_iter().collect();
        let y: BTreeMap<&str, &str> = [("a", "bc")].into_iter().collect();
        assert_ne!(canonical_digest(&x).unwrap(), canonical_digest(&y).unwrap());
    }

    #[test]
    fn a_reordered_vec_changes_the_digest() {
        let mut s = sample(&[("k1", 1)]);
        let base = canonical_digest(&s).unwrap();
        s.c = vec![1, 2, 3];
        assert_ne!(base, canonical_digest(&s).unwrap());
    }

    fn audit(event_id: u64) -> wrfcoin_native_chain::blockchain::state::AuditEventRecord {
        use wrfcoin_native_chain::blockchain::state::{AuditEventKind, AuditEventRecord};
        AuditEventRecord {
            event_id,
            block_height: 7,
            timestamp: 1_700_000_000 + event_id as i64,
            kind: AuditEventKind::BridgeSafetyHalt,
            subject_id: Some(format!("subject-{event_id}")),
            actor_id: None,
            details: None,
        }
    }

    /// Codex #272: `audit_events` is outside the state root and retention
    /// drains it from the FRONT, so two states holding the same events in a
    /// different order are different states. The root cannot see it; the
    /// digest must.
    #[test]
    fn reordered_non_root_audit_events_change_the_digest_but_not_the_root() {
        use wrfcoin_native_chain::blockchain::state::State;
        let mut a = State::new();
        a.audit_events = vec![audit(1), audit(2), audit(3)];
        a.recalculate_state_root();
        let mut b = a.clone();
        b.audit_events.swap(0, 2);
        b.recalculate_state_root();
        assert_eq!(
            a.state_root, b.state_root,
            "audit events are outside the root"
        );
        assert_ne!(canonical_digest(&a).unwrap(), canonical_digest(&b).unwrap());
    }

    /// The listed hash sets ARE order-free: the same members inserted in a
    /// different order (and so iterated differently) give one digest.
    #[test]
    fn listed_hash_sets_ignore_insertion_order() {
        use wrfcoin_native_chain::blockchain::state::State;
        let mut a = State::new();
        let mut b = State::new();
        for i in 0..200u32 {
            a.spent_oracle_nonces.insert(format!("n-{i}"));
            b.spent_oracle_nonces.insert(format!("n-{}", 199 - i));
        }
        b.spent_oracle_nonces.shrink_to_fit();
        assert_eq!(canonical_digest(&a).unwrap(), canonical_digest(&b).unwrap());
    }

    #[test]
    fn the_full_state_digest_is_stable_across_a_checkpoint_round_trip() {
        use wrfcoin_native_chain::blockchain::state::State;
        use wrfcoin_native_chain::storage::{
            decode_checkpoint_archive_bytes, encode_checkpoint_archive_bytes,
        };
        let mut state = State::new();
        for i in 0..50u64 {
            state.spent_oracle_nonces.insert(format!("nonce-{i}"));
            state
                .spent_oracle_nonces_height
                .insert(format!("nonce-{i}"), i);
        }
        let bytes = encode_checkpoint_archive_bytes(&state, 7).expect("encode");
        let decoded = decode_checkpoint_archive_bytes(&bytes, 7).expect("decode");
        assert_eq!(
            canonical_digest(&state).unwrap(),
            canonical_digest(&decoded).unwrap()
        );

        // A field OUTSIDE the state root changes the digest but not the root.
        let mut tampered = decoded.clone();
        tampered
            .spent_oracle_nonces_height
            .insert("nonce-0".into(), 99);
        assert_eq!(tampered.state_root, decoded.state_root);
        assert_ne!(
            canonical_digest(&tampered).unwrap(),
            canonical_digest(&decoded).unwrap()
        );
    }
}
