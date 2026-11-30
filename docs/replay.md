# Sessions and replay

A session is a run of the command line written down, one call a line, so that it can be run again
and shown to give the same bytes. An agent that took twenty commands to reach an answer hands over
the session, and an engineer replays it; a bug report is a session and the files it read, and
replaying it is how the bug is seen.

## Recording

Set `RECTILIS_RECORD` to the session's path, and every call of `rectilis` after it is appended to
the session when it ends:

```
export RECTILIS_RECORD=$PWD/session.jsonl
rectilis info chip.gds --json
rectilis view chip.gds --at VDD --pick 2 --out vdd.json
rectilis render --view vdd.json --png vdd.png
unset RECTILIS_RECORD
```

Nothing about how a command is typed changes, and nothing it prints or writes: `rectilis` runs
itself again without the variable and passes the output through, so the session holds exactly the
bytes the caller got. Calls made at once each wait for the one before on a lock,
`.<session name>.lock` beside the session, so no two lines are ever interleaved. A `replay` is not
recorded, nor a call whose arguments are not UTF-8 or whose folder cannot be read, nor one whose
output was cut off because what read it stopped, as `head` does; each of those says why on
stderr. That call still meets the closed pipe and ends as it would unrecorded, and a call ended
by a signal exits as a shell reports it, 128 and the signal's number.

Keep the session in the folder the calls run in, or a folder above it. A file is named relative to
the session's folder when it is under it, which is what lets the folder be moved or sent whole, and
replay runs a call only where it can write the same names in a fresh folder.

## The session

One JSON object a line, each a call. The schema is [schema/session-v1.json](schema/session-v1.json).

```json
{
  "rectilis_session": 1,
  "args": ["render", "--view", "vdd.json", "--png", "vdd.png", "--json"],
  "cwd": ".",
  "env": { "RECTILIS_INDEX_DIR": "/home/me/.rectilis-index" },
  "reads": [
    { "path": "chip.gds", "length": 53389042,
      "content_hash": "xxh3-128-chunked:3364c6c1232bfb126399b632644e4d7c", "indexed": true },
    { "path": "vdd.json", "length": 287,
      "content_hash": "xxh3-128-chunked:9a0700418156351bf63b0b6a2f7f1278" }
  ],
  "exit": 0,
  "stdout": { "length": 2203, "content_hash": "xxh3-128-chunked:4565001925bc7ef28704def1103a7efd" },
  "excluded": [
    { "field": "elapsed_ms", "why": "timing" },
    { "field": "phase_ms", "why": "timing" },
    { "field": "peak_rss_bytes", "why": "machine" }
  ],
  "writes": [
    { "path": "vdd.png", "length": 5120,
      "content_hash": "xxh3-128-chunked:e23914c19595f5d0b3c48df20c1a348c" }
  ]
}
```

A line is one line, so a session is appended to without being read, and every line carries the
version, so two sessions put one after the other are one session. A call cut off as its line was
written, by a crash or a full disk, loses only itself: the next call recorded starts a line of its
own. Replay refuses a session with a line that is not a call and names the line, rather than
replaying the others, so a replay that passed ran every call the session holds; delete the line to
replay the rest.

- `args` are the arguments after the program's name, as they were given; `cwd` is the folder they
  ran in, relative to the session's folder (`.` for the folder itself) or a full path when it is
  not under it.
- `env` holds the variables a command reads that were set: `RECTILIS_INDEX_DIR` and
  `RECTILIS_CACHE_DIR`.
- `reads` and `writes` name each file by `path`, with its `length` and `content_hash`, the hash a
  [view document](view.md) names its layout by. A file the call named that was not there has no
  length and no hash. `reads` is the file as it was before the call - every layout and input the
  arguments name, and the layouts a view document names - and `writes` as it was after, a folder
  `render --views` wrote into being every file in it. `indexed` marks a layout whose index was
  there and fresh before the call.
- `exit` is the exit code, `null` when the process was ended by a signal.
- `stdout` is what was printed, by `length` and `content_hash`, without the fields `excluded` names.

## What is compared, and what is not

Everything a command prints and writes is compared to the byte, except fields that differ between
two runs of the same call whatever the inputs are. Each is left out of `stdout` before it is
hashed, and the call lists the ones it left out, so the session itself says what it does not
claim:

