//! Field types per index pattern, cached from `_field_caps`.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::es_client::FieldCapsResponse;

const TTL: Duration = Duration::from_secs(300);

const INTEGERS: &[&str] = &["long", "integer", "short", "byte"];
const DECIMALS: &[&str] = &["double", "float", "half_float", "scaled_float"];

/// Field name → every type it is mapped with across the pattern's indices.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TypeMap(BTreeMap<String, Vec<String>>);

impl TypeMap {
    pub fn new(caps: &FieldCapsResponse) -> Self {
        Self(
            caps.fields
                .iter()
                .filter_map(|(name, types)| {
                    let kinds: Vec<String> =
                        types.keys().filter(|t| *t != "object").cloned().collect();
                    (!kinds.is_empty()).then(|| (name.clone(), kinds))
                })
                .collect(),
        )
    }

    pub fn types(&self, field: &str) -> &[String] {
        self.0.get(field).map_or(&[], Vec::as_slice)
    }

    pub fn has(&self, field: &str) -> bool {
        self.0.contains_key(field)
    }
}

pub fn is_integer(kind: &str) -> bool {
    INTEGERS.contains(&kind)
}

pub fn is_decimal(kind: &str) -> bool {
    DECIMALS.contains(&kind)
}

pub fn is_number(kind: &str) -> bool {
    is_integer(kind) || is_decimal(kind) || kind == "unsigned_long"
}

pub fn is_date(kind: &str) -> bool {
    matches!(kind, "date" | "date_nanos")
}

#[derive(Default)]
pub struct TypeCache(Mutex<HashMap<String, (Instant, Arc<TypeMap>)>>);

impl TypeCache {
    pub fn get(&self, index: &str) -> Option<Arc<TypeMap>> {
        let cache = self.0.lock().expect("type cache lock");
        cache
            .get(index)
            .filter(|(at, _)| at.elapsed() < TTL)
            .map(|(_, types)| types.clone())
    }

    pub fn put(&self, index: &str, types: Arc<TypeMap>) {
        let mut cache = self.0.lock().expect("type cache lock");
        cache.insert(index.to_owned(), (Instant::now(), types));
    }
}
