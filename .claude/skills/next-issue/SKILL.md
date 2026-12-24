---
name: next-issue
description: Take one hatarigato issue from Ready to closed - pick it, build it, prove it, have it reviewed, push it. Use when the owner says to take the next issue, or names one to do.
---

# Next issue

1. **Pick.** The issue the owner named, or the top of Ready:
   `gh project item-list 11 --owner phileggel --format json`. Read the whole
   issue. If its *Done when* is missing or reads two ways, ask one question and stop.
   Move it to In progress.
2. **Prove the gap.** Write the check that will hold the change, and see it red.
3. **Build** the least that turns it green.
4. **Run it for real.** For the driver or a tool:
   `TOS=<image> xvfb-run -a python3 -m unittest tests.test_live`. Ask where a ROM image is
   if none is known. A step that was not run is reported as not run.
5. **Review.** One pass of `python-reviewer`, with one or two precise questions. Fix each
   finding, or put it to the owner.
6. **Land.** One commit naming the issue. Show the owner what changed and push on their
   word; the hook runs the gate.
7. **Close** the issue with one comment saying what was verified, and move it to Done.

End with what now works, the gate's numbers, and what is left.