| Field | Why | Where |
|---|---|---|
| `elapsed_ms`, `phase_ms`, `seconds` | `timing`: a duration measured on the run | any report, at any depth |
| `peak_rss_bytes`, `rss_anon_bytes` | `machine`: the memory of this process on this computer | any report, at any depth |
| `threads` | `machine`: the threads the index was built with, one per core by default | `index` |
| `index_path` | `cache`: where this computer keeps the index | `index` |
| `index.built_at`, `index.path` | `cache`: when and where the index was built | `info` |
| `$SESSION` | `folder`: the session's folder written as a full path, compared as `$SESSION` | anywhere in stdout |

These were found by recording a session of every command on a real layout and replaying it.

A report printed as JSON loses each field's bytes and the comma that kept it apart from the next,
and nothing else: every other byte is compared as it was printed, the order of the keys, the
spacing and a number of any size included. A field named for any report is left out wherever an
object has a key of that name, a key in a map of names taken from the layout as well.

A report printed as text loses each line whose dotted name has the field as one of its parts. On a
line that prints an object as `name=value` pairs, a field loses only its own pair: a timing or a
memory field only where its value is a number, and `info`'s `index.built_at` and `index.path` on
its `index` line, a value running to the next ` key=`. Text does not say where a value printed on
such a line ends, so a name in the layout that itself holds ` elapsed_ms=12` loses those bytes
too; `--json` is compared with no such exception.

The index itself is a cache and is not a file a session carries: replay builds its own in a temporary
folder, and builds the index of a layout marked `indexed` before the call, so that `index` and
`info` find it there as the recorded call did.

## Replaying

```
rectilis replay session.jsonl --json
rectilis replay session.jsonl --out replayed
```

Every call runs again in a fresh folder laid out as the session's folder is: `--out`, which must
be empty or not there, or a temporary folder removed afterwards. A file a call reads is copied
there from the session's folder unless an earlier call of the session wrote it, and what a call
writes lands there, so nothing recorded is written over and a later call reads what the earlier
one wrote in this run. Each copy is a file of its own, never a link: a symbolic link in the
session's folder is read through, and a name a call writes reaches only the copy, however it is
spelled on a file system that ignores case. On APFS the copy is a clone, which takes a fraction
of a millisecond for a layout of 50 MB, no longer than a link. `--out` keeps it all to look at.

Before a call runs, each file it read is checked against its `content_hash`. A file that changed
is reported as `input_changed` with the hash recorded and the hash found, and the call is not run:
its output would differ because its input did, which is not the question. A call that ran is
`reproduced` when its exit code, its stdout and every file it wrote are the same bytes, and
`differs` otherwise, with each that was not. A call that ran outside the session's folder, or that
writes a file or an index (`--index`, `--index-dir`) named by its full path or outside the folder,
is `not_replayable`, since replaying it would write over what it recorded; so is a `replay`, which
recording never writes and which makes folders of its own outside the session's. A call's
`RECTILIS_INDEX_DIR` is replay's own index folder when the session gives it as a full path or
empty, since an empty one would put an index beside a layout named by its full path. A session
with a path that climbs out of its folder by `..`, which recording never writes, is refused whole.

The report gives the number of calls and of those that reproduced, every call's status, and
`first_difference`, the first call that did not reproduce, whole:

```json
{
  "session": "session.jsonl",
  "out": null,
  "calls": 14,
  "reproduced": 13,
  "first_difference": {
    "call": 11,
    "args": ["diff", "a.gds", "b.gds", "--json", "--quiet", "--findings", "d.jsonl"],
    "status": "input_changed",
    "differences": [
      { "what": "read", "path": "b.gds",
        "recorded": { "length": 53408770, "content_hash": "xxh3-128-chunked:f6c85553bb2d1f099f817ea975b28493" },
        "found": { "length": 52135716, "content_hash": "xxh3-128-chunked:52df78d04504be91ac578fcd03aeb91e" } }
    ]
  },
  "results": [{ "call": 1, "args": ["info", "a.gds", "--json"], "status": "reproduced" }]
}
```

A difference is `{"what": "exit"}`, `{"what": "stdout"}` or `{"what": "written", "path": ...}`,
each with `recorded` and `replayed`. Exit 0 says every call reproduced and 4, the verdict, that one
did not; a session that cannot be read is `invalid_input`, exit 2, with the line named.
