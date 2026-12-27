"""The hooks that hold the commit rules of CLAUDE.md: what each refuses, what passes."""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HOOKS = Path(__file__).resolve().parent.parent / ".githooks"
# A hook started by git inherits the repository it runs for. These name their own.
ENV = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
GIT = ["git", "-c", "user.name=t", "-c", "user.email=t@t"]
# What git sets for its hooks when no editor will open: -m, -F, --fixup.
NO_EDITOR = {"GIT_EDITOR": ":"}
SCISSORS = "# ------------------------ >8 ------------------------\n"


class Hooks(unittest.TestCase):
    def repo(self, branch, commits=0):
        """A repository of its own, on `branch`, with no hook installed."""
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.git(held.name, "init", "-q", "-b", branch)
        for _ in range(commits):
            self.git(held.name, "commit", "-q", "--allow-empty", "-m", "docs: a commit")
        return Path(held.name)

    def git(self, where, *args):
        subprocess.run([*GIT, *args], cwd=where, check=True, env=ENV)

    def run_hook(self, hook, *args, cwd, env=None, stdin=None):
        return subprocess.run([str(hook), *args], cwd=cwd, input=stdin, text=True,
                              capture_output=True, env={**ENV, **(env or {})})


class TestCommitMsg(Hooks):
    def setUp(self):
        self.where = self.repo("docs/a-change")

    def verdict(self, message, env=None):
        (self.where / "message").write_text(message)
        return self.run_hook(HOOKS / "commit-msg", "message", cwd=self.where,
                             env=env).returncode

    def test_a_title_within_the_rules_passes(self):
        for message in (
            "docs: define the branch workflow\n",
            "feat(session): start Hatari from a floppy image\n\nOne line of why.\n",
            "fixup! fix(screen): refuse a capture in medium resolution\n",
            "fixup! fixup! docs: define the branch workflow\n",
            "docs: " + "x" * 100 + "\n",
            "docs: " + "é" * 100 + "\n",
            "chore: add the hooks\n\n" + "why\n" * 5,
        ):
            for env in (None, NO_EDITOR):
                with self.subTest(message=message, env=env):
                    self.assertEqual(self.verdict(message, env), 0)

    def test_a_title_outside_the_rules_is_refused(self):
        for message in (
            "Updated stuff\n",
            "driver: launch Hatari\n",
            "feat(driver): launch Hatari\n",
            "docs:define the branch workflow\n",
            "docs:  \n",
            "docs: Define the branch workflow\n",
            "docs:  Define the branch workflow\n",
            "docs: Écrire la suite\n",
            "docs: define the branch workflow.\n",
            "docs: define the branch\nworkflow and more\n",
            "docs: " + "x" * 101 + "\n",
            "docs: define the branch workflow\n\n" + "why\n" * 6,
            "docs: define the branch workflow\n\nCo-authored-by: A <a@b.c>\n",
            "squash! docs: define the branch workflow\n",
            "\n",
        ):
            for env in (None, NO_EDITOR):
                with self.subTest(message=message, env=env):
                    self.assertEqual(self.verdict(message, env), 1)

    def test_after_an_editor_it_reads_what_git_will_keep(self):
        for message in (
            "docs: define the branch workflow\n\n" + "# a line git removes\n" * 9,
            "docs: define the branch workflow\n" + SCISSORS + "a line of diff\n" * 9,
            "\n\ndocs: " + "x" * 100 + " \n",
        ):
            with self.subTest(message=message):
                self.assertEqual(self.verdict(message), 0)
        self.assertEqual(self.verdict("docs: define the branch workflow. \n"), 1)

    def test_with_no_editor_a_comment_line_is_kept_and_judged(self):
        for message in (
            "#12 Fixed The Thing.\ndocs: define the branch workflow\n",
            "docs: define the branch workflow\n\n" + "#1 a line git keeps\n" * 6,
            "docs: define the branch workflow\n\n" + SCISSORS
            + "Co-Authored-By: A <a@b.c>\n",
        ):
            with self.subTest(message=message):
                self.assertEqual(self.verdict(message, NO_EDITOR), 1)

    def test_a_merge_keeps_the_title_git_gives_it(self):
        title = "Merge branch 'main' into docs/a-change\n"
        self.assertEqual(self.verdict(title, NO_EDITOR), 1)
        self.git(self.where, "commit", "-q", "--allow-empty", "-m", "docs: a commit")
        # What a merge in progress leaves: the commit being merged, named in this file.
        head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=self.where, check=True,
                              capture_output=True, text=True, env=ENV).stdout
        (self.where / ".git" / "MERGE_HEAD").write_text(head)
        self.assertEqual(self.verdict(title, NO_EDITOR), 0)


