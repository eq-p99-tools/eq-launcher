//! Index the map files in a resolved selection without touching the installation.
use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};

use crate::{Entry, Kind, Selection, manifest::validate_path};

/// One source of map data for a zone, retaining the exact manifest path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layer<'a> {
    /// Directory ID for named packs, or None for the conventional maps directory.
    pub pack: Option<&'a str>,
    /// Positive decimal suffix without leading zeroes, or None for a base file.
    /// Decimal text avoids an integer size limit on valid layer filenames.
    pub number: Option<&'a str>,
    pub entry: &'a Entry,
}

/// A read-only view of selected map entries, independent of file presence.
#[derive(Debug)]
pub struct Inventory<'a> {
    packs: Vec<&'a str>,
    zones: BTreeMap<String, Vec<Layer<'a>>>,
}

impl<'a> Inventory<'a> {
    /// Unique named pack IDs in stable order. Conventional maps need no flag.
    pub fn pack_ids(&self) -> &[&'a str] {
        &self.packs
    }

    /// Exact ASCII case-insensitive zone match. Conventional maps come first,
    /// then each named pack, with the base and numbered files in numeric order.
    pub fn layers(&self, zone: &str) -> &[Layer<'a>] {
        self.zones
            .get(&zone.to_ascii_lowercase())
            .map_or(&[], Vec::as_slice)
    }
}

/// Validate a single portable directory name before using it as a pack ID.
pub fn validate_pack_id(id: &str) -> Result<()> {
    validate_path(id)?;
    ensure!(
        id.starts_with(|c: char| c.is_ascii_alphanumeric())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "invalid map pack ID {id:?}"
    );
    Ok(())
}

pub(crate) fn parse_filename(file: &str) -> Result<(&str, Option<&str>)> {
    let (stem, ext) = file.rsplit_once('.').context("missing map extension")?;
    ensure!(ext.eq_ignore_ascii_case("txt"), "expected a .txt map");
    let (zone, number) = match stem.rsplit_once('_') {
        Some((zone, digits)) if digits.bytes().all(|b| b.is_ascii_digit()) => {
            let number = digits.trim_start_matches('0');
            ensure!(!number.is_empty(), "expected a positive map layer");
            (zone, Some(number))
        }
        _ => (stem, None),
    };
    ensure!(
        zone.starts_with(|c: char| c.is_ascii_alphanumeric())
            && zone.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid map zone {zone:?}"
    );
    Ok((zone, number))
}

