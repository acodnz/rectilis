// SPDX-License-Identifier: MIT OR Apache-2.0
//! Layer properties files: what the reader takes from a file and what it refuses, what the writer
//! writes, and the sky130 kit's own file read whole.
use std::fs;
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rectilis_fixtures::external_dir;
use rectilis_index::model::LayerKey;
use rectilis_index::style::layer_file::{
    MAX_BYTES, MAX_ELEMENT_DEPTH, MAX_GROUP_DEPTH, read, read_path, write,
};
use rectilis_index::style::{
    BUILTIN_STIPPLES, CustomStipple, LayerLook, LayerTable, LineStyle, LineStyleId, Node, Stipple,
    StippleId, Tab, builtin_stipple,
};

fn key(layer: u64, datatype: u64) -> LayerKey {
    LayerKey { layer, datatype }
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// Every entry of tab `tab`, groups and members alike, in document order (a group before its
/// members), as `(key, name, fill, visible)`.
type Entry = (
    Option<LayerKey>,
    Option<String>,
    Option<[u8; 3]>,
    Option<bool>,
);
fn entries(t: &LayerTable, tab: usize) -> Vec<Entry> {
    fn walk(n: &Node, out: &mut Vec<Entry>) {
        let l = &n.look;
        out.push((l.key, l.name.clone(), l.fill, l.visible));
        for m in &n.members {
            walk(m, out);
        }
    }
    let mut out = Vec::new();
    for n in &t.tabs[tab].nodes {
        walk(n, &mut out);
    }
    out
}

fn e(key: Option<LayerKey>, name: Option<&str>, fill: Option<[u8; 3]>, v: Option<bool>) -> Entry {
    (key, name.map(str::to_string), fill, v)
}

fn one(xml_inner: &str) -> LayerLook {
    let t = read(&format!(
        "<layer-properties><properties>{xml_inner}</properties></layer-properties>"
    ))
    .unwrap();
    t.tabs[0].nodes[0].look.clone()
}

// ---------------------------------------------------------------------------------------
// The reader.
// ---------------------------------------------------------------------------------------

#[test]
fn reads_the_sample() {
    let t = read_path(&data("sample.lyp")).expect("the sample reads");
    assert_eq!(t.tabs.len(), 1);
    assert_eq!(
        t.tabs[0].name.as_deref(),
        Some("a name for the whole file, not a layer")
    );
    assert_eq!(
        entries(&t, 0),
        vec![
            e(
                Some(key(1, 0)),
                Some("DIFF"),
                Some([0xff, 0x80, 0x00]),
                Some(true)
            ),
            e(
                Some(key(255, 1)),
                Some("POLY"),
                Some([0x33, 0x66, 0xcc]),
                Some(false)
            ),
            // A group: `*/*` names no one layer, so the group itself has no key.
            e(None, Some("WELLS"), None, Some(true)),
            e(Some(key(32768, 0)), Some("NWELL"), Some([0, 0xff, 0]), None),
            e(
                Some(key(32768, 255)),
                Some("PWELL"),
                Some([0, 0, 0xff]),
                Some(false)
            ),
            e(Some(key(65535, 1)), Some("METAL9"), None, None),
            e(Some(key(63, 0)), Some("TOPMETAL"), Some([0xc0; 3]), None),
        ]
    );
    let first = &t.tabs[0].nodes[0].look;
    assert_eq!(first.frame, Some([0xff, 0x80, 0x00]));
    assert_eq!(first.stipple, Some(StippleId::Builtin(1)));
    assert_eq!(
        (first.width, first.transparent, first.selectable),
        (Some(1), Some(false), Some(true))
    );
    // The group is a node with members, and a member takes the group's visibility.
    assert!(t.tabs[0].nodes[2].is_group());
    let layers = t.layers(0);
    let nwell = layers
        .iter()
        .find(|l| l.look.key == Some(key(32768, 0)))
        .unwrap();
    assert_eq!(nwell.look.visible, Some(true));
    assert_eq!(nwell.groups, vec![Some("WELLS".to_string())]);
    // The same text through `read`.
    assert_eq!(
        read(&fs::read_to_string(data("sample.lyp")).unwrap()).unwrap(),
        t
    );
}

#[test]
fn reads_every_element_tabs_groups_and_the_files_own_patterns() {
    let t = read_path(&data("every_element.lyp")).unwrap();
    assert_eq!(t.tabs.len(), 2);
    assert_eq!(t.tabs[0].name.as_deref(), Some("drawing"));
    assert_eq!(t.tabs[1].name.as_deref(), Some("second"));
    assert_eq!(t.count(), 6);
    let m1 = &t.tabs[0].nodes[0].look;
    assert_eq!(
        *m1,
        LayerLook {
            key: Some(key(10, 0)),
            name: Some("M1 & friends".into()),
            fill: Some([0x40, 0x50, 0x60]),
            frame: Some([0x10, 0x20, 0x30]),
            stipple: Some(StippleId::Custom(0)),
            line: Some(LineStyleId::Custom(0)),
            width: Some(2),
            transparent: Some(true),
            visible: Some(true),
            selectable: Some(false),
        }
    );
    assert_eq!(
        t.stipple(StippleId::Custom(0)),
        Stipple::from_text(["*...", ".*..", "..*."])
    );
    assert_eq!(t.stipples[0].name.as_deref(), Some("steps"));
    assert_eq!(t.line(LineStyleId::Custom(0)), LineStyle::from_text("**."));
    // A group in a group: M3 takes the outer group's frame and width and the inner one's
    // visibility, and keeps its own fill and stipple.
    let m3 = t
        .layers(0)
        .into_iter()
        .find(|l| l.look.key == Some(key(12, 0)))
        .unwrap();
    assert_eq!(m3.groups, vec![Some("METALS".into()), Some("UPPER".into())]);
    assert_eq!(m3.look.fill, Some([0, 0, 0xff]));
    assert_eq!(m3.look.frame, Some([0, 0xff, 0]));
    assert_eq!(m3.look.width, Some(3));
    assert_eq!(m3.look.visible, Some(false));
    assert_eq!(m3.look.stipple, Some(StippleId::Builtin(1)));
    assert_eq!(m3.look.line, Some(LineStyleId::Builtin(2)));
    // The second tab is read too.
    assert_eq!(
        entries(&t, 1),
        vec![e(
            Some(key(10, 0)),
            Some("M1 again"),
            Some([0xab, 0xcd, 0xef]),
            None
        )]
    );
}

#[test]
fn nested_groups_are_kept_and_bounded() {
    let xml = r#"<layer-properties>
      <properties><source>1/0</source>
        <group-members><source>2/0</source>
          <group-members><source>3/0</source><name>deep</name>
            <unknown><source>99/99</source></unknown>
          </group-members>
        </group-members>
        <group-members><source>4/0</source></group-members>
      </properties>
      <properties><source>5/0</source></properties>
    </layer-properties>"#;
    let t = read(xml).unwrap();
    let keys: Vec<_> = entries(&t, 0).into_iter().map(|e| e.0).collect();
    // Document order; an element the reader does not know is passed over with what it holds.
    assert_eq!(keys, [1, 2, 3, 4, 5].map(|l| Some(key(l, 0))).to_vec());
    assert_eq!(
        t.tabs[0].nodes[0].members[0].members[0]
            .look
            .name
            .as_deref(),
        Some("deep")
    );

    let nested = |levels: usize| {
        let mut s = String::from("<layer-properties><properties><source>0/0</source>");
        for l in 1..=levels {
            s.push_str(&format!("<group-members><source>{l}/0</source>"));
        }
        s.push_str(&"</group-members>".repeat(levels));
        s.push_str("</properties></layer-properties>");
        s
    };
    assert_eq!(
        read(&nested(MAX_GROUP_DEPTH)).unwrap().count(),
        MAX_GROUP_DEPTH + 1
    );
    let err = read(&nested(MAX_GROUP_DEPTH + 1)).unwrap_err();
    assert!(err.contains("nested"), "{err}");

    // Sources: `@n` is ignored, spaces around are trimmed, anything else names no layer.
    let src = |s: &str| one(&format!("<source>{s}</source>")).key;
    assert_eq!(src(" 10/20@3 "), Some(key(10, 20)));
    assert_eq!(src("10/20"), Some(key(10, 20)));
    for bad in ["*/*@*", "M1", "1/", "/2", "1/2/3", "-1/0", "", "1 / 0x"] {
        assert_eq!(src(bad), None, "{bad:?}");
    }
}

#[test]
fn malformed_xml_is_error_not_panic() {
    let deep = format!(
        "<layer-properties>{}{}</layer-properties>",
        "<x>".repeat(200_000),
        "</x>".repeat(200_000)
    );
    let deep_groups = format!(
        "<layer-properties><properties>{}{}</properties></layer-properties>",
        "<group-members>".repeat(200_000),
        "</group-members>".repeat(200_000)
    );
    let cases: Vec<String> = vec![
        String::new(),
        "not xml at all".into(),
        "<layer-properties>".into(),
        "<layer-properties><properties></layer-properties>".into(),
        "<layer-properties><properties><source>1/0</source></propertie></layer-properties>".into(),
        "<layer-properties a=\"1\" a=\"2\"/>".into(),
        // Entity definitions are not taken: a DTD is refused.
        "<!DOCTYPE l [<!ENTITY a \"aaaaaaaa\"><!ENTITY b \"&a;&a;&a;&a;&a;\">]>\
         <layer-properties><properties><name>&b;</name></properties></layer-properties>"
            .into(),
        // Not a layer properties file.
        "<html><body/></html>".into(),
        "<layer-properties-tabs/>".into(),
        deep,
        deep_groups,
    ];
    for (i, xml) in cases.iter().enumerate() {
        let result = catch_unwind(|| read(xml));
        let result = result.unwrap_or_else(|_| panic!("case {i} panicked"));
        assert!(result.is_err(), "case {i} is an error: {result:?}");
    }
    // A malformed prefix hides the nesting after it from the depth scan; the parser must refuse
    // the prefix before it recurses into the tail. Run on a small stack, so a parser that recursed
    // first would overflow here.
    let tail = format!("{}{}", "<x>".repeat(200_000), "</x>".repeat(200_000));
    let hidden = [
        format!("<layer-properties><a b='{tail}</layer-properties>"),
        format!("<layer-properties><!--{tail}</layer-properties>"),
    ];
    let small = std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(move || {
            hidden
                .iter()
                .map(|xml| read(xml).is_err())
                .collect::<Vec<_>>()
        })
        .unwrap()
        .join()
        .expect("no panic");
    assert_eq!(small, [true, true]);

    // An empty file of the right kind is fine, and has no entries.
    assert_eq!(read("<layer-properties/>").unwrap().count(), 0);

    // Not UTF-8, and a missing file.
    let dir = scratch();
    let bad = dir.path().join("bad.lyp");
    fs::write(&bad, b"<layer-properties>\xff\xfe</layer-properties>").unwrap();
    assert!(read_path(&bad).is_err());
    assert!(read_path(&dir.path().join("missing.lyp")).is_err());
}

/// Only regular files are read: a directory, or a FIFO (whose open and read would block for
/// ever), is refused before it is opened.
#[test]
fn non_regular_file_refused() {
    let dir = scratch();
    let err = read_path(dir.path()).unwrap_err();
    assert!(err.contains("not a regular file"), "{err}");
    #[cfg(unix)]
    {
        let fifo = dir.path().join("pipe.lyp");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_path(&path));
        });
        let err = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a FIFO is refused at once, not read")
            .unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }
}

