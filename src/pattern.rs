use std::path::Path;

/// One gitignore-style rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternRule {
    pub negated: bool,
    pub dir_only: bool,
    pub anchored: bool,
    pub segments: Vec<String>,
}

/// Ordered set of rules; the last matching rule wins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatternSet {
    rules: Vec<PatternRule>,
}

impl PatternSet {
    pub fn parse(lines: &[String]) -> Self {
        let mut rules = Vec::new();
        for line in lines {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut rule = PatternRule {
                negated: false,
                dir_only: false,
                anchored: false,
                segments: Vec::new(),
            };
            let mut rest = line;
            // A leading \# or \! is a literal, not a comment or a negation.
            if rest.starts_with(r"\#") || rest.starts_with(r"\!") {
                rest = &rest[1..];
            } else if let Some(r) = rest.strip_prefix('!') {
                rule.negated = true;
                rest = r;
            }
            if let Some(r) = rest.strip_prefix('/') {
                rule.anchored = true;
                rest = r;
            }
            if let Some(r) = rest.strip_suffix('/') {
                rule.dir_only = true;
                rest = r;
            }
            rule.segments = split_segments(rest);
            // A rule with an interior slash is anchored to the root.
            rule.anchored |= rule.segments.len() > 1;
            if !rule.segments.is_empty() {
                rules.push(rule);
            }
        }
        Self { rules }
    }

    /// True when no rule was parsed: the set matches nothing.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn is_excluded(&self, relative: &Path, is_dir: bool) -> bool {
        let normalized = relative.to_string_lossy().replace('\\', "/");
        let path: Vec<&str> = normalized
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();

        let mut excluded = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule_matches(rule, &path) {
                excluded = !rule.negated;
            }
        }
        excluded
    }
}

/// Splits a rule body on path separators. Escapes are kept in the segment
/// text so `wildcard_match` can treat the escaped character literally.
fn split_segments(pattern: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut segment = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' => push_segment(&mut segments, &mut segment),
            '\\' => {
                let next = chars.peek().copied();
                if is_escape(next) {
                    segment.push('\\');
                    segment.push(chars.next().unwrap());
                } else if cfg!(windows) {
                    // An unescaped backslash is a path separator on Windows.
                    push_segment(&mut segments, &mut segment);
                } else {
                    segment.push('\\');
                }
            }
            c => segment.push(c),
        }
    }
    push_segment(&mut segments, &mut segment);
    segments
}

fn push_segment(segments: &mut Vec<String>, segment: &mut String) {
    if !segment.is_empty() {
        segments.push(std::mem::take(segment));
    }
}

/// Whether a backslash before `next` is an escape. On Windows only the
/// gitignore special characters are escaped; any other backslash is a path
/// separator. Elsewhere every backslash escapes the next character.
fn is_escape(next: Option<char>) -> bool {
    match next {
        None => false,
        #[cfg(windows)]
        Some(c) => matches!(c, '\\' | '#' | '!' | ' ' | '*' | '?'),
        #[cfg(not(windows))]
        Some(_) => true,
    }
}

fn rule_matches(rule: &PatternRule, path: &[&str]) -> bool {
    if rule.anchored {
        return segments_match(&rule.segments, path);
    }
    // Unanchored rules match at any depth (an ancestor match counts too).
    (0..path.len()).any(|start| segments_match(&rule.segments, &path[start..]))
}

/// Matches `rule` against a prefix of `path`: once every rule segment is
/// consumed the rest of the path is covered by the matched ancestor.
fn segments_match(rule: &[String], path: &[&str]) -> bool {
    match rule.first() {
        None => true,
        Some(segment) if segment == "**" => {
            (0..=path.len()).any(|skip| segments_match(&rule[1..], &path[skip..]))
        }
        Some(segment) => match path.first() {
            Some(part) if wildcard_match(segment, part) => segments_match(&rule[1..], &path[1..]),
            _ => false,
        },
    }
}

