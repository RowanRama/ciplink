"""
Read-only S7comm-plus check of a real S7-1500 / S7-1200 with the installed ``ciplink``: connect, CPU info, browse,
read a sample of the tags twice, close.  Nothing is written.  Writes target/hw/<date>_<product>/summary.json (see
hwlib.py) and exits 1 if any step failed.

    python tools/hw/s7plus_readonly.py --address 192.0.2.20 [--sample 50 | --tags A.b C] [--soak 600] [--watch]
"""

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hwlib  # noqa: E402


def model(order_number):
    """the family from an order number: 6ES7 5.. is an S7-1500, 6ES7 2.. an S7-1200"""
    digits = (order_number or "").replace(" ", "")
    return {"5": "S7-1500 CPU", "2": "S7-1200 CPU"}.get(digits[4:5], "S7 CPU")


def sample(tag_list, count):
    """``count`` names spread evenly over the HMI-readable symbols"""
    names = [s["name"] for s in tag_list if s.get("hmi_accessible", True)]
    step = max(1, len(names) // max(1, count))
    return names[::step][:count]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    hwlib.add_common_args(parser)
    parser.add_argument("--sample", type=int, default=50, help="how many browsed tags to read")
    parser.add_argument("--tags", nargs="+", help="read these tags instead of a sample")
    parser.add_argument("--fingerprint", help="the PLC certificate's SHA-256 fingerprint to require")
    args = parser.parse_args(argv)

    from ciplink import S7PlusDriver

    run = hwlib.Run("Siemens S7-1500 / S7-1200", "S7comm-plus (TLS 1.3)")
    plc = S7PlusDriver(args.address, init_tags=False, tls_fingerprint=args.fingerprint)
    device = {"vendor": "Siemens"}
    if run.step("connect", plc.open, check=lambda ok: None if ok else "the PLC refused the connection"):
        info = run.step("cpu_info", plc.get_plc_info) or {}
        device.update(product_name=model(info.get("order_number")), product_code=info.get("order_number"),
                      firmware=info.get("firmware"))
        run.step("browse", plc.refresh_tags)
        run.note(blocks_and_tags=len(plc.tags), types=len(plc.data_types))
        symbols = run.step("tag_list", plc.tag_list) or []
        run.note(symbols=len(symbols))
        names = args.tags or sample(symbols, args.sample)
        read = lambda: plc.read(*names)  # noqa: E731
        run.step("read_sample", read, check=hwlib.check_tags)
        run.note(tags=len(names))
        run.step("read_sample_again", read, check=hwlib.check_tags)
        if args.soak:
            hwlib.soak(run, plc, read, args.soak)
        if args.watch is not None:
            hwlib.watch(run, plc, read, args.watch, args.interval, describe=lambda: f"tags_version {plc.tags_version}")
    run.step("close", plc.close)
    run.write(args.out, device)
    return 0 if run.ok else 1


if __name__ == "__main__":
    sys.exit(main())
