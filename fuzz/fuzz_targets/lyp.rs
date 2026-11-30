// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use std::collections::BTreeMap;

use libfuzzer_sys::fuzz_target;
use rectilis_index::model::LayerKey;
use rectilis_index::style::layer_file::{read, write};
use rectilis_index::style::{
    CustomLine, CustomStipple, LayerLook, LayerTable, LineStyle, LineStyleId, Node, Stipple,
    StippleId, Tab, UserStyles,
};

/// What the reader is allowed to leave in a table it hands back. Its promise is that a value it
/// cannot read is left out rather than guessed at, so a table that came back at all is one every
/// surface may use without checking it again.
fn node_is_readable(n: &Node) {
    if let Some(name) = &n.look.name {
        assert!(!name.is_empty(), "an empty name is no name: {n:?}");
    }
    for m in &n.members {
        node_is_readable(m);
    }
}

/// The last layer of the first tab that gives a value for a key is the one that counts. Built
/// here from the table's layers alone, so it is a reading of the file rather than a copy of what
/// `apply_table` did.
fn last_wins(t: &LayerTable) -> BTreeMap<LayerKey, LayerLook> {
    let mut want: BTreeMap<LayerKey, LayerLook> = BTreeMap::new();
    for placed in t.layers(0) {
        let e = placed.look;
        let Some(key) = e.key else { continue };
        let slot = want.entry(key).or_default();
        slot.key = Some(key);
        if e.name.is_some() {
            slot.name = e.name.clone();
        }
        if e.fill.is_some() {
            slot.fill = e.fill;
        }
        if e.visible.is_some() {
            slot.visible = e.visible;
        }
    }
    want
}

/// The bytes, read as a recipe for a table: what a client could hand the writer, names holding
/// any character at all. Every field the writer writes is reached.
struct Recipe<'a>(&'a [u8]);

impl Recipe<'_> {
    fn byte(&mut self) -> u8 {
        let Some((&b, rest)) = self.0.split_first() else {
            return 0;
        };
        self.0 = rest;
        b
    }

    fn word(&mut self) -> u32 {
        u32::from_le_bytes([self.byte(), self.byte(), self.byte(), self.byte()])
    }

    fn maybe(&mut self) -> bool {
        self.byte() & 1 == 1
    }

    fn name(&mut self) -> Option<String> {
        if !self.maybe() {
            return None;
        }
        let len = self.byte() % 6;
        Some(
            (0..len)
                .map(|_| match self.byte() {
                    // Mostly plain letters; now and then anything a `char` can be.
                    b @ 0..=191 => char::from(b'a' + b % 26),
                    b @ 192..=223 => char::from(b - 192),
                    _ => char::from_u32(self.word() % 0x11_0000).unwrap_or('?'),
                })
                .collect(),
        )
    }

    fn look(&mut self) -> LayerLook {
        let opt = |r: &mut Self| r.maybe();
        LayerLook {
            key: opt(self).then(|| LayerKey {
                layer: u64::from(self.word()),
                datatype: u64::from(self.byte()),
            }),
            name: self.name(),
            fill: opt(self).then(|| [self.byte(), self.byte(), self.byte()]),
            frame: opt(self).then(|| [self.byte(), self.byte(), self.byte()]),
            stipple: opt(self).then(|| {
                if self.maybe() {
                    StippleId::Builtin(self.word())
                } else {
                    StippleId::Custom(self.word())
                }
            }),
            line: opt(self).then(|| {
                if self.maybe() {
                    LineStyleId::Builtin(self.word())
                } else {
                    LineStyleId::Custom(self.word())
                }
            }),
            width: opt(self).then(|| self.word()),
            transparent: opt(self).then(|| self.maybe()),
            visible: opt(self).then(|| self.maybe()),
            selectable: opt(self).then(|| self.maybe()),
        }
    }

    fn node(&mut self, depth: u32) -> Node {
        let look = self.look();
        let n = if depth < 20 { self.byte() % 3 } else { 0 };
        Node {
            look,
            members: (0..n).map(|_| self.node(depth + 1)).collect(),
        }
    }

    fn table(&mut self) -> LayerTable {
        let tabs = (0..self.byte() % 3)
            .map(|_| Tab {
                name: self.name(),
                nodes: (0..self.byte() % 4).map(|_| self.node(0)).collect(),
            })
            .collect();
        let mut order = 0u32;
        let mut next_order = |r: &mut Self| {
            // Now and then out of order or twice, which the writer must refuse.
            order = if r.byte() < 16 { order } else { order + 1 };
            order
        };
        let stipples = (0..self.byte() % 3)
            .map(|_| CustomStipple {
                order: next_order(self),
                name: self.name(),
                stipple: Stipple::from_text(["*.", ".*"]).expect("a stipple"),
            })
            .collect();
        let lines = (0..self.byte() % 3)
            .map(|_| CustomLine {
                order: next_order(self),
                name: self.name(),
                line: LineStyle::new(1 + u32::from(self.byte() % 32), self.word()).expect("a line"),
            })
            .collect();
        LayerTable {
            tabs,
            stipples,
            lines,
        }
    }
}

// What every surface does with a layer properties file a design kit shipped: read it, record what
// it read as the user's own changes, and write it again. Any file may be refused; none may panic,
// none may leave a surface holding a value the file did not give, and what is written reads back
// as the same table.
fuzz_target!(|data: &[u8]| {
    // A table any client could hand the writer: written, it reads back as itself, or the writer
    // refuses it.
    let made = Recipe(data).table();
    if let Ok(text) = write(&made) {
        assert_eq!(read(&text).as_ref(), Ok(&made), "{made:?} does not survive a write");
    }

    let Ok(xml) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(table) = read(xml) else {
        return;
    };
    // The same text reads the same way twice: the walk carries its own stack and keeps nothing
    // between runs.
    assert_eq!(read(xml).as_ref(), Ok(&table), "{xml:?}");
    for n in table.tabs.iter().flat_map(|t| &t.nodes) {
        node_is_readable(n);
    }
    // What the reader gives, the writer takes and gives back; only a table its own text would make
    // too large may be refused.
    match write(&table) {
        Ok(text) => assert_eq!(read(&text).as_ref(), Ok(&table), "{xml:?} does not survive a write"),
        Err(e) => assert!(
            e.contains("16 MiB") || e.contains("more than a layer properties file holds"),
            "{xml:?} is read but not written: {e}"
        ),
    }

    let mut user = UserStyles::default();
    user.apply_table(&table);
    for (&key, e) in &last_wins(&table) {
        let got = user.get(key);
        assert_eq!(got.visible, e.visible, "visibility of {key:?} in {xml:?}");
        assert_eq!(got.colour, e.fill, "colour of {key:?} in {xml:?}");
        assert_eq!(user.name(key), e.name.as_deref(), "name of {key:?}");
    }

    // Applying the same table again changes nothing, which is what makes loading it twice safe.
    let mut twice = user.clone();
    twice.apply_table(&table);
    assert_eq!(twice, user, "{xml:?} does not apply the same way twice");
});