/// The nesting bound is checked on the text before it is parsed: exactly at the bound is read,
/// one more is refused, and markup that holds `<` or `>` without being an element does not count.
#[test]
fn element_depth_is_bounded() {
    let nest = |levels: usize, inner: &str| {
        format!(
            "<layer-properties>{}{inner}{}</layer-properties>",
            "<x a='/>'>".repeat(levels - 1),
            "</x>".repeat(levels - 1)
        )
    };
    assert!(
        read(&nest(MAX_ELEMENT_DEPTH, "<y/>"))
            .unwrap_err()
            .contains("nested")
    );
    assert_eq!(read(&nest(MAX_ELEMENT_DEPTH, "")).unwrap().count(), 0);
    let err = read(&nest(MAX_ELEMENT_DEPTH + 1, "")).unwrap_err();
    assert!(err.contains("nested"), "{err}");
    let quiet = "<!-- <x><x><x> --><![CDATA[<x><x>]]><?pi <x>?><x b=\">\"/>";
    assert_eq!(
        read(&nest(MAX_ELEMENT_DEPTH - 1, &quiet.repeat(4)))
            .unwrap()
            .count(),
        0
    );
}

/// roxmltree parses element content iteratively, so a level of nesting costs it no stack frame;
/// this is why the depth bound is a bound on junk and not a guard over a stack.
#[test]
fn parser_does_not_recurse_per_level() {
    let deep = format!(
        "<layer-properties>{}{}</layer-properties>",
        "<x>".repeat(200_000),
        "</x>".repeat(200_000)
    );
    let parsed = std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(move || {
            roxmltree::Document::parse_with_options(
                &deep,
                roxmltree::ParsingOptions {
                    allow_dtd: false,
                    nodes_limit: u32::MAX,
                    ..roxmltree::ParsingOptions::default()
                },
            )
            .is_ok()
        })
        .unwrap()
        .join()
        .expect("no panic");
    assert!(parsed, "200,000 levels parse on a small stack");
}

