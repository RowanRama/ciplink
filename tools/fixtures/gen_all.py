"""Runs every tools/fixtures/gen_*.py, then `cargo fmt --all` for the generated .rs files.

Each generator runs in its own interpreter (each loads the reference driver as ``ciplink``).  Run it from any
directory in an environment without the Rust-backed package, e.g.
``uv run --no-project --isolated --python 3.12 --with pytest python tools/fixtures/gen_all.py``; then
``git diff --text --exit-code crates/ciplink/tests/fixtures crates/ciplink/src`` shows whether anything changed.
"""

import glob
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))


def main():
    for script in sorted(glob.glob(os.path.join(HERE, "gen_*.py"))):
        if os.path.basename(script) != "gen_all.py":
            print("==", os.path.relpath(script, ROOT), flush=True)
            subprocess.run([sys.executable, script], cwd=ROOT, check=True)
    subprocess.run(["cargo", "fmt", "--all"], cwd=ROOT, check=True)


if __name__ == "__main__":
    main()
