# Test fixtures

Fixtures come only from data with a clear licence, or are generated synthetically in this
repository.

Permitted sources: SkyWater sky130, IHP SG13G2, GF180MCU, Tiny Tapeout public GDS, and OpenROAD
designs. Each fixture added to the repository is listed below with its source, licence and the
date it was obtained.

| Fixture | Source | Licence | Obtained |
| ------- | ------ | ------- | -------- |
| (none committed) | | | |

## External fixtures (downloaded, not committed)

Real designs are fetched by `scripts/fetch-fixtures.sh` into a directory outside the repository;
no downloaded file is ever stored under the repository tree. The directory is `$RECTILIS_FIXTURES_DIR`
if set, otherwise `${XDG_CACHE_HOME:-$HOME/.cache}/rectilis/fixtures` (for example
`~/.cache/rectilis/fixtures`). Each source gets its own subdirectory (`sky130_fd_sc_hd/`, ...). The
script and both Rust tests resolve the directory by the same rule, so setting `RECTILIS_FIXTURES_DIR`
for one sets it for all. The script checks every file against a committed SHA-256 manifest, fails
on a missing file or a mismatch, and skips files already present with the right hash. The
manifests (`fixtures/external-manifest/`) stay in the repository. The files are untrusted data:
they are only read, never executed.

Both variables must be absolute paths: the script and the tests run from different working
directories, so a relative value is rejected by both. The tests use only the files listed in the
manifests, not whatever `.gds` files sit in the directory. `external.rs` warns about and skips a
missing listed file and skips entirely (naming the directory) when none is present. The tests do not check hashes:
they trust `scripts/fetch-fixtures.sh` for content integrity, so re-run it after any manual change
to the cache.

### SkyWater sky130_fd_sc_hd standard cells

| Item | Value |
| ---- | ----- |
| Source repository | https://github.com/google/skywater-pdk-libs-sky130_fd_sc_hd |
| Pinned commit | `ac7fb61f06e6470b94e8afdf7c25268f62fbd7b1` (tip of `main` on 2026-10-18) |
| Files used | `cells/*/*.gds`, downloaded from `https://raw.githubusercontent.com/google/skywater-pdk-libs-sky130_fd_sc_hd/ac7fb61f06e6470b94e8afdf7c25268f62fbd7b1/<path>` |
| Licence | Apache-2.0: https://github.com/google/skywater-pdk-libs-sky130_fd_sc_hd/blob/ac7fb61f06e6470b94e8afdf7c25268f62fbd7b1/LICENSE |
| Downloaded | 2026-10-18 |
| File count | 437 (one single-cell library per file; the repository has no merged library GDS) |
| Total size | 4,220,820 bytes |
| Checksum manifest | [`fixtures/external-manifest/sky130_fd_sc_hd.sha256`](fixtures/external-manifest/sky130_fd_sc_hd.sha256) (per-file SHA-256, committed) |

Used by `crates/rectilis-gds/tests/external.rs` (parse, scan, flatten, throughput).

### efabless caravel_user_project (full-chip user project)

| Item | Value |
| ---- | ----- |
| Source repository | https://github.com/efabless/caravel_user_project |
| Pinned commit | `f534826abc72af4f9d467446b8b82c9471df68da` |
| File used | `gds/user_proj_example.gds`, downloaded from `https://raw.githubusercontent.com/efabless/caravel_user_project/f534826abc72af4f9d467446b8b82c9471df68da/gds/user_proj_example.gds` |
| Licence | Apache-2.0: https://github.com/efabless/caravel_user_project/blob/f534826abc72af4f9d467446b8b82c9471df68da/LICENSE |
| Downloaded | 2026-10-18 |
| Size | 53,389,042 bytes (one file; a real GDSII stream starting with a HEADER record, not a Git LFS pointer) |
| Checksum manifest | [`fixtures/external-manifest/caravel_user_project.sha256`](fixtures/external-manifest/caravel_user_project.sha256) (SHA-256, committed) |

Stored under `<fixtures directory>/caravel_user_project/gds/`. One large file, so the throughput
test reports it separately from the small cells.

### open_pdks sky130 layer properties file

