//! Bounded, disposable storage for the standalone archive walkthrough.
//! No HTTP server, filesystem paths or credentials are needed by the handler.
use std::collections::{HashMap, hash_map::Entry};

use factory_module_api::artifact::{CHUNK_BYTES, MAX_BYTES, VERSION, valid_uuid};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::Response;

const MAX_DELIVERIES: usize = 16;

#[derive(Default)]
pub struct Archive {
    deliveries: HashMap<String, Delivery>,
}

#[derive(Default)]
struct Delivery {
    data: Vec<u8>,
    // A bit at the last byte of each accepted chunk. Even one-byte chunks
    // cost at most 1 MiB of bookkeeping for a full 8 MiB delivery.
    ends: Vec<u64>,
    record: Option<Value>,
}

/// The only fields suitable for the walkthrough's terminal.
pub struct Confirmation {
    pub contents: bool,
    pub version_id: String,
    pub byte_count: u64,
    pub sha256: String,
}

impl Archive {
    pub fn committed(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.deliveries
            .iter()
            .filter_map(|(id, delivery)| Some((id.as_str(), delivery.record.as_ref()?)))
    }

    /// The handler is shared by the socket-free checks and the HTTP receiver.
    /// A rejection never changes accepted bytes or consumes a delivery slot.
    pub fn accept(
        &mut self,
        method: &str,
        path: &str,
        data: &[u8],
    ) -> (Response, Option<Confirmation>) {
        match self.receive(method, path, data) {
            Ok(Some(commit)) => (Response::new(201, commit.sha256.as_bytes()), Some(commit)),
            Ok(None) => (Response::new(204, []), None),
            Err(status) => (Response::new(status, []), None),
        }
    }

    fn receive(
        &mut self,
        method: &str,
        path: &str,
        data: &[u8],
    ) -> Result<Option<Confirmation>, u16> {
        let suffix = path.strip_prefix("/archive/").ok_or(400u16)?;
        let (id, offset) = match (method, suffix.split_once('/')) {
            ("POST", None) => (suffix, None),
            ("PUT", Some((id, offset)))
                if (1..=8).contains(&offset.len())
                    && offset.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (id, Some(offset.parse::<usize>().map_err(|_| 400u16)?))
            }
            _ => return Err(400),
        };
        if !valid_uuid(id) || !(1..=CHUNK_BYTES).contains(&data.len()) {
            return Err(400);
        }
        let full = self.deliveries.len() == MAX_DELIVERIES;
        let apply = |item: &mut Delivery| match offset {
            Some(start) => item.stage(start, data).map(|()| None),
            None => item.commit(data).map(Some),
        };
        match self.deliveries.entry(id.to_owned()) {
            Entry::Occupied(mut slot) => apply(slot.get_mut()),
            Entry::Vacant(_) if full => Err(403),
            Entry::Vacant(slot) => {
                let mut item = Delivery::default();
                let confirmation = apply(&mut item)?;
                slot.insert(item);
                Ok(confirmation)
            }
        }
    }
}

impl Delivery {
    fn boundary(&self, at: usize) -> bool {
        at == 0 || self.ends[(at - 1) / 64] & (1 << ((at - 1) % 64)) != 0
    }

    fn stage(&mut self, start: usize, data: &[u8]) -> Result<(), u16> {
        let end = start + data.len();
        if start == self.data.len() && end <= MAX_BYTES as usize && self.record.is_none() {
            self.data.extend_from_slice(data);
            self.ends.resize(end.div_ceil(64), 0);
            self.ends[(end - 1) / 64] |= 1 << ((end - 1) % 64);
        } else if self.data.get(start..end) != Some(data)
            || !self.boundary(start)
            || !self.boundary(end)
            || (start + 1..end).any(|at| self.boundary(at))
        {
            return Err(409);
        }
        Ok(())
    }

    fn commit(&mut self, data: &[u8]) -> Result<Confirmation, u16> {
        let record: Value = serde_json::from_slice(data).map_err(|_| 400u16)?;
        let artifact = &record["artifact"];
        let version_id = artifact["version_id"].as_str().ok_or(400u16)?;
        let byte_count = artifact["byte_count"].as_u64().ok_or(400u16)?;
        let sha256 = artifact["sha256"].as_str().ok_or(400u16)?;
        let contents = record["contents"].as_bool().ok_or(400u16)?;
        if record.as_object().is_none_or(|r| r.len() != 3)
            || record["version"] != VERSION
            || !valid_uuid(version_id)
            || byte_count > MAX_BYTES
            || sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err(400);
        }
        if let Some(previous) = &self.record {
            if previous != &record {
                return Err(409);
            }
        } else if contents {
            if byte_count != self.data.len() as u64
                || sha256 != hex::encode(Sha256::digest(&self.data))
            {
                return Err(409);
            }
        } else if !self.data.is_empty() {
            return Err(409);
        }
        let commit = Confirmation {
            contents,
            byte_count,
            version_id: version_id.into(),
            sha256: sha256.into(),
        };
        self.record = Some(record);
        Ok(commit)
    }
}
