"""
Read-only check of a real OPC UA server with the installed ``ciplink``: connect, the server's build info, browse the
Objects folder, read the NodeIds given on the command line twice, close.  Nothing is written.  Writes
target/hw/<date>_<product>/summary.json (see hwlib.py) and exits 1 if any step failed.

    python tools/hw/opcua_readonly.py --address opc.tcp://192.0.2.60:4840 --read "ns=2;s=Line1.Speed" [--soak 600]
        [--watch] [--security-policy Basic256Sha256 --security-mode SignAndEncrypt] [--username U --password P]
"""

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hwlib  # noqa: E402

# Server.ServerStatus.BuildInfo: ProductName, ManufacturerName, SoftwareVersion, ProductUri
BUILD_INFO = ("i=2261", "i=2263", "i=2264", "i=2262")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    hwlib.add_common_args(parser)
    parser.add_argument("--read", nargs="+", required=True, metavar="NODE_ID", help="NodeIds of variables to read")
    parser.add_argument("--security-policy", default="None")
    parser.add_argument("--security-mode", default="None")
    parser.add_argument("--username")
    parser.add_argument("--password")
    parser.add_argument("--trust-server-certs", action="store_true",
                        help="accept any server certificate (development only; by default it must be in the PKI "
                             "directory's trusted/)")
    args = parser.parse_args(argv)

    from ciplink import OpcUaDriver

    run = hwlib.Run("OPC UA", "OPC UA (opc.tcp)")
    ua = OpcUaDriver(args.address, security_policy=args.security_policy, security_mode=args.security_mode,
                     username=args.username, password=args.password, trust_server_certs=args.trust_server_certs)
    device = {}
    if run.step("connect", ua.open, check=lambda ok: None if ok else "the server refused the session"):
        build = run.step("build_info", lambda: ua.read(*BUILD_INFO), check=hwlib.check_tags) or []
        product, vendor, version, uri = (t.value or None for t in build) if len(build) == 4 else (None,) * 4
        device.update(vendor=vendor, product_name=product, product_code=uri, firmware=version)
        nodes = run.step("browse", lambda: ua.browse("i=85"), check=lambda n: None if n else "nothing under Objects")
        run.note(nodes=len(nodes or []))
        read = lambda: ua.read(*args.read)  # noqa: E731
        run.step("read_nodes", read, check=hwlib.check_tags)
        run.note(nodes=len(args.read))
        run.step("read_nodes_again", read, check=hwlib.check_tags)
        if args.soak:
            hwlib.soak(run, ua, read, args.soak)
        if args.watch is not None:
            hwlib.watch(run, ua, read, args.watch, args.interval)
    run.step("close", ua.close)
    run.write(args.out, device)
    return 0 if run.ok else 1


if __name__ == "__main__":
    sys.exit(main())
