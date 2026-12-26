"""The archive of a release: what its script refuses, and what it puts in it."""

import hashlib
import importlib.util
import os
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

SCRIPT = (
    Path(__file__).resolve().parent.parent / ".claude/skills/release/archive.py"
)
spec = importlib.util.spec_from_file_location("archive", SCRIPT)
archive = importlib.util.module_from_spec(spec)
spec.loader.exec_module(archive)

LUA_H = """#define LUA_VERSION_MAJOR\t"5"
#define LUA_VERSION_MINOR\t"4"
#define LUA_VERSION_NUM\t\t504
#define LUA_VERSION_RELEASE\t"9"
#define LUA_VERSION_RELEASE_NUM\t(LUA_VERSION_NUM * 100 + 9)
"""


class Held(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.where = Path(held.name)

    def refused(self, why, call, *args):
        with self.assertRaisesRegex(archive.Refused, why):
            call(*args)


class TestCommit(Held):
    def setUp(self):
        super().setUp()
        kept = {k: v for k, v in os.environ.items() if k.startswith("GIT_")}
        for name in kept:
            del os.environ[name]
        self.addCleanup(os.environ.update, kept)
        self.root = self.where / "here"
        self.git(self.where, "init", "-q", "--bare", "-b", "main", "origin")
        self.git(self.where, "clone", "-q", "origin", "here")
        self.git(self.root, "commit", "-q", "--allow-empty", "-m", "docs: one")
        self.git(self.root, "push", "-q", "origin", "HEAD:main")

    def git(self, where, *args):
        name = ["-c", "user.name=t", "-c", "user.email=t@t"]
        subprocess.run(
            ["git", *name, *args], cwd=where, check=True, capture_output=True
        )

    def test_the_head_of_main_is_released(self):
        self.assertRegex(archive.commit(self.root), "^[0-9a-f]{40}$")

    def test_a_file_that_is_not_committed_is_refused(self):
        (self.root / "new").write_text("")
        self.refused("not a commit", archive.commit, self.root)

    def test_another_commit_than_the_head_of_main_is_refused(self):
        self.git(self.root, "commit", "-q", "--allow-empty", "-m", "docs: two")
        self.refused("not the head", archive.commit, self.root)


class TestLicences(Held):
    def package(self, name, **files):
        folder = self.where / name
        folder.mkdir()
        for file, text in files.items():
            (folder / file).write_text(text)
        return {
            "id": name,
            "name": name,
            "version": "1.0.0",
            "license": "MIT",
            "manifest_path": str(folder / "Cargo.toml"),
        }

    def test_what_only_the_tests_use_is_not_held(self):
        def needs(name, kind):
            return {"pkg": name, "dep_kinds": [{"kind": kind}]}

        nodes = [
            {"id": "us", "deps": [needs("b", None), needs("test", "dev")]},
            {"id": "b", "deps": [needs("a", "build")]},
            {"id": "a", "deps": []},
            {"id": "test", "deps": []},
        ]
        packages = [{"id": n["id"], "name": n["id"], "version": "1"} for n in nodes]
        metadata = {"resolve": {"root": "us", "nodes": nodes}, "packages": packages}
        names = [package["name"] for package in archive.held(metadata)]
        self.assertEqual(names, ["a", "b"])

    def test_a_text_stands_once_under_the_names_that_share_it(self):
        packages = [
            self.package("a", LICENSE="the same"),
            self.package("b", COPYING="the same"),
        ]
        told = archive.licences(packages, "added")
        self.assertEqual(told.count("the same"), 1)
        self.assertIn("a 1.0.0 (MIT), LICENSE\nb 1.0.0 (MIT), COPYING\n", told)
        self.assertTrue(told.endswith("added"))

    def test_a_package_with_no_licence_is_to_be_added_by_hand(self):
        bare = [self.package("bare")]
        self.refused("bare 1.0.0 holds no licence", archive.licences, bare, "")
        other = "\nbare 1.0.1 (MIT)\n"
        self.refused("bare 1.0.0 holds no licence", archive.licences, bare, other)
        archive.licences(bare, "\nbare 1.0.0 (MIT)\n")

    def test_another_lua_than_the_one_told_is_refused(self):
        lua = [self.package("lua-src", LICENSE="its own")]
        (self.where / "lua-src/lua-5.4.9").mkdir()
        (self.where / "lua-src/lua-5.4.9/lua.h").write_text(LUA_H)
        old = "\nLua 5.4.8 (MIT)\n"
        self.refused("Lua is now 5.4.9", archive.licences, lua, old)
        archive.licences(lua, "\nLua 5.4.9 (MIT)\n")


class TestArchive(Held):
    def test_a_program_that_tells_the_home_or_needs_more_is_refused(self):
        home = str(Path.home()).encode()
        self.refused("a path of this", archive.checked, b"\0" + home + b"/x\0")
        self.refused("needs glibc 2.40", archive.checked, b"GLIBC_2.4\0GLIBC_2.40\0")
        archive.checked(b"GLIBC_2.4\0GLIBC_2.39\0/cargo/x\0")

    def test_the_archive_tells_nothing_of_who_made_it(self):
        folder = self.where / "a-1"
        folder.mkdir()
        (folder / "run").write_text("x")
        (folder / "run").chmod(0o775)
        (folder / "LICENSE").write_text("y")
        made, total = archive.packed(folder, 1000)
        with tarfile.open(made) as held:
            told = {e.name: (e.mode, e.uid, e.uname, e.mtime) for e in held}
        self.assertEqual(told, {
            "a-1": (0o755, 0, "", 1000),
            "a-1/run": (0o755, 0, "", 1000),
            "a-1/LICENSE": (0o644, 0, "", 1000),
        })
        digest = hashlib.sha256(made.read_bytes()).hexdigest()
        self.assertEqual(total.read_text(), f"{digest}  a-1.tar.gz\n")


if __name__ == "__main__":
    unittest.main()
