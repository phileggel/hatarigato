# CLAUDE.md

An MCP server that keeps one Hatari (Atari ST) session open for an agent. This file
is how the work is done. The other documents:

- `README.md` is for a user: what it does, how to install it, and its limits of today.
- `docs/` is for who uses the tools: `reference.md` holds each tool and what its answer is
  worth, `lua.md` the scripts.
- The issues hold what is left to build.

The change that makes a document false brings it up to date.

## Rules

1. **It knows Hatari and the ST, and no game**: no title, no address inside one, no path
   of a project that uses it.
2. **This repository is public.** No ROM, disk image, memory dump or capture of a
   commercial program goes in it, nor the name or content of a private project. EmuTOS is
   what the live test runs on, and it is not committed either.
3. **Hatari is GPL and this is MIT.** Hatari is run as a separate program. None of its
   source is copied here. Code taken from an MIT project keeps its notice.
4. **A wrong answer must not read like a clean one.** What cannot be established is
   refused, with the reason: a timeout, a dead emulator, a short read, a resolution that
   cannot be converted.
5. **The machine's state is always known**: running, frozen or gone. A tool that needs one
   of them refuses in the others.
6. **A test that cannot fail is not a test.** A new check is seen red once.
7. **An answer is a fact, and the same fact twice.** The same call on the same frozen
   machine returns the same bytes. An answer holds what was read or done, never a guess,
   advice or a summary: no clock, no duration, no generated name.

## Work

This project runs daneel's flow (`flow@daneel`); its method is the plugin's `method.md`,
and this file and the project's documents hold only what is this project's own.

- A change is made on a branch cut from a fresh `main`: `type/slug`, the number of its
  issue, when it has one, leading the slug (`feat/1-session-start-stop`). Nothing is
  committed or pushed to `main`.
- One change is one commit on `main`, in the least code that does it. No option without a
  use. A correction on the branch is a `git commit --fixup <sha>`.
- A title is `type: description` or `type(scope): description`. Types: `feat` and `fix`
  for what a user of the server notices, else `docs`, `test`, `chore`, `refactor`, `ci`.
  Scopes are the tool groups: `session`, `machine`, `state`, `screen`. The description is
  imperative, starts in lowercase, is at most 100 characters and ends with no period. A
  body is five lines at most, and carries no `Co-Authored-By`.
- A source file, in Rust or in Python, has 600 lines at most. Its tests go in a file of their
  own, `tests.rs` in the folder of the module or in `tests/`, which has no limit. A file that is
  already over it does not get longer than on `main`.
- The gate is the pre-push hook: the length of the source files, `cargo fmt --check`,
  `cargo clippy` with no warning, `cargo test`, and `ruff` and the tests for what is in Python.
  Once per clone: `git config core.hooksPath .githooks`. The `Quality` workflow runs the same on
  GitHub.
- A change to a tool is also run on a real Hatari:
  `TOS=<image> xvfb-run -a cargo test -- --ignored`.
- Every change, once committed and before it is pushed, gets one `/code-review medium`:
  code, a script or a document. Each finding is reproduced, by a test seen red where one
  can hold it, then fixed, or declined by the owner. One that cannot be reproduced is told
  in the pull request, with what was tried. The agent also reads the diff itself for what
  rule 2 bans.
- What goes wrong in this code, and a review looks for first: a short or stale read
  returned as an answer; a call cancelled at an `.await`, and what the next one meets; a
  wait with no bound, or one that hides the client's end; a panic that Hatari, a file or
  the client can cause; a `SAFETY` comment that a caller breaks; a test that cannot fail.
- The branch is pushed and a pull request opened under the commit's title, naming the
  issue it closes when it has one (`Closes #n`). Its body holds one line per finding of
  the review, with what became of it, or `review: no finding`. For a change to a tool,
  it also holds the live run made on the pushed commit: the command, with
  `TOS=<image>` and never the image's path, the counts of tests passed and failed, and
  that commit. A later push brings the body up to date, with a new live run. Once the gate
  and `Quality` are green, the live run of the last commit has no failure and every
  finding is settled, the agent squashes it into `main`
  under that title, with the commit's body and nothing of its fixups. The owner reads no
  pull request: the review is what stands between a change and `main`.
- A failure of the live run is never settled by running it again. One that the change
  causes is fixed in it. One that it does not cause is fixed in it too, in place of the
  method's `flaky` issue, when the failure was reproduced and only the test is at fault: the
  pull request holds the output, less any local path, the cause and how it was shown, and
  the fix is reviewed before the merge. For any other, or in doubt, a `flaky` issue is filed
  with that output, put on the board, and fixed in a pull request of its own before the
  change is merged. When the cause cannot be found, that pull request makes the test say
  what it saw, and the owner decides whether the change goes on. The branch then takes in
  `main` and gets a live run of its own.
- The `Quality` run of the merge commit is read too. Until it is green, nothing is merged
  except what repairs it, and no batch is tagged. A red one comes first: its cause is
  fixed, or a `flaky` issue is filed and fixed.
- Never force-push, rewrite published history, bypass a hook, or make a tag, without the
  owner's word. The one exception is the `batch/<date>` tag that ends a batch. The owner alone
  publishes a version: the agent prepares its draft.

## Backlog

GitHub issues, on the `hatarigato` board: **Inbox** waits for the owner, **Ready** may
enter a batch once labelled and sized, **Queued** is the batch the owner approved and is
taken from the top, then **In progress**, **In review** and **Done**. A feature or a bug
says its *Done when*.
Issues are public, whatever the board is. `/run-entry` takes one from Queued to closed,
and `/run-batch` takes them all and ends the batch.

No document reports progress or promises what is not built. No file tells how it came to
be; `git log` holds that.
