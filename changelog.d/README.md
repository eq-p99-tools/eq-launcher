# Writing release notes

For a user-facing change, add a small Markdown file here in the same PR.
Write a bullet about what changed for the person using the launcher.
For example, `map-restore.fix.md` might contain the following.

> - Restoring Titanium maps now keeps your custom labels.

Use `<slug>.feature.md`, `<slug>.fix.md` or `<slug>.md` for other changes.
Choose a unique name and leave the file in Git. Internal work can omit a note.
Open the release notes check on your PR to review the wording.

The shared Towncrier workflow collects changes since the preceding RC
of this version or, for the first RC, since the last stable release.
A stable release combines all changes since the last stable tag.
The `rollup/` directory preserves highlights from before this workflow
was adopted for the first stable release. New notes go here at the top level.

Keep recurring installation instructions in
[the release footer](../.github/RELEASE_FOOTER.md).
