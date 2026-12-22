# Writing release notes

Add a note in the same pull request as a change users will notice.
Internal changes can skip this step.

## Write for the person using EQ Launcher

Start with what someone can do or the problem they’ll recognize. Aim for
one or two short sentences per bullet. For a new option, say where to find
it and whether it starts on. If an upgrade needs action, lead with that step.

Use **bold** for controls, **→** for menu paths and backticks for commands,
settings and filenames. Leave out issue numbers, commit IDs and
implementation details.

If a repair or update changes files, tell people which files it affects
and what happens to their own edits.

- **Good** — **Verify files** and repairs leave your own map labels in `maps/player/` alone.
- **Too vague** — Improved map handling.

## Add a file

Run `reno new launch-utilities` from the repository root. Keep the generated
suffix and replace the template with only the sections you need.

You can also write the file by hand without Reno or PyYAML. Use a short
slug and a fresh 16-character lowercase hexadecimal suffix, for example
`releasenotes/notes/launch-utilities-a4c27e1b3d905f68.yaml`.
To generate a suffix with the Python standard library, run
`python -c "import secrets; print(secrets.token_hex(8))"`.

Use `features` for new capabilities, `fixes` for bugs and `other` for
removals, upgrade tips and compatibility changes. Each section holds a
list of Markdown strings. The workflow adds the headings and bullets.

```yaml
features:
  - "Install NinjaLooter or P99 Login Proxy under **Play → Utilities**. Use the arrow beside **Launch EQ** to open either one."
```

For a fix, name the symptom and when it happened.

```yaml
fixes:
  - "Repairing your installation now preserves your map edits and custom UI skins."
```

Check the [pull request preview](../.github/workflows/release-notes.yml).
Keep the file in Git after release. Create a new file for each later change.

## How notes reach a release

The [release workflow](../.github/workflows/release.yml) uses Reno to
collect notes from the tagged commit.

- A release candidate covers changes since the previous candidate in the
  same series. The first candidate starts from the previous stable release.
- A stable release combines changes since the previous stable release.
  The `notes/rollup/` directory holds stable-only highlights from earlier
  candidates that predate this workflow. Add new files directly to `notes/`.

Keep recurring setup instructions in
[the release footer](../.github/RELEASE_FOOTER.md).
