//! Which part of a file name an inline rename selects (stem, extension, all).

use unicode_segmentation::UnicodeSegmentation;

/// Which part of a file name is selected while renaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Stem,
    Extension,
    All,
}

impl Part {
    /// What a rename starts with: the stem of a file, all of a folder.
    pub fn initial(is_dir: bool) -> Self {
        if is_dir { Part::All } else { Part::Stem }
    }

    /// The next part when F2 is pressed again: stem → extension → all → stem
    /// (parts that don't exist are skipped).
    pub fn next(self, name: &str, is_dir: bool) -> Self {
        let order = [Part::Stem, Part::Extension, Part::All];
        let at = order.iter().position(|p| *p == self).unwrap_or(0);
        (1..=3)
            .map(|i| order[(at + i) % 3])
            .find(|p| p.range(name, is_dir).is_some_and(|r| r != self.range(name, is_dir).unwrap_or((0, 0))))
            .unwrap_or(self)
    }

    /// The part's (start, end) grapheme range in `name`, `None` if it has
    /// none. Extensions follow `Entry::split_name`: after the last dot,
    /// unless it's the first character; folders have none.
    pub fn range(self, name: &str, is_dir: bool) -> Option<(usize, usize)> {
        let len = name.graphemes(true).count();
        let dot = if is_dir { None } else { name.rfind('.').filter(|&i| i > 0) };
        let stem = dot.map_or(len, |i| name[..i].graphemes(true).count());
        match self {
            Part::All => Some((0, len)),
            Part::Stem => Some((0, stem)),
            Part::Extension => (dot.is_some() && stem + 1 < len).then_some((stem + 1, len)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Part::{self, All, Extension, Stem};

    #[test]
    fn ranges_skip_the_extension() {
        assert_eq!(Stem.range("report.final.txt", false), Some((0, 12)));
        assert_eq!(Extension.range("report.final.txt", false), Some((13, 16)));
        assert_eq!(All.range("report.final.txt", false), Some((0, 16)));
        // Folders, dotfiles, no dot, trailing dot.
        assert_eq!(Stem.range("my.folder", true), Some((0, 9)));
        assert_eq!(Extension.range("my.folder", true), None);
        assert_eq!(Stem.range(".gitignore", false), Some((0, 10)));
        assert_eq!(Extension.range(".gitignore", false), None);
        assert_eq!(Stem.range("README", false), Some((0, 6)));
        assert_eq!(Stem.range("foo.", false), Some((0, 3)));
        assert_eq!(Extension.range("foo.", false), None);
        assert_eq!(All.range("", false), Some((0, 0)));
    }

    #[test]
    fn ranges_count_graphemes_not_bytes() {
        // "ž" is 2 bytes, "e\u{301}" is 2 chars but one grapheme.
        assert_eq!(Stem.range("žaba.txt", false), Some((0, 4)));
        assert_eq!(Extension.range("žaba.txt", false), Some((5, 8)));
        assert_eq!(Stem.range("cafe\u{301}.ünï", false), Some((0, 4)));
        assert_eq!(Extension.range("cafe\u{301}.ünï", false), Some((5, 8)));
        assert_eq!(Stem.range("日本語.文書", false), Some((0, 3)));
        assert_eq!(All.range("日本語.文書", false), Some((0, 6)));
    }

    #[test]
    fn f2_cycles_through_the_parts() {
        assert_eq!(Part::initial(false), Stem);
        assert_eq!(Part::initial(true), All);
        let name = "a.txt";
        assert_eq!(Stem.next(name, false), Extension);
        assert_eq!(Extension.next(name, false), All);
        assert_eq!(All.next(name, false), Stem);
        // No extension: stem and all are the same range, nothing to cycle.
        assert_eq!(Stem.next("README", false), Stem);
        assert_eq!(All.next("folder.x", true), All);
    }
}