class TestNoCommitOnMain(Hooks):
    def test_a_commit_on_main_is_refused(self):
        for hook in ("pre-commit", "pre-merge-commit"):
            with self.subTest(hook=hook):
                done = self.run_hook(HOOKS / hook, cwd=self.repo("main"))
                self.assertEqual(done.returncode, 1)
                self.assertIn("no commit on main", done.stdout)

    def test_a_tag_named_main_does_not_hide_the_branch(self):
        where = self.repo("main", commits=1)
        self.git(where, "tag", "main")
        self.assertEqual(self.run_hook(HOOKS / "pre-commit", cwd=where).returncode, 1)

    def test_a_commit_on_a_branch_passes(self):
        done = self.run_hook(HOOKS / "pre-commit", cwd=self.repo("docs/a-change"))
        self.assertEqual(done.returncode, 0)

    def test_a_detached_head_passes(self):
        where = self.repo("main", commits=1)
        self.git(where, "checkout", "-q", "--detach")
        self.assertEqual(self.run_hook(HOOKS / "pre-commit", cwd=where).returncode, 0)


class TestNoPushToMain(Hooks):
    """`pre-push`, run from a copy in an empty folder.

    Past its refusal the hook runs the gate, which is these tests. In the copy's folder
    the gate has no test to find: it fails at once, on stderr, and never comes back.
    """

    def pushed(self, *refs):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        copy = Path(held.name) / ".githooks" / "pre-push"
        copy.parent.mkdir()
        shutil.copy(HOOKS / "pre-push", copy)
        lines = "".join("refs/heads/x 1111 %s 2222\n" % ref for ref in refs)
        return self.run_hook(copy, "origin", "url", cwd=held.name, stdin=lines)

    def test_a_push_to_main_stops_before_the_gate(self):
        for refs in (["refs/heads/main"], ["refs/heads/docs/a", "refs/heads/main"]):
            with self.subTest(refs=refs):
                done = self.pushed(*refs)
                self.assertEqual(done.returncode, 1)
                self.assertIn("main takes no push", done.stdout)
                self.assertEqual(done.stderr, "")

    def test_any_other_push_reaches_the_gate(self):
        for ref in ("refs/heads/docs/a", "refs/heads/maintenance", "refs/tags/main"):
            with self.subTest(ref=ref):
                done = self.pushed(ref)
                self.assertNotIn("main takes no push", done.stdout)
                self.assertNotEqual(done.stderr, "")