#[test]
fn a_value_that_cannot_be_read_is_left_out_and_the_rest_stays() {
    let colour = |c: &str| {
        let l = one(&format!(
            "<fill-color>{c}</fill-color><frame-color>{c}</frame-color>\
             <visible>false</visible><name>N</name><source>1/0</source>"
        ));
        assert_eq!(l.key, Some(key(1, 0)));
        assert_eq!(l.visible, Some(false));
        assert_eq!(l.name.as_deref(), Some("N"));
        assert_eq!(l.fill, l.frame);
        l.fill
    };
    assert_eq!(colour("#a0B1c2"), Some([0xa0, 0xb1, 0xc2]));
    assert_eq!(colour(" #000000 "), Some([0, 0, 0]));
    for bad in [
        "",
        "#",
        "#12345",
        "#1234567",
        "#ff00000",
        "#gg0000",
        "ff0000",
        "red",
        "#ff000080",
        "#+1+2+3",
        "#ｆｆ0000",
    ] {
        assert_eq!(colour(bad), None, "{bad:?}");
    }
    assert_eq!(one("<visible>maybe</visible>").visible, None);
    assert_eq!(one("<transparent>1</transparent>").transparent, None);
    for (text, id) in [
        ("I0", Some(StippleId::Builtin(0))),
        (" C12 ", Some(StippleId::Custom(12))),
        ("I", None),
        ("C-1", None),
        ("X3", None),
        ("I+3", None),
    ] {
        assert_eq!(
            one(&format!("<dither-pattern>{text}</dither-pattern>")).stipple,
            id,
            "{text:?}"
        );
    }
    assert_eq!(
        one("<line-style>C3</line-style>").line,
        Some(LineStyleId::Custom(3))
    );
    assert_eq!(one("<width>0</width>").width, Some(0));
    assert_eq!(one("<width>wide</width>").width, None);
    // A pattern that cannot be read is left out of the table, and so is one with no order.
    let t = read(
        "<layer-properties>\
         <custom-dither-pattern><pattern><line>*o</line></pattern><order>1</order></custom-dither-pattern>\
         <custom-dither-pattern><pattern><line>*.</line></pattern></custom-dither-pattern>\
         <custom-dither-pattern><pattern><line>.*</line></pattern><order>2</order></custom-dither-pattern>\
         <custom-dither-pattern><pattern><line>**</line></pattern><order>2</order></custom-dither-pattern>\
         </layer-properties>",
    )
    .unwrap();
    assert_eq!(
        t.stipples,
        vec![CustomStipple {
            order: 2,
            name: None,
            stipple: Stipple::from_text([".*"]).unwrap()
        }],
        "the first of an order counts"
    );
}

