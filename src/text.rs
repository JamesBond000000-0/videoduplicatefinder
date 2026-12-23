use serde::{Deserialize, Serialize};

/// UI language. English strings double as the translation catalog keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lang {
    #[default]
    English,
    Japanese,
}

impl Lang {
    /// Display name of the language, written in that language.
    pub fn label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Japanese => "日本語",
        }
    }
}

/// "1 file" / "2 files" - whole strings with a count, never "(s)" fragments.
pub fn count_noun(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

/// Convenience wrapper for the most common noun.
pub fn files(count: usize) -> String {
    count_noun(count, "file", "files")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singular_for_one() {
        assert_eq!(count_noun(1, "group", "groups"), "1 group");
    }

    #[test]
    fn plural_for_zero_and_many() {
        assert_eq!(count_noun(0, "group", "groups"), "0 groups");
        assert_eq!(count_noun(2, "group", "groups"), "2 groups");
    }

    #[test]
    fn files_helper() {
        assert_eq!(files(1), "1 file");
        assert_eq!(files(3), "3 files");
    }
}