class TestLengths(Hooks):
    """`lengths`: a source file against the limit, and against what it was on main."""

    def verdict(self, before, after):
        """Its answer for files of so many lines, on main and then on the branch."""
        where = self.repo("main", commits=1)
        for files in (before, after):
            for name, lines in files.items():
                (where / name).parent.mkdir(parents=True, exist_ok=True)
                (where / name).write_text("x\n" * lines)
            self.git(where, "add", "-A")
            self.git(where, "commit", "-q", "--allow-empty", "-m", "docs: a commit")
        done = self.run_hook(HOOKS / "lengths", "HEAD^", cwd=where)
        self.assertEqual(done.stderr, "")
        return done.returncode, done.stdout

    def test_a_file_within_the_limit_or_no_longer_than_it_was_passes(self):
        for before, after in (
            ({}, {"src/a.rs": 600, "a b.py": 600}),
            ({"src/a.rs": 700}, {}),
            ({"src/a.rs": 700}, {"src/a.rs": 700}),
            ({"src/a.rs": 700}, {"src/a.rs": 650}),
            ({}, {"src/a/tests.rs": 601, "tests/a.rs": 601, "tests/b/c.py": 601}),
            ({}, {"Cargo.lock": 601, "docs/a.md": 601}),
        ):
            with self.subTest(before=before, after=after):
                self.assertEqual(self.verdict(before, after), (0, ""))

    def test_a_file_that_goes_over_the_limit_is_refused(self):
        for before, after in (
            ({}, {"src/a.rs": 601}),
            ({}, {"a b.py": 601}),
            ({"src/a.rs": 600}, {"src/a.rs": 601}),
            ({}, {"src/contests.rs": 601}),
        ):
            with self.subTest(before=before, after=after):
                code, told = self.verdict(before, after)
                self.assertEqual(code, 1)
                self.assertIn("601 lines, and 600 at most", told)

    def test_a_file_over_the_limit_that_grows_is_refused(self):
        code, told = self.verdict({"src/a.rs": 700}, {"src/a.rs": 701})
        self.assertEqual(code, 1)
        self.assertIn("src/a.rs has 701 lines, and 700 on main", told)

    def test_a_file_that_was_moved_is_compared_with_what_it_was(self):
        for lines, code in ((650, 0), (700, 0), (701, 1)):
            with self.subTest(lines=lines):
                where = self.repo("main")
                text = "".join(f"line {n}\n" for n in range(701))
                (where / "a.rs").write_text("".join(text.splitlines(True)[:700]))
                self.git(where, "add", "-A")
                self.git(where, "commit", "-q", "-m", "docs: a commit")
                self.git(where, "mv", "a.rs", "b c.rs")
                (where / "b c.rs").write_text("".join(text.splitlines(True)[:lines]))
                self.git(where, "commit", "-q", "-a", "-m", "docs: a commit")
                done = self.run_hook(HOOKS / "lengths", "HEAD^", cwd=where)
                self.assertEqual(done.returncode, code, done.stdout)

    def test_the_hook_passes_a_file_that_only_main_made_shorter(self):
        where = self.repo("main")
        shutil.copytree(HOOKS, where / ".githooks")
        (where / "a.rs").write_text("x\n" * 700)
        self.git(where, "add", "-A")
        self.git(where, "commit", "-q", "-m", "docs: a commit")
        self.git(where, "switch", "-q", "-c", "docs/a-change")
        self.git(where, "commit", "-q", "--allow-empty", "-m", "docs: a commit")
        self.git(where, "switch", "-q", "main")
        (where / "a.rs").write_text("x\n" * 650)
        self.git(where, "commit", "-q", "-a", "-m", "docs: a commit")
        self.git(where, "update-ref", "refs/remotes/origin/main", "main")
        self.git(where, "switch", "-q", "docs/a-change")
        ref = "refs/heads/x 1111 refs/heads/x 2222\n"
        done = self.run_hook(where / ".githooks/pre-push", cwd=where, stdin=ref)
        self.assertNotIn("RED", done.stdout)
        # It went on to the gate, which has no test to find here.
        self.assertNotEqual(done.stderr, "")

    def test_a_main_that_is_not_known_is_refused(self):
        done = self.run_hook(HOOKS / "lengths", "origin/main", cwd=self.repo("main", 1))
        self.assertEqual(done.returncode, 1)
        self.assertIn("main, 'origin/main', is not known", done.stdout)


if __name__ == "__main__":
    unittest.main()
