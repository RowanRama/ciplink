# -*- coding: utf-8 -*-
#
# Copyright (c) 2021 Ian Ottoway <ian@ottoway.dev>
# Copyright (c) 2014 Agostino Ruscito <ruscito@gmail.com>
#
# Permission is hereby granted, free of charge, to any person obtaining a copy
# of this software and associated documentation files (the "Software"), to deal
# in the Software without restriction, including without limitation the rights
# to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
# copies of the Software, and to permit persons to whom the Software is
# furnished to do so, subject to the following conditions:
#
# The above copyright notice and this permission notice shall be included in all
# copies or substantial portions of the Software.
#
# THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
# IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
# FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
# AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
# LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
# OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
# SOFTWARE.
#


"""
CIP status and identity lookup tables (status texts, vendors, product types...).

The tables live in the Rust core (generated from the reference driver's tables); these dicts are built from them.
"""

from .._core import status_tables as _status_tables


def _nested(rows):
    table = {}
    for (outer, inner), text in rows:
        table.setdefault(outer, {})[inner] = text
    return table


_tables = _status_tables()

EXTERNAL_ACCESS = dict(_tables["external_access"])

# States defined in CIP Spec Vol 1, chapter 5, Identity Object
STATES = dict(_tables["states"])

# From Rockwell KB Article #28917
KEYSWITCH = _nested(_tables["keyswitch"])

#: EtherNet/IP encapsulation status codes, returned in the encapsulation header
STATUS = dict(_tables["encap_status"])

#: CIP general status codes (Rockwell Automation 1756-RM003)
SERVICE_STATUS = dict(_tables["service_status"])

#: extended status texts by general status, then first extended status word
EXTEND_CODES = _nested(_tables["extend_codes"])

PCCC_ERROR_CODE = dict(_tables["pccc_error"])

_PRODUCT_TYPES = dict(_tables["product_types"])

#: product type names by code, and codes by name
PRODUCT_TYPES = {
    **_PRODUCT_TYPES,
    **{v: k for k, v in _PRODUCT_TYPES.items()},
}

_VENDORS = dict(_tables["vendors"])

#: vendor names by id, and ids by name
VENDORS = {
    **_VENDORS,
    **{v: k for k, v in _VENDORS.items()},
}

del _tables
