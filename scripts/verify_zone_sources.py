"""Verify the code-only Q1 migration reference without executing research scripts."""
import argparse
import hashlib
import json
from pathlib import Path
from zipfile import ZipFile, ZIP_DEFLATED


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="Original ntrend research workspace")
    parser.add_argument("--snapshot", type=Path, help="New source-only archive, never overwritten")
    args = parser.parse_args()
    root = args.root.resolve(strict=True)
    pins = Path(__file__).with_name("zone_sources.json")
    spec = json.loads(pins.read_bytes())
    sources = {}
    issues = []
    for group in ("manifest", "archived_sources", "observed_upstream"):
        for name, digest in spec[group].items():
            file = (root / name).resolve()
            if not file.is_relative_to(root) or not file.is_file():
                issues.append(f"{group}: missing or outside workspace: {name}")
                continue
            content = file.read_bytes()
            if hashlib.sha256(content).hexdigest() != digest:
                issues.append(f"{group}: SHA-256 mismatch: {name}")
                continue
            sources[name] = content
    if issues:
        raise SystemExit("\n".join(issues))
    if args.snapshot:
        with ZipFile(args.snapshot, "x", compression=ZIP_DEFLATED) as archive:
            archive.write(pins, "zone_sources.json")
            for name, content in sources.items():
                archive.writestr(name, content)
    print(f"{spec['version']} {spec['batch']}: {len(spec['archived_sources'])} archived, "
          f"{len(spec['observed_upstream'])} separately pinned upstream files verified")


if __name__ == "__main__":
    main()