#[test]
fn oversized_file_refused() {
    let dir = scratch();
    let big = dir.path().join("big.lyp");
    let f = fs::File::create(&big).unwrap();
    f.set_len(MAX_BYTES + 1).unwrap();
    drop(f);
    let err = read_path(&big).unwrap_err();
    assert!(err.contains("16 MiB"), "{err}");

    let open = "<layer-properties><properties><source>1/0</source></properties>";
    let close = "</layer-properties>";
    let pad = MAX_BYTES as usize - open.len() - close.len();
    let exact = format!("{open}{}{close}", " ".repeat(pad));
    fs::write(&big, &exact).unwrap();
    assert_eq!(read_path(&big).unwrap().count(), 1);
    assert_eq!(read(&exact).unwrap().count(), 1);
    let over = format!("{open} {}{close}", " ".repeat(pad));
    assert!(read(&over).unwrap_err().contains("16 MiB"));
    fs::write(&big, &over).unwrap();
    assert!(read_path(&big).unwrap_err().contains("16 MiB"));
}

// ---------------------------------------------------------------------------------------
// The writer.
// ---------------------------------------------------------------------------------------

/// What is written reads back as the same table, for every file the tests have.
#[test]
fn writing_then_reading_gives_the_same_table() {
    for name in ["sample.lyp", "every_element.lyp"] {
        let t = read_path(&data(name)).unwrap();
        let text = write(&t).unwrap();
        assert_eq!(read(&text).as_ref(), Ok(&t), "{name}:\n{text}");
        // And the text is stable: writing what was read back gives the same bytes.
        assert_eq!(write(&read(&text).unwrap()), Ok(text), "{name}");
    }
}

