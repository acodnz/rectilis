// SPDX-License-Identifier: MIT OR Apache-2.0
//! Layer properties files (`.lyp`): the layer names, colours, stipples and groups a design kit
//! often ships with, read into a [`LayerTable`] and written from one.
//!
//! Written from the file format's public user-facing description only: an XML document whose
//! root `layer-properties` holds one `properties` element per entry, each with child elements
//! `source` (`layer/datatype`, optionally `@n` for the layout it applies to), `name`,
//! `fill-color` and `frame-color` (`#rrggbb`), `dither-pattern` and `line-style` (`In` for the
//! `n`th built-in, `Cn` for the file's own), `width` (pixels), and `visible`, `transparent` and
//! `valid` (`true` or `false`; `valid` says whether the layer's shapes may be picked). A
//! `properties` element may hold `group-members` elements of the same shape, which makes it a
//! group. The file's own stipples are `custom-dither-pattern` elements (`pattern` of `line`
//! rows of `*` and `.`, `order`, `name`) and its own line styles `custom-line-style` (`pattern`
//! of one such row, `order`, `name`). A file of several tabs has the root `layer-properties-tabs`
//! holding one `layer-properties` per tab, and a `name` beside a tab's entries names the tab.
//!
//! **What is read.** Every `properties` and `group-members` element becomes one [`Node`], in
//! document order, taking only its own direct children; the first of each counts. Every other
//! element is passed over with whatever it holds. A value that cannot be read is left out of its
//! look (`None`) and the rest of the look stays: a colour that is not exactly `#` and six hex
//! digits, a flag other than `true` or `false`, a source that is not two decimal numbers around a
//! `/` (wildcards such as `*/*` name no single layer), a pattern reference that is not `I` or `C`
//! and a decimal number, an empty name. A pattern of the file's own that cannot be read, or has no
//! order, is left out of the table, and of two with the same order the first counts. The file's
//! own patterns of every tab go into the one table.
//!
//! **What is refused**, as an error and never a panic: a file over [`MAX_BYTES`] (16 MiB),
//! checked from its length before it is read; text that is not UTF-8 or not well-formed XML; a
//! DTD (so no entity definitions); more than [`MAX_NODES`] XML nodes; elements nested deeper
//! than [`MAX_ELEMENT_DEPTH`] or groups deeper than [`MAX_GROUP_DEPTH`]; a root element that is
//! neither `layer-properties` nor `layer-properties-tabs` holding at least one.
//!
//! **What is written** ([`write()`]) is the same form, one element a line, holding only what the
//! table holds: a field that is `None` is not written, and a look with no key is written with the
//! source `*/*`. Reading what was written gives the same table. A name is written with the five
//! characters XML gives a meaning, and a carriage return (which XML would read as a line feed), as
//! references. What reading could not give back is refused rather than written: no tab, a name
//! that is empty or begins or ends with white space (the reader trims it), a name holding a
//! character XML 1.0 cannot carry at all (a control character other than tab, line feed and
//! carriage return, or U+FFFE and U+FFFF), the file's own patterns out of order or with an order
//! twice, groups deeper than the reader takes, and text over [`MAX_BYTES`] or [`MAX_NODES`].
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use roxmltree::{Document, Node as XmlNode, ParsingOptions};

use super::{
    CustomLine, CustomStipple, LayerLook, LayerTable, LineStyle, LineStyleId, Node, Stipple,
    StippleId, Tab, colour_text, parse_colour,
};
use crate::model::LayerKey;

/// The largest file read: 16 MiB. Real files are far smaller (a few hundred kilobytes).
pub const MAX_BYTES: u64 = 16 << 20;

/// The most XML nodes (elements, text, comments) a file may have: about 40 times what a
/// thousand-layer file needs (some 27 nodes a layer). It bounds the parsed tree's size.
pub const MAX_NODES: u32 = 1 << 20;

/// The deepest element nesting accepted anywhere in the file, the root being 1. A file of tabs
/// with groups [`MAX_GROUP_DEPTH`] deep needs 20, so this is room for every real file and little
/// more. It bounds junk before a tree is built for it, beside [`MAX_BYTES`] and [`MAX_NODES`], and
/// it is no longer a guard over anyone's stack: the walk in [`read`] carries its own stack, and
/// roxmltree parses element content iteratively as of 0.21.2.
pub const MAX_ELEMENT_DEPTH: usize = 32;

/// The deepest nesting of `group-members` accepted below a `properties` element. Real files nest
/// one or two deep.
pub const MAX_GROUP_DEPTH: usize = 16;

fn too_big() -> String {
    "larger than 16 MiB, the most a layer properties file may be".to_string()
}

