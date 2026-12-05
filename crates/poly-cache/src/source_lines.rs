//! The normalised source lines a file's findings point at.
//!
//! Stamping a finding's fingerprint (ADR 0087) hashes the text of the first line of its span, so a
//! run that replays a record would otherwise open every file it reports on just to read those
//! lines again. A record keeps the lines instead: they describe the bytes its [`ContentDigest`]
//! vouches for, so a replay can compute exactly the fingerprints the recording run computed,
//! without touching the file.
//!
//! The entries are keyed by 1-based line number and hold the whitespace-normalised line, the same
//! form the fingerprint hashes. Only the lines findings point at are kept, so the table is a
//! handful of entries per file rather than the file itself.
//!
//! The text lives in one buffer per file and the entries hold offsets into it: a loaded index keeps
//! a table for every file the run reports on, so paying a separate allocation, a `String` header
//! and its slack per line would cost megabytes on a finding-heavy tree.
//!
//! [`ContentDigest`]: crate::ContentDigest

/// Where one line's text sits in the [`SourceLines`] buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    line: u32,
    start: u32,
    len: u32,
}

/// The lines of one file that findings point at, sorted by line number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceLines {
    text: Box<str>,
    entries: Vec<Entry>,
}

impl SourceLines {
    /// A table from `(line, text)` pairs; a later pair for one line replaces an earlier one.
    ///
    /// Sorted rather than inserted, so a caller can collect the lines of a file's findings in
    /// report order and pay one sort whatever order they arrive in.
    pub fn new(pairs: impl IntoIterator<Item = (u32, String)>) -> Self {
        let mut pairs: Vec<(u32, String)> = pairs.into_iter().collect();
        if pairs.is_empty() {
            return Self::default();
        }
        pairs.sort_by_key(|(line, _)| *line);
        pairs.dedup_by(|later, earlier| {
            if later.0 == earlier.0 {
                earlier.1 = std::mem::take(&mut later.1);
                true
            } else {
                false
            }
        });
        let total: usize = pairs.iter().map(|(_, text)| text.len()).sum();
        let mut text = String::with_capacity(total);
        let mut entries = Vec::with_capacity(pairs.len());
        for (line, line_text) in pairs {
            let start = text.len();
            text.push_str(&line_text);
            entries.push(Entry {
                line,
                start: u32::try_from(start).unwrap_or(u32::MAX),
                len: u32::try_from(line_text.len()).unwrap_or(u32::MAX),
            });
        }
        Self {
            text: text.into_boxed_str(),
            entries,
        }
    }

    /// The normalised text of 1-based `line`, when the table holds it.
    pub fn get(&self, line: u32) -> Option<&str> {
        let index = self.entries.binary_search_by_key(&line, |entry| entry.line).ok()?;
        let entry = self.entries[index];
        let (start, len) = (entry.start as usize, entry.len as usize);
        self.text.get(start..start.checked_add(len)?)
    }

    /// Whether nothing was recorded: a file whose findings all lack a span, or a record that found
    /// nothing across all its findings.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How many lines the table holds.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The lines, in order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, &str)> {
        self.entries
            .iter()
            .filter_map(move |entry| self.get(entry.line).map(|text| (entry.line, text)))
    }

    /// Add every line of `other` this table does not already hold.
    ///
    /// A record that keeps an earlier record's engine segments keeps their lines too, so the table
    /// covers every finding the merged record can replay.
    pub fn merge(&mut self, other: &SourceLines) {
        if other.is_empty() {
            return;
        }
        let missing: Vec<(u32, String)> = other
            .iter()
            .filter(|(line, _)| self.get(*line).is_none())
            .map(|(line, text)| (line, text.to_owned()))
            .collect();
        if missing.is_empty() {
            return;
        }
        let mut pairs: Vec<(u32, String)> = self.iter().map(|(line, text)| (line, text.to_owned())).collect();
        pairs.extend(missing);
        *self = Self::new(pairs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_pair_for_one_line_replaces_the_earlier_one() {
        let table = SourceLines::new([(2, "first".to_owned()), (2, "second".to_owned())]);
        assert_eq!(table.len(), 1);
        assert_eq!(table.get(2), Some("second"));
    }

    #[test]
    fn lines_are_kept_in_order_and_missing_ones_are_none() {
        let table = SourceLines::new([(9, "nine".to_owned()), (1, "one".to_owned()), (4, "four".to_owned())]);
        assert_eq!(
            table.iter().collect::<Vec<_>>(),
            vec![(1, "one"), (4, "four"), (9, "nine")]
        );
        assert_eq!(table.get(4), Some("four"));
        assert_eq!(table.get(2), None);
        assert_eq!(table.get(100), None);
    }

    #[test]
    fn merging_keeps_the_text_the_table_already_had() {
        let mut table = SourceLines::new([(1, "mine".to_owned()), (2, "two".to_owned())]);
        table.merge(&SourceLines::new([(1, "theirs".to_owned()), (3, "three".to_owned())]));
        assert_eq!(table.get(1), Some("mine"));
        assert_eq!(table.get(3), Some("three"));
        assert_eq!(table.len(), 3);
    }

    #[test]
    fn an_empty_table_holds_nothing() {
        let table = SourceLines::default();
        assert!(table.is_empty());
        assert_eq!(table.get(1), None);
        assert_eq!(table.iter().count(), 0);
    }
}