/// A table built in code, with what a file can carry at its edges: a 32 x 32 stipple, a line of
/// 32, names that need escaping, an empty group name, a tab without a name, and every built-in.
#[test]
fn a_table_made_in_code_survives_the_file() {
    let wide = "*.".repeat(16);
    let big = Stipple::from_text(std::iter::repeat_n(wide.as_str(), 32)).unwrap();
    let layer = |k: u64, s: u32| Node {
        look: LayerLook {
            key: Some(key(k, 7)),
            name: Some(format!("<{k}> \"q\" 'a' & b")),
            stipple: Some(StippleId::Builtin(s)),
            ..LayerLook::default()
        },
        members: vec![],
    };
    let t = LayerTable {
        tabs: vec![
            Tab {
                name: None,
                nodes: (0..BUILTIN_STIPPLES)
                    .map(|s| layer(u64::from(s), s))
                    .collect(),
            },
            Tab {
                name: Some("two".into()),
                nodes: vec![Node {
                    look: LayerLook {
                        frame: Some([1, 2, 3]),
                        line: Some(LineStyleId::Custom(0)),
                        ..LayerLook::default()
                    },
                    members: vec![layer(99, 0)],
                }],
            },
        ],
        stipples: vec![CustomStipple {
            order: 1,
            name: Some("big".into()),
            stipple: big,
        }],
        lines: vec![rectilis_index::style::CustomLine {
            order: 1,
            name: None,
            line: LineStyle::from_text(&"*.".repeat(16)).unwrap(),
        }],
    };
    assert_eq!(read(&write(&t).unwrap()), Ok(t));
}

