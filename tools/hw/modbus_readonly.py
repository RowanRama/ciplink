"""
Read-only Modbus check of a real device with the installed ``ciplink``: connect, device identification (FC43, if
the device has it), read the register ranges given on the command line twice, close.  Nothing is written.  Writes
target/hw/<date>_<product>/summary.json (see hwlib.py) and exits 1 if any step failed.

Ranges are plain addresses (0-based, see the Modbus guide): ``hr0{10}`` holding registers 0-9, ``ir5:int32``,
``co0{16}``, ``di7@3``.

    python tools/hw/modbus_readonly.py --address tcp://192.0.2.30 --read hr0{10} ir0{4} [--soak 600] [--watch]
"""

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hwlib  # noqa: E402


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    hwlib.add_common_args(parser)
    parser.add_argument("--read", nargs="+", required=True, metavar="RANGE", help="plain addresses to read")
    parser.add_argument("--model", help="the product name to file the run under if the device has no FC43")
    args = parser.parse_args(argv)

    from ciplink import ModbusDriver, ResponseError

    run = hwlib.Run("Modbus", "Modbus TCP" if args.address.startswith("tcp://") else "Modbus RTU")
    plc = ModbusDriver(args.address)

    def identity():
        try:
            return plc.device_info()
        except ResponseError as err:  # FC43 is optional: an exception reply means the device has none
            return {"note": f"no device identification: {err}"}

    device = {"product_name": args.model}
    if run.step("connect", plc.open):
        info = run.step("identity", identity) or {}
        device.update(vendor=info.get("vendor_name"), product_code=info.get("product_code"),
                      firmware=info.get("revision"))
        device["product_name"] = args.model or info.get("product_name") or info.get("model_name")
        read = lambda: plc.read(*args.read)  # noqa: E731
        run.step("read_ranges", read, check=hwlib.check_tags)
        run.note(ranges=len(args.read))
        run.step("read_ranges_again", read, check=hwlib.check_tags)
        if args.soak:
            hwlib.soak(run, plc, read, args.soak)
        if args.watch is not None:
            hwlib.watch(run, plc, read, args.watch, args.interval)
    run.step("close", plc.close)
    run.write(args.out, device)
    return 0 if run.ok else 1


if __name__ == "__main__":
    sys.exit(main())
