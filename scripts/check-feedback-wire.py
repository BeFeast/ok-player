"""Verify the offline feedback contract against its pinned upstream Git tree."""
import argparse
from pathlib import Path
import subprocess


REVISION = "e336117d003763b3e90571ed8907128c2db5949e"
UPSTREAM = f"{REVISION}:crates/oklabs-feedback-client/wire"
LOCAL = Path(__file__).resolve().parents[1] / "rust/crates/oklabs-feedback-wire"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("okilum", type=Path, help="local Okilum clone")
    options = parser.parse_args()

    def git(*args):
        return subprocess.check_output(["git", "-C", options.okilum, *args])

    names = git("ls-tree", "-rz", "--name-only", UPSTREAM).decode().split("\0")
    expected = set(filter(None, names))
    actual = {p.relative_to(LOCAL).as_posix() for p in LOCAL.rglob("*")
              if p.is_symlink() or not p.is_dir()}
    if expected != actual:
        raise SystemExit(f"Unexpected or missing files: {sorted(expected ^ actual)}")
    for name in sorted(expected):
        path = LOCAL / name
        if path.is_symlink() or path.read_bytes() != git("show", f"{UPSTREAM}/{name}"):
            raise SystemExit(f"Feedback contract differs from {REVISION}: {name}")
    print(f"Verified {len(actual)} feedback contract files against {REVISION}")


if __name__ == "__main__":
    main()
