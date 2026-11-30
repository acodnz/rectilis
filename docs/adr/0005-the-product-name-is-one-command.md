# 0005 — The product name is one command, not one constant

2026-11-23

The name reaches far more of this repository than a constant could hold: ten crate directories,
the `rectilis` and `rectilis-view` commands, 132 exported C symbols, the `RECTILIS_*` environment
variables, the Python module, the glyph font's internal names, the index file's extension and the
magic in its first eight bytes. Three of those layers are literal by construction and cannot be
made otherwise: Cargo resolves a crate by the name written in `Cargo.toml`, `use rectilis_index::`
is the language and not a string, and an exported C symbol's name *is* the ABI — a macro could
build it from a prefix, but the linker still needs the literal, and a reader could no longer grep
for the symbol they are calling. The same argument applies to the environment variables: making
`RECTILIS_COUNT_HEAP` out of a prefix and a suffix would mean no one could find where it is read.

So the name is not centralised into a constant. It is centralised into **one record and one
command**. `brand.toml` holds the name and the three-letter index tag, and nothing else; the
extension `rctidx` and the magic `RCTIDX` are derived from the tag. `scripts/rename-brand.py
NEW_NAME NEW_TAG` performs the whole change — crate directories, file names, every occurrence in
every tracked text file, the glyph font, the committed index seeds — and rewrites `brand.toml`
last. `crates/rectilis-cli/tests/brand.rs` then fails if the crate directories, the command's
name, `format::MAGIC` or `format::EXTENSION` disagree with that file, so the record cannot quietly
go stale and a half-finished rename cannot pass the gate.

The cost of a rename is therefore one command and one review of its diff, whatever the occurrence
count grows to. What it is *not* free of is anything already published under the old name: a name
on crates.io can never be deleted or reused, a released index file carries the old magic in its
bytes, and a compiled caller is bound to the old C symbols. The index format carries no
compatibility promise before 1.0 and an index of another version is rebuilt rather than read, so
only the first publish to a registry makes the name permanent. That is the deadline for the name,
not the first push to a public host.