/// Reads the layer properties file at `path`. The file is refused from its length when it is over
/// [`MAX_BYTES`], and never read past that. Errors name the file.
pub fn read_path(path: &Path) -> Result<LayerTable, String> {
    let bytes = read_bytes(path)?;
    read_text(path, bytes)
}

/// The bytes of the file at `path`, as [`read_path`] reads them: only a regular file, refused from
/// its length when it is over [`MAX_BYTES`], and never read past that. A caller that names the
/// file by its content hashes these and parses them with [`read_text`], so what is named is what
/// is read. Errors name the file.
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let shown = path.display();
    // Only a regular file: opening or reading a FIFO or a device can block for ever. Checked on
    // the path before it is opened (opening a FIFO blocks too), and again on the file opened.
    let regular = |m: std::fs::Metadata| {
        if m.is_file() {
            Ok(m.len())
        } else {
            Err(format!("{shown} is not a regular file"))
        }
    };
    let len = regular(std::fs::metadata(path).map_err(|e| format!("cannot read {shown}: {e}"))?)?;
    if len > MAX_BYTES {
        return Err(format!("{shown} is {}", too_big()));
    }
    let file = File::open(path).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let len = regular(
        file.metadata()
            .map_err(|e| format!("cannot read {shown}: {e}"))?,
    )?;
    if len > MAX_BYTES {
        return Err(format!("{shown} is {}", too_big()));
    }
    // The file may grow between the check and the read: read one byte past the limit at most.
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {shown}: {e}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("{shown} is {}", too_big()));
    }
    Ok(bytes)
}

/// Reads `bytes`, the content of the file at `path` as [`read_bytes`] gave it, as a layer
/// properties file. Errors name the file.
pub fn read_text(path: &Path, bytes: Vec<u8>) -> Result<LayerTable, String> {
    let shown = path.display();
    let text = String::from_utf8(bytes).map_err(|_| format!("{shown} is not UTF-8 text"))?;
    read(&text).map_err(|e| format!("{shown}: {e}"))
}

/// Reads the layer properties in `xml`, as described in the module documentation.
pub fn read(xml: &str) -> Result<LayerTable, String> {
    if xml.len() as u64 > MAX_BYTES {
        return Err(format!("the file is {}", too_big()));
    }
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    // Junk is refused before a tree is built for it.
    check_depth(xml)?;
    let doc = Document::parse_with_options(xml, options)
        .map_err(|e| format!("not a valid XML file: {e}"))?;
    let root = doc.root_element();
    let lists: Vec<XmlNode> = match root.tag_name().name() {
        "layer-properties" => vec![root],
        "layer-properties-tabs" => children(root, "layer-properties").collect(),
        other => {
            return Err(format!(
                "not a layer properties file: its root element is <{other}>"
            ));
        }
    };
    if lists.is_empty() {
        return Err("a file of tabs with no tab in it".to_string());
    }
    let mut table = LayerTable::default();
    for list in lists {
        table.tabs.push(Tab {
            name: name_of(list),
            nodes: nodes(list)?,
        });
        for c in children(list, "custom-dither-pattern") {
            let stipple = children(c, "pattern")
                .next()
                .and_then(|p| Stipple::from_text(children(p, "line").map(raw)));
            if let (Some(order), Some(stipple)) = (value(c, "order").and_then(number32), stipple)
                && !table.stipples.iter().any(|s| s.order == order)
            {
                table.stipples.push(CustomStipple {
                    order,
                    name: name_of(c),
                    stipple,
                });
            }
        }
        for c in children(list, "custom-line-style") {
            let line = children(c, "pattern")
                .next()
                .and_then(|p| LineStyle::from_text(raw(p)));
            if let (Some(order), Some(line)) = (value(c, "order").and_then(number32), line)
                && !table.lines.iter().any(|s| s.order == order)
            {
                table.lines.push(CustomLine {
                    order,
                    name: name_of(c),
                    line,
                });
            }
        }
    }
    table.stipples.sort_by_key(|s| s.order);
    table.lines.sort_by_key(|s| s.order);
    Ok(table)
}