/// `*` matches any run of characters, `?` exactly one, within one segment.
/// A backslash escapes the next pattern character, which then matches
/// literally.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    #[cfg(windows)]
    let (pattern, text) = (pattern.to_lowercase(), text.to_lowercase());

    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<usize> = None;
    let mut resume = 0;

    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            resume = t;
            p += 1;
        } else if p < pattern.len() && unit_matches(&pattern, p, text[t]) {
            p += unit_len(&pattern, p);
            t += 1;
        } else if let Some(s) = star {
            p = s + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Number of pattern characters in the unit at `p`: two for an escape.
fn unit_len(pattern: &[char], p: usize) -> usize {
    if pattern[p] == '\\' && p + 1 < pattern.len() { 2 } else { 1 }
}

/// Whether the pattern unit at `p` matches `c` literally.
fn unit_matches(pattern: &[char], p: usize, c: char) -> bool {
    match pattern[p] {
        '\\' if p + 1 < pattern.len() => pattern[p + 1] == c,
        '?' => true,
        other => other == c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn rules(lines: &[&str]) -> PatternSet {
        PatternSet::parse(&lines.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn is_empty_reports_whether_any_rule_was_parsed() {
        assert!(PatternSet::default().is_empty());
        assert!(!rules(&["*.mp4"]).is_empty());
    }

    #[test]
    fn unanchored_rules_match_at_any_depth() {
        let set = rules(&["cache"]);
        assert!(set.is_excluded(Path::new("cache"), true));
        assert!(set.is_excluded(Path::new("a/b/cache"), true));
        assert!(!set.is_excluded(Path::new("a/cache_file.mp4"), false));
    }

    #[test]
    fn anchored_rules_match_only_from_the_root() {
        let set = rules(&["/build"]);
        assert!(set.is_excluded(Path::new("build"), true));
        assert!(!set.is_excluded(Path::new("a/build"), true));
    }

    #[test]
    fn double_star_spans_segments() {
        let set = rules(&["exports/**/*.mp4"]);
        assert!(set.is_excluded(Path::new("exports/a.mp4"), false));
        assert!(set.is_excluded(Path::new("exports/x/y/a.mp4"), false));
        assert!(!set.is_excluded(Path::new("other/a.mp4"), false));
    }

    #[test]
    fn directory_only_rules_ignore_files() {
        let set = rules(&["temp/"]);
        assert!(set.is_excluded(Path::new("temp"), true));
        assert!(!set.is_excluded(Path::new("temp"), false));
    }

    #[test]
    fn negations_win_when_last() {
        let set = rules(&["*.mp4", "!keep.mp4"]);
        assert!(set.is_excluded(Path::new("a.mp4"), false));
        assert!(!set.is_excluded(Path::new("keep.mp4"), false));
    }

    #[test]
    fn last_matching_rule_wins() {
        let set = rules(&["!a.mp4", "*.mp4"]);
        assert!(set.is_excluded(Path::new("a.mp4"), false));
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        assert!(rules(&["", "# note"]).is_excluded(Path::new("x"), false) == false);
    }

    #[test]
    fn question_mark_matches_one_character() {
        let set = rules(&["clip?.mp4"]);
        assert!(set.is_excluded(Path::new("clip1.mp4"), false));
        assert!(!set.is_excluded(Path::new("clip10.mp4"), false));
    }

    #[test]
    fn interior_slash_anchors_the_pattern() {
        let set = rules(&["doc/frotz"]);
        assert!(set.is_excluded(Path::new("doc/frotz"), true));
        assert!(!set.is_excluded(Path::new("a/doc/frotz"), true));
    }

    #[test]
    fn leading_bang_and_hash_can_be_escaped() {
        assert!(rules(&[r"\!important"]).is_excluded(Path::new("!important"), false));
        assert!(rules(&[r"\#temp"]).is_excluded(Path::new("#temp"), false));
        // An unescaped '#' is still a comment and '!' still negates.
        assert!(!rules(&["#comment"]).is_excluded(Path::new("#comment"), false));
    }

    #[test]
    fn escaped_spaces_are_literal() {
        assert!(rules(&[r"name\ with space"]).is_excluded(Path::new("name with space"), false));
    }

    #[test]
    fn escaped_wildcards_are_literal() {
        assert!(rules(&[r"a\*b"]).is_excluded(Path::new("a*b"), false));
        assert!(!rules(&[r"a\*b"]).is_excluded(Path::new("axb"), false));
    }

    #[cfg(windows)]
    #[test]
    fn backslashes_separate_segments_on_windows() {
        let set = rules(&[r"doc\frotz"]);
        assert!(set.is_excluded(Path::new("doc/frotz"), true));
        assert!(!set.is_excluded(Path::new("a/doc/frotz"), true));
    }
}