| Item | Value |
| ---- | ----- |
| Source repository | https://github.com/RTimothyEdwards/open_pdks |
| Pinned commit | `c0b74da07d7b98cb322648dc9d940f13334ec910` (tip of `main` on 2026-11-28) |
| File used | the sky130 layer properties file, git blob `ad00629a9b5ad86444a33087b885a35828c78faa`, downloaded from `https://api.github.com/repos/RTimothyEdwards/open_pdks/git/blobs/ad00629a9b5ad86444a33087b885a35828c78faa` (raw) |
| Licence | BSD-2-Clause, copyright 2020 laurentc2, in the licence file beside it (git blob `a5fca4dc5015369b1ed26cc7eef240f58941ba90`); the repository as a whole is Apache-2.0 |
| Downloaded | 2026-11-28 |
| Size | 245,054 bytes: 427 layers in one tab, no groups, 55 stipples and 8 line styles of its own |
| Checksum manifest | [`fixtures/external-manifest/open_pdks_sky130.sha256`](fixtures/external-manifest/open_pdks_sky130.sha256) (SHA-256, committed) |

Stored under `<fixtures directory>/open_pdks_sky130/sky130.lyp`. Fetched by its blob, so the
manifest names it by its content. Used by `crates/rectilis-index/tests/layer_file.rs` (every entry
read and written) and `crates/rectilis-viewer/tests/golden.rs` (a saved view of Caravel drawn by
`rectilis render --view` and by the viewer). Not redistributed: the licence's notice travels with a
copy, and none is made.

## Generated large files (not committed)

`gen-large` (`crates/rectilis-fixtures/src/large.rs`) builds large synthetic OASIS files from a real
GDSII design, normally Caravel above, for the benchmark in `bench/`. Nothing it writes is
committed: the files go to `<fixtures directory>/large/` (or anywhere else outside the
repository), take up to several gigabytes and are deleted after a run. They are derived data, so
they carry the seed's licence (Apache-2.0 for Caravel), and each one holds the file property
`RECTILIS_SYNTHETIC` saying it is generated and not a real design. Results taken from them are
labelled synthetic. The same seed and options always give the same bytes. See
`bench/README.md` for the command lines.

### The M3 set (regenerated when needed, not kept)

The M3 desktop viewer work uses five of these files, all **synthetic** (they carry `RECTILIS_SYNTHETIC`),
under `<fixtures directory>/large-m3/`: `hier-1g.oas` (1,076,956,280 bytes), `flat-1g.oas`
(1,300,420,888), `hier-3g.oas` (3,223,077,340), `hier-10g.oas` (10,738,215,797) and `flat-10g.oas`
(10,847,115,181). Each is made by `gen-large` from Caravel with `--mode hier` or `--mode flat`; the
byte counts let a regenerated file be checked against the one measured. Two more carry
`S_BOUNDING_BOX` on every cell, also **synthetic** (`RECTILIS_SYNTHETIC` is carried over):
`hier-10g-bbox.oas` (10,738,233,427 bytes) and `flat-10g-bbox.oas` (10,847,115,235), made from the
10 GB files by `rectilis rewrite --strict --bounding-boxes`.

They were first kept between runs for the length of M3. With their indexes that came to 99 GB on a
laptop disk, and nothing deleted them, so they were deleted on 2026-11-16. They follow the rule
for every generated large file now: make the ones a run needs, then delete them and their
`.rctidx` when the run is done. Regenerating the two `-bbox` files is the slow part (about 45
minutes to rewrite and 20 to 28 to index, each; see `bench/README.md`), so batch the runs that
need them. A network share is not a place to keep them: a benchmark read from one measures the
network.

## Generated deep hierarchy (not committed)

The `gen-large` files are only two levels deep below their top, too shallow to try the viewer's
depth on. `gen-soc` (`crates/rectilis-fixtures/src/soc.rs`) writes a synthetic OASIS file shaped like
a system on chip, drawn entirely in this repository from a seeded random generator, with no seed
design: a core of clusters of subsystems, each with logic blocks (rows of standard cells over via
stacks), an SRAM (bit cells mirrored four ways, columns, banks) and in every third an analog block
nested eight levels deep, inside a square pad ring. The top is 14 levels deep and branches end at
different depths (a subsystem without the analog block is 7). Every cell carries no
`S_BOUNDING_BOX`. The file carries `RECTILIS_SYNTHETIC`.

```
target/release/gen-soc --out <fixtures directory>/soc/soc-1g.oas --target-bytes 1G [--seed 1]
```

On 2026-10-25 a 1 GiB file (1,074,167,203 bytes, 20,399 cells, a 40.6 mm square) took about 70 s
to write and 7 s to index on a ten-thread laptop; it is kept in `$HOME/.cache/cae/fixtures/soc/`. It
is not committed. `crates/rectilis-index/tests/soc.rs` looks deep into it; without the file those
tests fail, naming it, unless `RECTILIS_SKIP_SOC=1` says to skip them, as CI does.