/// The entries of one tab, groups holding their members.
fn nodes(list: XmlNode) -> Result<Vec<Node>, String> {
    // Built depth first with a stack of its own, since the file decides the depth: each frame is
    // an element whose members are still being read and the members read so far.
    struct Frame<'a, 'i> {
        look: LayerLook,
        pending: Vec<XmlNode<'a, 'i>>,
        done: Vec<Node>,
    }
    let mut top = Vec::new();
    for element in children(list, "properties") {
        let mut stack = vec![Frame {
            look: look(element),
            pending: children(element, "group-members").rev_collect(),
            done: Vec::new(),
        }];
        while let Some(frame) = stack.last_mut() {
            if let Some(next) = frame.pending.pop() {
                if stack.len() > MAX_GROUP_DEPTH {
                    return Err(format!(
                        "groups are nested more than {MAX_GROUP_DEPTH} levels deep"
                    ));
                }
                stack.push(Frame {
                    look: look(next),
                    pending: children(next, "group-members").rev_collect(),
                    done: Vec::new(),
                });
            } else {
                let frame = stack.pop().expect("a frame");
                let node = Node {
                    look: frame.look,
                    members: frame.done,
                };
                match stack.last_mut() {
                    Some(parent) => parent.done.push(node),
                    None => top.push(node),
                }
            }
        }
    }
    Ok(top)
}

trait RevCollect<T> {
    fn rev_collect(self) -> Vec<T>;
}

impl<T, I: Iterator<Item = T>> RevCollect<T> for I {
    /// The items, last first, so popping gives them in order.
    fn rev_collect(self) -> Vec<T> {
        let mut v: Vec<T> = self.collect();
        v.reverse();
        v
    }
}

/// Refuses text whose elements nest deeper than [`MAX_ELEMENT_DEPTH`], scanning the markup
/// without parsing it (one pass, no recursion). It never refuses well-formed XML within the
/// bound; what it lets through malformed is the parser's to refuse. Comments, CDATA sections,
/// processing instructions and declarations are skipped, and quoted attribute values (which may
/// hold `>`) are stepped over.
fn check_depth(xml: &str) -> Result<(), String> {
    let b = xml.as_bytes();
    let find = |from: usize, what: &[u8]| {
        b[from.min(b.len())..]
            .windows(what.len())
            .position(|w| w == what)
            .map_or(b.len(), |p| from + p + what.len())
    };
    let mut depth = 0usize;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &b[i + 1..];
        if rest.starts_with(b"!--") {
            i = find(i + 4, b"-->");
        } else if rest.starts_with(b"![CDATA[") {
            i = find(i + 9, b"]]>");
        } else if rest.starts_with(b"?") {
            i = find(i + 2, b"?>");
        } else if rest.starts_with(b"!") {
            i = find(i + 2, b">");
        } else if rest.starts_with(b"/") {
            depth = depth.saturating_sub(1);
            i = find(i + 2, b">");
        } else {
            // A start tag: to its `>`, past quoted values; `/>` closes it at once.
            let mut j = i + 1;
            let mut quote = None;
            while j < b.len() {
                match (quote, b[j]) {
                    (Some(q), c) if c == q => quote = None,
                    (Some(_), _) => {}
                    (None, c @ (b'"' | b'\'')) => quote = Some(c),
                    (None, b'>') => break,
                    _ => {}
                }
                j += 1;
            }
            if j < b.len() {
                // An empty element (`<a/>`) is at the next level too, but holds nothing.
                if depth == MAX_ELEMENT_DEPTH {
                    return Err(format!(
                        "elements are nested more than {MAX_ELEMENT_DEPTH} levels deep"
                    ));
                }
                if b[j - 1] != b'/' {
                    depth += 1;
                }
            }
            i = j + 1;
        }
    }
    Ok(())
}

/// The child elements of `node` named `name` (local name, any namespace).
fn children<'a, 'i>(
    node: XmlNode<'a, 'i>,
    name: &'static str,
) -> impl Iterator<Item = XmlNode<'a, 'i>> {
    node.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

/// The text of an element as it is: a row of a pattern may begin or end with a space.
fn raw<'a>(node: XmlNode<'a, '_>) -> &'a str {
    node.text().unwrap_or("")
}

/// The trimmed text of an element.
fn text<'a>(node: XmlNode<'a, '_>) -> &'a str {
    node.text().unwrap_or("").trim()
}

/// The trimmed text of the first child element of `node` named `name`.
fn value<'a>(node: XmlNode<'a, '_>, name: &'static str) -> Option<&'a str> {
    children(node, name).next().map(text)
}

