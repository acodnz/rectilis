// SPDX-License-Identifier: MIT OR Apache-2.0
//! A layer map that renumbers, drops and copies: each layer of a layout goes to none, one or
//! several layers of the layout written or compared.
//!
//! A layer the map lists goes to the layers listed for it: none drops it, one renumbers it, several
//! copy it (a layer kept as well as copied lists itself). A layer the map does not list is kept as
//! it is, or dropped when the map says [`LayerRules::drop_unlisted`]. Layers are numbers,
//! `LAYER/DATATYPE`; a text's datatype is its texttype, and a text goes where a shape of the same
//! numbers goes.
//!
//! This is the map a recipe's inputs and `MapLayers` carry ([`crate::layout_ops::recipe`]) and the
//! one `diff` reads its first file through, so that a layout written through a map is compared
//! with its original through the same map.
use std::collections::BTreeMap;
use std::fmt;

use crate::model::LayerKey;

/// Where each layer goes. The default keeps every layer as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayerRules {
    /// The layers listed, each with where it goes; an empty list drops it.
    pub map: BTreeMap<LayerKey, Vec<LayerKey>>,
    /// Drop the layers [`map`](Self::map) does not list, instead of keeping them.
    pub drop_unlisted: bool,
}

impl LayerRules {
    /// Whether the map leaves every layer as it is.
    pub fn is_identity(&self) -> bool {
        !self.drop_unlisted && self.map.iter().all(|(k, to)| to.as_slice() == [*k])
    }

    /// Calls `f` once for each layer `key` goes to, in the order the map lists them.
    pub fn each(&self, key: LayerKey, mut f: impl FnMut(LayerKey)) {
        match self.map.get(&key) {
            Some(to) => to.iter().copied().for_each(f),
            None if self.drop_unlisted => {}
            None => f(key),
        }
    }

    /// The layers that go to `key`, ascending: what has to be read to fill it.
    pub fn sources_of(&self, key: LayerKey) -> Vec<LayerKey> {
        let mut out: Vec<LayerKey> = self
            .map
            .iter()
            .filter(|(_, to)| to.contains(&key))
            .map(|(from, _)| *from)
            .collect();
        if !self.drop_unlisted && !self.map.contains_key(&key) {
            out.push(key);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// A layer written `LAYER/DATATYPE` that is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadLayer(pub String);

impl fmt::Display for BadLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a layer; write a layer as LAYER/DATATYPE, two whole numbers",
            self.0
        )
    }
}

impl std::error::Error for BadLayer {}

/// `LAYER/DATATYPE`, two whole numbers.
pub fn parse_layer_key(text: &str) -> Result<LayerKey, BadLayer> {
    let bad = || BadLayer(text.to_string());
    let (l, d) = text.trim().split_once('/').ok_or_else(bad)?;
    Ok(LayerKey {
        layer: l.trim().parse().map_err(|_| bad())?,
        datatype: d.trim().parse().map_err(|_| bad())?,
    })
}

/// A layer as [`parse_layer_key`] reads it.
pub fn layer_key_text(key: LayerKey) -> String {
    format!("{}/{}", key.layer, key.datatype)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(layer: u64, datatype: u64) -> LayerKey {
        LayerKey { layer, datatype }
    }

    fn all(rules: &LayerRules, key: LayerKey) -> Vec<LayerKey> {
        let mut out = Vec::new();
        rules.each(key, |to| out.push(to));
        out
    }

    #[test]
    fn a_map_renumbers_drops_copies_and_keeps_the_rest() {
        let rules = LayerRules {
            map: BTreeMap::from([
                (k(68, 20), vec![k(168, 20)]),
                (k(81, 4), vec![]),
                (k(66, 20), vec![k(66, 20), k(1066, 20)]),
            ]),
            drop_unlisted: false,
        };
        assert_eq!(all(&rules, k(68, 20)), [k(168, 20)]);
        assert_eq!(all(&rules, k(81, 4)), []);
        assert_eq!(all(&rules, k(66, 20)), [k(66, 20), k(1066, 20)]);
        assert_eq!(all(&rules, k(1, 0)), [k(1, 0)]);
        assert!(!rules.is_identity());
        // A layer the map does not list is kept, so 168/20 of the input fills 168/20 too.
        assert_eq!(rules.sources_of(k(168, 20)), [k(68, 20), k(168, 20)]);
        assert_eq!(rules.sources_of(k(68, 20)), Vec::<LayerKey>::new());
        assert_eq!(rules.sources_of(k(1066, 20)), [k(66, 20), k(1066, 20)]);
        let dropping = LayerRules {
            drop_unlisted: true,
            ..rules
        };
        assert_eq!(all(&dropping, k(1, 0)), []);
        assert_eq!(dropping.sources_of(k(1, 0)), Vec::<LayerKey>::new());
        assert_eq!(dropping.sources_of(k(168, 20)), [k(68, 20)]);
    }

    #[test]
    fn a_layer_is_two_whole_numbers() {
        assert_eq!(parse_layer_key("68/20"), Ok(k(68, 20)));
        assert_eq!(parse_layer_key(" 1 / 0 "), Ok(k(1, 0)));
        for bad in ["68", "68/", "a/b", "1/2/3", "-1/0", ""] {
            assert!(parse_layer_key(bad).is_err(), "{bad:?}");
        }
        assert_eq!(layer_key_text(k(68, 20)), "68/20");
        assert!(LayerRules::default().is_identity());
    }
}
