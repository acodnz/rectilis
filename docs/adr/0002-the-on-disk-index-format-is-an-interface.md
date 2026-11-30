---
status: accepted
date: 2026-10-25
---

# The on-disk index format is an interface, so the build's tests may read it

An architecture review proposed splitting `build_to` (`crates/rectilis-index/src/build.rs`) into
six phase modules with typed hand-offs, because its tests read the written file through `Header`,
`SectionEntry` and the tile decoder rather than through a phase's output. We keep `build_to` as
one sequence. The persisted index is the product: it is versioned, read by every client, and will
be read by the C ABI and the wheel. A test that asserts on what the file holds sits on that
interface, not past it. The two phases still inline (instances, publish) share their locals to
keep the peak memory of a build where the memory budget says it is; splitting them would need
either copies or a shared context object, and the deletion test gave no gain to pay for that.

Reopen this if a phase needs to be tested without a full source-to-index round trip; until then,
new build behaviour is tested the way the existing 104 tests are.
