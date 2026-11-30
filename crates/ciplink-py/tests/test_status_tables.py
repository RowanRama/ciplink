"""The package's status tables (built from the Rust core) equal the reference driver's Python tables."""

import os
import runpy

import ciplink.cip.status_info as package

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
# the reference module imports nothing, so it runs on its own without loading the reference package
REFERENCE = runpy.run_path(os.path.join(REPO, "tools", "reference", "ciplink_ref", "cip", "status_info.py"))

NAMES = ["EXTERNAL_ACCESS", "STATES", "KEYSWITCH", "STATUS", "SERVICE_STATUS", "EXTEND_CODES", "PCCC_ERROR_CODE",
         "_PRODUCT_TYPES", "PRODUCT_TYPES", "_VENDORS", "VENDORS"]


def test_tables_equal_the_reference():
    for name in NAMES:
        assert getattr(package, name) == REFERENCE[name], name


def test_public_names_equal_the_reference():
    assert {n for n in vars(package) if not n.startswith("_")} == {n for n in REFERENCE if not n.startswith("_")}
