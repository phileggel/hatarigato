---
name: release
description: Prepare a version of hatarigato for the owner to publish - its number, its archive, its notes, its tag and its draft on GitHub. Use only when the owner asks for a release.
---

# Prepare a release

The owner's word starts it, and the owner alone publishes it. A release is made of what is on
`main`: nothing is built or changed for it but the number of the version.

1. **What is in it.** `git log --oneline <last v* tag>..origin/main`, and the pull request of each
   `feat` and `fix`. With none, say so and stop. A `feat` raises the middle number, `fix` alone
   the last one. Look for what a user of the version before must now do otherwise, and try it
   with the program of that version, `~/.cargo/bin/hatarigato` or its archive: does a state that
   it saved still load? The answer goes in the notes. Such a program started with no script is a
   server that waits for its client: give it `</dev/null`.
2. **The number.** A pull request `chore: set the version to X` changes `Cargo.toml` and
   `Cargo.lock` alone, and lands as `CLAUDE.md` says. Wait until `Quality` is green on `main`.
3. **The archive.** `python3 .claude/skills/release/archive.py <a new folder>`, on `main`, the
   folder outside the repository. It first runs `cargo audit`
   (`cargo install --locked cargo-audit`), and stops on a dependency with a known vulnerability,
   which is updated by a pull request. It refuses what a release must not be, and a clone that
   changes while it builds: leave it alone meanwhile. A licence that it asks for goes in `licences.txt`, by a pull request, and the archive is made again.
4. **Try it.** Unpack the archive, and run a script with that program and a real ROM image, for
   each `feat` that `hatarigato run` can show.
5. **The notes.** Those of the last release are the model: `gh release view <tag> --json body`.
   One line on what it brings, then New, Changed, What it needs, Install, Known limits. They are
   for a user: no pull request, no number of an issue. The limits are those of `README.md`, and
   the links name the new tag.
6. **The tag and the draft.** On the commit that the script told:
   `git tag -a vX -m "vX" <commit>`, `git push origin vX`, then
   `gh release create vX --draft --verify-tag --title vX --notes-file <notes> <archive> <sum>`.
   Download both files again, and check the sum. A `main` that moved on since is left for the
   next version, unless the owner wants it in: then all is made again, before the tag.
7. **Say it.** What it brings, what a user must do otherwise, and the link of the draft. The owner
   publishes it there, or with `! gh release edit vX --draft=false`.

Once it is published, and only on the owner's yes, put the program in `~/.cargo/bin`: other
sessions may be running the one that is there, and none of them is stopped.
