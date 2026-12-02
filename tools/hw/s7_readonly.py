"""
Read-only classic S7comm check of a real S7-300 / S7-400, or an S7-1200 / S7-1500 with PUT/GET, with the installed
``ciplink``: connect, CPU info and PDU size, read the absolute addresses given on the command line twice, close.
Nothing is written.  Writes target/hw/<date>_<product>/summary.json (see hwlib.py) and exits 1 if any step failed.

    python tools/hw/s7_readonly.py --address 192.0.2.50 --slot 2 --read DB1.DBW0:INT MW10 I0.0 [--soak 600] [--watch]
"""

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hwlib  # noqa: E402


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    hwlib.add_common_args(parser)
    parser.add_argument("--read", nargs="+", required=True, metavar="ADDRESS", help="absolute addresses to read")
    parser.add_argument("--rack", type=int, default=0)
    parser.add_argument("--slot", type=int, default=1, help="2 on an S7-300, 1 on an S7-1200 / S7-1500 (default 1)")
    args = parser.parse_args(argv)

    from ciplink import S7Driver

    run = hwlib.Run("Siemens S7 (classic)", "S7comm (ISO-on-TCP)")
    plc = S7Driver(args.address, rack=args.rack, slot=args.slot)
    device = {"vendor": "Siemens"}
    if run.step("connect", plc.open, check=lambda ok: None if ok else "the CPU refused the connection"):
        # the module type and order number only: never the module, station or serial
        info = run.step("cpu_info", plc.get_plc_info) or {}
        device.update(product_name=info.get("module_type") or "S7 CPU", product_code=info.get("order_number"),
                      firmware=info.get("firmware"))
        run.note(pdu_size=plc.pdu_size)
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