/// A name with a carriage return, a tab or a line feed inside survives the file: XML keeps a
/// character reference where it would turn a raw carriage return into a line feed.
#[test]
fn a_name_xml_can_carry_survives_the_file() {
    for name in ["a\rb", "a\r\nb", "tab\there", "two\nlines"] {
        let t = LayerTable {
            tabs: vec![Tab {
                name: Some(name.into()),
                nodes: vec![Node {
                    look: LayerLook {
                        key: Some(key(1, 0)),
                        name: Some(name.into()),
                        ..LayerLook::default()
                    },
                    members: vec![],
                }],
            }],
            ..LayerTable::default()
        };
        let text = write(&t).unwrap();
        assert_eq!(read(&text).as_ref(), Ok(&t), "{name:?}:\n{text}");
    }
}

/// What reading could not give back is refused at write, saying why, and never written.
#[test]
fn a_table_reading_would_not_give_back_is_refused() {
    let named = |name: &str| LayerTable {
        tabs: vec![Tab {
            name: None,
            nodes: vec![Node {
                look: LayerLook {
                    name: Some(name.into()),
                    ..LayerLook::default()
                },
                members: vec![],
            }],
        }],
        ..LayerTable::default()
    };
    for (name, why) in [
        ("", "empty name"),
        (" lead", "white space"),
        ("trail\n", "white space"),
        ("\u{a0}nbsp", "white space"),
        ("bell\u{7}", "cannot carry"),
        ("nul\u{0}", "cannot carry"),
        ("\u{fffe}", "cannot carry"),
    ] {
        let e = write(&named(name)).unwrap_err();
        assert!(e.contains(why), "{name:?}: {e}");
    }
    assert!(
        write(&LayerTable::default())
            .unwrap_err()
            .contains("no tabs")
    );
    let mut deep = Node::default();
    for _ in 0..=MAX_GROUP_DEPTH {
        deep = Node {
            look: LayerLook::default(),
            members: vec![deep],
        };
    }
    let mut t = named("x");
    t.tabs[0].nodes = vec![deep.clone()];
    assert!(write(&t).unwrap_err().contains("levels deep"));
    // One level less is read back whole.
    t.tabs[0].nodes = deep.members.clone();
    assert_eq!(read(&write(&t).unwrap()), Ok(t));
    let stipple = |order| CustomStipple {
        order,
        name: None,
        stipple: builtin_stipple(3).unwrap(),
    };
    let mut t = named("x");
    t.stipples = vec![stipple(2), stipple(1)];
    assert!(write(&t).unwrap_err().contains("in order"));
    t.stipples = vec![stipple(1), stipple(1)];
    assert!(write(&t).unwrap_err().contains("in order"));
}

/// Any table the writer takes reads back as itself: tables made from a seeded generator, with
/// names drawn from characters at the edges of what XML carries.
#[test]
fn every_table_the_writer_takes_reads_back_as_itself() {
    fn next(seed: &mut u64, n: u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed % n
    }
    const ALPHABET: &str = "aZ \t\n\r&<>\"'\u{1}\u{a0}\u{fffe}\u{e9}\u{1f600}]";
    fn name(seed: &mut u64) -> Option<String> {
        if next(seed, 2) == 0 {
            return None;
        }
        let len = next(seed, 5);
        Some(
            (0..len)
                .map(|_| {
                    let count = ALPHABET.chars().count() as u64;
                    ALPHABET.chars().nth(next(seed, count) as usize).unwrap()
                })
                .collect(),
        )
    }
    fn node(seed: &mut u64, members: Vec<Node>) -> Node {
        Node {
            look: LayerLook {
                key: Some(key(next(seed, 3), next(seed, 2))),
                name: name(seed),
                ..LayerLook::default()
            },
            members,
        }
    }
    let seed = &mut 0x9e37_79b9_7f4a_7c15u64;
    let mut taken = 0;
    for _ in 0..3000 {
        let member = node(seed, vec![]);
        let group = node(seed, vec![member]);
        let leaf = node(seed, vec![]);
        let tabs = (0..1 + next(seed, 2))
            .map(|_| Tab {
                name: name(seed),
                nodes: vec![group.clone(), leaf.clone()],
            })
            .collect();
        let t = LayerTable {
            tabs,
            stipples: vec![CustomStipple {
                order: 1,
                name: name(seed),
                stipple: builtin_stipple(2).unwrap(),
            }],
            ..LayerTable::default()
        };
        if let Ok(text) = write(&t) {
            taken += 1;
            assert_eq!(read(&text).as_ref(), Ok(&t), "{text}");
        }
    }
    assert!(taken > 100, "only {taken} tables were taken");
}

