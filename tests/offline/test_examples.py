"""Every example script compiles (the examples are not run: most need a controller)."""

import glob
import os
import py_compile

import pytest

EXAMPLES = sorted(glob.glob(os.path.join(os.path.dirname(__file__), "..", "..", "examples", "*.py")))


def test_examples_found():
    assert EXAMPLES


@pytest.mark.parametrize("path", EXAMPLES, ids=os.path.basename)
def test_example_compiles(path, tmp_path):
    py_compile.compile(path, cfile=str(tmp_path / "example.pyc"), doraise=True)
