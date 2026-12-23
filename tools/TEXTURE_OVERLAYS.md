# Texture add-ons

A texture add-on supplies individual BMP or DDS members of a root S3D.
The native client reads the files directly. Titanium uses the same inputs
to build a replacement archive locally after the user approves the review.
The launcher keeps the original, named pack files and generated archives
separate so switching back needs no network access when those files are intact.

## Prepare a component

1. Add an optional component to the native profile with `graphics: true`
   and `overlay: true`. Give it a unique ID and label. Do not add a
   `legacy-` mirror, dependencies or overrides for the add-on.
2. List each member as a `skin` file with a size and SHA-256 at
   `graphics/packs/<id>/<archive>.s3d/<name>.bmp` or `.dds`. Preserve
   the original archive member name even for DDS data in a BMP slot.
3. Publish the member files in a ZIP. For a flat ZIP targeting one
   archive set the publisher archive destination to
   `graphics/packs/<id>/<archive>.s3d` with an empty `strip_prefix`.
   Record the exact HTTPS URL, size, SHA-256 and provenance page.
   No torrent is required. The installer checks the archive and members.
4. For each affected archive and each supported combination of base
   and add-ons, compute the exact Titanium result with the same locked
   dependencies used for the launcher.

   ```sh
   cargo run --locked -p eq-install --example compose_s3d -- BASE.s3d ADDON_DIR [OTHER_ADDON_DIR ...]
   ```

   Use a clean base, including a separate run for any full pack that
   replaces this archive. The tool reads a flat member directory for
   each add-on. Add `--compare EXISTING.s3d` after the base to require
   identical unpacked filenames and contents to a known existing copy.
5. Append the tool's `base_sha256`, `size` and `sha256` to a record in the
   top-level `compositions` list. Include `archive` (lowercase root file)
   and `overlays` (sorted IDs of only the add-ons affecting this archive).
   Add-ons affecting different archives combine independently. Two touching
   the same archive need a result for that combination. Conflicting writes
   to the same texture are rejected. Server-owned paths always win.

If an earlier tool packed the same files differently, include its verified
archive size and SHA-256 as an object in the record's optional `imports`
array only after the comparison passes. This can identify an existing mod.
It cannot authorize replacing an unknown installation or stand in for
a stock backup. A modified or unrecognized archive is preserved.

## Verify before release

Test stock → add-on → full pack with add-on → full pack alone → stock in a
disposable installation. Check that the original is restored exactly, the
named inputs are intact and subsequent scans use the signed result for
the active combination. Test an altered input and an altered output pin.
The staging tool, inventory and signature process are described in
[Data releases](DATA_RELEASES.md). Keep source assets and generated S3Ds
out of both Git repositories.
