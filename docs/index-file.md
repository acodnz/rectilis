# The index file

Where rectilis keeps the index it builds for a layout, what the index holds, and how much disk a
build needs while it runs. Built once, read by every client; see the
[README](../README.md) for what the index is for.

## Where the index lives

The index is `<file>.rctidx`, beside the layout, when a fresh one is already there or the
directory is writable. Otherwise it is written to the cache directory: `$RECTILIS_CACHE_DIR` (an
absolute path), else `$XDG_CACHE_HOME`, else `$HOME/.cache`, else `%LOCALAPPDATA%`, under
`rectilis/index/` and named by a hash of the layout's full path. `--index` overrides all of this.

`$RECTILIS_INDEX_DIR`, an absolute path, or `--index-dir` on the command line, keeps every index
in that directory instead, and nothing is written beside a layout or looked for there: an agent
reading layouts in a shared tree or another person's project sets it once. The index is named as
in the cache directory, `<hash>-<file name>.rctidx` with the hash of the layout's full path after
symbolic links are resolved, so two paths to one file share an index and two files do not. The
index records its layout's length, modification time and content hash as it does anywhere else,
so a layout changed since is found stale and rebuilt in the same place. The directory is made if
it is not there. A `$RECTILIS_INDEX_DIR` that is not an absolute path is a usage error
(`invalid_argument`, exit 1) wherever an index would be opened or built, and by `rectilis info`,
which looks for one; nothing is written.

A `<index>.lock` file stays beside each index and is never deleted; it serialises concurrent
builds, so a second `rectilis` waits for the first instead of building the same index twice. The
index is written to a temporary name and renamed into place, so a reader never sees a partial
file. The rename replaces only an index: a file already at the index's path is built over when it
is empty or starts with the six bytes `RCTIDX` that every version of the format starts with, and
anything else - a layout or a list named as `--index` by mistake - is refused with
`invalid_argument` (exit 1) before any lock file is made, and left as it was.

An index is fresh while the layout's length and modification time match the ones recorded. If
the length matches but the time does not, `rectilis` hashes the whole layout (xxh3-128) and reuses
the index only when the hash matches too, so a file edited in place without changing its size
is caught. A stale, damaged or older-format index is rebuilt (the report's `reason` says why; a damaged
one also warns). A different
format version always rebuilds: the index format has no compatibility promise before 1.0.

Besides the geometry, the index holds each cell's distinct children with how often each is
placed (`stats` is read from these without opening an instance block), a summary of the
placements and area under every R-tree node, a coverage grid per layer for every tile, and for a
tile part of 1,024 shapes or more a finer one (64 x 64, four bits a cell, over the box of its
shapes) per layer.

It also keeps every property the layout carries: the file's own (OASIS, after START), each cell's
and each element's - shapes, texts and instances - with GDSII's numbered attributes stored as the
OASIS standard `S_GDS_PROPERTY`, so either format's can be written to the other. They are in two
sections of their own, read only by a call that asks for them (`Index::properties`, Python
`Index.properties`, `rectilis_properties` in C), so a query that does not pays nothing for them.
A shape, text or instance that has properties carries a reference into its cell's: its place
among the cell's elements in source order.

The design target is an index of at most the source size plus 16 bytes per instance record
(plus 64 KiB), with geometry and tables together at or below the source size. One case is known
to miss it: a file of very many tiny cells, where the per-cell layer-count records alone exceed
the source (an `#[ignore]`d test in `crates/rectilis-cli/tests/large.rs` pins it).

## Disk space a build needs

A build works in a directory beside the index (`<index>.tmp.<host>.<pid>.<n>.work`, removed when
the build ends or fails) and then writes the index. The work files are kept compact (instance
records and tile records are DEFLATEd, the tile records as differences between vertices) and are
deleted as soon as the build has read them for the last time; the index file is assembled from
the section files by moving them in tail first, so the data is on disk twice only a chunk at a
time. The disk the build holds at once (work files plus the part of the index written so far,
`work_peak_bytes` in the report) stays, on files like the benchmark files, within

    peak <= index size + source size

which is measured and pinned by a test, not proved: when the source is much smaller than its index
(a highly regular file), the peak can reach about twice the index, and `max(index + source,
2 x index)` covers every fixture in the test (an observed figure).

That peak is the free disk a build needs besides the source. Measured on 1 GiB synthetic files it
was 1.39 x the source for a hierarchical file (index 1.38 x) and 1.32 x for a flat one (index 0.95
x). Measured on the 10 GB files it was 14.9 GB (hierarchical, 1.39 x the source) and 14.2 GB
(flat, 1.31 x), against bounds (index + source) of about 25.6 GB and about 21.2 GB. To check a build's disk
yourself, sample the allocated blocks of the work directory and the temporary index (`st_blocks`, or `du`
without `-A`), never file lengths: the temporary index is written tail first and is sparse, so its length
runs ahead of what it holds and a sum of lengths overstates the disk by about the size of the tile data. The index can be larger than 1.4 x the source (a file of very many tiny
cells), and the bound moves with it. The measurements, and the state before this bound (2.4 x and
5.6 x the source past the index), are in
[bench/README.md](../bench/README.md#temporary-disk-of-an-index-build).

The size of the index itself (source plus 16 bytes per instance and a few hundred per cell) assumes
that labels repeat, as pin and net names do: each distinct label of a tiled cell is stored once in
the index's string table, uncompressed. A file of millions of distinct labels can exceed the
bound; 3 million distinct labels in one cell of a strict OASIS file give an index of 2.44 x the
source, because the strings themselves are needed. Compressing the string table, or storing
label bytes inside the tiles, is a follow-up (it changes the format).

On Windows the tail-first move writes past the end of the index file. The temporary index is marked
sparse (`FSCTL_SET_SPARSE`) first, so the gap is not allocated. Only if the file system refuses (FAT,
some network shares) does the peak rise, by up to one section (the largest is about the size of the
tile data). The code compiles for the Windows target but has not been run on Windows.
