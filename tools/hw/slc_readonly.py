"""
Read-only check of a real SLC 500 or MicroLogix with the installed ``ciplink``: connect, identity, processor type,
read the data table addresses given on the command line twice, close.  Nothing is written.  Writes
target/hw/<date>_<product>/summary.json (see hwlib.py) and exits 1 if any step failed.

    python tools/hw/slc_readonly.py --address 192.0.2.40 --read N7:0{10} F8:0 B3:0 [--soak 600] [--watch]
"""

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hwlib  # noqa: E402


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    hwlib.add_common_args(parser)
    parser.add_argument("--read", nargs="+", required=True, metavar="ADDRESS", help="data table addresses to read")
    args = parser.parse_args(argv)

    from ciplink import SLCDriver

    run = hwlib.Run("SLC 500 / MicroLogix", "EtherNet/IP PCCC")
    plc = SLCDriver(args.address)
    device = {}
    if run.step("connect", plc.open, check=lambda ok: None if ok else "the controller refused the connection"):
        info = run.step("identity", plc.get_identity) or {}
        rev = info.get("revision") or {}
        device.update(vendor=info.get("vendor"), product_name=info.get("product_name"),
                      product_code=info.get("product_code"),
                      firmware=f"{rev['major']}.{rev['minor']}" if rev else None)
        run.step("processor_type", plc.get_processor_type, check=lambda t: None if t else "no processor type")
        read = lambda: plc.read(*args.read)  # noqa: E731
        run.step("read_addresses", read, check=hwlib.check_tags)
        run.note(addresses=len(args.read))
        run.step("read_addresses_again", read, check=hwlib.check_tags)
        if args.soak:
            hwlib.soak(run, plc, read, args.soak)
        if args.watch is not None:
            hwlib.watch(run, plc, read, args.watch, args.interval)
    run.step("close", plc.close)
    run.write(args.out, device)
    return 0 if run.ok else 1


if __name__ == "__main__":
    sys.exit(main())
