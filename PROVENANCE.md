# Provenance

## Sources

Every source actually used, with the date it was used. A source not listed here was not used.

The documents named below describe file formats. This repository implements those formats and
reproduces no part of the documents that describe them: no text, table or figure from any SEMI or
Calma document appears in it, and a section reference in the source is a citation, not an excerpt.

- Calma, *GDS II Stream Format Manual*, Release 6.0 (publicly archived). The specification for
  the record lexer, parser, writer and flattener, used throughout 2026-10-18.
- A widely used layout reader, run from 2026-10-18 as a black box in a separate process through
  its documented scripting API, to compare results. Its source was not read and nothing was
  copied from it. Behaviour taken from its observed output:
  - layer and datatype numbers above 32,767 read as unsigned 16-bit values;
  - a BOUNDARY whose points continue over several XY records read as one polygon;
  - XY records longer than 32,767 bytes read with an unsigned record length;
  - absolute magnification and angle flags read as relative, which the index and the OASIS
    conversion also do (the flattener follows the manual).
- gdstk 1.0.2: source not read. The clean-room rules allow reading it (BSL-1.0) for corner cases
  and no task has done so. One behaviour is taken from a file it writes, and the reader cites it in
  three places: it computes the OASIS END validation signature from the first byte of the file,
  magic string included, rather than from the START record (§14.4.2, §14.5.1). That is observable
  from the bytes of its output - compute each candidate signature and see which matches - and the
  draft specification's own sample program in A1-1 does the same thing, so the fact is available
  from the public specification alone.
- SEMI P39-0416 free preview excerpt (12 pages, sections 1 to 13, partial), published by SEMI and
  obtained from them on 2026-10-18. Used only to confirm that the draft's record set and section
  numbering carry into the published standard.
- SkyWater `sky130_fd_sc_hd` standard-cell GDS files (437 files, Apache-2.0), from
  google/skywater-pdk-libs-sky130_fd_sc_hd at commit `ac7fb61f06e6470b94e8afdf7c25268f62fbd7b1`,
  downloaded 2026-10-18. Used as test fixtures only (parse, scan, flatten and the reference comparison);
  nothing is copied into the source tree. Details and checksums: [FIXTURES.md](FIXTURES.md).
- efabless `caravel_user_project` `gds/user_proj_example.gds` (one 53,389,042-byte file,
  Apache-2.0), from efabless/caravel_user_project at commit
  `f534826abc72af4f9d467446b8b82c9471df68da`, downloaded 2026-10-18. Used as a test fixture only
  (parse, scan, flatten and the reference comparison), stored outside the repository; nothing is copied
  into the source tree. Details and checksum: [FIXTURES.md](FIXTURES.md).
- SEMI Draft Document 3626 (2003-04-23, 'OASIS 1.0h'), a pre-publication draft of what became
  SEMI P39, held by the author. The specification for the OASIS reader and writer, used from
  2026-10-18. The section references in the source (`§7`, `§13`, `§14.4.2` and the rest) are
  citations to it. Where the published P39-0416 may have moved since the draft, the difference is
  settled against the observed behaviour of the reference reader above, never against text from
  the published standard.

- The viewer (`rectilis-viewer`, M3, 2026-10-23 to 2026-10-24) adds these dependencies, each
  checked by `scripts/check-licences.py` to have a licence outside GPL, LGPL, AGPL and SSPL:
  `eframe` and `egui` 0.37.0 (MIT OR Apache-2.0; `winit` through them is Apache-2.0), `wgpu`
  30.0.2, `lyon_tessellation` 1.0.23, `roxmltree` 0.21.2, `clap`, `serde`, `serde_json`,
  `xxhash-rust` and `zerocopy` (each MIT or Apache-2.0, or both), and for tests only
  `egui_kittest` 0.37.0 and `png`. Slint was considered and excluded for having no permissive
  licence option.
- Layer properties files (`.lyp`) are read and written from the format's public user-facing
  description only: an XML document of `properties` elements (with `group-members` of the same
  shape, and tabs of them) whose children name the source, the name, the fill and frame colours,
  the stipple and line style, the width and the visible, transparent and valid flags, and the
  file's own stipples and line styles. No other tool's reader or writer was read, and no file
  written by another tool is committed; the test files are written in this repository. The
  built-in stipples beyond solid and hollow, and the built-in line styles, are drawn here. That a
  reference `Cn` names the file's own pattern of order `n + 1` is taken from the sky130 file below,
  whose boundary layers all name `C0`, its pattern of order 1, called blank.
- The sky130 layer properties file that open_pdks ships (one 245,054-byte file, BSD-2-Clause,
  copyright 2020 laurentc2, per the licence file beside it), from RTimothyEdwards/open_pdks at
  commit `c0b74da07d7b98cb322648dc9d940f13334ec910`, fetched by its git blob
  `ad00629a9b5ad86444a33087b885a35828c78faa` on 2026-11-28. Used as a test fixture only (every
  entry read, written and read again; a saved view of Caravel drawn by `render` and the viewer),
  stored outside the repository; nothing is copied into the source tree. Details and checksum:
  [FIXTURES.md](FIXTURES.md).
- No other layout viewer's source was read for the viewer's design, rendering, level of detail
  or controls.
- The report-database XML that an open layout viewer writes for check results is read and written
  (`rectilis_index::results`, from 2026-11-28) from that project's public description of the format
  only: one web page, fetched 2026-11-28 (SHA-256
  `c659b263a847bd37e17789d54fd2c022cca0d0b3e3fe5d4b0756851ba42f45fe` of the page as served), whose
  address is kept in the owner's notes because it names the tool. The page carries no licence
  statement; it is published so that others can read and write the format, and nothing of its text
  or sample is reproduced here. What was taken from it is the element structure (a root of tags,
  categories, cells and items; an item's category path, cell, visited flag, multiplicity, comment,
  tags and values), the category path notation (names joined with dots, a name quoted when it holds
  one), the qualified cell name, the micrometre unit, and the spelling of the box, edge, polygon,
  label, path and text values. The project's public scripting reference for a report value was
  read the same day: it names further kinds of value, an edge pair and a number among them, without
  spelling them, so a value of a kind the page does not spell is kept by its points alone and never
  parsed by a guessed grammar. The tool's source and its own test files were not read, no file it
  wrote is committed, and every test database in this repository is written by hand from the
  description and says so.
- The ASCII results format that the commercial sign-off checkers write is **not** implemented. No
  public description of it was found on 2026-11-28: its description is in the vendor's manual,
  which is licensed to the vendor's customers, and the open viewer's documentation says that it
  reads the format without describing it. A reader written without a description would be a guess
  or a copy, so the format waits until a public description can be cited here.
- `crates/rectilis-viewer/fonts/rectilis-glyphs.ttf` (under 1 KiB) is drawn in this repository by
  `scripts/make-glyph-font.py` from straight lines; it carries the repository's licence. It adds
  the clipboard glyph egui's colour picker draws and egui's bundled fonts lack.

## Declaration

No code, data, documents, rule constants or API designs from the author's former employers were used in this project.

## Exceptions log

Any unavoidable departure from the clean-room rules in [CONTRIBUTING.md](CONTRIBUTING.md) is
recorded here with its date and reason. There are none so far.
