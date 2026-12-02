"""Add iptables and its shared libraries to the Linux guest's gen_init_cpio list."""
import re
import subprocess
from pathlib import Path


def add_file(path):
    if path in installed:
        return
    add_directory(path.parent)
    print(f"file {path} {path.resolve(strict=True)} 755 0 0")
    installed.add(path)


def add_directory(path):
    if path == path.parent or path in installed:
        return
    add_directory(path.parent)
    print(f"dir {path} 755 0 0")
    installed.add(path)


# The Debian packages provide an architecture-specific loader and extension folder.
multiarch = subprocess.check_output(["gcc", "-print-multiarch"], text=True).strip()
binary = Path("/usr/sbin/xtables-legacy-multi")
plugins = Path("/usr/lib") / multiarch / "xtables"
installed = set()
files = [binary, *sorted(plugins.glob("*.so"))]
if len(files) == 1:
    raise SystemExit(f"iptables extensions missing from {plugins}")
for path in files:
    add_file(path)
    libraries = subprocess.check_output(["ldd", path], text=True)
    for line in libraries.splitlines():
        if "not found" in line:
            raise SystemExit(line)
        library = re.search(r"(?:=>\s+|^\s*)(/\S+)", line)
        if library:
            add_file(Path(library.group(1)))
for name in ["iptables", "ip6tables"]:
    print(f"slink /usr/sbin/{name} {binary.name} 777 0 0")
