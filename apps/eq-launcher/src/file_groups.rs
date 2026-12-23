//! Display groups retain source indices so opening a group can never change
//! the scan evidence or the list of approved writes.
use eq_install::Entry;
use std::collections::BTreeMap;

#[derive(Debug)]
pub struct FileGroup {
    pub label: String,
    pub indices: Vec<usize>,
}

impl FileGroup {
    pub fn title(&self) -> String {
        format!("{} ({})", self.label, crate::file_count(self.indices.len()))
    }
}

pub fn file_groups<'a>(
    files: impl Iterator<Item = (usize, &'a Entry)>,
    labels: &BTreeMap<String, String>,
) -> Vec<FileGroup> {
    let mut groups = BTreeMap::<&str, Vec<usize>>::new();
    for (index, file) in files {
        groups.entry(&file.component).or_default().push(index);
    }
    let mut groups: Vec<_> = groups
        .into_iter()
        .map(|(id, indices)| FileGroup {
            label: labels.get(id).map_or_else(|| id.to_owned(), Clone::clone),
            indices,
        })
        .collect();
    groups.sort_by(|a, b| a.label.cmp(&b.label));
    groups
}
