"""Collect license notices from the locked crates used by the app."""

import json
import shutil
import sys
from pathlib import Path

metadata = json.load(sys.stdin)
output = Path(sys.argv[2])
selected = {
    tuple(line.split()[:2])
    for line in Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
}
root = metadata["resolve"]["root"]
packages = [
    package for package in metadata["packages"]
    if (package["name"], f"v{package['version']}") in selected
]
if len(packages) != len(selected):
    raise SystemExit("Could not match all dependencies to locked package metadata.")

output.mkdir(parents=True, exist_ok=True)
index = []
for package in sorted(
    (package for package in packages if package["id"] != root),
    key=lambda package: (package["name"], package["version"]),
):
    name = package["name"]
    version = package["version"]
    source = Path(package["manifest_path"]).resolve().parent
    notices = {
        path
        for pattern in ("LICENSE*", "COPYING*", "COPYRIGHT*", "NOTICE*")
        for path in source.glob(pattern)
        if path.is_file()
    }
    notices.update(path for path in source.glob("LICENSES/**/*") if path.is_file())
    if package["license_file"]:
        notices.add(source / package["license_file"])
    if name == "epaint_default_fonts":
        notices.update(source.glob("fonts/*.txt"))

    terms = package["license"] or package["license_file"] or "See crate source"
    index.append(f"{name} {version}  {terms}")
    for notice in sorted(notices):
        notice = notice.resolve(strict=True)
        relative = notice.relative_to(source)
        destination = output / f"{name}-{version}" / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(notice, destination)

(output / "CRATES.txt").write_text("\n".join(index) + "\n", encoding="utf-8")