fn name_of(node: XmlNode) -> Option<String> {
    value(node, "name")
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

fn flag(node: XmlNode, name: &'static str) -> Option<bool> {
    match value(node, name)? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn look(node: XmlNode) -> LayerLook {
    let colour = |name| value(node, name).and_then(|c| parse_colour(c).ok());
    LayerLook {
        key: value(node, "source").and_then(parse_source),
        name: name_of(node),
        fill: colour("fill-color"),
        frame: colour("frame-color"),
        stipple: value(node, "dither-pattern")
            .and_then(reference)
            .map(|(builtin, n)| {
                if builtin {
                    StippleId::Builtin(n)
                } else {
                    StippleId::Custom(n)
                }
            }),
        line: value(node, "line-style")
            .and_then(reference)
            .map(|(builtin, n)| {
                if builtin {
                    LineStyleId::Builtin(n)
                } else {
                    LineStyleId::Custom(n)
                }
            }),
        width: value(node, "width").and_then(number32),
        transparent: flag(node, "transparent"),
        visible: flag(node, "visible"),
        selectable: flag(node, "valid"),
    }
}

/// `In` as `(true, n)` and `Cn` as `(false, n)`.
fn reference(s: &str) -> Option<(bool, u32)> {
    let builtin = match s.as_bytes().first()? {
        b'I' => true,
        b'C' => false,
        _ => return None,
    };
    Some((builtin, number32(&s[1..])?))
}

/// `layer/datatype`, with an `@n` suffix ignored.
fn parse_source(s: &str) -> Option<LayerKey> {
    let s = s.split('@').next().unwrap_or("");
    let (layer, datatype) = s.split_once('/')?;
    Some(LayerKey {
        layer: number(layer.trim())?,
        datatype: number(datatype.trim())?,
    })
}

fn number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn number32(s: &str) -> Option<u32> {
    number(s).and_then(|n| u32::try_from(n).ok())
}

/// `text` with the five characters XML gives a meaning, and a carriage return, written as
/// references. [`check_name`] has refused what no reference can carry.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // A raw one is read back as a line feed.
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

/// Refuses a name `what` that reading the file would not give back as it is: empty, beginning or
/// ending with white space (the reader trims a value), or holding a character no XML 1.0 document
/// can carry, even as a reference.
fn check_name(name: &str, what: &dyn Fn() -> String) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!(
            "{} has an empty name, which a file cannot hold",
            what()
        ));
    }
    if name.trim() != name {
        return Err(format!(
            "the name {name:?} of {} begins or ends with white space, which reading drops",
            what()
        ));
    }
    if let Some(c) = name.chars().find(|&c| {
        (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{fffe}' | '\u{ffff}')
    }) {
        return Err(format!(
            "the name {name:?} of {} holds {c:?}, which an XML file cannot carry",
            what()
        ));
    }
    Ok(())
}

/// Refuses what [`write()`] could not write so that reading it gives `table` back.
fn check(table: &LayerTable) -> Result<(), String> {
    if table.tabs.is_empty() {
        return Err("a table of no tabs: a file holds at least one".to_string());
    }
    for (i, tab) in table.tabs.iter().enumerate() {
        if let Some(name) = &tab.name {
            check_name(name, &|| format!("tab {i}"))?;
        }
        // Depth first with a stack of its own: the depth is the caller's.
        let mut stack: Vec<(&Node, usize)> = tab.nodes.iter().map(|n| (n, 1)).collect();
        while let Some((node, depth)) = stack.pop() {
            // The reader takes a top entry and MAX_GROUP_DEPTH levels of members under it.
            if depth > MAX_GROUP_DEPTH + 1 {
                return Err(format!(
                    "groups are nested more than {MAX_GROUP_DEPTH} levels deep"
                ));
            }
            if let Some(name) = &node.look.name {
                check_name(name, &|| format!("an entry of tab {i}"))?;
            }
            stack.extend(node.members.iter().map(|m| (m, depth + 1)));
        }
    }
    let orders = |what: &str, orders: &mut dyn Iterator<Item = u32>| {
        let mut last = None;
        for o in orders {
            if last.is_some_and(|l| l >= o) {
                return Err(format!(
                    "the file's own {what} are not in order of their orders, each once"
                ));
            }
            last = Some(o);
        }
        Ok(())
    };
    orders("stipples", &mut table.stipples.iter().map(|s| s.order))?;
    orders("line styles", &mut table.lines.iter().map(|s| s.order))?;
    for s in &table.stipples {
        if let Some(name) = &s.name {
            check_name(name, &|| format!("stipple {}", s.order))?;
        }
    }
    for l in &table.lines {
        if let Some(name) = &l.name {
            check_name(name, &|| format!("line style {}", l.order))?;
        }
    }
    Ok(())
}

