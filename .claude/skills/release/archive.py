"""Build the archive of a release from `main`: the program, its licence, those of the
code it holds, and a sum. Whatever is not as a release needs it is refused, with the
reason.

    python3 .claude/skills/release/archive.py <a new folder>
"""

import hashlib
import json
import os
import re
import subprocess
import sys
import tarfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent.parent
TARGET = "x86_64-unknown-linux-gnu"
# The notes of a release say that this one is enough.
GLIBC = (2, 39)
LINE = "=" * 80
LICENCE = re.compile("LICEN|COPYING|NOTICE", re.IGNORECASE)


class Refused(Exception):
    pass


def said(*command, cwd=ROOT, **more):
    done = subprocess.run(command, cwd=cwd, capture_output=True, text=True, **more)
    if done.returncode:
        raise Refused(f"{' '.join(map(str, command))}: {done.stderr.strip()}")
    return done.stdout


def commit(root):
    """The commit that is released: what is on disk, and what `main` is on GitHub."""
    if said("git", "status", "--porcelain", cwd=root):
        raise Refused("the working tree is not a commit")
    said("git", "fetch", "-q", "origin", "main", cwd=root)
    here = said("git", "rev-parse", "HEAD", cwd=root).strip()
    if here != said("git", "rev-parse", "origin/main", cwd=root).strip():
        raise Refused("this commit is not the head of origin/main")
    return here


def held(metadata):
    """The packages whose code the program holds, without itself, by name."""
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    root = metadata["resolve"]["root"]
    seen, left = set(), [root]
    while left:
        package = left.pop()
        if package not in seen:
            seen.add(package)
            left += [
                needed["pkg"]
                for needed in nodes[package]["deps"]
                if any(kind["kind"] != "dev" for kind in needed["dep_kinds"])
            ]
    packages = [p for p in metadata["packages"] if p["id"] in seen - {root}]
    return sorted(packages, key=lambda package: (package["name"], package["version"]))


def licences(packages, added):
    """The licences of these packages, each text once, then those added by hand."""
    texts = {}
    for package in packages:
        name = f"{package['name']} {package['version']}"
        folder = Path(package["manifest_path"]).parent
        files = [
            file
            for file in [*sorted(folder.glob("*")), *sorted(folder.glob("lua-5.4*/*"))]
            if file.is_file() and LICENCE.search(file.name)
        ]
        # The licence of Lua is in none of its files with such a name.
        for source in folder.glob("lua-5.4*/lua.h"):
            number = r'define LUA_VERSION_[MR]\w+\s+"(\d+)"'
            lua = ".".join(re.findall(number, source.read_text()))
            if f"\nLua {lua} (" not in added:
                raise Refused(f"Lua is now {lua}: say so in licences.txt")
        if not files and f"\n{name} (" not in added:
            raise Refused(f"{name} holds no licence: add it to licences.txt")
        for file in files:
            text = file.read_text(errors="replace").strip()
            told = f"{name} ({package['license']}), {file.name}"
            texts.setdefault(text, []).append(told)
    parts = ["The program hatarigato holds code of the projects below, each under its "
             "licence.\n\n"]
    for text, names in texts.items():
        parts.append("\n".join([LINE, *names, LINE, "", text, "", ""]))
    return "".join(parts) + added


def checked(program):
    """Refuse a program that tells a path of this computer, or needs a newer glibc."""
    if str(Path.home()).encode() + b"/" in program:
        raise Refused("the program holds a path of this computer")
    for found in re.findall(rb"GLIBC_(\d+)\.(\d+)", program):
        if tuple(map(int, found)) > GLIBC:
            raise Refused(f"the program needs glibc {b'.'.join(found).decode()}")


def version(program):
    """What the program says that it is, once started as an MCP client starts it."""
    hello = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "release", "version": "1"},
        },
    }
    told = said(program, input=json.dumps(hello) + "\n", timeout=30)
    return json.loads(told.splitlines()[0])["result"]["serverInfo"]["version"]


def packed(folder, date):
    """The archive of a folder, that tells nothing of who made it, and its sum."""

    def plain(entry):
        entry.uid = entry.gid = 0
        entry.uname = entry.gname = ""
        entry.mtime = date
        entry.mode = 0o755 if entry.isdir() or entry.mode & 0o100 else 0o644
        return entry

    archive = folder.with_name(folder.name + ".tar.gz")
    with tarfile.open(archive, "w:gz") as made:
        made.add(folder, folder.name, filter=plain)
    told = hashlib.sha256(archive.read_bytes()).hexdigest()
    total = archive.with_name(archive.name + ".sha256")
    total.write_text(f"{told}  {archive.name}\n")
    return archive, total


def main(out):
    released = commit(ROOT)
    out = Path(out).resolve()
    if out.is_relative_to(ROOT):
        raise Refused(f"{out}: in the repository")
    out.mkdir(parents=True)
    added = (HERE / "licences.txt").read_text()
    asked = ["--format-version", "1", "--locked", "--filter-platform", TARGET]
    metadata = json.loads(said("cargo", "metadata", *asked))
    [name] = [
        p["version"]
        for p in metadata["packages"]
        if p["id"] == metadata["resolve"]["root"]
    ]
    home = Path.home()
    flags = [
        f"--remap-path-prefix={home}/.cargo=/cargo",
        f"--remap-path-prefix={home}/.rustup=/rustup",
        f"--remap-path-prefix={ROOT}=/hatarigato",
        "-C strip=symbols",
    ]
    env = {**os.environ, "RUSTFLAGS": " ".join(flags)}
    target = ["--target-dir", str(out / "target")]
    said("cargo", "build", "--release", "--locked", *target, env=env)
    program = (out / "target/release/hatarigato").read_bytes()
    checked(program)

    folder = out / f"hatarigato-{name}-x86_64-linux"
    folder.mkdir()
    (folder / "hatarigato").write_bytes(program)
    (folder / "hatarigato").chmod(0o755)
    (folder / "LICENSE").write_bytes((ROOT / "LICENSE").read_bytes())
    (folder / "THIRD-PARTY-LICENSES").write_text(licences(held(metadata), added))
    told = version(folder / "hatarigato")
    if told != name:
        raise Refused(f"the program says that it is {told}, and not {name}")
    date = int(said("git", "log", "-1", "--format=%ct"))
    print(f"commit {released}", *packed(folder, date), sep="\n")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    try:
        main(sys.argv[1])
    except (Refused, FileExistsError, subprocess.TimeoutExpired) as why:
        sys.exit(f"refused: {why}")
