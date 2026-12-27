---
name: run-batch
description: Run the batch the owner approved, every Queued issue of hatarigato through run-entry in order, then end it with its tag, its audit and a closing brief. Use only when the owner says to run or to do the batch.
---

# Run the batch

It chains what exists and decides nothing: an issue is `/run-entry`'s, the batch is the
owner's. `{flow}` is the `installPath` of `flow@daneel` for this project in
`~/.claude/plugins/installed_plugins.json`.

1. **Show it.** `git status --short` is empty, and `main` is checked out and fresh
   (`git pull --ff-only`). Else stop and say so. `python3 {flow}/scripts/project.py batch`
   prints the issues in order. With none Queued, In progress or In review, look for the tag
   of that batch, `git ls-remote --tags origin 'batch/<name>'`: with no tag, the batch was
   stopped before its end, so go to step 4; with the tag and no `batch-audit` issue of that
   name, only the audit and what follows it are left; with both, there is no batch to run:
   say so, and offer `/flow:plan-batch`. Else show the list and start: the owner's word was
   the yes.
2. **Ask first.** Read every issue left, as `/run-entry` does, and the code it names. What only the owner can
   answer is asked now, one question at a time, and each answer is recorded on its issue as
   `/run-entry` says. After that, a question is asked only for what the reading could not
   show.
3. **Run them.** `/run-entry` for each, in order; one that has a branch or a pull request
   goes on from there. No yes is asked between two issues: one line says what landed, and
   the next starts.
   - Once one is committed, the next may be prepared in a worktree of its own, even on the
     same files, unless it needs the first. It goes In progress when that worktree is made.
     They land in order: once the first is merged or left, the other is put on the
     fresh `main` before its review and its last live run.
   - A live run has the computer to itself: no build, no test, no gate and no other live run
     beside it. To read and to write is what can be done meanwhile.
   - An issue that waits for the owner is named and left, its question in a comment, with the
     label `needs-owner`; the next one is taken, unless that one needs it.
   - The same check that fails three times on one issue stops the batch: say where, and what
     was tried.
4. **End it**, once every issue is Done or left:
   - An issue left goes back to Ready: `python3 {flow}/scripts/project.py back <n>`. One with
     `needs-owner` goes to Inbox instead.
   - The worktrees and the branches that this run made are removed once merged, on GitHub
     too. Anything else that is found is named and not touched.
   - `main` is checked out and fresh (`git pull --ff-only`), and the `Quality` run of that
     very commit is green.
   - That commit gets the tag, annotated, with the name of the batch on the board:
     `git tag -a batch/<name> -m "Batch <name>" <hash>`, then `git push origin batch/<name>`.
     A batch where nothing landed gets no tag and no audit.
   - `/flow:flow-audit`.
5. **Say it**, last and in plain words: what landed, each with its pull request; what a user
   of the server notices, or nothing; what was left, and why; what the audit found; whether
   a `feat` or a `fix` waits for a release. Then what the audit asks of the owner, one
   question at a time.

The batch is never added to, reordered or cut without the owner's yes. No release is made.