/// `table` as a layer properties file, as described in the module documentation: the root is
/// `layer-properties` for a table of one tab and `layer-properties-tabs` otherwise. The file's
/// own patterns are written in the first tab. A table reading the text would not give back is
/// refused, saying why.
pub fn write(table: &LayerTable) -> Result<String, String> {
    check(table)?;
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    let tabbed = table.tabs.len() > 1;
    if tabbed {
        out.push_str("<layer-properties-tabs>\n");
    }
    let pad = if tabbed { " " } else { "" };
    for (i, tab) in table.tabs.iter().enumerate() {
        let _ = writeln!(out, "{pad}<layer-properties>");
        for node in &tab.nodes {
            write_node(&mut out, node, "properties", &format!("{pad} "));
        }
        if i == 0 {
            for s in &table.stipples {
                let _ = writeln!(out, "{pad} <custom-dither-pattern>");
                let _ = writeln!(out, "{pad}  <pattern>");
                for line in s.stipple.to_text() {
                    let _ = writeln!(out, "{pad}   <line>{line}</line>");
                }
                let _ = writeln!(out, "{pad}  </pattern>");
                let _ = writeln!(out, "{pad}  <order>{}</order>", s.order);
                if let Some(name) = &s.name {
                    let _ = writeln!(out, "{pad}  <name>{}</name>", escape(name));
                }
                let _ = writeln!(out, "{pad} </custom-dither-pattern>");
            }
            for l in &table.lines {
                let _ = writeln!(out, "{pad} <custom-line-style>");
                let _ = writeln!(out, "{pad}  <pattern>{}</pattern>", l.line.to_text());
                let _ = writeln!(out, "{pad}  <order>{}</order>", l.order);
                if let Some(name) = &l.name {
                    let _ = writeln!(out, "{pad}  <name>{}</name>", escape(name));
                }
                let _ = writeln!(out, "{pad} </custom-line-style>");
            }
        }
        if let Some(name) = &tab.name {
            let _ = writeln!(out, "{pad} <name>{}</name>", escape(name));
        }
        let _ = writeln!(out, "{pad}</layer-properties>");
    }
    if tabbed {
        out.push_str("</layer-properties-tabs>\n");
    }
    if out.len() as u64 > MAX_BYTES {
        return Err(format!("the table is {}", too_big()));
    }
    // Each XML node takes a byte at least, so only text this long can hold more than the reader
    // takes; that is counted by the parser the reader uses.
    if out.len() >= MAX_NODES as usize {
        let options = ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_NODES,
            ..ParsingOptions::default()
        };
        Document::parse_with_options(&out, options)
            .map_err(|e| format!("the table is more than a layer properties file holds: {e}"))?;
    }
    Ok(out)
}

/// One entry and its members, depth first with a stack of its own.
fn write_node(out: &mut String, node: &Node, tag: &'static str, indent: &str) {
    // `Open` writes an element's look and its members after it; `Close` ends it.
    enum Step<'a> {
        Open(&'a Node, &'static str, String),
        Close(&'static str, String),
    }
    let mut steps = vec![Step::Open(node, tag, indent.to_string())];
    while let Some(step) = steps.pop() {
        match step {
            Step::Close(tag, indent) => {
                let _ = writeln!(out, "{indent}</{tag}>");
            }
            Step::Open(node, tag, indent) => {
                let _ = writeln!(out, "{indent}<{tag}>");
                write_look(out, &node.look, &format!("{indent} "));
                steps.push(Step::Close(tag, indent.clone()));
                for m in node.members.iter().rev() {
                    steps.push(Step::Open(m, "group-members", format!("{indent} ")));
                }
            }
        }
    }
}

fn write_look(out: &mut String, l: &LayerLook, indent: &str) {
    let mut field = |name: &str, value: String| {
        let _ = writeln!(out, "{indent}<{name}>{value}</{name}>");
    };
    if let Some(c) = l.frame {
        field("frame-color", colour_text(c));
    }
    if let Some(c) = l.fill {
        field("fill-color", colour_text(c));
    }
    if let Some(s) = l.stipple {
        field(
            "dither-pattern",
            match s {
                StippleId::Builtin(n) => format!("I{n}"),
                StippleId::Custom(n) => format!("C{n}"),
            },
        );
    }
    if let Some(s) = l.line {
        field(
            "line-style",
            match s {
                LineStyleId::Builtin(n) => format!("I{n}"),
                LineStyleId::Custom(n) => format!("C{n}"),
            },
        );
    }
    if let Some(v) = l.selectable {
        field("valid", v.to_string());
    }
    if let Some(v) = l.visible {
        field("visible", v.to_string());
    }
    if let Some(v) = l.transparent {
        field("transparent", v.to_string());
    }
    if let Some(w) = l.width {
        field("width", w.to_string());
    }
    if let Some(name) = &l.name {
        field("name", escape(name));
    }
    field(
        "source",
        match l.key {
            Some(k) => format!("{}/{}", k.layer, k.datatype),
            None => "*/*".to_string(),
        },
    );
}