// ---------------------------------------------------------------------------------------
// The sky130 kit's file.
// ---------------------------------------------------------------------------------------

/// The layer properties file the open_pdks sky130 kit ships (`fixtures/external-manifest`,
/// fetched by `scripts/fetch-fixtures.sh`); `None`, with a note, when it has not been fetched.
fn sky130_layers() -> Option<PathBuf> {
    let path = external_dir::external_fixtures_dir()
        .join("open_pdks_sky130")
        .join("sky130.lyp");
    if path.is_file() {
        Some(path)
    } else {
        eprintln!(
            "skipped: {} is missing; run scripts/fetch-fixtures.sh",
            path.display()
        );
        None
    }
}

/// Every `properties` element of the kit's file is an entry of the table, in its tab, with its
/// group (none in this file) and with a stipple the table can draw; and the table survives being
/// written and read again. The count is taken from the file's own elements, not from the reader.
#[test]
fn the_sky130_file_is_read_whole() {
    let Some(path) = sky130_layers() else { return };
    let text = fs::read_to_string(&path).unwrap();
    let doc = roxmltree::Document::parse(&text).unwrap();
    let properties: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("properties"))
        .collect();
    let groups = doc
        .descendants()
        .filter(|n| n.has_tag_name("group-members"))
        .count();
    assert!(properties.len() > 400, "{} properties", properties.len());

    let t = read_path(&path).unwrap();
    assert_eq!(t.tabs.len(), 1);
    assert_eq!(t.count(), properties.len() + groups);
    let layers = t.layers(0);
    assert_eq!(layers.len(), properties.len());
    for (placed, element) in layers.iter().zip(&properties) {
        let child = |name: &str| {
            element
                .children()
                .find(|c| c.has_tag_name(name))
                .and_then(|c| c.text())
                .map(str::trim)
        };
        let look = &placed.look;
        assert!(placed.groups.is_empty());
        assert_eq!(look.name.as_deref(), child("name"));
        let id = look
            .stipple
            .unwrap_or_else(|| panic!("{:?} has no stipple", look.name));
        assert!(
            t.stipple(id).is_some(),
            "{:?} names {id:?}, which is not there",
            look.name
        );
        assert!(look.fill.is_some() && look.frame.is_some() && look.key.is_some());
        assert_eq!(look.visible, child("visible").map(|v| v == "true"));
        if let Some(line) = look.line {
            assert!(t.line(line).is_some(), "{line:?}");
        }
    }
    let customs = doc
        .descendants()
        .filter(|n| n.has_tag_name("custom-dither-pattern"))
        .count();
    assert_eq!(t.stipples.len(), customs);
    assert!(t.stipples.iter().all(|s| s.stipple.width() == 16));
    assert_eq!(
        t.stipple(StippleId::Custom(0)).map(|s| s.is_hollow()),
        Some(true),
        "C0 is the kit's blank pattern"
    );
    assert_eq!(t.stipple(StippleId::Builtin(1)), builtin_stipple(1));
    assert_eq!(read(&write(&t).unwrap()), Ok(t));
}