/// Collect only selected map entries. Reject ambiguous names before launch.
/// Separate packs can each provide their own base and layer for the same zone.
pub fn inventory(selected: &Selection) -> Result<Inventory<'_>> {
    let mut packs = BTreeMap::new();
    let mut zones: BTreeMap<String, Vec<Layer<'_>>> = BTreeMap::new();
    for entry in selected
        .files
        .iter()
        .filter(|entry| entry.kind == Kind::Map)
    {
        validate_path(&entry.path)?;
        let parts = entry.path.split('/').collect::<Vec<_>>();
        let (pack, file) = match parts.as_slice() {
            ["maps", file] => (None, *file),
            ["maps", "packs", id, file] => {
                validate_pack_id(id)?;
                let known = packs.entry(id.to_ascii_lowercase()).or_insert(*id);
                ensure!(known == id, "map pack ID case collision: {known} and {id}");
                (Some(*id), *file)
            }
            _ => bail!("unsupported map layout: {}", entry.path),
        };
        let (zone, number) =
            parse_filename(file).with_context(|| format!("invalid map {}", entry.path))?;
        zones
            .entry(zone.to_ascii_lowercase())
            .or_default()
            .push(Layer {
                pack,
                number,
                entry,
            });
    }

    for layers in zones.values_mut() {
        // Equal-width digit strings have the same numeric and lexical ordering.
        layers.sort_unstable_by_key(|layer| {
            (
                layer.pack,
                layer.number.map(|digits| (digits.len(), digits)),
            )
        });
        for pair in layers.windows(2) {
            ensure!(
                (pair[0].pack, pair[0].number) != (pair[1].pack, pair[1].number),
                "duplicate map layer: {} and {}",
                pair[0].entry.path,
                pair[1].entry.path
            );
        }
    }
    let mut packs = packs.into_values().collect::<Vec<_>>();
    packs.sort_unstable();
    Ok(Inventory { packs, zones })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(paths: &[&str]) -> Selection {
        Selection {
            server_component: None,
            revision: "demo".into(),
            generation: "titanium".into(),
            files: paths
                .iter()
                .map(|path| Entry {
                    path: path.to_string(),
                    size: 1,
                    sha256: "a".repeat(64),
                    component: "sample".into(),
                    kind: Kind::Map,
                })
                .collect(),
            excluded: vec!["maps/packs/disabled/demo.txt".into()],
        }
    }

    #[test]
    fn conventional_and_overlapping_named_packs_remain_distinct() {
        let selected = selection(&[
            "maps/packs/slate/demo_4.txt",
            "maps/packs/atlas-2/demo.txt",
            "maps/demo_4.txt",
            "maps/packs/slate/demo.txt",
            "maps/demo.txt",
            "maps/packs/atlas-2/demo_4.txt",
        ]);
        let index = inventory(&selected).unwrap();
        assert_eq!(index.pack_ids(), ["atlas-2", "slate"]);
        let paths = index
            .layers("demo")
            .iter()
            .map(|l| l.entry.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            [
                "maps/demo.txt",
                "maps/demo_4.txt",
                "maps/packs/atlas-2/demo.txt",
                "maps/packs/atlas-2/demo_4.txt",
                "maps/packs/slate/demo.txt",
                "maps/packs/slate/demo_4.txt",
            ]
        );
    }

    #[test]
    fn sparse_positive_numbers_are_sorted_without_numeric_overflow() {
        let selected = selection(&[
            "maps/demo_10.txt",
            "maps/demo_100000000000000000000000000000000000000000.txt",
            "maps/demo_004.txt",
            "maps/demo_2.txt",
        ]);
        let index = inventory(&selected).unwrap();
        let numbers = index
            .layers("demo")
            .iter()
            .map(|l| l.number.unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            numbers,
            ["2", "4", "10", "100000000000000000000000000000000000000000"]
        );
        assert!(index.pack_ids().is_empty());
    }

    #[test]
    fn exact_zone_names_and_only_selected_map_files() {
        let mut selected = selection(&[
            "maps/demo2.txt",
            "maps/demo_extra_1.txt",
            "maps/Demo.TXT",
            "maps/demolition.txt",
            "core.dat",
        ]);
        selected.files.last_mut().unwrap().kind = Kind::Required;
        let index = inventory(&selected).unwrap();
        assert_eq!(index.layers("DEMO").len(), 1);
        assert_eq!(index.layers("demo")[0].entry.path, "maps/Demo.TXT");
        assert_eq!(index.layers("demo_extra")[0].number, Some("1"));
        assert!(index.layers("dem").is_empty());
        assert!(index.layers("demo_extra_1").is_empty());
        assert!(index.pack_ids().is_empty());
    }

    #[test]
    fn refuse_ambiguous_layers_and_pack_aliases() {
        for pair in [
            ["maps/demo.txt", "maps/DEMO.txt"],
            ["maps/demo_1.txt", "maps/demo_01.txt"],
            ["maps/packs/a/demo_4.txt", "maps/packs/a/demo_004.txt"],
            ["maps/packs/Atlas/demo.txt", "maps/packs/atlas/other.txt"],
        ] {
            assert!(inventory(&selection(&pair)).is_err(), "{pair:?}");
        }
    }

    #[test]
    fn invalid_pack_ids_and_layouts_fail_closed() {
        for id in [
            "", ".", "..", "a/b", r"a\b", "-option", "bad name", "NUL", "aux.txt", "x:", "a.",
        ] {
            assert!(validate_pack_id(id).is_err(), "{id:?}");
            assert!(inventory(&selection(&[&format!("maps/packs/{id}/demo.txt")])).is_err());
        }
        for path in [
            "demo.txt",
            "maps/x/demo.txt",
            "maps/packs/x/y/demo.txt",
            "maps/demo.csv",
            "maps/demo_0.txt",
            "maps/demo_-1.txt",
            "maps/demo_.txt",
            "maps/_2.txt",
        ] {
            assert!(inventory(&selection(&[path])).is_err(), "{path}");
        }
    }
}
