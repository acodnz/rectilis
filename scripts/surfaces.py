"""Reading a surface out of its source, once, for the checks that compare two of them.

`check-surface-parity.py` holds Python against the C ABI and `check-cli-parity.py` holds the
command line against the libraries, and both have to agree on what the Python surface *is*. Two
copies of these patterns would not stay in step, and the way they would fail is the bad way: a
pattern that matches less than it should reports a clean surface and says nothing. That already
happened once - the first version of the Python parse matched `impl Py...` without requiring
`#[pymethods]` above it, missed most of the methods, and made an early "no gaps" rest on an
incomplete list. So the patterns live here and are read from one place.

Nothing in here knows what either check decides. It reads names, and the tables that say what a
name means stay in the check that owns them.
"""

import re

# What a module-level function is listed under, where a method is listed under its class. The
# module is what a caller types in front of one.
MODULE = "rectilis"


def python_surface(source: str) -> list[tuple[str, str]]:
    """Everything a Python caller can reach, as `(owner, name)` pairs.

    The owner is `MODULE` for the module's own functions and the Rust struct's name for a method,
    which is what a table keyed on the class is keyed on.
    """
    out: list[tuple[str, str]] = []
    # The module's functions, under the name Python callers type rather than the Rust one: a
    # `#[pyo3(name = ...)]` is there because the Rust name was already taken, and the parity is of
    # what a caller can reach. The attributes between `#[pyfunction]` and the `fn` are read as a
    # block rather than matched as one line, because one of them carries a `signature` beside the
    # name and a pattern that wanted the name alone passed over the function in silence.
    for attributes, rust in re.findall(
        r"^#\[pyfunction\]\n((?:#\[.*\]\n)*)fn ([a-z_0-9]+)", source, re.M
    ):
        published = re.search(r'name = "([a-z_0-9]+)"', attributes)
        out.append((MODULE, published.group(1) if published else rust))
    # Only `#[pymethods]` blocks: a plain `impl` beside one holds Rust-internal helpers that no
    # Python caller can reach, so comparing them with another surface would ask for calls nobody
    # wants. Dunders are the language's own protocol rather than a capability.
    for block in re.finditer(
        r"^#\[pymethods\]\nimpl (Py[A-Za-z]+) \{(.*?)^\}", source, re.M | re.S
    ):
        cls, body = block.group(1), block.group(2)
        for method in sorted(set(re.findall(r"^\s{4}fn ([a-z_0-9]+)", body, re.M))):
            if not method.startswith("__"):
                out.append((cls, method))
    return out


def python_class_names(source: str) -> dict[str, str]:
    """The name each class is published under, mapped to the Rust struct behind it.

    `Index` is what a caller types and `PyIndex` is what the method tables are keyed on, so a
    table written in the caller's spelling needs this to be read.
    """
    return {
        published: struct
        for published, struct in re.findall(
            r'^#\[pyclass\([^\n]*name = "([A-Za-z]+)"[^\n]*\)\]\n(?:pub )?struct (Py[A-Za-z]+)',
            source,
            re.M,
        )
    }


def c_entry_points(source: str) -> set[str]:
    """Every function the C ABI exports."""
    return set(re.findall(r'pub (?:unsafe )?extern "C" fn ([a-z_0-9]+)', source))
