---
name: next-issue
description: Take one hatarigato issue from Queued to closed - pick it, build it, prove it, have it reviewed, merge it. Use when the owner says to take the next issue, or names one to do.
---

# Next issue

1. **Pick.** The issue the owner named, or the top of Queued:
   `gh project item-list 11 --owner phileggel --format json`. Read the whole
   issue. If the *Done when* of a feature or a bug is missing, or the issue reads two
   ways, ask one question and stop. Move it to In progress, and cut its branch from a
   fresh `main`.
2. **Prove the gap.** Write the check that will hold the change, and see it red.
3. **Build** the least that turns it green.
4. **Run it for real.** For the driver or a tool:
   `TOS=<image> xvfb-run -a cargo test -- --ignored`. Ask where a ROM image is
   if none is known. A step that was not run is reported as not run.
5. **Review.** Commit, so that new files are read too, then one `/code-review medium` of the
   branch. Settle each finding as `CLAUDE.md` says, and read the diff for what its rule 2
   bans.
6. **Land.** One commit, its corrections as fixups. For the driver or a tool, a fixup made
   after the live run means running it again. Push the branch, where the hook runs
   the gate, and open the pull request that closes the issue. Its body holds one line per
   finding of the review, with what became of it, or `review: no finding`; for the driver
   or a tool, also the live run on the pushed commit: the command, the count of tests
   passed and that commit. Move the issue to In review. Once `Quality` is green and every finding is settled, squash it
   into `main` under the commit's title and body:
   `gh pr merge <n> --squash --subject "<title> (#<n>)" --body "<body>"`.
7. **Close.** One comment on the issue saying what was verified, and move it to Done.

End with what now works, the gate's numbers, and what is left.
